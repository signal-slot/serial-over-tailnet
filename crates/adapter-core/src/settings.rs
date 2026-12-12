//! The adapter's own settings and their commands in the setup shell (the
//! shell itself, with Wi-Fi and the Tailscale login, is tailnet-rs's).

use alloc::format;
use alloc::string::{String, ToString};

/// The first TCP port when none is configured: interface n of the target is
/// served on 35930 + n, so a plain CDC console is on 35930, the UART of a
/// Raspberry Pi Debug Probe on 35931 and the Verdin console of a Toradex
/// Dahlia on 35933.
pub const DEFAULT_TCP_PORT: u16 = 35930;
pub const DEFAULT_BAUD: u32 = 115_200;
/// `usbdrv` value that exports the whole USB device over USB/IP (TCP 3240)
/// instead of bridging its serial interfaces.
pub const USBIP: &str = "usbip";
/// `usbdrv` value that switches the port power of a USB hub on the USB port
/// at a client's command (`hubpower`) instead of bridging a device.
pub const HUB: &str = "hub";

/// Where the settings are kept in the device's store.
pub const K_PORT: &str = "tcp_port";
pub const K_BAUD: &str = "baud_rate";
pub const K_USBDRV: &str = "usb_drv";
/// Written by firmware before every interface got its own port; removed on
/// save so nothing stale is left behind.
pub const LEGACY_KEYS: &[&str] = &["usb_if", "usb_if2", "tcp_port2"];

/// The lines of `help` for [`Settings::command`].
pub const HELP: &[&str] = &[
    "port <n>           first TCP port (default 35930); USB interface n is served on port+n",
    "baud <rate>        USB serial baud rate (default 115200)",
    "usbdrv <name>      force the USB serial driver (auto/cdc/ftdi/cp210x/ch34x),",
    "                   or usbip: export the whole device over USB/IP (port 3240),",
    "                   or hub: switch the power of a USB hub's ports (commands on port)",
];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Settings {
    /// The first TCP port. Every serial interface of the target is bridged
    /// on its own port, this one plus the interface number; `None` means
    /// [`DEFAULT_TCP_PORT`].
    pub tcp_port: Option<u16>,
    pub baud_rate: Option<u32>,
    /// Forced USB serial driver name (`cdc`, `ftdi`, `cp210x`, `ch34x`), or
    /// [`USBIP`] or [`HUB`]; `None` auto-detects from the device's vendor and product
    /// ID.
    pub usb_driver: Option<String>,
}

impl Settings {
    /// Reads the settings with `get`, the store's lookup by key.
    pub fn load(get: impl Fn(&str) -> Option<String>) -> Self {
        Settings {
            tcp_port: get(K_PORT).and_then(|p| p.parse().ok()),
            baud_rate: get(K_BAUD).and_then(|b| b.parse().ok()),
            usb_driver: get(K_USBDRV).filter(|d| !d.is_empty()),
        }
    }

    /// What to store: each key with its value, `None` for a key to remove.
    pub fn entries(&self) -> [(&'static str, Option<String>); 3] {
        [
            (K_PORT, self.tcp_port.map(|p| p.to_string())),
            (K_BAUD, self.baud_rate.map(|b| b.to_string())),
            (K_USBDRV, self.usb_driver.clone()),
        ]
    }

    pub fn port(&self) -> u16 {
        self.tcp_port.unwrap_or(DEFAULT_TCP_PORT)
    }

    pub fn baud(&self) -> u32 {
        self.baud_rate.unwrap_or(DEFAULT_BAUD)
    }

    /// Applies one of the commands `port`, `baud` and `usbdrv`. `None` when
    /// `verb` is none of them; `Ok` when a setting changed and is to be
    /// stored; `Err` with the usage otherwise.
    pub fn command(&mut self, verb: &str, args: &[&str]) -> Option<Result<(), String>> {
        Some(match verb {
            "port" => match args.first().and_then(|p| p.parse::<u16>().ok()) {
                Some(p) if p != 0 => {
                    self.tcp_port = Some(p);
                    Ok(())
                }
                _ => Err(format!(
                    "usage: port <1-65535>  (first port, default {DEFAULT_TCP_PORT}; USB interface n is served on port+n)"
                )),
            },
            "usbdrv" => match args.first().copied() {
                Some("auto") => {
                    self.usb_driver = None;
                    Ok(())
                }
                Some(d @ ("cdc" | "ftdi" | "cp210x" | "ch34x" | USBIP | HUB)) => {
                    self.usb_driver = Some(d.to_string());
                    Ok(())
                }
                _ => Err("usage: usbdrv <auto|cdc|ftdi|cp210x|ch34x|usbip|hub>".into()),
            },
            "baud" => match args.first().and_then(|b| b.parse::<u32>().ok()) {
                Some(b) if b != 0 => {
                    self.baud_rate = Some(b);
                    Ok(())
                }
                _ => Err("usage: baud <rate>".into()),
            },
            _ => return None,
        })
    }

    /// The settings for the `Config:` line of `status`.
    pub fn describe(&self) -> String {
        format!(
            "port={} baud={} usbdrv={}",
            self.port(),
            self.baud(),
            self.usb_driver.as_deref().unwrap_or("auto")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_change_the_settings() {
        let mut s = Settings::default();
        assert_eq!(s.describe(), "port=35930 baud=115200 usbdrv=auto");
        assert_eq!(s.command("port", &["2301"]), Some(Ok(())));
        assert_eq!(s.command("baud", &["9600"]), Some(Ok(())));
        assert_eq!(s.describe(), "port=2301 baud=9600 usbdrv=auto");
        assert!(s.command("port", &["0"]).unwrap().is_err());
        assert!(s.command("baud", &[]).unwrap().is_err());
        assert_eq!(s.command("hostname", &["x"]), None);
    }

    #[test]
    fn usbdrv_selects_usbip_and_back() {
        let mut s = Settings::default();
        assert_eq!(s.command("usbdrv", &["usbip"]), Some(Ok(())));
        assert_eq!(s.usb_driver.as_deref(), Some(USBIP));
        assert_eq!(
            s.command("usbdrv", &["nope"]),
            Some(Err(
                "usage: usbdrv <auto|cdc|ftdi|cp210x|ch34x|usbip|hub>".into()
            ))
        );
        assert_eq!(s.usb_driver.as_deref(), Some(USBIP));
        assert_eq!(s.command("usbdrv", &["auto"]), Some(Ok(())));
        assert_eq!(s.usb_driver, None);
    }

    #[test]
    fn stored_and_loaded() {
        let s = Settings {
            tcp_port: Some(2301),
            baud_rate: None,
            usb_driver: Some("ftdi".into()),
        };
        let stored = s.entries();
        assert_eq!(stored[1], (K_BAUD, None));
        let loaded = Settings::load(|key| {
            stored
                .iter()
                .find(|(k, _)| *k == key)
                .and_then(|(_, v)| v.clone())
        });
        assert_eq!(loaded, s);
    }
}
