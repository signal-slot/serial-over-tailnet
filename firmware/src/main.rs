//! serial-over-tailnet firmware for the ESP32-S3 (see `board` for the
//! boards it runs on).
//!
//! Boot flow:
//! - Setup Mode (BOOT button held, or Wi-Fi/Tailscale not yet set up): the
//!   native USB port is a CDC-ACM serial device running an interactive setup
//!   shell; the same shell is available on UART0.
//! - Normal Mode: native USB port is a USB host for the target's serial
//!   console(s); Wi-Fi + Tailscale node + one TCP bridge per serial interface
//!   of the target, on the first port plus the interface number. The shell
//!   stays available on UART0 (`status`, `setup`, ...).
//!
//! The XIAO ESP32S3 (feature `board-xiao-s3`) has one USB port and no USB
//! host: its port is the console in both modes (the setup wizard in Setup
//! Mode, a quiet shell otherwise), and Normal Mode bridges the UART on D10
//! and D9 on the first port.
#![allow(unexpected_cfgs)]

mod app;
mod board;
mod bridge;
#[cfg(not(board_xiao))]
mod hubpower;
#[cfg(any(feature = "board-adapter", board_xiao))]
mod uart_link;
// Not for a board without a USB host (the ESP32-C3 has no host controller).
#[cfg(not(board_xiao))]
mod usb_host;
#[cfg(not(board_xiao))]
mod usbip;

#[cfg(not(board_xiao))]
use adapter_core::settings::{HUB, USBIP};
use anyhow::{Context, Result};
use esp_idf_svc::eventloop::EspSystemEventLoop;
#[cfg(not(feature = "board-xiao-c3"))]
use esp_idf_svc::hal::gpio::AnyIOPin;
use esp_idf_svc::hal::peripherals::Peripherals;
#[cfg(not(feature = "board-xiao-c3"))]
use esp_idf_svc::hal::uart::UartDriver;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use log::{info, warn};
use std::sync::Arc;
#[cfg(not(board_xiao))]
use std::sync::OnceLock;
use tailnet::esp::nvs_store::{self, NvsStore};
use tailnet::esp::{boot, button, console, wifi, EspPlatform};

pub const FIRMWARE_VERSION: &str = env!("CARGO_PKG_VERSION");
/// The adapter board's UART header is bridged on the first port plus this,
/// above the interfaces a USB device can have (an FT4232H has 0 to 3; a
/// composite device with CDC functions has 0, 2, 4, ...).
#[cfg(feature = "board-adapter")]
pub const UART_HEADER_INTERFACE: u16 = 8;
/// The XIAO has no USB host: its UART is the only channel, on the first port.
#[cfg(board_xiao)]
pub const UART_HEADER_INTERFACE: u16 = 0;

