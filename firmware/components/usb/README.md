# usb (ESP-IDF v5.5.5, modified)

ESP-IDF's USB Host component (`components/usb` of ESP-IDF v5.5.5, Apache-2.0: `LICENSE` and the SPDX headers; the tests are left out), placed here so that it replaces ESP-IDF's own component of the same name.

Change: `ext_hub.c`, `device_enable_int_ep()`, does not enqueue the hub's status change URB again while it is still enqueued.
The External Hub Driver re-enables the hub's interrupt endpoint when it has handled its ports, assuming that the handling was started by a status change (which dequeued the URB).
A port disabled through `hub_port_disable()` (`usbdrv hub` lets go of each device once it has read it, see `src/hubpower.rs`) is handled without one, and the second enqueue failed with `ESP_ERR_INVALID_STATE` and aborted ("EXT_HUB: [1] Failed to submit in urb").
The same code is in espressif/esp-usb `host/usb` 1.6.1.

When ESP-IDF is upgraded, replace these files with the new version's and apply the change again.
