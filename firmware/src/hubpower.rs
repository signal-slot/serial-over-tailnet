//! `usbdrv hub`: a USB hub on the USB port, whose ports a client switches on
//! and off over the tailnet (`adapter_core::hubpower` for the commands and
//! the port names). ESP-IDF's hub driver (`CONFIG_USB_HOST_HUBS_SUPPORTED`)
//! enumerates the hubs and what is plugged into them; this module only
//! sends the port power requests, from its own client.
//!
//! Nothing is kept open between commands: every command opens the devices
//! on the bus, reads the hub tree from their parents, does its work and
//! closes them. A device kept open after it is unplugged (or switched off)
//! would hold its port: ESP-IDF frees a device, and recycles its port, only
//! when every client has closed it.
//!
//! `hub-ident` reads who is on each port and has ESP-IDF let go of it
//! (`adapter_core::hubpower::Identities`): the USB host has channels for
//! only two devices besides the RSH-A10's three hub chips. A port whose
//! device was never read is reset, one at a time, to have it enumerated.

use adapter_core::hubpower::{self, Command, Hub, Identities, Identity, PortSeen};
use adapter_core::mcp::{self, PortState, Ports, SerialMemory};
use anyhow::{anyhow, Result};
use esp_idf_svc::sys::{self, usb};
use log::{debug, info, warn};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::c_void;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tailnet::netstack::TcpStream;
use tailnet::node::Node;

const USB_CLASS_HUB: u8 = 0x09;
/// A client idle for this long is closed, so the next one gets its turn.
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(1);
/// The MCP server (`adapter_core::mcp`), plain HTTP like eplug-bt-over-tailnet's.
const MCP_PORT: u16 = 80;
/// MCP requests served at once: a `power_cycle` waits up to 30 s, and the
/// clients are several agents, each switching its own board. Threads are
/// made once (one made per request would leak on ESP-IDF).
const MCP_WORKERS: usize = 3;
/// Connections waiting beyond this are turned away.
const MCP_QUEUE_MAX: usize = 8;
const MCP_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// How often `hub-ident` looks at the bus.
const IDENTIFY_EVERY: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
struct ClientHandle(usb::usb_host_client_handle_t);
unsafe impl Send for ClientHandle {}
unsafe impl Sync for ClientHandle {}

struct Server {
    client: OnceLock<ClientHandle>,
    /// Finished control transfers by address: status and bytes moved.
    done: Mutex<BTreeMap<usize, (u32, usize)>>,
    /// Transfers given up on; the callback frees them.
    abandoned: Mutex<BTreeSet<usize>>,
    cv: Condvar,
    /// MCP connections accepted and waiting for a worker.
    mcp_queue: Mutex<VecDeque<TcpStream>>,
    /// The port each USB serial number was last seen on.
    memory: Mutex<SerialMemory>,
    /// Who is on each port, read before the device was let go.
    ids: Mutex<Identities>,
    started: Instant,
    /// Held for each scan of the bus and what is done with it: commands
    /// come from several clients at once.
    usb: Mutex<()>,
    port: u16,
}

static SERVER: OnceLock<&'static Server> = OnceLock::new();

