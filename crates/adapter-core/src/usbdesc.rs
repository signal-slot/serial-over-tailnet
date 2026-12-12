//! Which interfaces of a USB device are serial ports, read from its
//! configuration descriptor. Pure functions, unit-tested on the host.
//!
//! The firmware bridges every serial interface of the attached device on its
//! own TCP port (the first port plus the interface number), so it has to know
//! which interfaces those are before it opens anything:
//!
//! - A CDC-ACM function is a control interface (class 2, subclass 2) followed
//!   by a data interface (class 10). The control interface's number names the
//!   function; the data interface is skipped, it belongs to the one before.
//! - A USB-serial bridge chip (FTDI, CP210x, CH34x) is vendor class (255) with
//!   a bulk endpoint in each direction on every port. Such interfaces count
//!   only when the device is known to be a serial bridge, because a vendor
//!   interface with bulk endpoints can also be a debugger or anything else
//!   (the Raspberry Pi Debug Probe has CMSIS-DAP on interface 0).

use alloc::vec::Vec;

pub const CLASS_CDC: u8 = 0x02;
pub const SUBCLASS_ACM: u8 = 0x02;
/// The protocol RNDIS (Microsoft's USB Ethernet) gives its control interface,
/// which otherwise looks like a CDC ACM one (class 02, subclass 02). Linux's
/// USB gadgets offer it, e.g. a LicheeRV Nano with Sipeed's image.
pub const PROTOCOL_RNDIS: u8 = 0xff;
pub const CLASS_CDC_DATA: u8 = 0x0a;
pub const CLASS_VENDOR: u8 = 0xff;

const DESC_INTERFACE: u8 = 4;
const DESC_ENDPOINT: u8 = 5;
const XFER_BULK: u8 = 2;

/// Alternate setting 0 of one interface, with what its endpoints can do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interface {
    pub number: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub bulk_in: bool,
    pub bulk_out: bool,
}

/// Walks a configuration descriptor (the whole `wTotalLength` bytes) and
/// lists its interfaces. Alternate settings other than 0 and descriptors it
/// does not know are skipped; a truncated descriptor ends the walk.
pub fn interfaces(config: &[u8]) -> Vec<Interface> {
    let mut out: Vec<Interface> = Vec::new();
    // The interface whose endpoints are being read; `None` inside an
    // alternate setting, whose endpoints belong to nobody we list.
    let mut current: Option<Interface> = None;
    let mut at = 0;
    while at + 2 <= config.len() {
        let len = config[at] as usize;
        if len < 2 || at + len > config.len() {
            break;
        }
        let d = &config[at..at + len];
        match d[1] {
            DESC_INTERFACE if len >= 9 => {
                if let Some(done) = current.take() {
                    out.push(done);
                }
                if d[3] == 0 {
                    current = Some(Interface {
                        number: d[2],
                        class: d[5],
                        subclass: d[6],
                        protocol: d[7],
                        bulk_in: false,
                        bulk_out: false,
                    });
                }
            }
            DESC_ENDPOINT if len >= 7 => {
                if let Some(c) = current.as_mut() {
                    if d[3] & 0x03 == XFER_BULK {
                        if d[2] & 0x80 != 0 {
                            c.bulk_in = true;
                        } else {
                            c.bulk_out = true;
                        }
                    }
                }
            }
            _ => {}
        }
        at += len;
    }
    if let Some(done) = current {
        out.push(done);
    }
    out
}

/// The interface numbers to bridge as serial channels, in descriptor order.
/// `vendor_serial` says the device is a known USB-serial bridge chip (or the
/// user forced a driver), so its vendor-class interfaces are serial ports.
pub fn serial_interfaces(config: &[u8], vendor_serial: bool) -> Vec<u8> {
    interfaces(config)
        .into_iter()
        .filter(|i| match i.class {
            CLASS_CDC => i.subclass == SUBCLASS_ACM && i.protocol != PROTOCOL_RNDIS,
            CLASS_VENDOR => vendor_serial && i.bulk_in && i.bulk_out,
            _ => false,
        })
        .map(|i| i.number)
        .collect()
}

/// An endpoint of an interface's alternate setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpoint {
    /// Address with the direction in bit 7.
    pub address: u8,
    /// Transfer type in bits 0 and 1 (0 control, 1 isochronous, 2 bulk,
    /// 3 interrupt).
    pub attributes: u8,
    /// wMaxPacketSize without the high-bandwidth bits.
    pub max_packet: u16,
}

