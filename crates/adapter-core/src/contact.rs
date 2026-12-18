//! Contacts: outputs that close a switch on the target, such as its reset or
//! recovery button, through a photo relay (a TLP241A whose LED a pin drives
//! through a resistor). A pin driven high closes the contact.
//!
//! This module has the hardware-independent parts: the `contacts` setting
//! (which contact is on which pin of the board) and its shell command, and
//! the line protocol of the control port, [`CONTROL_PORT`]. Which pins a
//! board has is the firmware's to say.
//!
//! The protocol is the one of the USB reset dongle for the MIMXRT1170-EVKB
//! (usb-imx-rt1170-evk-reset), so its `rt1170-cli` works unchanged; the
//! commands without a contact name act on the first contact. One command per
//! line, case ignored, one reply line each:
//!
//! ```text
//! PING                 -> PONG
//! RESET [<ms>]         -> OK RESET <ms>          first contact, 10..=1000 ms
//! ON                   -> OK ON                  first contact closed
//! OFF                  -> OK OFF                 first contact open
//! PRESS <name> [<ms>]  -> OK PRESS <name> <ms>   10..=10000 ms
//! HOLD <name>          -> OK HOLD <name>         closed until RELEASE
//! RELEASE <name>       -> OK RELEASE <name>
//! LIST                 -> OK <name>=<on|off> ...
//! anything else        -> ERR <reason>
//! ```

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// How many contacts the setting can name.
pub const MAX_CONTACTS: usize = 4;
pub const DEFAULT_PRESS_MS: u32 = 100;
/// `RESET` is clamped like the dongle does.
pub const RESET_MS: (u32, u32) = (10, 1000);
/// `PRESS` allows longer presses (a power button held for seconds).
pub const PRESS_MS: (u32, u32) = (10, 10_000);

/// One contact of the `contacts` setting: its name and its pin, as the
/// board labels it in lower case (`d7` on the XIAO, `k1` for the relay of the
/// RT1170 reset board).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contact {
    pub name: String,
    pub pin: String,
}

/// Parses the `contacts` setting, `<name>=<pin>` separated by commas
/// (`reset=d7,recovery=d8`). Names are letters, digits, `-` and `_`; a pin is
/// one to three letters and up to two digits (`d7`, `io21`, `tx`), case ignored. Whether the
/// board has the pin is not checked here.
pub fn parse_contacts(s: &str) -> Result<Vec<Contact>, String> {
    let mut out: Vec<Contact> = Vec::new();
    for item in s.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let (name, pin) = item
            .split_once('=')
            .ok_or_else(|| format!("'{item}': expected <name>=<pin>"))?;
        let name = name.trim();
        if name.is_empty()
            || name.len() > 16
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!(
                "'{name}': a name is 1 to 16 letters, digits, '-' or '_'"
            ));
        }
        let pin = parse_pin(pin.trim())
            .ok_or_else(|| format!("'{}': expected a pin such as d7", pin.trim()))?;
        if out.iter().any(|c| c.name.eq_ignore_ascii_case(name)) {
            return Err(format!("'{name}' is named twice"));
        }
        if let Some(c) = out.iter().find(|c| c.pin == pin) {
            return Err(format!("{pin} is already '{}'", c.name));
        }
        out.push(Contact {
            name: name.to_string(),
            pin,
        });
    }
    if out.len() > MAX_CONTACTS {
        return Err(format!("at most {MAX_CONTACTS} contacts"));
    }
    Ok(out)
}

fn parse_pin(s: &str) -> Option<String> {
    let digits = s.trim_start_matches(|c: char| c.is_ascii_alphabetic());
    let letters = s.len() - digits.len();
    let ok = (1..=3).contains(&letters)
        && digits.len() <= 2
        && digits.bytes().all(|b| b.is_ascii_digit());
    ok.then(|| s.to_ascii_lowercase())
}

/// The setting as it is stored and shown: `reset=d7,recovery=d8`.
pub fn format_contacts(contacts: &[Contact]) -> String {
    let items: Vec<String> = contacts
        .iter()
        .map(|c| format!("{}={}", c.name, c.pin))
        .collect();
    items.join(",")
}

/// The control port: the port the USB reset dongle's `rt1170-cli --host`
/// uses, above the serial bridges (35930 + interface, the adapter board's
/// UART header on 35938).
pub const CONTROL_PORT: u16 = 35939;

/// Where the `contacts` setting is kept in the device's store.
pub const K_CONTACTS: &str = "contacts";

/// The lines of `help` for [`command`].
pub const HELP: &[&str] = &[
    "contacts <list>    photo relays to the target's buttons and their pins, e.g.",
    "                   reset=d7,recovery=d8; commands on port 35939 (contacts",
    "                   default: the board's own, none on most boards)",
];