fn main() -> Result<()> {
    boot::init("serial-over-tailnet", FIRMWARE_VERSION);

    let peripherals = Peripherals::take()?;
    let sysloop = EspSystemEventLoop::take()?;
    tailnet::esp::flash_mode::match_bootloader();
    let nvs_part = EspDefaultNvsPartition::take()?;
    let store = Arc::new(NvsStore::open(nvs_part.clone(), "tsusb")?);

    // UART0 (GPIO43/44) for the shell; log output shares the pins. Not on
    // the XIAO ESP32C3, whose RAM has no room for a second shell; its log
    // still goes to UART0 (D6 and D7) and its USB port has the shell.
    #[cfg(not(feature = "board-xiao-c3"))]
    let uart = UartDriver::new(
        peripherals.uart0,
        peripherals.pins.gpio43,
        peripherals.pins.gpio44,
        Option::<AnyIOPin>::None,
        Option::<AnyIOPin>::None,
        &Default::default(),
    )?;

    // BOOT: GPIO0 on the ESP32-S3, GPIO9 on the ESP32-C3.
    #[cfg(not(feature = "board-xiao-c3"))]
    let boot_pin = peripherals.pins.gpio0;
    #[cfg(feature = "board-xiao-c3")]
    let boot_pin = peripherals.pins.gpio9;
    let mut boot_button = button::Button::new(boot_pin)?;

    let config = nvs_store::load_config(store.as_ref());
    let settings = app::settings(&store);
    let setup_mode = boot::setup_mode(&store, &config, boot_button.held_at_boot());

    // The board's own circuitry: which port is the PC's, where the USB goes.
    #[cfg(feature = "board-adapter")]
    let board = board::Board::init(
        board::Pins {
            mux_sel: peripherals.pins.gpio21,
            vbus_en_a: peripherals.pins.gpio6,
            vbus_en_b: peripherals.pins.gpio40,
            fault_a: peripherals.pins.gpio5,
            fault_b: peripherals.pins.gpio39,
            id_a: peripherals.pins.gpio4,
            id_b: peripherals.pins.gpio38,
            led: peripherals.pins.gpio2,
            vref_sense: peripherals.pins.gpio1,
            adc1: peripherals.adc1,
            pwr_st: peripherals.pins.gpio7,
            i2c0: peripherals.i2c0,
            sda: peripherals.pins.gpio8,
            scl: peripherals.pins.gpio9,
        },
        setup_mode,
    )
    .context("board")?;
    #[cfg(not(feature = "board-adapter"))]
    let board = board::Board::init(setup_mode).context("board")?;

    let wifi = wifi::WifiManager::new(
        peripherals.modem,
        sysloop.clone(),
        nvs_part,
        board::WIFI_MAX_TX_QDBM,
    )
    .context("wifi")?;
    let _sntp = esp_idf_svc::sntp::EspSntp::new_default().ok();

    // Native USB port: host (normal) or CDC device (setup); never both.
    // The host is started below, after the node, so a target present at
    // boot finds a node to be bridged on. A board without a USB host keeps
    // the CDC device in both modes.
    // USB D- and D+: GPIO19/20 on the ESP32-S3, GPIO18/19 on the ESP32-C3.
    #[cfg(not(feature = "board-xiao-c3"))]
    let (usb_dm, usb_dp) = (peripherals.pins.gpio19, peripherals.pins.gpio20);
    #[cfg(feature = "board-xiao-c3")]
    let (usb_dm, usb_dp) = (peripherals.pins.gpio18, peripherals.pins.gpio19);
    let cdc = if setup_mode || cfg!(board_xiao) {
        match console::UsbSerialConsole::install(peripherals.usb_serial, usb_dm, usb_dp) {
            Ok(c) => Some(c),
            Err(e) => {
                warn!("setup: USB serial console unavailable: {e:#}; use UART0");
                None
            }
        }
    } else {
        None
    };

    let platform = Arc::new(EspPlatform::new(
        store.clone(),
        wifi,
        setup_mode,
        app::Adapter {
            #[cfg(not(board_xiao))]
            usb: OnceLock::new(),
            board,
        },
    ));
    boot::start_network(&platform, &config)?;

    // The UART to the target (the adapter board's header, the XIAO's D10 and
    // D9). Set up in both modes, so that its TX line idles high instead of
    // floating into the target's RX.
    #[cfg(feature = "board-adapter")]
    let (uart_tx, uart_rx) = (peripherals.pins.gpio33, peripherals.pins.gpio34);
    // Not D6 and D7, the pins the board labels TX and RX: they are UART0,
    // where the ROM prints at every reset, which a target's boot loader
    // would take for a key press. D10 and D9 sit next to 3V3 and GND, so
    // one 4-pin socket there carries the whole link.
    #[cfg(feature = "board-xiao-s3")]
    let (uart_tx, uart_rx) = (peripherals.pins.gpio9, peripherals.pins.gpio8);
    // The XIAO ESP32C3 keeps TX on D10 (GPIO10) but takes RX on D8 (GPIO8),
    // one pin further: its D9 is GPIO9, which the BOOT button pulls to
    // ground (and which selects download mode if low at reset). GPIO8 is a
    // strapping pin too, but only matters when GPIO9 is low.
    #[cfg(feature = "board-xiao-c3")]
    let (uart_tx, uart_rx) = (peripherals.pins.gpio10, peripherals.pins.gpio8);
    #[cfg(any(feature = "board-adapter", board_xiao))]
    let mut uart_header = Some(
        uart_link::UartSerial::new(peripherals.uart1, uart_tx, uart_rx, settings.baud())
            .context("uart header")?,
    );

    // USB host: every serial interface of the target gets a bridge on
    // `port + interface` the first time the device shows it.
    if !setup_mode {
        let base_port = settings.port();
        // `usbdrv usbip`: the whole device is exported over USB/IP instead.
        #[cfg(not(board_xiao))]
        if settings.usb_driver.as_deref() == Some(USBIP) {
            let node = platform.node().expect("node started in normal mode");
            let h = usbip::start(node).context("usbip")?;
            if platform.app.usb.set(app::UsbRole::UsbIp(h)).is_err() {
                warn!("usb: host started twice");
            }
        }
        // `usbdrv hub`: a USB hub's port power, switched at a client's
        // command on `port`.
        #[cfg(not(board_xiao))]
        if settings.usb_driver.as_deref() == Some(HUB) {
            let node = platform.node().expect("node started in normal mode");
            let h = hubpower::start(node, base_port).context("hub power")?;
            if platform.app.usb.set(app::UsbRole::Hub(h)).is_err() {
                warn!("usb: host started twice");
            }
        }
        #[cfg(not(board_xiao))]
        if !matches!(settings.usb_driver.as_deref(), Some(USBIP | HUB)) {
            let baud = settings.baud();
            let forced = settings
                .usb_driver
                .as_deref()
                .and_then(usb_host::Driver::parse)
                .flatten();
            let node = platform.node().expect("node started in normal mode");
            let host = usb_host::UsbHost::start(
                baud,
                forced,
                base_port,
                Box::new(move |interface, port, serial| {
                    let node = node.clone();
                    let spawned = tailnet::esp::spawn_thread(
                        &format!("bridge{port}"),
                        8 * 1024,
                        true,
                        Box::new(move || {
                            if let Err(e) = bridge::run(node, serial, port) {
                                warn!(
                                    "bridge: interface {interface} on port {port} stopped: {e:#}"
                                );
                            }
                        }),
                    );
                    if let Err(e) = spawned {
                        warn!("bridge: interface {interface} on port {port} not started: {e}");
                    }
                }),
            )
            .context("usb host")?;
            if platform.app.usb.set(app::UsbRole::Serial(host)).is_err() {
                warn!("usb: host started twice");
            }
        }

        // The UART to the target, bridged like another interface.
        #[cfg(any(feature = "board-adapter", board_xiao))]
        {
            let port = base_port + UART_HEADER_INTERFACE;
            let serial = uart_header
                .take()
                .expect("the UART header is set up in both modes");
            let node = platform.node().expect("node started in normal mode");
            tailnet::esp::spawn_thread(
                "bridge-uart",
                tailnet::esp::small_ram(8 * 1024, 4 * 1024),
                true,
                Box::new(move || {
                    if let Err(e) = bridge::run(node, serial, port) {
                        warn!("bridge: UART header on port {port} stopped: {e:#}");
                    }
                }),
            )
            .map_err(|e| anyhow::anyhow!(e))
            .context("uart bridge")?;
        }
    }

    // Shell on the USB CDC console: in setup mode the wizard runs when a
    // terminal opens; otherwise (a board without a USB host) it is quiet
    // until a key is pressed.
    if let Some(cdc) = cdc {
        boot::spawn_usb_shell(&platform, cdc)?;
    }

    // Shell on UART0. Quiet: prompt appears after Enter. Not on the XIAO
    // ESP32C3, whose RAM has no room for a second shell (its USB port has
    // one in both modes).
    #[cfg(not(feature = "board-xiao-c3"))]
    boot::spawn_quiet_shell(&platform, "shell-uart", console::UartConsole::new(uart))?;

    if setup_mode {
        info!("setup: open the USB serial port (or press Enter on UART0) to configure");
    }
    boot::supervise(platform, (!setup_mode).then_some(boot_button))
}
