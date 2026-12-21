//! Hardware-free WirelessCAN logic, tested on the host with `cargo test`.
//!
//! Everything the firmware decides lives here; `wcan-firmware` only moves bytes between this crate
//! and the hardware. The design is in docs/firmware.md.

#![cfg_attr(not(test), no_std)]

pub mod build_info;
