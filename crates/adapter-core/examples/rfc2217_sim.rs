//! A host-side stand-in for the firmware's bridge: serves sessions on a TCP
//! port with a fake serial port that echoes what it is sent, so that real
//! clients (pyserial's `rfc2217://`, esptool, `telnet`, `nc`) can be run
//! against the Telnet/RFC 2217 state machine without hardware. Every
//! request from the client is printed; the fake port refuses one and a
//! half stop bits so that a refusal can be seen too. DTR and RTS go through
//! `ModemLines` as in the bridge, and every state put on the line is printed
//! (an ESP32's auto-reset circuit releases EN whenever both are equal).
//!
//! ```text
//! cargo run -p adapter-core --example rfc2217_sim -- 2217
//! python -m serial.tools.miniterm rfc2217://localhost:2217 9600
//! ```

use adapter_core::rfc2217::{Command, ModemLines, Session};
use adapter_core::usbserial::{LineSettings, StopBits};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

fn main() {
    let port: u16 = std::env::args()
        .nth(1)
        .and_then(|p| p.parse().ok())
        .unwrap_or(2217);
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind");
    eprintln!("rfc2217_sim: listening on 127.0.0.1:{port}");
    for conn in listener.incoming().flatten() {
        serve(conn);
    }
}

fn serve(mut conn: TcpStream) {
    let peer = conn.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    eprintln!("client {peer} connected");
    let mut session = Session::new(LineSettings::new(115200), "rfc2217_sim");
    let mut buf = [0u8; 512];
    let mut to_serial = Vec::new();
    let mut to_client = Vec::new();
    let mut commands = Vec::new();
    let started = Instant::now();
    let now_ms = || started.elapsed().as_millis() as u64;
    let mut lines = ModemLines::new(true, true);
    let _ = conn.set_read_timeout(Some(Duration::from_millis(100)));
    loop {
        if let Some(state) = lines.due(now_ms()) {
            eprintln!(
                "  {:>6} ms line DTR {}, RTS {} (held DTR)",
                now_ms(),
                state.0,
                state.1
            );
            lines.set(state, true);
        }
        let n = match conn.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(_) => break,
        };
        to_serial.clear();
        to_client.clear();
        commands.clear();
        let was_telnet = session.is_telnet();
        session.feed(&buf[..n], &mut to_serial, &mut to_client, &mut commands);
        if !was_telnet && session.is_telnet() {
            eprintln!("  telnet session");
        }
        for &command in &commands {
            let applied = command != Command::StopBits(StopBits::OneAndHalf);
            eprintln!("  {command:?}{}", if applied { "" } else { " (refused)" });
            if matches!(command, Command::Dtr(_) | Command::Rts(_)) {
                match lines.request(command, now_ms()) {
                    Some(state) => {
                        eprintln!("  {:>6} ms line DTR {}, RTS {}", now_ms(), state.0, state.1);
                        lines.set(state, true);
                    }
                    None => eprintln!("  {:>6} ms (held back)", now_ms()),
                }
            }
            session.complete(command, applied, &mut to_client);
        }
        if !to_serial.is_empty() {
            eprintln!("  to serial: {:?}", String::from_utf8_lossy(&to_serial));
            // The fake target echoes what it is sent.
            session.encode(&to_serial, &mut to_client);
        }
        if conn.write_all(&to_client).is_err() {
            break;
        }
    }
    eprintln!(
        "client {peer} left; the line was {}{}",
        session.line(),
        if session.is_telnet() {
            " (telnet)"
        } else {
            " (raw)"
        }
    );
}