/// Applies the shell command `contacts` to the stored value `setting`
/// (`None`: the board's default, `default`). `Ok` when it changed and is to
/// be stored; `Err` with the usage otherwise.
pub fn command(setting: &mut Option<String>, args: &[&str], default: &str) -> Result<(), String> {
    match args {
        [] => Err(format!(
            "usage: contacts <name>=<pin>[,<name>=<pin>...] | default  (default: {})",
            if default.is_empty() { "none" } else { default }
        )),
        ["default"] => {
            *setting = None;
            Ok(())
        }
        _ => match parse_contacts(&args.join(",")) {
            Ok(c) if c.is_empty() => Err("name at least one contact".into()),
            Ok(c) => {
                *setting = Some(format_contacts(&c));
                Ok(())
            }
            Err(e) => Err(e),
        },
    }
}

/// The contacts of the stored `setting`, or of the board's `default` when
/// there is none or it no longer parses.
pub fn configured(setting: Option<&str>, default: &str) -> Vec<Contact> {
    setting
        .filter(|s| !s.is_empty())
        .and_then(|s| parse_contacts(s).ok())
        .unwrap_or_else(|| parse_contacts(default).unwrap_or_default())
}

/// One request on the control port. `contact` is an index into the
/// configured contacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Ping,
    List,
    /// Close the contact for `ms`, then open it. `legacy` for `RESET`.
    Pulse {
        contact: usize,
        ms: u32,
        legacy: bool,
    },
    /// Close (`on`) or open the contact. `legacy` for `ON` and `OFF`.
    Set {
        contact: usize,
        on: bool,
        legacy: bool,
    },
}

/// Parses one line of the control port; `Err` is the reply (`ERR ...`).
pub fn parse_request(line: &str, names: &[&str]) -> Result<Request, String> {
    let mut words = line.split_whitespace();
    let verb = words.next().unwrap_or("");
    let first = || {
        if names.is_empty() {
            Err(String::from("ERR no contacts configured"))
        } else {
            Ok(0)
        }
    };
    let named = |word: Option<&str>| -> Result<usize, String> {
        let name = word.ok_or_else(|| format!("ERR usage: {} <name>", verb.to_uppercase()))?;
        names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("ERR no contact named '{name}'"))
    };
    let ms = |word: Option<&str>, (lo, hi): (u32, u32)| -> Result<u32, String> {
        match word {
            None => Ok(DEFAULT_PRESS_MS),
            Some(w) => w
                .parse::<u32>()
                .map(|v| v.clamp(lo, hi))
                .map_err(|_| format!("ERR '{w}' is not a number of milliseconds")),
        }
    };
    let request = match verb.to_ascii_uppercase().as_str() {
        "PING" => Request::Ping,
        "LIST" => Request::List,
        "RESET" => Request::Pulse {
            contact: first()?,
            ms: ms(words.next(), RESET_MS)?,
            legacy: true,
        },
        "ON" | "OFF" => Request::Set {
            contact: first()?,
            on: verb.eq_ignore_ascii_case("ON"),
            legacy: true,
        },
        "PRESS" => {
            let contact = named(words.next())?;
            Request::Pulse {
                contact,
                ms: ms(words.next(), PRESS_MS)?,
                legacy: false,
            }
        }
        "HOLD" | "RELEASE" => Request::Set {
            contact: named(words.next())?,
            on: verb.eq_ignore_ascii_case("HOLD"),
            legacy: false,
        },
        "" => return Err("ERR empty line".into()),
        _ => return Err(format!("ERR unknown command '{verb}'")),
    };
    if words.next().is_some() {
        return Err("ERR too many arguments".into());
    }
    Ok(request)
}

