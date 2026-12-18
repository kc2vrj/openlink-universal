//! IAX2 for OpenLink Universal: the RFC 5456 wire format, G.711, and a sans-IO endpoint that
//! places and accepts calls, with an AllStarLink node-linking profile.

pub mod frame;
pub use olu_codec::g711;
pub mod jitter;
pub mod endpoint;

pub use endpoint::{Accept, CallInfo, CallState, Dial, Endpoint, EndpointConfig, Event, Output, Peer, PeerInfo, Profile, Register, RegistrationInfo, Target, SUPPORTED_FORMATS};
pub use endpoint::format_by_name;
