//! `usbdrv hub`: the USB port feeds a USB hub, and the adapter switches the
//! power of the hub's ports on and off at a client's command (a hub that
//! does per-port power switching cuts the port's 5 V). The lines a client
//! sends, the names of the ports and the requests to the hub are here; the
//! firmware does the USB transfers and the TCP connection.
//!
//! A port is named by its path, as Linux and uhubctl do: `2` is port 2 of
//! the hub on the adapter's USB port, `3.1` is port 1 of the hub on that
//! hub's port 3. A hub made of several hub chips (the RSHTECH RSH-A10 is
//! three) shows its downstream chips this way.
//!
//! The ESP32-S3's USB host has 8 channels, and ESP-IDF holds one for every
//! device's control pipe and one more for every hub's interrupt pipe: with
//! three hub chips only two other devices fit. The firmware does not need
//! the devices themselves, only who they are, so it reads each one's
//! identity and lets it go (the port is disabled, its power stays on), and
//! a port whose device was never read is reset, one at a time, to have it
//! enumerated ([`Identities`]).

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// How long a port stays off in `cycle` when no time is given.
pub const DEFAULT_CYCLE_MS: u32 = 2000;
/// The longest `cycle` accepted.
pub const MAX_CYCLE_MS: u32 = 60_000;

/// The text of `help`.
pub const HELP: &str = "\
status               every port: power, and what is connected
on <port>...         switch power on (a port is a path: 2, 3.1)
off <port>...        switch power off
cycle <port>... [Ns] off for N seconds (default 2), then on
restart              restart the adapter: the hub is reset, every port goes off and on
help                 this text
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Status,
    Help,
    Power {
        ports: Vec<String>,
        on: bool,
    },
    Cycle {
        ports: Vec<String>,
        off_ms: u32,
    },
    /// Restart the adapter. The hub is reset with it and every port loses
    /// power until the hub is enumerated again: the way out when a hub chip
    /// stopped answering and nobody is near the board.
    Restart,
}

/// Reads one line from a client. `Ok(None)` for an empty line.
pub fn parse(line: &str) -> Result<Option<Command>, String> {
    let mut words = line.split_whitespace();
    let Some(verb) = words.next() else {
        return Ok(None);
    };
    let args: Vec<&str> = words.collect();
    let ports = |args: &[&str]| -> Result<Vec<String>, String> {
        if args.is_empty() {
            return Err(format!("usage: {verb} <port>..."));
        }
        args.iter()
            .map(|a| {
                if is_path(a) {
                    Ok(a.to_string())
                } else {
                    Err(format!("not a port: {a} (a port is a path: 2, 3.1)"))
                }
            })
            .collect()
    };
    Ok(Some(match verb {
        "status" | "s" => Command::Status,
        "help" | "?" => Command::Help,
        "restart" if args.is_empty() => Command::Restart,
        "restart" => {
            return Err("usage: restart (it takes no port: every port goes off and on)".into())
        }
        "on" => Command::Power {
            ports: ports(&args)?,
            on: true,
        },
        "off" => Command::Power {
            ports: ports(&args)?,
            on: false,
        },
        "cycle" => {
            let (off_ms, rest) = match args.split_last() {
                Some((last, rest)) if last.ends_with('s') => {
                    let secs = &last[..last.len() - 1];
                    let ms = parse_seconds(secs)
                        .filter(|ms| (1..=MAX_CYCLE_MS).contains(ms))
                        .ok_or_else(|| {
                            format!(
                                "not a time: {last} (seconds, up to {}: 5s, 0.5s)",
                                MAX_CYCLE_MS / 1000
                            )
                        })?;
                    (ms, rest)
                }
                _ => (DEFAULT_CYCLE_MS, &args[..]),
            };
            Command::Cycle {
                ports: ports(rest)?,
                off_ms,
            }
        }
        _ => return Err(format!("unknown command: {verb} (try help)")),
    }))
}

/// Seconds with an optional fraction ("5", "0.5") in milliseconds.
fn parse_seconds(s: &str) -> Option<u32> {
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    if whole.is_empty() && frac.is_empty() || frac.len() > 3 {
        return None;
    }
    let digits = |d: &str| d.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole) || !digits(frac) {
        return None;
    }
    let whole: u32 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let mut ms = 0u32;
    for (i, b) in frac.bytes().enumerate() {
        ms += (b - b'0') as u32 * [100, 10, 1][i];
    }
    whole.checked_mul(1000)?.checked_add(ms)
}

