//! The hub's ports as an MCP server (`usbdrv hub`): JSON-RPC over HTTP POST,
//! stateless, one request per connection, answered with JSON. The same
//! shape as the plugs of eplug-bt-over-tailnet, so that what switches one
//! switches the other.
//!
//! `/mcp` offers every port: `list_ports`, and `power_on`, `power_off`,
//! `power_cycle` and `power_status` with the argument `port` (a path such
//! as `3.2`, see [`crate::hubpower`]). `/mcp/PORT` offers that port alone,
//! with the same four tools and no argument: the address to give to
//! something that may switch one device. `/mcp/serial/SN` is the port the
//! device with the USB serial number SN is plugged into, wherever that is:
//! the address that follows a board moved to another port. A device is not
//! seen while its port is off, so the port it was last seen on is kept
//! ([`SerialMemory`]).

use alloc::borrow::ToOwned;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use serde_json::{json, Value};

const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];
pub const HEAD_MAX: usize = 4096;
pub const BODY_MAX: usize = 16 * 1024;
const OFF_DEFAULT_MS: u64 = 2_000;
const OFF_MAX_MS: u64 = 30_000;

/// A port as the hub reports it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortState {
    pub path: String,
    /// `None` when the hub did not answer.
    pub power: Option<bool>,
    /// `hub`, a device's VID:PID, `connected`, or `None` for nothing.
    pub device: Option<String>,
    /// The device's USB serial number, when it has one.
    pub serial: Option<String>,
}

/// The port each serial number was last seen on.
#[derive(Debug, Default)]
pub struct SerialMemory(BTreeMap<String, String>);

impl SerialMemory {
    /// Takes in what is plugged in now. A port showing another device
    /// forgets the one it had; a port that is off keeps it.
    pub fn update(&mut self, ports: &[PortState]) {
        for p in ports {
            if p.device.is_some() {
                self.0
                    .retain(|serial, path| *path != p.path || p.serial.as_ref() == Some(serial));
            }
            if let Some(serial) = &p.serial {
                self.0.retain(|s, path| s != serial || *path == p.path);
                self.0.insert(serial.clone(), p.path.clone());
            }
        }
    }

    pub fn get(&self, serial: &str) -> Option<String> {
        self.0.get(serial).cloned()
    }
}

/// What the server switches.
pub trait Ports {
    fn list(&self) -> Result<Vec<PortState>, String>;
    fn set(&self, path: &str, on: bool) -> Result<(), String>;
    fn sleep_ms(&self, ms: u64);
    /// The port the device with `serial` was last seen on.
    fn remembered(&self, serial: &str) -> Option<String>;
}

/// One HTTP request.
#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub body: Vec<u8>,
}

/// Reads a request from what has arrived so far: `Ok(None)` while it is
/// incomplete, `Err` with the HTTP status for one that cannot be served.
pub fn parse_request(data: &[u8]) -> Result<Option<Request>, u16> {
    let Some(head_end) = data
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
    else {
        return if data.len() > HEAD_MAX {
            Err(413)
        } else {
            Ok(None)
        };
    };
    let head = String::from_utf8_lossy(&data[..head_end]);
    let mut lines = head.split("\r\n");
    let mut request = lines.next().unwrap_or("").split(' ');
    let method = request.next().unwrap_or("").to_string();
    let path = request.next().unwrap_or("").to_string();
    let length = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map_or(Ok(0), |(_, v)| v.trim().parse::<usize>())
        .map_err(|_| 400u16)?;
    if length > BODY_MAX {
        return Err(413);
    }
    if data.len() < head_end + length {
        return Ok(None);
    }
    Ok(Some(Request {
        method,
        path,
        body: data[head_end..head_end + length].to_vec(),
    }))
}

/// The whole HTTP answer for `status` and `body`.
pub fn http_response(status: u16, body: &str) -> String {
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        503 => "Service Unavailable",
        _ => "Payload Too Large",
    };
    format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// The answer to one request: the HTTP status and the body.
