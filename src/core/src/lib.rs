//! Hardware-free WirelessCAN logic, tested on the host with `cargo test`.
//!
//! Everything the firmware decides lives here; `wcan-firmware` only moves bytes between this crate
//! and the hardware. The design is in docs/firmware.md.
//!
//! - [`frame`]: a classic CAN frame.
//! - [`protocol`]: the ESP-NOW packet format shared with the C++ client library.
//! - [`gateway`]: the forwarding rules, built from [`peers`] (with [`sequence`]), [`air_queue`]
//!   (batching), [`wire_queue`] (priority order) and [`loop_detect`].
//! - [`settings`]: the board's settings and their flash record; [`console`]: the USB console.

#![cfg_attr(not(test), no_std)]

pub mod air_queue;
pub mod board;
pub mod build_info;
pub mod console;
pub mod frame;
pub mod gateway;
pub mod loop_detect;
pub mod node;
pub mod peers;
pub mod protocol;
mod ring;
pub mod sequence;
pub mod settings;
pub mod siphash;
pub mod update;
pub mod wire_queue;