/// `2`, `3.1`: port numbers 1 to 255 joined with dots.
fn is_path(s: &str) -> bool {
    s.split('.').all(|p| {
        !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && matches!(p.parse::<u8>(), Ok(1..))
    })
}

/// A hub seen on the bus. `parent` is the hub and port it hangs on, `None`
/// for the hub on the adapter's own port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hub {
    pub parent: Option<(usize, u8)>,
    pub ports: u8,
}

/// A downstream port of one of the hubs: its path, its hub (an index into
/// the slice given to [`ports`]) and its number on that hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    pub path: String,
    pub hub: usize,
    pub number: u8,
}

/// Every port of every hub reachable from the top one, depth first: a port
/// with a hub behind it is followed by that hub's ports.
pub fn ports(hubs: &[Hub]) -> Vec<Port> {
    let mut out = Vec::new();
    if let Some(top) = hubs.iter().position(|h| h.parent.is_none()) {
        walk(hubs, top, "", &mut out, 0);
    }
    out
}

fn walk(hubs: &[Hub], hub: usize, prefix: &str, out: &mut Vec<Port>, depth: usize) {
    // USB allows five hubs in a row; a loop in the parents stops here too.
    if depth > 5 {
        return;
    }
    for number in 1..=hubs[hub].ports {
        let path = if prefix.is_empty() {
            format!("{number}")
        } else {
            format!("{prefix}.{number}")
        };
        out.push(Port {
            path: path.clone(),
            hub,
            number,
        });
        if let Some(child) = hubs.iter().position(|h| h.parent == Some((hub, number))) {
            walk(hubs, child, &path, out, depth + 1);
        }
    }
}

/// Port status bits of a USB 2.0 hub (`wPortStatus`, USB 2.0 table 11-21).
pub const PORT_CONNECTION: u16 = 1 << 0;
pub const PORT_ENABLE: u16 = 1 << 1;
pub const PORT_POWER: u16 = 1 << 8;
/// The `PORT_POWER` feature selector.
pub const FEAT_PORT_POWER: u16 = 8;
/// The `PORT_RESET` feature selector.
pub const FEAT_PORT_RESET: u16 = 4;

/// SetPortFeature or ClearPortFeature(PORT_POWER) for `port`.
pub fn port_power_request(port: u8, on: bool) -> [u8; 8] {
    let request = if on { 3 } else { 1 };
    [0x23, request, FEAT_PORT_POWER as u8, 0, port, 0, 0, 0]
}

/// SetPortFeature(PORT_RESET) for `port`: the hub resets the device and
/// enables the port, and the host enumerates what is there.
pub fn port_reset_request(port: u8) -> [u8; 8] {
    [0x23, 3, FEAT_PORT_RESET as u8, 0, port, 0, 0, 0]
}

/// GetPortStatus for `port`: 4 bytes come back, `wPortStatus` first.
pub fn port_status_request(port: u8) -> [u8; 8] {
    [0xa3, 0, 0, 0, port, 0, 4, 0]
}

/// GetDescriptor(hub) with room for `len` bytes; `bNbrPorts` is byte 2.
pub fn hub_descriptor_request(len: u8) -> [u8; 8] {
    [0xa0, 6, 0, 0x29, 0, 0, len, 0]
}

/// One line of `status`: path, power, and what is behind the port (`hub`, a
/// device's VID:PID, `connected` when the hub sees one the host has not
/// enumerated, or nothing).
pub fn status_line(path: &str, power: Option<bool>, device: Option<&str>) -> String {
    let power = match power {
        Some(true) => "on",
        Some(false) => "off",
        None => "?",
    };
    format!("{path:<5} {power:<3} {}", device.unwrap_or(""))
        .trim_end()
        .to_string()
}

/// Who a device is, as read while it was enumerated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub vid: u16,
    pub pid: u16,
    pub serial: Option<String>,
}

/// The first reset of a port waits this long after it was seen unread; each
/// one that brings nothing doubles it, up to `RESET_WAIT_MAX_MS`.
pub const RESET_WAIT_FIRST_MS: u64 = 2_000;
pub const RESET_WAIT_MAX_MS: u64 = 300_000;

/// The devices read on each port, and when to reset a port whose device has
/// not been read.
#[derive(Default)]
pub struct Identities {
    known: BTreeMap<String, Identity>,
    /// Unread ports: when the next reset may be sent, and the wait after it.
    waiting: BTreeMap<String, (u64, u64)>,
}

