//! The adapter's part of the setup shell (`tailnet::esp::App`): its settings
//! (`port`, `baud`, `usbdrv`, `contacts`) and its lines of `status`.

use crate::contact::Contacts;
#[cfg(usb_host)]
use crate::hubpower::HubPowerHandle;
#[cfg(usb_host)]
use crate::usb_host::UsbHost;
#[cfg(usb_host)]
use crate::usbip::UsbIpHandle;
use adapter_core::contact::{self as contact_core, K_CONTACTS};
use adapter_core::settings::{Settings, LEGACY_KEYS};
use std::sync::OnceLock;
use tailnet::esp::nvs_store::{set_or_remove, NvsStore};
use tailnet::esp::{App, EspPlatform};
use tailnet::node::Store;

/// What the USB host port does: bridge the device's serial interfaces, or
/// export the whole device over USB/IP (`usbdrv usbip`), or switch a hub's
/// port power (`usbdrv hub`).
#[cfg(usb_host)]
pub enum UsbRole {
    Serial(UsbHost),
    UsbIp(UsbIpHandle),
    Hub(HubPowerHandle),
}

pub struct Adapter {
    /// The USB host, set once it is started (normal mode only).
    #[cfg(usb_host)]
    pub usb: OnceLock<UsbRole>,
    pub board: crate::board::Board,
    /// The photo relays to the target's buttons (`contacts`).
    pub contacts: Contacts,
}

pub type Platform = EspPlatform<Adapter>;

pub fn settings(store: &NvsStore) -> Settings {
    Settings::load(|key| store.get(key))
}

/// The `contacts` setting as stored (`None`: the board's default).
pub fn contacts_setting(store: &NvsStore) -> Option<String> {
    store.get(K_CONTACTS).filter(|c| !c.is_empty())
}

/// The contacts to drive: the stored ones, or the board's.
pub fn contacts(store: &NvsStore) -> Vec<contact_core::Contact> {
    contact_core::configured(
        contacts_setting(store).as_deref(),
        crate::board::contact_pins::DEFAULT,
    )
}

/// A board with neither a USB host nor a UART to the target only presses
/// buttons: `port`, `baud` and `usbdrv` mean nothing there.
const BRIDGES: bool = cfg!(any(usb_host, uart_link));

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
        if BRIDGES {
            "target-console"
        } else {
            "target-buttons"
        }
    }

    fn status(&self, _platform: &Platform) -> Vec<(String, String)> {
        #[cfg(not(usb_host))]
        let usb = "console (this board has no USB host)".to_string();
        #[cfg(usb_host)]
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
        let mut rows = Vec::new();
        if BRIDGES {
            rows.push(("USB".to_string(), usb));
        }
        let board = self.board.describe();
        if !board.is_empty() {
            rows.push(("Board".into(), board));
        }
        if !self.contacts.is_empty() {
            let state = if _platform.setup_mode {
                "setup mode, control port off".to_string()
            } else {
                format!("control port {}", contact_core::CONTROL_PORT)
            };
            rows.push((
                "Contacts".into(),
                format!("{} ({state})", self.contacts.describe()),
            ));
        }
        rows
    }

    fn help(&self) -> &[&str] {
        static HELP: OnceLock<Vec<&'static str>> = OnceLock::new();
        HELP.get_or_init(|| {
            let bridges: &[&str] = if BRIDGES {
                adapter_core::settings::HELP
            } else {
                &[]
            };
            [bridges, contact_core::HELP].concat()
        })
    }

    fn command(&self, platform: &Platform, verb: &str, args: &[&str]) -> Option<String> {
        if verb == "contacts" {
            let mut setting = contacts_setting(&platform.store);
            let default = crate::board::contact_pins::DEFAULT;
            return Some(match contact_core::command(&mut setting, args, default) {
                Err(usage) => usage,
                Ok(()) => match crate::contact::check(&contact_core::configured(
                    setting.as_deref(),
                    default,
                )) {
                    Err(e) => e,
                    Ok(()) => {
                        match set_or_remove(platform.store.as_ref(), K_CONTACTS, setting.as_deref())
                        {
                            Ok(()) => "saved; takes effect after reboot".into(),
                            Err(e) => format!("save failed: {e}"),
                        }
                    }
                },
            });
        }
        if !BRIDGES {
            return None;
        }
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
        let contacts = contact_core::format_contacts(&contacts(&platform.store));
        let contacts = if contacts.is_empty() {
            String::new()
        } else {
            format!("contacts={contacts}")
        };
        if !BRIDGES {
            return contacts;
        }
        let bridges = settings(&platform.store).describe();
        if contacts.is_empty() {
            bridges
        } else {
            format!("{bridges} {contacts}")
        }
    }

    fn after_setup(&self) -> &str {
        if BRIDGES {
            "Connect the adapter's USB port to the target board."
        } else {
            "Connect the photo relays to the target's buttons."
        }
    }
}
