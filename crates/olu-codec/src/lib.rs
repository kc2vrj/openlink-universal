//! Voice codecs and codec providers. Every codec works on 8 kHz signed 16-bit PCM.
//!
//! A [`Provider`] offers encoders and decoders for some [`Profile`]s; a [`Registry`] holds the
//! providers in order of preference and picks the first that can do what a route needs.

pub mod ambe2;
pub mod imbe;
pub mod codec2;
pub mod dvsi;
pub mod g711;
pub mod gsm;
mod provider;
pub mod tcd;

pub use provider::{Builtin, Capability, CodecError, Decoder, Encoder, Profile, Provider, Registry};