/// The endpoints of alternate setting `alt` of interface `interface`.
pub fn endpoints(config: &[u8], interface: u8, alt: u8) -> Vec<Endpoint> {
    let mut out = Vec::new();
    let mut inside = false;
    let mut at = 0;
    while at + 2 <= config.len() {
        let len = config[at] as usize;
        if len < 2 || at + len > config.len() {
            break;
        }
        let d = &config[at..at + len];
        match d[1] {
            DESC_INTERFACE if len >= 9 => inside = d[2] == interface && d[3] == alt,
            DESC_ENDPOINT if len >= 7 && inside => out.push(Endpoint {
                address: d[2],
                attributes: d[3],
                max_packet: u16::from_le_bytes([d[4], d[5]]) & 0x07ff,
            }),
            _ => {}
        }
        at += len;
    }
    out
}

/// The interface an endpoint address belongs to, given the alternate
/// setting each interface is in.
pub fn interface_of(
    config: &[u8],
    address: u8,
    alt_of: impl Fn(u8) -> u8,
) -> Option<(u8, Endpoint)> {
    let mut found = None;
    let mut current: Option<u8> = None;
    let mut at = 0;
    while at + 2 <= config.len() {
        let len = config[at] as usize;
        if len < 2 || at + len > config.len() {
            break;
        }
        let d = &config[at..at + len];
        match d[1] {
            DESC_INTERFACE if len >= 9 => {
                current = (d[3] == alt_of(d[2])).then_some(d[2]);
            }
            DESC_ENDPOINT if len >= 7 && d[2] == address => {
                if let Some(i) = current {
                    found = Some((
                        i,
                        Endpoint {
                            address,
                            attributes: d[3],
                            max_packet: u16::from_le_bytes([d[4], d[5]]) & 0x07ff,
                        },
                    ));
                    break;
                }
            }
            _ => {}
        }
        at += len;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_of_an_interface_and_back() {
        let c = config(&[
            ftdi_port(0),
            interface(1, 0, CLASS_VENDOR, 0xff),
            [
                interface(1, 1, CLASS_VENDOR, 0xff),
                endpoint(0x83, XFER_BULK),
                endpoint(0x04, XFER_BULK),
            ]
            .concat(),
        ]);
        let e = endpoints(&c, 0, 0);
        assert_eq!(
            e.iter()
                .map(|e| (e.address, e.max_packet))
                .collect::<Vec<_>>(),
            vec![(0x81, 64), (0x02, 64)]
        );
        assert!(endpoints(&c, 1, 0).is_empty());
        assert_eq!(endpoints(&c, 1, 1).len(), 2);
        assert_eq!(interface_of(&c, 0x02, |_| 0).map(|(i, _)| i), Some(0));
        // 0x83 exists only in interface 1's alternate setting 1.
        assert_eq!(interface_of(&c, 0x83, |_| 0), None);
        assert_eq!(
            interface_of(&c, 0x83, |i| i).map(|(i, e)| (i, e.attributes)),
            Some((1, 2))
        );
        for cut in 0..c.len() {
            let _ = interface_of(&c[..cut], 0x83, |i| i);
            let _ = endpoints(&c[..cut], 1, 1);
        }
    }

    fn interface(number: u8, alt: u8, class: u8, subclass: u8) -> Vec<u8> {
        interface_p(number, alt, class, subclass, 0)
    }

    fn interface_p(n: u8, alt: u8, class: u8, subclass: u8, proto: u8) -> Vec<u8> {
        vec![9, DESC_INTERFACE, n, alt, 0, class, subclass, proto, 0]
    }

    fn endpoint(address: u8, xfer: u8) -> Vec<u8> {
        vec![7, DESC_ENDPOINT, address, xfer, 64, 0, 0]
    }

    /// A CDC functional descriptor (class-specific interface, type 0x24).
    fn cdc_functional() -> Vec<u8> {
        vec![5, 0x24, 0x00, 0x10, 0x01]
    }

    fn config(parts: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = parts.concat();
        let total = (9 + body.len()) as u16;
        let mut c = vec![9, 2, total as u8, (total >> 8) as u8, 0, 1, 0, 0x80, 50];
        c.extend(body);
        c
    }

    fn ftdi_port(n: u8) -> Vec<u8> {
        [
            interface(n, 0, CLASS_VENDOR, 0xff),
            endpoint(0x81 + 2 * n, XFER_BULK),
            endpoint(0x02 + 2 * n, XFER_BULK),
        ]
        .concat()
    }

    fn cdc_function(control: u8, notif_ep: u8, in_ep: u8, out_ep: u8) -> Vec<u8> {
        [
            interface(control, 0, CLASS_CDC, SUBCLASS_ACM),
            cdc_functional(),
            endpoint(notif_ep, 3),
            interface(control + 1, 0, CLASS_CDC_DATA, 0),
            endpoint(in_ep, XFER_BULK),
            endpoint(out_ep, XFER_BULK),
        ]
        .concat()
    }

    #[test]
    fn ft4232h_has_four_ports() {
        let c = config(&[ftdi_port(0), ftdi_port(1), ftdi_port(2), ftdi_port(3)]);
        assert_eq!(serial_interfaces(&c, true), vec![0, 1, 2, 3]);
        // Not known to be a serial chip: vendor interfaces are left alone.
        assert_eq!(serial_interfaces(&c, false), Vec::<u8>::new());
    }

    #[test]
    fn debug_probe_uart_is_interface_1_and_cmsis_dap_is_not_a_port() {
        // Interface 0 is CMSIS-DAP v2: vendor class with bulk in and out.
        let c = config(&[
            [
                interface(0, 0, CLASS_VENDOR, 0),
                endpoint(0x01, XFER_BULK),
                endpoint(0x82, XFER_BULK),
            ]
            .concat(),
            cdc_function(1, 0x83, 0x85, 0x04),
        ]);
        assert_eq!(serial_interfaces(&c, false), vec![1]);
        // A forced driver makes the vendor interface a port too.
        assert_eq!(serial_interfaces(&c, true), vec![0, 1]);
    }

    #[test]
    fn ch340_single_port_with_interrupt_endpoint() {
        let c = config(&[[
            interface(0, 0, CLASS_VENDOR, 1),
            endpoint(0x82, XFER_BULK),
            endpoint(0x02, XFER_BULK),
            endpoint(0x81, 3),
        ]
        .concat()]);
        assert_eq!(serial_interfaces(&c, true), vec![0]);
    }

    #[test]
    fn rndis_and_ncm_are_not_ports_but_acm_beside_them_is() {
        // A LicheeRV Nano with Sipeed's USB networking (359f:2120): RNDIS on
        // interfaces 0 and 1, NCM on 2 and 3. Its RNDIS control interface
        // is class 02 subclass 02 like ACM, with protocol ff; taking it for
        // a port made every session fail with ESP_ERR_NOT_FOUND.
        let rndis = [
            interface_p(0, 0, CLASS_CDC, SUBCLASS_ACM, PROTOCOL_RNDIS),
            cdc_functional(),
            endpoint(0x81, 3),
            interface(1, 0, CLASS_CDC_DATA, 0),
            endpoint(0x82, XFER_BULK),
            endpoint(0x01, XFER_BULK),
        ]
        .concat();
        let ncm = [
            interface(2, 0, CLASS_CDC, 0x0d),
            cdc_functional(),
            endpoint(0x83, 3),
            interface_p(3, 0, CLASS_CDC_DATA, 0, 1),
            interface_p(3, 1, CLASS_CDC_DATA, 0, 1),
            endpoint(0x84, XFER_BULK),
            endpoint(0x02, XFER_BULK),
        ]
        .concat();
        let c = config(&[rndis.clone(), ncm.clone()]);
        assert_eq!(serial_interfaces(&c, false), Vec::<u8>::new());
        // With the image's serial console (usb.GS0) the ACM function is a port.
        let c = config(&[cdc_function(0, 0x85, 0x86, 0x03), rndis, ncm]);
        assert_eq!(serial_interfaces(&c, false), vec![0]);
    }

    #[test]
    fn two_cdc_functions_are_named_by_their_control_interfaces() {
        let c = config(&[
            cdc_function(0, 0x81, 0x82, 0x02),
            cdc_function(2, 0x83, 0x84, 0x04),
        ]);
        assert_eq!(serial_interfaces(&c, false), vec![0, 2]);
    }

    #[test]
    fn alternate_settings_do_not_duplicate_or_hide_an_interface() {
        // Interface 1 has an alternate setting 1 with the bulk endpoints and
        // a setting 0 without (as some CDC data interfaces do). Setting 0
        // is what we list; a vendor interface with no bulk endpoints in
        // setting 0 is not a port, and setting 1 is not listed twice.
        let c = config(&[
            ftdi_port(0),
            interface(1, 0, CLASS_VENDOR, 0xff),
            [
                interface(1, 1, CLASS_VENDOR, 0xff),
                endpoint(0x83, XFER_BULK),
                endpoint(0x04, XFER_BULK),
            ]
            .concat(),
        ]);
        assert_eq!(
            interfaces(&c)
                .iter()
                .map(|i| (i.number, i.bulk_in && i.bulk_out))
                .collect::<Vec<_>>(),
            vec![(0, true), (1, false)]
        );
        assert_eq!(serial_interfaces(&c, true), vec![0]);
    }

    #[test]
    fn truncated_or_garbage_descriptors_do_not_panic() {
        let c = config(&[ftdi_port(0), ftdi_port(1)]);
        for cut in 0..c.len() {
            let _ = serial_interfaces(&c[..cut], true);
        }
        assert_eq!(serial_interfaces(&[0, 0, 0], true), Vec::<u8>::new());
        assert_eq!(serial_interfaces(&[9, 4, 0], true), Vec::<u8>::new());
        assert_eq!(serial_interfaces(&[], true), Vec::<u8>::new());
    }
}