pub struct HubPowerHandle(&'static Server);

impl HubPowerHandle {
    pub fn describe(&self) -> String {
        format!("hub port power, commands on port {}", self.0.port)
    }
}

fn ticks(d: Duration) -> u32 {
    (d.as_millis() as u64 * sys::configTICK_RATE_HZ as u64 / 1000).max(1) as u32
}

fn esp_check(rc: sys::esp_err_t, what: &str) -> Result<()> {
    if rc == sys::ESP_OK {
        Ok(())
    } else {
        Err(anyhow!("{what} failed: esp_err {rc}"))
    }
}

unsafe extern "C" fn client_cb(_msg: *const usb::usb_host_client_event_msg_t, _arg: *mut c_void) {}

/// Runs on the client thread for every finished transfer.
unsafe extern "C" fn transfer_cb(t: *mut usb::usb_transfer_t) {
    let Some(server) = SERVER.get() else { return };
    let key = t as usize;
    if server.abandoned.lock().unwrap().remove(&key) {
        usb::usb_host_transfer_free(t);
        return;
    }
    let tr = &*t;
    server
        .done
        .lock()
        .unwrap()
        .insert(key, (tr.status, tr.actual_num_bytes.max(0) as usize));
    server.cv.notify_all();
}

/// Starts the command server on the node's `port`.
pub fn start(node: Node, port: u16) -> Result<HubPowerHandle> {
    let server: &'static Server = Box::leak(Box::new(Server {
        client: OnceLock::new(),
        done: Mutex::new(BTreeMap::new()),
        abandoned: Mutex::new(BTreeSet::new()),
        cv: Condvar::new(),
        mcp_queue: Mutex::new(VecDeque::new()),
        memory: Mutex::new(SerialMemory::default()),
        ids: Mutex::new(Identities::default()),
        started: Instant::now(),
        usb: Mutex::new(()),
        port,
    }));
    if SERVER.set(server).is_err() {
        return Err(anyhow!("hub power already started"));
    }
    crate::usb_host::install_host()?;
    let client = unsafe {
        let mut cfg: usb::usb_host_client_config_t = core::mem::zeroed();
        cfg.is_synchronous = false;
        cfg.max_num_event_msg = 5;
        cfg.__bindgen_anon_1.async_.client_event_callback = Some(client_cb);
        cfg.__bindgen_anon_1.async_.callback_arg = core::ptr::null_mut();
        let mut h: usb::usb_host_client_handle_t = core::ptr::null_mut();
        esp_check(
            usb::usb_host_client_register(&cfg, &mut h),
            "usb_host_client_register",
        )?;
        ClientHandle(h)
    };
    let _ = server.client.set(client);
    tailnet::esp::spawn_thread(
        "hub-client",
        4 * 1024,
        false,
        Box::new(move || loop {
            unsafe {
                usb::usb_host_client_handle_events(
                    server.client(),
                    ticks(Duration::from_millis(100)),
                )
            };
        }),
    )?;
    // Letting devices go works inside ESP-IDF's hub driver. Should it bring
    // the board down, the restart resets the hub and cuts every port: after
    // a crash it is left off, so that one cannot repeat at every start.
    let reason = unsafe { sys::esp_reset_reason() };
    let crashed = [
        sys::esp_reset_reason_t_ESP_RST_PANIC,
        sys::esp_reset_reason_t_ESP_RST_INT_WDT,
        sys::esp_reset_reason_t_ESP_RST_TASK_WDT,
        sys::esp_reset_reason_t_ESP_RST_WDT,
    ]
    .contains(&reason);
    if crashed {
        warn!("hubpower: started after a crash: devices are not read and let go until the next restart");
    } else {
        tailnet::esp::spawn_thread(
            "hub-ident",
            8 * 1024,
            true,
            Box::new(move || loop {
                server.identify();
                std::thread::sleep(IDENTIFY_EVERY);
            }),
        )?;
    }
    let node_mcp = node.clone();
    tailnet::esp::spawn_thread(
        "hubpower",
        8 * 1024,
        true,
        Box::new(move || server.serve(node)),
    )?;
    let node2 = node_mcp;
    tailnet::esp::spawn_thread(
        "hub-mcp",
        4 * 1024,
        true,
        Box::new(move || server.accept_mcp(node2)),
    )?;
    for i in 0..MCP_WORKERS {
        tailnet::esp::spawn_thread(
            &format!("hub-mcp{i}"),
            10 * 1024,
            true,
            Box::new(move || server.mcp_worker()),
        )?;
    }
    info!(
        "hubpower: switching the hub's ports at commands on tailnet port {port}, MCP on port {MCP_PORT}"
    );
    Ok(HubPowerHandle(server))
}

/// A device on the bus, opened for one command.
struct Dev {
    handle: usb::usb_device_handle_t,
    /// The hub it hangs on (null for the one on the adapter's port) and the
    /// port there.
    parent: usb::usb_device_handle_t,
    parent_port: u8,
    vid: u16,
    pid: u16,
    hub: bool,
    serial: Option<String>,
}

