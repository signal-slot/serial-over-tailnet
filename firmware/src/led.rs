//! The status LED, on a board that has one (`board::STATUS_LED_GPIO`):
//!
//! - setup mode: slow blink (1 s period);
//! - normal mode, the node not yet on the tailnet: fast blink (250 ms);
//! - normal mode, the node on the tailnet: on.

use crate::app::Platform;
use crate::board;
use esp_idf_svc::hal::gpio::{AnyOutputPin, PinDriver};
use log::warn;
use std::sync::Arc;
use std::time::Duration;
use tailnet::node::NodeState;

/// Starts the LED's thread; nothing on a board without an LED.
pub fn spawn(platform: Arc<Platform>) {
    let Some(gpio) = board::STATUS_LED_GPIO else {
        return;
    };
    // SAFETY: the LED's pin is taken by nothing else in the firmware.
    let pin = unsafe { AnyOutputPin::steal(gpio) };
    let mut led = match PinDriver::output(pin) {
        Ok(d) => d,
        Err(e) => {
            warn!("led: GPIO{gpio}: {e}");
            return;
        }
    };
    let result = tailnet::esp::spawn_thread(
        "led",
        3 * 1024,
        true,
        Box::new(move || {
            let mut lit = false;
            let mut tick = 0u32;
            loop {
                let running = platform
                    .node()
                    .is_some_and(|n| matches!(n.status().state, NodeState::Running));
                // Ticks of 125 ms: setup toggles every 4, connecting every 1.
                let want = if platform.setup_mode {
                    (tick / 4) % 2 == 0
                } else if running {
                    true
                } else {
                    !lit
                };
                if want != lit {
                    let _ = if want { led.set_high() } else { led.set_low() };
                    lit = want;
                }
                tick = tick.wrapping_add(1);
                // The node's status is not cheap (it walks the peers): asked
                // for once per tick at most, which is plenty.
                std::thread::sleep(Duration::from_millis(125));
            }
        }),
    );
    if let Err(e) = result {
        warn!("led: {e}");
    }
}