/// The reply once `request` is carried out; `closed` is the state of every
/// contact afterwards (for `LIST`).
pub fn reply(request: Request, names: &[&str], closed: &[bool]) -> String {
    match request {
        Request::Ping => "PONG".into(),
        Request::List => {
            let mut s = String::from("OK");
            for (name, on) in names.iter().zip(closed) {
                s.push_str(&format!(" {name}={}", if *on { "on" } else { "off" }));
            }
            s
        }
        Request::Pulse {
            ms, legacy: true, ..
        } => format!("OK RESET {ms}"),
        Request::Pulse { contact, ms, .. } => format!("OK PRESS {} {ms}", names[contact]),
        Request::Set {
            on: true,
            legacy: true,
            ..
        } => "OK ON".into(),
        Request::Set {
            on: false,
            legacy: true,
            ..
        } => "OK OFF".into(),
        Request::Set { contact, on, .. } => format!(
            "OK {} {}",
            if on { "HOLD" } else { "RELEASE" },
            names[contact]
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_round_trip() {
        let c = parse_contacts("reset=d7, recovery=D8").unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(
            c[1],
            Contact {
                name: "recovery".into(),
                pin: "d8".into()
            }
        );
        assert_eq!(format_contacts(&c), "reset=d7,recovery=d8");
        assert_eq!(parse_contacts("").unwrap(), Vec::new());
    }

    #[test]
    fn setting_errors() {
        assert!(parse_contacts("reset").is_err());
        assert!(parse_contacts("reset=7").is_err());
        assert!(parse_contacts("reset=d123").is_err());
        assert!(parse_contacts("reset=gpio33").is_err());
        assert!(parse_contacts("reset=d7x").is_err());
        assert_eq!(parse_contacts("reset=K1").unwrap()[0].pin, "k1");
        assert!(parse_contacts("re set=d7").is_err());
        assert!(parse_contacts("reset=d7,RESET=d8").is_err());
        assert!(parse_contacts("reset=d7,recovery=d7").is_err());
        assert!(parse_contacts("a=d0,b=d1,c=d2,d=d3,e=d4").is_err());
    }

    #[test]
    fn dongle_commands_act_on_the_first_contact() {
        let names = ["reset", "recovery"];
        let r = parse_request("reset", &names).unwrap();
        assert_eq!(
            r,
            Request::Pulse {
                contact: 0,
                ms: 100,
                legacy: true
            }
        );
        assert_eq!(reply(r, &names, &[false, false]), "OK RESET 100");
        let r = parse_request("RESET 5000", &names).unwrap();
        assert_eq!(reply(r, &names, &[false, false]), "OK RESET 1000");
        let r = parse_request(" on\r", &names).unwrap();
        assert_eq!(reply(r, &names, &[true, false]), "OK ON");
        let r = parse_request("OFF", &names).unwrap();
        assert_eq!(reply(r, &names, &[false, false]), "OK OFF");
        assert_eq!(parse_request("PING", &[]).unwrap(), Request::Ping);
        assert_eq!(
            parse_request("RESET", &[]),
            Err("ERR no contacts configured".into())
        );
        assert!(parse_request("BOOTSEL", &names)
            .unwrap_err()
            .starts_with("ERR"));
    }

    #[test]
    fn named_commands() {
        let names = ["reset", "recovery"];
        let r = parse_request("press Recovery 3000", &names).unwrap();
        assert_eq!(
            r,
            Request::Pulse {
                contact: 1,
                ms: 3000,
                legacy: false
            }
        );
        assert_eq!(reply(r, &names, &[false, false]), "OK PRESS recovery 3000");
        let r = parse_request("PRESS reset 1", &names).unwrap();
        assert_eq!(
            r,
            Request::Pulse {
                contact: 0,
                ms: 10,
                legacy: false
            }
        );
        let r = parse_request("HOLD recovery", &names).unwrap();
        assert_eq!(reply(r, &names, &[false, true]), "OK HOLD recovery");
        let r = parse_request("release recovery", &names).unwrap();
        assert_eq!(reply(r, &names, &[false, false]), "OK RELEASE recovery");
        let r = parse_request("LIST", &names).unwrap();
        assert_eq!(reply(r, &names, &[false, true]), "OK reset=off recovery=on");
        assert_eq!(
            parse_request("HOLD power", &names),
            Err("ERR no contact named 'power'".into())
        );
        assert!(parse_request("HOLD", &names).is_err());
        assert!(parse_request("PRESS reset x", &names).is_err());
        assert!(parse_request("RELEASE reset now", &names).is_err());
    }

    #[test]
    fn the_setting_and_its_command() {
        let mut s = None;
        assert!(command(&mut s, &[], "")
            .unwrap_err()
            .contains("default: none"));
        assert_eq!(command(&mut s, &["reset=d7,", "recovery=D8"], ""), Ok(()));
        assert_eq!(s.as_deref(), Some("reset=d7,recovery=d8"));
        assert_eq!(configured(s.as_deref(), "").len(), 2);
        assert!(command(&mut s, &["reset=d999"], "").is_err());
        assert!(command(&mut s, &["reset=7"], "").is_err());
        assert!(command(&mut s, &[","], "").is_err());
        assert_eq!(s.as_deref(), Some("reset=d7,recovery=d8"));
        assert_eq!(command(&mut s, &["default"], "reset=k1"), Ok(()));
        assert_eq!(s, None);
        // A pin without digits: the adapter board's `tx`.
        assert_eq!(command(&mut s, &["reset=TX"], ""), Ok(()));
        assert_eq!(s.as_deref(), Some("reset=tx"));
        assert_eq!(configured(None, ""), Vec::new());
        assert_eq!(configured(None, "reset=k1")[0].pin, "k1");
        assert_eq!(configured(Some("bad"), "reset=k1")[0].pin, "k1");
    }
}