/// The text of a USB string descriptor (UTF-16LE after a 2-byte header).
unsafe fn string_descriptor(d: *const usb::usb_str_desc_t) -> Option<String> {
    if d.is_null() {
        return None;
    }
    let bytes = d as *const u8;
    let len = *bytes as usize;
    let units: Vec<u16> = (0..len.saturating_sub(2) / 2)
        .map(|i| u16::from_le_bytes([*bytes.add(2 + 2 * i), *bytes.add(3 + 2 * i)]))
        .collect();
    let text = String::from_utf16_lossy(&units);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Everything on the bus, closed on drop.
struct Bus {
    client: usb::usb_host_client_handle_t,
    devs: Vec<Dev>,
    /// The hubs among `devs` (indices into it) and their tree.
    hub_devs: Vec<usize>,
    hubs: Vec<Hub>,
}

impl Drop for Bus {
    fn drop(&mut self) {
        for d in &self.devs {
            unsafe { usb::usb_host_device_close(self.client, d.handle) };
        }
    }
}

impl Server {
    fn client(&self) -> usb::usb_host_client_handle_t {
        self.client.get().map_or(core::ptr::null_mut(), |c| c.0)
    }

    /// A control transfer to `dev`, waited for; returns the data stage.
    fn control(
        &self,
        dev: usb::usb_device_handle_t,
        setup: [u8; 8],
        in_len: usize,
    ) -> Result<Vec<u8>> {
        let mut t: *mut usb::usb_transfer_t = core::ptr::null_mut();
        // An IN data stage is received in whole packets: room for 64.
        let size = 8 + in_len.div_ceil(64) * 64;
        esp_check(
            unsafe { usb::usb_host_transfer_alloc(size, 0, &mut t) },
            "transfer alloc",
        )?;
        unsafe {
            let tr = &mut *t;
            std::ptr::copy_nonoverlapping(setup.as_ptr(), tr.data_buffer, 8);
            tr.num_bytes = (8 + in_len) as i32;
            tr.device_handle = dev;
            tr.bEndpointAddress = 0;
            tr.callback = Some(transfer_cb);
            tr.context = core::ptr::null_mut();
            tr.timeout_ms = 0;
        }
        let key = t as usize;
        if let Err(e) = esp_check(
            unsafe { usb::usb_host_transfer_submit_control(self.client(), t) },
            "control transfer",
        ) {
            unsafe { usb::usb_host_transfer_free(t) };
            return Err(e);
        }
        let deadline = Instant::now() + CONTROL_TIMEOUT;
        let mut done = self.done.lock().unwrap();
        let (status, actual) = loop {
            if let Some(r) = done.remove(&key) {
                break r;
            }
            let now = Instant::now();
            if now >= deadline {
                self.abandoned.lock().unwrap().insert(key);
                // It may have finished between the two locks.
                if done.remove(&key).is_some() {
                    self.abandoned.lock().unwrap().remove(&key);
                    unsafe { usb::usb_host_transfer_free(t) };
                }
                return Err(anyhow!("control transfer timed out"));
            }
            done = self.cv.wait_timeout(done, deadline - now).unwrap().0;
        };
        drop(done);
        let data = unsafe {
            let tr = &*t;
            let n = actual.saturating_sub(8).min(in_len);
            std::slice::from_raw_parts(tr.data_buffer.add(8), n).to_vec()
        };
        unsafe { usb::usb_host_transfer_free(t) };
        if status != usb::usb_transfer_status_t_USB_TRANSFER_STATUS_COMPLETED {
            return Err(anyhow!("control transfer ended with status {status}"));
        }
        Ok(data)
    }

    /// Opens every device on the bus and reads the hub tree.
    fn scan(&self) -> Bus {
        let client = self.client();
        let mut bus = Bus {
            client,
            devs: Vec::new(),
            hub_devs: Vec::new(),
            hubs: Vec::new(),
        };
        let mut addrs = [0u8; 32];
        let mut n: i32 = 0;
        if unsafe {
            usb::usb_host_device_addr_list_fill(addrs.len() as i32, addrs.as_mut_ptr(), &mut n)
        } != sys::ESP_OK
        {
            return bus;
        }
        for &addr in &addrs[..n.clamp(0, addrs.len() as i32) as usize] {
            let mut h: usb::usb_device_handle_t = core::ptr::null_mut();
            if unsafe { usb::usb_host_device_open(client, addr, &mut h) } != sys::ESP_OK {
                // Going away, or not enumerated yet.
                continue;
            }
            let mut desc: *const usb::usb_device_desc_t = core::ptr::null();
            let mut info: usb::usb_device_info_t = unsafe { core::mem::zeroed() };
            let ok = unsafe {
                usb::usb_host_get_device_descriptor(h, &mut desc) == sys::ESP_OK
                    && !desc.is_null()
                    && usb::usb_host_device_info(h, &mut info) == sys::ESP_OK
            };
            if !ok {
                unsafe { usb::usb_host_device_close(client, h) };
                continue;
            }
            // SAFETY: the descriptor union is read as the device descriptor it is.
            let (vid, pid, class) = unsafe {
                let d = &(*desc).__bindgen_anon_1;
                (d.idVendor, d.idProduct, d.bDeviceClass)
            };
            bus.devs.push(Dev {
                handle: h,
                parent: info.parent.dev_hdl,
                parent_port: info.parent.port_num,
                vid,
                pid,
                hub: class == USB_CLASS_HUB,
                // SAFETY: the descriptor lives while the device is open.
                serial: unsafe { string_descriptor(info.str_desc_serial_num) },
            });
        }
        for (i, d) in bus.devs.iter().enumerate() {
            if !d.hub {
                continue;
            }
            match self.control(d.handle, hubpower::hub_descriptor_request(9), 9) {
                Ok(desc) if desc.len() >= 3 => {
                    bus.hub_devs.push(i);
                    bus.hubs.push(Hub {
                        parent: None,
                        ports: desc[2],
                    });
                }
                Ok(_) => warn!(
                    "hubpower: hub {:04x}:{:04x}: short hub descriptor",
                    d.vid, d.pid
                ),
                Err(e) => warn!("hubpower: hub {:04x}:{:04x}: {e:#}", d.vid, d.pid),
            }
        }
        for k in 0..bus.hubs.len() {
            let d = &bus.devs[bus.hub_devs[k]];
            if d.parent.is_null() {
                continue;
            }
            bus.hubs[k].parent = bus
                .hub_devs
                .iter()
                .position(|&j| bus.devs[j].handle == d.parent)
                .map(|p| (p, d.parent_port));
            if bus.hubs[k].parent.is_none() {
                // Its parent hub is not open: leave it out of the tree.
                bus.hubs[k].ports = 0;
                bus.hubs[k].parent = Some((usize::MAX, 0));
            }
        }
        bus
    }

    /// Reads the devices ESP-IDF has enumerated and lets them go, and resets
    /// one port whose device has not been read when none is enumerated.
    fn identify(&self) {
        let _usb = self.usb.lock().unwrap();
        let bus = self.scan();
        let mut seen = Vec::new();
        let mut release = Vec::new();
        let mut busy = false;
        for p in hubpower::ports(&bus.hubs) {
            let hub = bus.devs[bus.hub_devs[p.hub]].handle;
            let Some(status) = self
                .control(hub, hubpower::port_status_request(p.number), 4)
                .ok()
                .filter(|s| s.len() >= 4)
                .map(|s| u16::from_le_bytes([s[0], s[1]]))
            else {
                continue;
            };
            let connected = status & hubpower::PORT_CONNECTION != 0;
            let enabled = status & hubpower::PORT_ENABLE != 0;
            let dev = bus
                .devs
                .iter()
                .find(|d| d.parent == hub && d.parent_port == p.number && !d.hub);
            if let Some(d) = dev {
                busy = true;
                if connected && enabled {
                    let id = Identity {
                        vid: d.vid,
                        pid: d.pid,
                        serial: d.serial.clone(),
                    };
                    let mut ids = self.ids.lock().unwrap();
                    if ids.get(&p.path) != Some(&id) {
                        info!(
                            "hubpower: port {}: {:04x}:{:04x} {}",
                            p.path,
                            id.vid,
                            id.pid,
                            id.serial.as_deref().unwrap_or("(no serial number)")
                        );
                    }
                    ids.read(&p.path, id);
                    release.push((hub, p.number));
                }
            }
            seen.push((p.path, connected, enabled, hub, p.number));
        }
        let ports: Vec<PortSeen> = seen
            .iter()
            .map(|(path, connected, enabled, _, _)| PortSeen {
                path,
                connected: *connected,
                enabled: *enabled,
            })
            .collect();
        if !release.is_empty() {
            // Closed first: ESP-IDF frees a device only when no client has
            // it open, and the port's handling stalls if the port is
            // disabled before the device is freed.
            drop(bus);
            for (hub, port) in release {
                crate::usb_host::release_port(hub, port);
            }
            return;
        }
        let now = self.started.elapsed().as_millis() as u64;
        let reset = self.ids.lock().unwrap().next_reset(&ports, busy, now);
        let Some(path) = reset else { return };
        let Some((_, _, _, hub, number)) = seen.iter().find(|s| s.0 == path) else {
            return;
        };
        match self.control(*hub, hubpower::port_reset_request(*number), 0) {
            Ok(_) => info!("hubpower: port {path}: reset, to read its device"),
            Err(e) => warn!("hubpower: port {path}: reset: {e:#}"),
        }
    }

    /// Every port as the hub reports it now.
    fn port_states(&self) -> Vec<PortState> {
        let _usb = self.usb.lock().unwrap();
        let bus = self.scan();
        let mut out = Vec::new();
        for p in hubpower::ports(&bus.hubs) {
            let hub = bus.devs[bus.hub_devs[p.hub]].handle;
            let status = self
                .control(hub, hubpower::port_status_request(p.number), 4)
                .ok()
                .filter(|s| s.len() >= 4);
            if let Some(s) = &status {
                debug!(
                    "hubpower: port {} status {:02x}{:02x} change {:02x}{:02x}",
                    p.path, s[1], s[0], s[3], s[2]
                );
            }
            let status = status.map(|s| u16::from_le_bytes([s[0], s[1]]));
            // ESP-IDF can keep a device whose port was switched off: the hub
            // is what says whether one is there.
            let connected = status.is_some_and(|s| s & hubpower::PORT_CONNECTION != 0);
            let dev = bus
                .devs
                .iter()
                .find(|d| d.parent == hub && d.parent_port == p.number)
                .filter(|_| connected);
            // A device let go of is known from when it was read.
            let id = dev
                .filter(|d| !d.hub)
                .map(|d| Identity {
                    vid: d.vid,
                    pid: d.pid,
                    serial: d.serial.clone(),
                })
                .or_else(|| {
                    let ids = self.ids.lock().unwrap();
                    ids.get(&p.path).filter(|_| connected).cloned()
                });
            let device = if dev.is_some_and(|d| d.hub) {
                Some("hub".to_string())
            } else if let Some(id) = &id {
                Some(format!("{:04x}:{:04x}", id.vid, id.pid))
            } else {
                connected.then(|| "connected".to_string())
            };
            out.push(PortState {
                path: p.path,
                power: status.map(|s| s & hubpower::PORT_POWER != 0),
                device,
                serial: id.and_then(|id| id.serial),
            });
        }
        self.memory.lock().unwrap().update(&out);
        out
    }

    /// Switches `paths` on or off; an error names the first port that
    /// failed. Every port is checked before any is switched.
    fn switch(&self, paths: &[String], on: bool) -> Result<()> {
        let _usb = self.usb.lock().unwrap();
        let bus = self.scan();
        let ports = hubpower::ports(&bus.hubs);
        let mut targets = Vec::new();
        for path in paths {
            let p = ports
                .iter()
                .find(|p| &p.path == path)
                .ok_or_else(|| anyhow!("no port {path}"))?;
            targets.push((path, bus.devs[bus.hub_devs[p.hub]].handle, p.number));
        }
        for (path, hub, number) in targets {
            self.control(hub, hubpower::port_power_request(number, on), 0)
                .map_err(|e| anyhow!("port {path}: {e:#}"))?;
            info!("hubpower: port {path} {}", if on { "on" } else { "off" });
        }
        Ok(())
    }

    fn run(&self, cmd: Command) -> String {
        let done = |r: Result<()>| match r {
            Ok(()) => "ok\n".to_string(),
            Err(e) => format!("error: {e:#}\n"),
        };
        match cmd {
            Command::Help => hubpower::HELP.into(),
            // Done by `session`, after the answer is on its way.
            Command::Restart => "restarting: every port goes off and on\n".into(),
            Command::Status => {
                let ports = self.port_states();
                if ports.is_empty() {
                    return "no hub on the USB port\n".into();
                }
                ports
                    .iter()
                    .map(|p| {
                        let what = match (&p.device, &p.serial) {
                            (Some(d), Some(s)) => Some(format!("{d} {s}")),
                            (d, _) => d.clone(),
                        };
                        hubpower::status_line(&p.path, p.power, what.as_deref()) + "\n"
                    })
                    .collect()
            }
            Command::Power { ports, on } => done(self.switch(&ports, on)),
            Command::Cycle { ports, off_ms } => {
                if let Err(e) = self.switch(&ports, false) {
                    return done(Err(e));
                }
                // Not under the USB lock: other ports can be switched meanwhile.
                std::thread::sleep(Duration::from_millis(off_ms as u64));
                done(self.switch(&ports, true))
            }
        }
    }

    // --------------------------------------------------------------- network

    fn serve(&self, node: Node) {
        let listener = node.listen(self.port);
        loop {
            let Some(conn) = listener.accept(Duration::from_secs(1)) else {
                continue;
            };
            info!("hubpower: client {}", conn.peer_addr());
            self.session(&conn);
            conn.close();
        }
    }

    /// Reads commands line by line until the client leaves or is idle.
    fn session(&self, conn: &TcpStream) {
        let mut line = Vec::new();
        let mut buf = [0u8; 128];
        let mut last = Instant::now();
        loop {
            match conn.read(&mut buf, Duration::from_millis(500)) {
                Ok(0) => return,
                Ok(n) => {
                    last = Instant::now();
                    for &b in &buf[..n] {
                        if b == b'\n' || b == b'\r' {
                            let text = String::from_utf8_lossy(&line).into_owned();
                            line.clear();
                            let parsed = hubpower::parse(&text);
                            let restart = parsed == Ok(Some(Command::Restart));
                            let reply = match parsed {
                                Ok(None) => continue,
                                Ok(Some(cmd)) => self.run(cmd),
                                Err(e) => format!("error: {e}\n"),
                            };
                            let sent = conn.write_all(reply.replace('\n', "\r\n").as_bytes());
                            if restart {
                                // The answer needs a moment to leave the board.
                                warn!("hubpower: restart asked by {}", conn.peer_addr());
                                std::thread::sleep(Duration::from_secs(1));
                                conn.close();
                                std::thread::sleep(Duration::from_millis(500));
                                // SAFETY: restarts the chip; nothing to keep.
                                unsafe { sys::esp_restart() };
                            }
                            if sent.is_err() {
                                return;
                            }
                        } else if line.len() < 256 {
                            line.push(b);
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                    if conn.is_closed() || last.elapsed() > IDLE_TIMEOUT {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    }

    fn accept_mcp(&self, node: Node) {
        let listener = node.listen(MCP_PORT);
        loop {
            let Some(conn) = listener.accept(Duration::from_secs(1)) else {
                continue;
            };
            let mut q = self.mcp_queue.lock().unwrap();
            if q.len() >= MCP_QUEUE_MAX {
                drop(q);
                warn!("hubpower: MCP busy, turning {} away", conn.peer_addr());
                let _ = conn.write_all(mcp::http_response(503, "").as_bytes());
                conn.close();
                continue;
            }
            q.push_back(conn);
        }
    }

    fn mcp_worker(&'static self) {
        loop {
            let conn = self.mcp_queue.lock().unwrap().pop_front();
            match conn {
                Some(conn) => {
                    self.mcp_request(&conn);
                    conn.close();
                }
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    /// Serves the one HTTP request of `conn`.
    fn mcp_request(&'static self, conn: &TcpStream) {
        let deadline = Instant::now() + MCP_READ_TIMEOUT;
        let mut data = Vec::new();
        let mut buf = [0u8; 512];
        let request = loop {
            match mcp::parse_request(&data) {
                Ok(Some(r)) => break Ok(r),
                Ok(None) => {}
                Err(status) => break Err(status),
            }
            match conn.read(&mut buf, Duration::from_millis(200)) {
                Ok(0) => return,
                Ok(n) => data.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                    if Instant::now() >= deadline || conn.is_closed() {
                        return;
                    }
                }
                Err(_) => return,
            }
        };
        drop(data);
        let (status, body) = match request {
            Ok(r) => mcp::respond(&r.method, &r.path, &r.body, &McpPorts(self)),
            Err(status) => (status, String::new()),
        };
        let _ = conn.write_all(mcp::http_response(status, &body).as_bytes());
    }
}

/// The ports as the MCP server sees them.
struct McpPorts(&'static Server);

impl Ports for McpPorts {
    fn list(&self) -> std::result::Result<Vec<PortState>, String> {
        Ok(self.0.port_states())
    }

    fn set(&self, path: &str, on: bool) -> std::result::Result<(), String> {
        self.0
            .switch(&[path.to_string()], on)
            .map_err(|e| format!("{e:#}"))
    }

    fn remembered(&self, serial: &str) -> Option<String> {
        self.0.memory.lock().unwrap().get(serial)
    }

    fn sleep_ms(&self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
}
