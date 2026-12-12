//! The adapter's part of the setup shell (`tailnet::esp::App`): its settings
//! (`port`, `baud`, `usbdrv`) and its lines of `status`.

#[cfg(not(board_xiao))]
use crate::hubpower::HubPowerHandle;
#[cfg(not(board_xiao))]
use crate::usb_host::UsbHost;
#[cfg(not(board_xiao))]
use crate::usbip::UsbIpHandle;
use adapter_core::settings::{Settings, LEGACY_KEYS};
#[cfg(not(board_xiao))]
use std::sync::OnceLock;
use tailnet::esp::nvs_store::{set_or_remove, NvsStore};
use tailnet::esp::{App, EspPlatform};
use tailnet::node::Store;

/// What the USB host port does: bridge the device's serial interfaces, or
/// export the whole device over USB/IP (`usbdrv usbip`), or switch a hub's
/// port power (`usbdrv hub`).
#[cfg(not(board_xiao))]
pub enum UsbRole {
    Serial(UsbHost),
    UsbIp(UsbIpHandle),
    Hub(HubPowerHandle),
}

pub struct Adapter {
    /// The USB host, set once it is started (normal mode only).
    #[cfg(not(board_xiao))]
    pub usb: OnceLock<UsbRole>,
    pub board: crate::board::Board,
}

pub type Platform = EspPlatform<Adapter>;

pub fn settings(store: &NvsStore) -> Settings {
    Settings::load(|key| store.get(key))
}

fn save(store: &NvsStore, settings: &Settings) -> std::io::Result<()> {
    for (key, value) in settings.entries() {
        set_or_remove(store, key, value.as_deref())?;
    }
    for key in LEGACY_KEYS {
        let _ = store.remove(key);
    }
    Ok(())
}

impl App for Adapter {
    fn product(&self) -> &str {
        "serial-over-tailnet"
    }

    fn version(&self) -> &str {
        crate::FIRMWARE_VERSION
    }

    fn default_hostname(&self) -> &str {
        "target-console"
    }

    fn status(&self, _platform: &Platform) -> Vec<(String, String)> {
        #[cfg(board_xiao)]
        let usb = "console (this board has no USB host)".to_string();
        #[cfg(not(board_xiao))]
        let usb = match self.usb.get() {
            Some(UsbRole::Serial(h)) => {
                format!("{} ({})", h.describe(), crate::usb_host::root_port_state())
            }
            Some(UsbRole::UsbIp(h)) => {
                format!("{} ({})", h.describe(), crate::usb_host::root_port_state())
            }
            Some(UsbRole::Hub(h)) => {
                format!("{} ({})", h.describe(), crate::usb_host::root_port_state())
            }
            None if _platform.setup_mode => "device mode (setup console)".into(),
            None => "starting".into(),
        };
        let mut rows = vec![("USB".to_string(), usb)];
        let board = self.board.describe();
        if !board.is_empty() {
            rows.push(("Board".into(), board));
        }
        rows
    }

    fn help(&self) -> &[&str] {
        adapter_core::settings::HELP
    }

    fn command(&self, platform: &Platform, verb: &str, args: &[&str]) -> Option<String> {
        let mut settings = settings(&platform.store);
        Some(match settings.command(verb, args)? {
            Ok(()) => match save(&platform.store, &settings) {
                Ok(()) => "saved".into(),
                Err(e) => format!("save failed: {e}"),
            },
            Err(usage) => usage,
        })
    }

    fn config(&self, platform: &Platform) -> String {
        settings(&platform.store).describe()
    }

    fn after_setup(&self) -> &str {
        "Connect the adapter's USB port to the target board."
    }
}
