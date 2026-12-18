//! Platform-independent logic for the adapter firmware, kept separate so it can
//! be unit-tested on the host: the adapter's settings and their commands in
//! the setup shell (the shell itself is tailnet-rs's), the port power
//! commands of `usbdrv hub`, the contacts to the target's buttons and their
//! control protocol, the line-setting
//! encodings of USB-serial chips, the reading of USB descriptors and the
//! Telnet/RFC 2217 state machine of the bridge.
//!
//! It needs only `alloc`: the ESP32 firmware uses it on std, the Pico 2 W
//! firmware without.

// The tests run on the host with std.
#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod contact;
pub mod hubpower;
pub mod mcp;
pub mod rfc2217;
pub mod settings;
pub mod usbdesc;
pub mod usbip;
pub mod usbserial;