/// A port as its hub reports it.
pub struct PortSeen<'a> {
    pub path: &'a str,
    pub connected: bool,
    pub enabled: bool,
}

impl Identities {
    /// The device on `path` has been read.
    pub fn read(&mut self, path: &str, id: Identity) {
        self.waiting.remove(path);
        self.known.insert(path.to_string(), id);
    }

    pub fn get(&self, path: &str) -> Option<&Identity> {
        self.known.get(path)
    }

    /// Takes the hub's view of every port at `now_ms`: a port without a
    /// connection forgets its device. Returns the port to reset, if any:
    /// one that is connected, disabled (so the host holds no device on it),
    /// not read yet and due. `busy` (a device is enumerated and not yet let
    /// go) holds every reset back, as the channels may be in use.
    pub fn next_reset(&mut self, ports: &[PortSeen], busy: bool, now_ms: u64) -> Option<String> {
        for p in ports.iter().filter(|p| !p.connected) {
            self.known.remove(p.path);
            self.waiting.remove(p.path);
        }
        let mut due = None;
        for p in ports {
            if !p.connected || p.enabled || self.known.contains_key(p.path) {
                continue;
            }
            let (at, _) = *self
                .waiting
                .entry(p.path.to_string())
                .or_insert((now_ms + RESET_WAIT_FIRST_MS, RESET_WAIT_FIRST_MS));
            if due.is_none() && !busy && now_ms >= at {
                due = Some(p.path);
            }
        }
        let path = due?;
        let wait = self.waiting.get(path).map_or(RESET_WAIT_FIRST_MS, |w| w.1);
        self.waiting.insert(
            path.to_string(),
            (now_ms + wait, (wait * 2).min(RESET_WAIT_MAX_MS)),
        );
        Some(path.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_commands() {
        assert_eq!(parse("  "), Ok(None));
        assert_eq!(parse("status"), Ok(Some(Command::Status)));
        assert_eq!(parse("restart"), Ok(Some(Command::Restart)));
        // Not a way to switch one port: a port after it is a mistake.
        assert!(parse("restart 4").is_err());
        assert_eq!(
            parse("off 1 3.2"),
            Ok(Some(Command::Power {
                ports: strings(&["1", "3.2"]),
                on: false
            }))
        );
        assert_eq!(
            parse("on 4.4\r"),
            Ok(Some(Command::Power {
                ports: strings(&["4.4"]),
                on: true
            }))
        );
        assert_eq!(
            parse("cycle 2"),
            Ok(Some(Command::Cycle {
                ports: strings(&["2"]),
                off_ms: DEFAULT_CYCLE_MS
            }))
        );
        assert_eq!(
            parse("cycle 2 3.1 0.5s"),
            Ok(Some(Command::Cycle {
                ports: strings(&["2", "3.1"]),
                off_ms: 500
            }))
        );
        assert_eq!(
            parse("cycle 2 5s"),
            Ok(Some(Command::Cycle {
                ports: strings(&["2"]),
                off_ms: 5000
            }))
        );
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse("off").is_err());
        assert!(parse("off 0").is_err());
        assert!(parse("off 3.").is_err());
        assert!(parse("off a").is_err());
        assert!(parse("off 256").is_err());
        assert!(parse("cycle 5s").is_err());
        assert!(parse("cycle 1 0s").is_err());
        assert!(parse("cycle 1 61s").is_err());
        assert!(parse("cycle 1 xs").is_err());
        assert!(parse("cycle 1 .s").is_err());
        assert!(parse("reboot").is_err());
    }

    #[test]
    fn seconds() {
        assert_eq!(parse_seconds("5"), Some(5000));
        assert_eq!(parse_seconds("0.25"), Some(250));
        assert_eq!(parse_seconds(".5"), Some(500));
        assert_eq!(parse_seconds("1.0001"), None);
        assert_eq!(parse_seconds("99999999"), None);
    }

    #[test]
    fn rsh_a10_ports() {
        // The RSH-A10: a 4-port chip on the adapter, two more on its
        // ports 3 and 4.
        let hubs = vec![
            Hub {
                parent: Some((2, 4)),
                ports: 4,
            },
            Hub {
                parent: None,
                ports: 4,
            },
            Hub {
                parent: Some((1, 3)),
                ports: 4,
            },
        ];
        let p = ports(&hubs);
        let paths: Vec<&str> = p.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(
            paths,
            ["1", "2", "3", "3.1", "3.2", "3.3", "3.4", "3.4.1", "3.4.2", "3.4.3", "3.4.4", "4"]
        );
        assert_eq!(
            p[8],
            Port {
                path: "3.4.2".into(),
                hub: 0,
                number: 2
            }
        );
    }

    #[test]
    fn no_hub_no_ports() {
        assert!(ports(&[]).is_empty());
        // A loop in the parents does not hang.
        let hubs = vec![
            Hub {
                parent: None,
                ports: 1,
            },
            Hub {
                parent: Some((0, 1)),
                ports: 1,
            },
        ];
        assert_eq!(ports(&hubs).len(), 2);
    }

    #[test]
    fn requests() {
        assert_eq!(port_power_request(3, false), [0x23, 1, 8, 0, 3, 0, 0, 0]);
        assert_eq!(port_power_request(3, true), [0x23, 3, 8, 0, 3, 0, 0, 0]);
        assert_eq!(port_status_request(2), [0xa3, 0, 0, 0, 2, 0, 4, 0]);
        assert_eq!(port_reset_request(4), [0x23, 3, 4, 0, 4, 0, 0, 0]);
        assert_eq!(hub_descriptor_request(9), [0xa0, 6, 0, 0x29, 0, 0, 9, 0]);
    }

    #[test]
    fn status_lines() {
        assert_eq!(
            status_line("1", Some(true), Some("1a86:55d3")),
            "1     on  1a86:55d3"
        );
        assert_eq!(status_line("3.2", Some(false), None), "3.2   off");
        assert_eq!(
            status_line("2", Some(true), Some("connected")),
            "2     on  connected"
        );
        assert_eq!(status_line("4", None, Some("hub")), "4     ?   hub");
    }

    #[test]
    fn identities() {
        let id = |s: &str| Identity {
            vid: 0x1a86,
            pid: 0x55d3,
            serial: Some(s.to_string()),
        };
        let seen = |path, connected, enabled| PortSeen {
            path,
            connected,
            enabled,
        };
        let mut ids = Identities::default();
        // 4.1 read and let go (disabled); 4.2 never read; 4.3 empty.
        ids.read("4.1", id("A"));
        let ports = [
            seen("4.1", true, false),
            seen("4.2", true, false),
            seen("4.3", false, false),
        ];
        assert_eq!(ids.next_reset(&ports, false, 0), None);
        assert_eq!(ids.next_reset(&ports, false, 1_999), None);
        // Due, but a device is still enumerated.
        assert_eq!(ids.next_reset(&ports, true, 2_000), None);
        assert_eq!(ids.next_reset(&ports, false, 2_000).as_deref(), Some("4.2"));
        // Nothing came of it: the next try waits twice as long.
        assert_eq!(ids.next_reset(&ports, false, 3_999), None);
        assert_eq!(ids.next_reset(&ports, false, 4_000).as_deref(), Some("4.2"));
        assert_eq!(ids.next_reset(&ports, false, 7_999), None);
        assert_eq!(ids.next_reset(&ports, false, 8_000).as_deref(), Some("4.2"));
        // Enabled: the host has it, no reset.
        let enabled = [seen("4.2", true, true)];
        assert_eq!(ids.next_reset(&enabled, false, 100_000), None);
        ids.read("4.2", id("B"));
        assert_eq!(ids.get("4.2"), Some(&id("B")));
        // Unplugged (or switched off): forgotten, and waits from the start.
        assert_eq!(
            ids.next_reset(&[seen("4.1", false, false)], false, 9_000),
            None
        );
        assert_eq!(ids.get("4.1"), None);
        assert_eq!(
            ids.next_reset(&[seen("4.1", true, false)], false, 9_000),
            None
        );
        assert_eq!(
            ids.next_reset(&[seen("4.1", true, false)], false, 11_000)
                .as_deref(),
            Some("4.1")
        );
        // The wait stops growing.
        let mut ids = Identities::default();
        let one = [seen("1", true, false)];
        let mut now = 0;
        let mut last = 0;
        for _ in 0..20 {
            while ids.next_reset(&one, false, now).is_none() {
                now += 1_000;
            }
            last = now;
        }
        let mut gap = 0;
        while ids.next_reset(&one, false, last + gap).is_none() {
            gap += 1_000;
        }
        assert_eq!(gap, RESET_WAIT_MAX_MS);
    }
}
