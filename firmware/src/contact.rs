//! Contacts on the board's pins (the `contacts` setting, the pins
//! `board::contact_pins` allows): each pin drives the LED of a photo relay (TLP241A, through 1 kohm
//! on the dongle board, 470 ohm on the RT1170 reset board) whose output
//! closes a button of the target, such as its reset (the JTAG nSRST line to
//! GND) or its recovery button. High closes the contact.
//!
//! The pins are driven low from boot in both modes, so that a contact never
//! closes by itself. In normal mode a control port on the tailnet takes the
//! line protocol of `adapter_core::contact`, one client at a time; a client
//! that sends nothing for [`IDLE`] is dropped so that a forgotten session
//! does not lock the others out. A contact closed with `ON` or `HOLD` stays
//! closed after the client leaves, as on the USB reset dongle.

use crate::board;
use adapter_core::contact::{parse_request, reply, Contact, Request};
use anyhow::{anyhow, Result};
use esp_idf_svc::hal::gpio::{AnyOutputPin, Output, PinDriver};
use log::{info, warn};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tailnet::node::Node;

/// A client is dropped after this long without a command.
const IDLE: Duration = Duration::from_secs(30);

/// Checks a `contacts` value against this board's pins.
pub fn check(contacts: &[Contact]) -> Result<(), String> {
    for c in contacts {
        board::contact_pins::gpio(&c.pin).map_err(|why| format!("{}={}: {why}", c.name, c.pin))?;
    }
    Ok(())
}

struct Pin {
    name: String,
    driver: PinDriver<'static, Output>,
}

#[derive(Clone)]
pub struct Contacts {
    pins: Arc<Mutex<Vec<Pin>>>,
}

impl Contacts {
    /// Takes the pins of `contacts` and drives them low (open). A contact
    /// on a pin this board cannot use is left out with a warning.
    pub fn new(contacts: &[Contact]) -> Contacts {
        let mut pins = Vec::new();
        for c in contacts {
            let gpio = match board::contact_pins::gpio(&c.pin) {
                Ok(g) => g,
                Err(why) => {
                    warn!("contact: {}={} left out: {why}", c.name, c.pin);
                    continue;
                }
            };
            // SAFETY: `contact_pins::gpio` only gives pins nothing else in the
            // firmware takes (UART0's RX on the XIAO ESP32S3 is left to the
            // contact, `main`), and the setting names each pin once.
            let pin = unsafe { AnyOutputPin::steal(gpio) };
            match PinDriver::output(pin).and_then(|mut d| d.set_low().map(|_| d)) {
                Ok(driver) => {
                    info!("contact: {} on {} (GPIO{gpio})", c.name, c.pin);
                    pins.push(Pin {
                        name: c.name.clone(),
                        driver,
                    });
                }
                Err(e) => warn!("contact: {} on GPIO{gpio}: {e}", c.name),
            }
        }
        Contacts {
            pins: Arc::new(Mutex::new(pins)),
        }
    }

    /// Whether a contact drives GPIO `gpio`.
    pub fn uses_gpio(&self, gpio: u8) -> bool {
        self.pins
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.driver.pin() == gpio)
    }

    pub fn is_empty(&self) -> bool {
        self.pins.lock().unwrap().is_empty()
    }

    /// For `status`: `reset=off recovery=on`.
    pub fn describe(&self) -> String {
        let pins = self.pins.lock().unwrap();
        let items: Vec<String> = pins
            .iter()
            .map(|p| {
                let on = p.driver.is_set_high();
                format!("{}={}", p.name, if on { "on" } else { "off" })
            })
            .collect();
        items.join(" ")
    }

    /// Carries out one line of the protocol and gives its reply.
    fn handle(&self, line: &str) -> String {
        let mut pins = self.pins.lock().unwrap();
        let names: Vec<&str> = pins.iter().map(|p| p.name.as_str()).collect();
        let request = match parse_request(line, &names) {
            Ok(r) => r,
            Err(e) => return e,
        };
        drop(names);
        let result = match request {
            Request::Ping | Request::List => Ok(()),
            Request::Pulse { contact, ms, .. } => {
                let d = &mut pins[contact].driver;
                // The lock is held through the pulse: another command waits
                // for it instead of acting on the line half way.
                d.set_high().and_then(|_| {
                    std::thread::sleep(Duration::from_millis(ms.into()));
                    d.set_low()
                })
            }
            Request::Set { contact, on, .. } => {
                let d = &mut pins[contact].driver;
                if on {
                    d.set_high()
                } else {
                    d.set_low()
                }
            }
        };
        if let Err(e) = result {
            return format!("ERR {e}");
        }
        if !matches!(request, Request::Ping | Request::List) {
            info!("contact: {}", line.trim());
        }
        let names: Vec<&str> = pins.iter().map(|p| p.name.as_str()).collect();
        let closed: Vec<bool> = pins.iter().map(|p| p.driver.is_set_high()).collect();
        reply(request, &names, &closed)
    }
}

/// Serves the control port; does not return.
pub fn run(node: Node, contacts: Contacts, port: u16) -> Result<()> {
    let listener = node.listen(port);
    info!("contact: control port on tailnet port {port}");
    loop {
        let Some(conn) = listener.accept(Duration::from_secs(1)) else {
            continue;
        };
        let peer = conn.peer_addr();
        info!("contact: client {peer}");
        let mut line = Vec::with_capacity(64);
        let mut buf = [0u8; 64];
        let result: Result<()> = (|| loop {
            let n = match conn.read(&mut buf, IDLE) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                    return Err(anyhow!("idle for {}s", IDLE.as_secs()))
                }
                Err(e) => return Err(e.into()),
            };
            for &b in &buf[..n] {
                match b {
                    b'\n' | b'\r' => {
                        if line.is_empty() {
                            continue;
                        }
                        let text = String::from_utf8_lossy(&line).into_owned();
                        line.clear();
                        let mut out = contacts.handle(&text);
                        out.push_str("\r\n");
                        conn.write_all(out.as_bytes())?;
                    }
                    _ if line.len() < 128 => line.push(b),
                    _ => {}
                }
            }
        })();
        if let Err(e) = result {
            warn!("contact: client {peer}: {e:#}");
        }
        conn.close();
        info!("contact: client {peer} left");
    }
}