pub fn respond(method: &str, path: &str, body: &[u8], ports: &dyn Ports) -> (u16, String) {
    let path = path.split('?').next().unwrap_or("");
    let scope = match path.strip_prefix("/mcp") {
        Some("" | "/") => None,
        Some(rest) if rest.starts_with('/') => Some(rest[1..].trim_end_matches('/')),
        _ => return (404, String::new()),
    };
    if method != "POST" {
        return (405, String::new());
    }
    let Ok(message) = serde_json::from_slice::<Value>(body) else {
        return (200, error(&Value::Null, -32700, "not JSON").to_string());
    };
    let Some(id) = message.get("id").filter(|id| !id.is_null()).cloned() else {
        return (202, String::new()); // a notification
    };
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let reply = match message.get("method").and_then(Value::as_str) {
        Some("initialize") => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            let version = PROTOCOL_VERSIONS
                .iter()
                .find(|v| Some(**v) == asked)
                .unwrap_or(&PROTOCOL_VERSIONS[0]);
            result(
                &id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "usb-hub-power", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": "The ports of a USB hub, whose 5 V is switched per port. \
                        power_off and power_cycle cut the supply of whatever is plugged in, at once \
                        and without a shutdown; a device with its own supply loses only its USB \
                        connection. A port is a path: 2 is port 2 of the first hub, 3.1 port 1 of \
                        the hub on its port 3.",
                }),
            )
        }
        Some("ping") => result(&id, json!({})),
        Some("tools/list") => result(&id, json!({"tools": tools(scope)})),
        Some("tools/call") => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(Value::Null);
            let (text, failed) = match call(scope, name, &args, ports) {
                Ok(text) => (text, false),
                Err(text) => (text, true),
            };
            result(
                &id,
                json!({"content": [{"type": "text", "text": text}], "isError": failed}),
            )
        }
        _ => error(&id, -32601, "method not found"),
    };
    (200, reply.to_string())
}

fn result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn tools(scope: Option<&str>) -> Value {
    let what = match scope {
        None => "the port".to_string(),
        Some(s) => match s.strip_prefix("serial/") {
            Some(serial) => format!("the port of the device with serial number {serial}"),
            None => format!("port {s}"),
        },
    };
    let schema = |off: bool| {
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();
        if scope.is_none() {
            properties.insert(
                "port".into(),
                json!({"type": "string", "description": "A port's path, such as 2 or 3.1 (see list_ports)."}),
            );
            required.push("port");
        }
        if off {
            properties.insert(
                "off_ms".into(),
                json!({"type": "integer", "minimum": 0, "maximum": OFF_MAX_MS,
                       "description": "How long the port stays off, in milliseconds (default 2000)."}),
            );
        }
        json!({"type": "object", "properties": properties, "required": required})
    };
    let tool = |name: &str, text: String, off: bool, read_only: bool| {
        json!({"name": name, "description": text, "inputSchema": schema(off),
               "annotations": {"readOnlyHint": read_only}})
    };
    let mut list = Vec::new();
    if scope.is_none() {
        list.push(json!({
            "name": "list_ports",
            "description": "Every port: its path, its power (on or off) and what is plugged in (hub, a VID:PID, connected, or nothing).",
            "inputSchema": {"type": "object", "properties": {}},
            "annotations": {"readOnlyHint": true},
        }));
    }
    list.push(tool(
        "power_status",
        format!("Asks the hub whether {what} is powered (on or off) and what is plugged in; switches nothing."),
        false,
        true,
    ));
    list.push(tool(
        "power_on",
        format!("Switches {what} on."),
        false,
        false,
    ));
    list.push(tool(
        "power_off",
        format!("Switches {what} off, cutting its 5 V at once."),
        false,
        false,
    ));
    list.push(tool(
        "power_cycle",
        format!("Switches {what} off, waits, and switches it on again."),
        true,
        false,
    ));
    Value::Array(list)
}

fn describe(p: &PortState) -> String {
    let power = match p.power {
        Some(true) => "on",
        Some(false) => "off",
        None => "unknown",
    };
    match (&p.device, &p.serial) {
        (Some(d), Some(s)) => format!("{power} ({d} {s})"),
        (Some(d), None) => format!("{power} ({d})"),
        _ => power.to_owned(),
    }
}

