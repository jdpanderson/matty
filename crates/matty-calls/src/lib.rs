//! Joins a call of Mattermost's Calls plugin (`docs/calls.md`): the
//! signaling over a WebSocket of its own, WebRTC to the server, and the
//! microphone and speakers.
//!
//! [`join`] runs the call on its own threads. The app holds the [`Call`] to
//! mute and leave, and reads [`CallEvent`]s. Who is in the call comes from
//! the account's own WebSocket (`matty_model::calls`), as it does for calls
//! the user has not joined. Plain Rust: this crate must never depend on GPUI.

mod audio;
mod peer;
mod session;
mod voices;

pub use audio::{Sound, VirtualSound};
pub use session::{Call, CallEvent, Ended, join};

/// Samples per second everywhere but at the devices: what Opus runs at.
const RATE: u32 = 48_000;
/// Samples in the 10 ms that the echo canceller and jitter buffer work on.
const FRAME: usize = RATE as usize / 100;
/// Samples in one packet, 20 ms.
const PACKET: usize = FRAME * 2;
