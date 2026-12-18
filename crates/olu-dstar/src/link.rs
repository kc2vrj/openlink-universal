//! A protocol-neutral view of the D-STAR link protocols (DExtra, DCS, DPlus), so the reflector and
//! client state machines are written once. DCS carries the header in every voice packet; the
//! codec turns that into a header frame when a stream starts, and rebuilds DCS packets from the
//! last header seen for each outgoing stream.

use crate::dsvt::DvFrame;
use crate::header::{Call, Header};
use crate::{dcs, dextra, dplus};
use std::collections::HashMap;
use std::net::SocketAddr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Proto {
    DExtra,
    Dcs,
    DPlus,
}

impl Proto {
    pub fn name(self) -> &'static str {
        match self {
            Proto::DExtra => "dextra",
            Proto::Dcs => "dcs",
            Proto::DPlus => "dplus",
        }
    }

    /// DPlus stations link to the whole reflector, receive every module's streams and name a
    /// module in RPT2 when they talk.
    pub fn all_modules(self) -> bool {
        self == Proto::DPlus
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    /// DPlus first link step; the reflector echoes it.
    Connect,
    /// `reflector`: the reflector callsign the station asked for (DCS only).
    Link { call: Call, target: u8, reflector: Option<Call> },
    Unlink { call: Call },
    Ack,
    Nak,
    Keepalive { call: Call },
    Disconnected,
    Dv(DvFrame),
}

#[derive(Debug, Clone)]
struct TxStream {
    header: Header,
    counter: u32,
}

pub struct Codec {
    proto: Proto,
    /// DCS receive: last stream ID seen from each sender.
    rx_stream: HashMap<SocketAddr, u16>,
    /// DCS transmit: header and frame counter per outgoing stream.
    tx: HashMap<u16, TxStream>,
}

impl Codec {
    pub fn new(proto: Proto) -> Codec {
        Codec { proto, rx_stream: HashMap::new(), tx: HashMap::new() }
    }

    pub fn proto(&self) -> Proto {
        self.proto
    }

    pub fn decode(&mut self, from: SocketAddr, b: &[u8]) -> Vec<Msg> {
        match self.proto {
            Proto::DExtra => match dextra::Packet::parse(b) {
                Some(dextra::Packet::Link { call, target }) => vec![Msg::Link { call, target, reflector: None }],
                Some(dextra::Packet::Unlink { call }) => vec![Msg::Unlink { call }],
                Some(dextra::Packet::Ack { .. }) => vec![Msg::Ack],
                Some(dextra::Packet::Nak { .. }) => vec![Msg::Nak],
                Some(dextra::Packet::Keepalive { call }) => vec![Msg::Keepalive { call }],
                Some(dextra::Packet::Disconnected) => vec![Msg::Disconnected],
                Some(dextra::Packet::Dv(f)) => vec![Msg::Dv(f)],
                None => vec![],
            },
            Proto::Dcs => match dcs::Packet::parse(b) {
                Some(dcs::Packet::Link { call, target, reflector }) => vec![Msg::Link { call, target, reflector: Some(reflector) }],
                Some(dcs::Packet::Unlink { call }) => vec![Msg::Unlink { call }],
                Some(dcs::Packet::Ack { .. }) => vec![Msg::Ack],
                Some(dcs::Packet::Nak { .. }) => vec![Msg::Nak],
                Some(dcs::Packet::Keepalive { call }) => vec![Msg::Keepalive { call }],
                Some(dcs::Packet::Voice { header, stream_id, seq, ambe, data, .. }) => {
                    let mut out = Vec::with_capacity(2);
                    if self.rx_stream.get(&from) != Some(&stream_id) {
                        self.rx_stream.insert(from, stream_id);
                        out.push(Msg::Dv(DvFrame::Header { stream_id, header }));
                    }
                    let v = DvFrame::Voice { stream_id, seq, ambe, data };
                    if v.is_last() {
                        self.rx_stream.remove(&from);
                    }
                    out.push(Msg::Dv(v));
                    out
                }
                None => vec![],
            },
            Proto::DPlus => match dplus::Packet::parse(b) {
                Some(dplus::Packet::Connect) => vec![Msg::Connect],
                Some(dplus::Packet::Disconnect) => vec![Msg::Unlink { call: Call::new("") }],
                Some(dplus::Packet::Login { call }) => vec![Msg::Link { call, target: b' ', reflector: None }],
                Some(dplus::Packet::LoginOk) => vec![Msg::Ack],
                Some(dplus::Packet::LoginRefused) => vec![Msg::Nak],
                Some(dplus::Packet::Keepalive) => vec![Msg::Keepalive { call: Call::new("") }],
                Some(dplus::Packet::Dv(f)) => vec![Msg::Dv(f)],
                None => vec![],
            },
        }
    }