fn call(
    scope: Option<&str>,
    name: &str,
    args: &Value,
    ports: &dyn Ports,
) -> Result<String, String> {
    if name == "list_ports" && scope.is_none() {
        let list = ports.list()?;
        if list.is_empty() {
            return Ok("no hub on the USB port".into());
        }
        return Ok(list
            .iter()
            .map(|p| format!("{} {}", p.path, describe(p)))
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let who = match scope {
        Some(s) => s.to_owned(),
        None => args
            .get("port")
            .and_then(Value::as_str)
            .ok_or("the argument port (a port's path, such as 3.1) is missing")?
            .to_owned(),
    };
    let who = match who.strip_prefix("serial/") {
        None => who,
        Some(serial) => {
            let list = ports.list()?;
            let mut here = list.iter().filter(|p| p.serial.as_deref() == Some(serial));
            match (here.next(), here.next()) {
                (Some(_), Some(_)) => {
                    return Err(format!("more than one device has serial number {serial}"))
                }
                (Some(p), None) => p.path.clone(),
                (None, _) => ports.remembered(serial).ok_or_else(|| {
                    format!("no device with serial number {serial} has been seen")
                })?,
            }
        }
    };
    let who = who.as_str();
    // The port must exist before anything is switched.
    let state = || -> Result<PortState, String> {
        ports
            .list()?
            .into_iter()
            .find(|p| p.path == who)
            .ok_or_else(|| format!("no port {who}"))
    };
    // A port with a hub behind it feeds every port of that hub: switching it
    // would cut devices that are someone else's.
    let switchable = || -> Result<(), String> {
        match state()? {
            p if p.device.as_deref() == Some("hub") => Err(format!(
                "port {who} has a hub behind it: switching it would cut every port of that hub"
            )),
            _ => Ok(()),
        }
    };
    match name {
        "power_status" => state().map(|p| describe(&p)),
        "power_on" => {
            switchable()?;
            ports.set(who, true).map(|()| "on".into())
        }
        "power_off" => {
            switchable()?;
            ports.set(who, false).map(|()| "off".into())
        }
        "power_cycle" => {
            let off = match args.get("off_ms") {
                None | Some(Value::Null) => OFF_DEFAULT_MS,
                Some(v) => v
                    .as_u64()
                    .filter(|ms| *ms <= OFF_MAX_MS)
                    .ok_or_else(|| format!("off_ms is 0 to {OFF_MAX_MS}"))?,
            };
            switchable()?;
            ports.set(who, false)?;
            ports.sleep_ms(off);
            ports
                .set(who, true)
                .map(|()| "on, after being off".into())
                .map_err(|e| format!("the port is OFF and did not come back on: {e}"))
        }
        _ => Err(format!("no tool named {name:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use core::cell::RefCell;

    struct Fake {
        ports: RefCell<Vec<PortState>>,
        log: RefCell<Vec<String>>,
        memory: RefCell<SerialMemory>,
    }

    impl Ports for Fake {
        fn list(&self) -> Result<Vec<PortState>, String> {
            // A device is not seen on a port that is off.
            let seen: Vec<PortState> = self
                .ports
                .borrow()
                .iter()
                .map(|p| match p.power {
                    Some(false) => PortState {
                        device: None,
                        serial: None,
                        ..p.clone()
                    },
                    _ => p.clone(),
                })
                .collect();
            self.memory.borrow_mut().update(&seen);
            Ok(seen)
        }
        fn remembered(&self, serial: &str) -> Option<String> {
            self.memory.borrow().get(serial)
        }
        fn set(&self, path: &str, on: bool) -> Result<(), String> {
            self.log.borrow_mut().push(format!("{path} {on}"));
            for p in self.ports.borrow_mut().iter_mut() {
                if p.path == path {
                    p.power = Some(on);
                }
            }
            Ok(())
        }
        fn sleep_ms(&self, ms: u64) {
            self.log.borrow_mut().push(format!("sleep {ms}"));
        }
    }

    fn fake() -> Fake {
        let port = |path: &str, device: Option<&str>| PortState {
            path: path.into(),
            power: Some(true),
            device: device.map(Into::into),
            serial: (path == "1").then(|| "5D33038629".into()),
        };
        Fake {
            ports: RefCell::new(vec![
                port("1", Some("1a86:55d3")),
                port("3", Some("hub")),
                port("3.1", None),
            ]),
            log: RefCell::new(Vec::new()),
            memory: RefCell::new(SerialMemory::default()),
        }
    }

    fn rpc(path: &str, method: &str, params: Value, ports: &Fake) -> Value {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let (status, text) = respond("POST", path, body.to_string().as_bytes(), ports);
        assert_eq!(status, 200);
        serde_json::from_str(&text).unwrap()
    }

    fn call_text(path: &str, name: &str, args: Value, ports: &Fake) -> (String, bool) {
        let r = rpc(
            path,
            "tools/call",
            json!({"name": name, "arguments": args}),
            ports,
        );
        (
            r["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_string(),
            r["result"]["isError"].as_bool().unwrap(),
        )
    }

    #[test]
    fn tools_per_scope() {
        let f = fake();
        let names = |path: &str| -> Vec<String> {
            rpc(path, "tools/list", json!({}), &f)["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(
            names("/mcp"),
            [
                "list_ports",
                "power_status",
                "power_on",
                "power_off",
                "power_cycle"
            ]
        );
        assert_eq!(
            names("/mcp/3.1"),
            ["power_status", "power_on", "power_off", "power_cycle"]
        );
        let init = rpc(
            "/mcp",
            "initialize",
            json!({"protocolVersion": "2025-06-18"}),
            &f,
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    }

    #[test]
    fn switching() {
        let f = fake();
        assert_eq!(
            call_text("/mcp", "list_ports", json!({}), &f),
            (
                "1 on (1a86:55d3 5D33038629)\n3 on (hub)\n3.1 on".into(),
                false
            )
        );
        assert_eq!(
            call_text("/mcp/1", "power_off", json!({}), &f),
            ("off".into(), false)
        );
        assert_eq!(
            call_text("/mcp/1", "power_status", json!({}), &f),
            ("off".into(), false)
        );
        assert_eq!(
            call_text(
                "/mcp",
                "power_cycle",
                json!({"port": "3.1", "off_ms": 500}),
                &f
            ),
            ("on, after being off".into(), false)
        );
        assert_eq!(
            *f.log.borrow(),
            ["1 false", "3.1 false", "sleep 500", "3.1 true"]
        );
    }

    #[test]
    fn refusals() {
        let f = fake();
        assert_eq!(
            call_text("/mcp/9", "power_off", json!({}), &f),
            ("no port 9".into(), true)
        );
        assert!(call_text("/mcp", "power_on", json!({}), &f).1);
        assert!(call_text("/mcp/1", "power_cycle", json!({"off_ms": 31000}), &f).1);
        assert!(call_text("/mcp/1", "list_ports", json!({}), &f).1);
        assert_eq!(
            call_text("/mcp/3", "power_off", json!({}), &f),
            (
                "port 3 has a hub behind it: switching it would cut every port of that hub".into(),
                true
            )
        );
        assert_eq!(
            call_text("/mcp/3", "power_status", json!({}), &f),
            ("on (hub)".into(), false)
        );
        assert!(f.log.borrow().is_empty());
        assert_eq!(respond("GET", "/mcp", b"", &f).0, 405);
        assert_eq!(respond("POST", "/other", b"", &f).0, 404);
        let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        assert_eq!(
            respond("POST", "/mcp", note.to_string().as_bytes(), &f).0,
            202
        );
    }

    #[test]
    fn requests() {
        let req = b"POST /mcp/1 HTTP/1.1\r\nHost: x\r\nContent-Length: 4\r\n\r\nabcd";
        assert_eq!(parse_request(&req[..20]), Ok(None));
        assert_eq!(parse_request(&req[..req.len() - 1]), Ok(None));
        assert_eq!(
            parse_request(req),
            Ok(Some(Request {
                method: "POST".into(),
                path: "/mcp/1".into(),
                body: b"abcd".to_vec()
            }))
        );
        assert_eq!(
            parse_request(b"POST / HTTP/1.1\r\nContent-Length: x\r\n\r\n"),
            Err(400)
        );
        assert_eq!(
            parse_request(b"POST / HTTP/1.1\r\nContent-Length: 99999\r\n\r\n"),
            Err(413)
        );
        assert!(
            http_response(200, "{}").ends_with("Content-Length: 2\r\nConnection: close\r\n\r\n{}")
        );
    }

    #[test]
    fn by_serial_number() {
        let f = fake();
        let me = "/mcp/serial/5D33038629";
        assert_eq!(
            call_text(me, "power_status", json!({}), &f),
            ("on (1a86:55d3 5D33038629)".into(), false)
        );
        // Off, it is not seen; its port is remembered.
        assert_eq!(
            call_text(me, "power_off", json!({}), &f),
            ("off".into(), false)
        );
        assert_eq!(
            call_text(me, "power_status", json!({}), &f),
            ("off".into(), false)
        );
        assert_eq!(
            call_text(me, "power_on", json!({}), &f),
            ("on".into(), false)
        );
        // Moved to port 3.1.
        {
            let mut ports = f.ports.borrow_mut();
            ports[2].device = ports[0].device.take();
            ports[2].serial = ports[0].serial.take();
        }
        assert_eq!(
            call_text(me, "power_off", json!({}), &f),
            ("off".into(), false)
        );
        assert_eq!(*f.log.borrow(), ["1 false", "1 true", "3.1 false"]);
        assert_eq!(
            call_text("/mcp/serial/nope", "power_off", json!({}), &f),
            (
                "no device with serial number nope has been seen".into(),
                true
            )
        );
        assert_eq!(
            call_text(
                "/mcp",
                "power_status",
                json!({"port": "serial/5D33038629"}),
                &f
            ),
            ("off".into(), false)
        );
    }

    #[test]
    fn serial_memory() {
        let state = |path: &str, device: bool, serial: Option<&str>| PortState {
            path: path.into(),
            power: Some(true),
            device: device.then(|| "1234:5678".into()),
            serial: serial.map(Into::into),
        };
        let mut m = SerialMemory::default();
        m.update(&[state("1", true, Some("A")), state("2", true, Some("B"))]);
        // 1 is off (nothing seen): A stays; B moved to 3.
        m.update(&[
            state("1", false, None),
            state("2", false, None),
            state("3", true, Some("B")),
        ]);
        assert_eq!(m.get("A").as_deref(), Some("1"));
        assert_eq!(m.get("B").as_deref(), Some("3"));
        // Another device on 1, without a serial number: A is forgotten.
        m.update(&[state("1", true, None)]);
        assert_eq!(m.get("A"), None);
    }
}
