//! A client for JetKVM devices.
//!
//! It logs in, negotiates a WebRTC session over the device's signaling WebSocket, and
//! speaks the device's two control protocols: JSON-RPC on the `rpc` data channel and
//! binary HID reports on the `hidrpc` channels.
//! It knows nothing about windows, rendering or decoding: video leaves it as encoded
//! access units, and audio as encoded packets.

pub mod address;
pub mod audio;
pub mod auth;
pub mod discovery;
pub mod display;
pub mod download;
pub mod guest;
pub mod hid;
mod http;
pub mod message;
pub mod microphone;
pub mod network;
pub mod numbers;
pub mod pointer;
pub mod power;
pub mod reach;
pub mod rpc;
pub mod session;
pub mod signaling;
pub mod state;
pub mod system_state;
pub mod video;

pub use jetkvm_desktop_pairing as pairing;