    /// Encode a voice frame. DCS: a header frame is remembered (nothing is sent) and voice is
    /// sent with it; voice for a stream whose header was never seen is dropped.
    pub fn encode_dv(&mut self, f: &DvFrame) -> Option<Vec<u8>> {
        match self.proto {
            Proto::DExtra => Some(f.encode()),
            Proto::DPlus => Some(dplus::Packet::Dv(f.clone()).encode()),
            Proto::Dcs => match f {
                DvFrame::Header { stream_id, header } => {
                    if self.tx.len() > 64 {
                        self.tx.clear();
                    }
                    let counter = self.tx.get(stream_id).map(|t| t.counter).unwrap_or(0);
                    self.tx.insert(*stream_id, TxStream { header: header.as_ref().clone(), counter });
                    None
                }
                DvFrame::Voice { stream_id, seq, ambe, data } => {
                    let t = self.tx.get_mut(stream_id)?;
                    let p = dcs::Packet::Voice { header: Box::new(t.header.clone()), stream_id: *stream_id, seq: *seq, ambe: *ambe, data: *data, counter: t.counter };
                    t.counter = (t.counter + 1) & 0xFF_FFFF;
                    if f.is_last() {
                        self.tx.remove(stream_id);
                    }
                    Some(p.encode())
                }
            },
        }
    }

    pub fn link(&self, station: Call, target: u8, reflector: &str) -> Vec<u8> {
        match self.proto {
            Proto::DExtra => dextra::Packet::Link { call: station, target }.encode(),
            Proto::Dcs => dcs::Packet::Link { call: station, target, reflector: Call::new(reflector) }.encode(),
            Proto::DPlus => dplus::CONNECT.to_vec(),
        }
    }

    /// DPlus second link step, sent after the reflector echoes the connect.
    pub fn login(&self, station: Call) -> Vec<u8> {
        dplus::Packet::Login { call: station }.encode()
    }

    /// DPlus: the reflector's echo of a connect.
    pub fn connect_reply(&self) -> Vec<u8> {
        dplus::CONNECT.to_vec()
    }

    pub fn unlink(&self, station: Call) -> Vec<u8> {
        match self.proto {
            Proto::DExtra => dextra::Packet::Unlink { call: station }.encode(),
            Proto::Dcs => dcs::Packet::Unlink { call: station }.encode(),
            Proto::DPlus => dplus::DISCONNECT.to_vec(),
        }
    }

    pub fn ack(&self, station: Call, target: u8, ok: bool) -> Vec<u8> {
        match (self.proto, ok) {
            (Proto::DExtra, true) => dextra::Packet::Ack { call: station, target }.encode(),
            (Proto::DExtra, false) => dextra::Packet::Nak { call: station, target }.encode(),
            (Proto::Dcs, true) => dcs::Packet::Ack { call: station, target }.encode(),
            (Proto::Dcs, false) => dcs::Packet::Nak { call: station, target }.encode(),
            (Proto::DPlus, true) => dplus::Packet::LoginOk.encode(),
            (Proto::DPlus, false) => dplus::Packet::LoginRefused.encode(),
        }
    }

    /// Reply to an unlink, sent by a reflector.
    pub fn unlinked(&self, station: Call) -> Vec<u8> {
        match self.proto {
            Proto::DExtra => dextra::Packet::Disconnected.encode(),
            Proto::Dcs => dcs::Packet::Unlink { call: station }.encode(),
            Proto::DPlus => dplus::DISCONNECT.to_vec(),
        }
    }

    pub fn reflector_keepalive(&self, reflector: &str, module: u8, station: &Call) -> Vec<u8> {
        match self.proto {
            Proto::DExtra => dextra::Packet::Keepalive { call: Call::new(reflector) }.encode(),
            Proto::Dcs => dcs::reflector_keepalive(reflector, module, station),
            Proto::DPlus => dplus::KEEPALIVE.to_vec(),
        }
    }

    pub fn station_keepalive(&self, station: &Call, reflector: &str, module: u8) -> Vec<u8> {
        match self.proto {
            Proto::DExtra => dextra::Packet::Keepalive { call: Call::new(&station.base()) }.encode(),
            Proto::Dcs => dcs::station_keepalive(station, &Call::with_module(reflector, module)),
            Proto::DPlus => dplus::KEEPALIVE.to_vec(),
        }
    }

    pub fn forget(&mut self, from: SocketAddr) {
        self.rx_stream.remove(&from);
    }
}
