//! Clean-room Virtual USB Host supporting standard USB 2.0 enumeration,
//! Casio Protocol 7.00 (CESG502), and USB Mass Storage (Bulk-Only Transport / SCSI).

use std::collections::VecDeque;
use std::fmt::Write as _;

use crate::Machine;
use crate::usb::UsbHostError;

/// Casio USB Vendor ID (`0x07CF`).
pub const CASIO_VID: u16 = 0x07CF;
/// Casio fx-9860G / fx-9860GII Protocol 7.00 (CESG502) Product ID (`0x6101`).
pub const CASIO_PID_P7: u16 = 0x6101;
/// Casio fx-CG / fx-9860GIII USB Mass Storage Product ID (`0x6102`).
pub const CASIO_PID_MSC: u16 = 0x6102;

// Protocol 7.00 packet type bytes.
const P7_TYPE_CMD: u8 = 0x01;
const P7_TYPE_DATA: u8 = 0x02;
const P7_TYPE_CHECK: u8 = 0x05;
const P7_TYPE_ACK: u8 = 0x06;
const P7_TYPE_NAK: u8 = 0x15;
const P7_TYPE_TERM: u8 = 0x18;

const P7_CHUNK_RAW_BYTES: usize = 256;

// USB Mass Storage Bulk-Only Transport signatures.
const MSC_CBW_SIGNATURE: u32 = 0x4342_5355; // "USBC" (LE)
const MSC_CSW_SIGNATURE: u32 = 0x5342_5355; // "USBS" (LE)

/// Step quantum used when polling the emulated SH7305 CPU during USB transfers.
const STEP_QUANTUM_CYCLES: u32 = 20_000;
/// Maximum CPU cycles to wait for a single control/enumeration stage.
const CTRL_TIMEOUT_CYCLES: u64 = 30_000_000;
/// Maximum CPU cycles to wait for a bulk transfer (covers Casio OS flash write / link startup).
const BULK_TIMEOUT_CYCLES: u64 = 120_000_000;

/// Metadata collected from a USB device during standard enumeration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbDeviceInfo {
    pub vid: u16,
    pub pid: u16,
    pub bcd_device: u16,
    pub device_class: u8,
    pub device_subclass: u8,
    pub device_protocol: u8,
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
    pub configuration_value: u8,
    pub interface_number: u8,
    pub interface_class: u8,
    pub interface_subclass: u8,
    pub interface_protocol: u8,
    pub bulk_in_ep: Option<u8>,
    pub bulk_in_max_packet: u16,
    pub bulk_out_ep: Option<u8>,
    pub bulk_out_max_packet: u16,
    pub interrupt_in_ep: Option<u8>,
    /// Detected transport mode: `"protocol7"`, `"mass_storage"`, or `"unknown"`.
    pub mode: String,
}

impl UsbDeviceInfo {
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(256);
        out.push('{');
        let _ = write!(
            out,
            "\"vid\":{},\"vidHex\":\"0x{:04X}\",\"pid\":{},\"pidHex\":\"0x{:04X}\",\"bcdDevice\":{},\"deviceClass\":{},\"deviceSubclass\":{},\"deviceProtocol\":{},\"manufacturer\":",
            self.vid,
            self.vid,
            self.pid,
            self.pid,
            self.bcd_device,
            self.device_class,
            self.device_subclass,
            self.device_protocol
        );
        push_json_str(&mut out, &self.manufacturer);
        out.push_str(",\"product\":");
        push_json_str(&mut out, &self.product);
        out.push_str(",\"serial\":");
        push_json_str(&mut out, &self.serial);
        let _ = write!(
            out,
            ",\"configurationValue\":{},\"interfaceNumber\":{},\"interfaceClass\":{},\"interfaceSubclass\":{},\"interfaceProtocol\":{},\"bulkInEp\":",
            self.configuration_value,
            self.interface_number,
            self.interface_class,
            self.interface_subclass,
            self.interface_protocol
        );
        match self.bulk_in_ep {
            Some(ep) => {
                let _ = write!(out, "{ep}");
            }
            None => out.push_str("null"),
        }
        let _ = write!(
            out,
            ",\"bulkInMaxPacket\":{},\"bulkOutEp\":",
            self.bulk_in_max_packet
        );
        match self.bulk_out_ep {
            Some(ep) => {
                let _ = write!(out, "{ep}");
            }
            None => out.push_str("null"),
        }
        let _ = write!(
            out,
            ",\"bulkOutMaxPacket\":{},\"interruptInEp\":",
            self.bulk_out_max_packet
        );
        match self.interrupt_in_ep {
            Some(ep) => {
                let _ = write!(out, "{ep}");
            }
            None => out.push_str("null"),
        }
        out.push_str(",\"mode\":");
        push_json_str(&mut out, &self.mode);
        out.push('}');
        out
    }
}

/// Parsed Casio Protocol 7.00 Device Information (`0x01` `"01"` -> `0x06` `"02"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct P7DeviceInfo {
    pub hwid: String,
    pub cpu: String,
    pub rom_capacity_kb: u32,
    pub ram_capacity_kb: u32,
    pub os_version: String,
    pub protocol_version: String,
    pub model: String,
    pub raw_strings: Vec<String>,
}

impl P7DeviceInfo {
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(256);
        out.push_str("{\"hwid\":");
        push_json_str(&mut out, &self.hwid);
        out.push_str(",\"cpu\":");
        push_json_str(&mut out, &self.cpu);
        let _ = write!(
            out,
            ",\"romCapacityKb\":{},\"ramCapacityKb\":{},\"osVersion\":",
            self.rom_capacity_kb, self.ram_capacity_kb
        );
        push_json_str(&mut out, &self.os_version);
        out.push_str(",\"protocolVersion\":");
        push_json_str(&mut out, &self.protocol_version);
        out.push_str(",\"model\":");
        push_json_str(&mut out, &self.model);
        out.push_str(",\"rawStrings\":[");
        for (i, s) in self.raw_strings.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_json_str(&mut out, s);
        }
        out.push_str("]}");
        out
    }
}

/// Parsed SCSI `INQUIRY` (`0x12`) response from a USB Mass Storage device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MscInquiry {
    pub peripheral_type: u8,
    pub removable: bool,
    pub vendor: String,
    pub product: String,
    pub revision: String,
}

impl MscInquiry {
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(160);
        let _ = write!(
            out,
            "{{\"peripheralType\":{},\"removable\":{},\"vendor\":",
            self.peripheral_type, self.removable
        );
        push_json_str(&mut out, &self.vendor);
        out.push_str(",\"product\":");
        push_json_str(&mut out, &self.product);
        out.push_str(",\"revision\":");
        push_json_str(&mut out, &self.revision);
        out.push('}');
        out
    }
}

/// Decoded Protocol 7.00 packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct P7Packet {
    pub pkt_type: u8,
    pub subtype: [u8; 2],
    pub extended: bool,
    pub raw_data: Vec<u8>,
}

/// Virtual USB Host driving the emulated SH7305 USB 2.0 Function Controller.
#[derive(Clone, Debug, Default)]
pub struct VirtualUsbHost {
    info: Option<UsbDeviceInfo>,
    p7_rx_buf: VecDeque<u8>,
    msc_tag: u32,
    msc_block_size: Option<u32>,
}

impl VirtualUsbHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the most recently enumerated device info, if any.
    pub fn device_info(&self) -> Option<&UsbDeviceInfo> {
        self.info.as_ref()
    }

    fn sync_usb_irq(m: &mut Machine) {
        if m.bus.usb.is_irq_pending() {
            m.bus.intc.raise(0xA20);
        } else {
            m.bus.intc.clear(0xA20);
        }
    }

    fn step_host(m: &mut Machine, cycles: u32) {
        m.bus.usb.host_advance_frame();
        m.step_cycles(cycles);
    }

    /// Attaches VBUS (if not already connected), waits for D+ pull-up, issues a USB Bus Reset,
    /// performs standard enumeration (`GET_DESCRIPTOR`, `SET_ADDRESS`, `SET_CONFIGURATION`),
    /// and executes the Casio CESG502 vendor handshake when Protocol 7.00 mode is detected.
    pub fn attach_and_enumerate(&mut self, m: &mut Machine) -> Result<UsbDeviceInfo, String> {
        self.p7_rx_buf.clear();
        self.msc_block_size = None;
        self.info = None;

        if !m.bus.usb.vbus_connected {
            m.set_usb_vbus(true);
        }

        // Wait up to ~1s of emulated time for firmware to enable USBE + DPRPU.
        let mut waited = 0u64;
        while !m.bus.usb.is_pulled_up() {
            if waited >= CTRL_TIMEOUT_CYCLES {
                return Err(
                    "USB device did not assert D+ pull-up (make sure calculator is in LINK -> RECV or USB mode)"
                        .to_string(),
                );
            }
            Self::step_host(m, STEP_QUANTUM_CYCLES);
            waited += STEP_QUANTUM_CYCLES as u64;
        }

        // Bus Reset -> Default state
        m.bus
            .usb
            .host_bus_reset()
            .map_err(|e| format!("USB bus reset failed: {e:?}"))?;
        Self::sync_usb_irq(m);
        for _ in 0..10 {
            Self::step_host(m, STEP_QUANTUM_CYCLES);
        }

        // 1. GET_DESCRIPTOR (Device, 18 bytes)
        let dev_desc = self.control_in(m, 0x80, 0x06, 0x0100, 0, 18)?;
        if dev_desc.len() < 18 || dev_desc[1] != 0x01 {
            return Err(format!(
                "Invalid USB device descriptor ({} bytes)",
                dev_desc.len()
            ));
        }
        let device_class = dev_desc[4];
        let device_subclass = dev_desc[5];
        let device_protocol = dev_desc[6];
        let vid = u16::from_le_bytes([dev_desc[8], dev_desc[9]]);
        let pid = u16::from_le_bytes([dev_desc[10], dev_desc[11]]);
        let bcd_device = u16::from_le_bytes([dev_desc[12], dev_desc[13]]);
        let i_manufacturer = dev_desc[14];
        let i_product = dev_desc[15];
        let i_serial = dev_desc[16];

        // 2. SET_ADDRESS (1)
        self.control_out(m, 0x00, 0x05, 1, 0, &[])?;

        // 3. GET_DESCRIPTOR (Configuration header 9B -> full config descriptor)
        let cfg_hdr = self.control_in(m, 0x80, 0x06, 0x0200, 0, 9)?;
        if cfg_hdr.len() < 9 || cfg_hdr[1] != 0x02 {
            return Err(format!(
                "Invalid USB configuration descriptor header ({} bytes)",
                cfg_hdr.len()
            ));
        }
        let total_len = u16::from_le_bytes([cfg_hdr[2], cfg_hdr[3]]).max(9);
        let cfg_full = self.control_in(m, 0x80, 0x06, 0x0200, 0, total_len)?;
        let parsed_cfg = parse_config_descriptor(&cfg_full);

        // 4. Optional String Descriptors (best-effort; ignore STALLs)
        let manufacturer = if i_manufacturer != 0 {
            self.read_string_descriptor(m, i_manufacturer)
                .unwrap_or_default()
        } else {
            String::new()
        };
        let product = if i_product != 0 {
            self.read_string_descriptor(m, i_product)
                .unwrap_or_default()
        } else {
            String::new()
        };
        let serial = if i_serial != 0 {
            self.read_string_descriptor(m, i_serial).unwrap_or_default()
        } else {
            String::new()
        };

        // 5. SET_CONFIGURATION
        let cfg_val = if parsed_cfg.configuration_value != 0 {
            parsed_cfg.configuration_value
        } else {
            1
        };
        self.control_out(m, 0x00, 0x09, cfg_val as u16, 0, &[])?;

        let mode = if parsed_cfg.interface_class == 0x08
            && parsed_cfg.interface_subclass == 0x06
            && parsed_cfg.interface_protocol == 0x50
        {
            "mass_storage".to_string()
        } else if (vid == CASIO_VID && pid == CASIO_PID_P7)
            || (parsed_cfg.interface_class == 0xFF
                && parsed_cfg.bulk_in_ep.is_some()
                && parsed_cfg.bulk_out_ep.is_some())
        {
            "protocol7".to_string()
        } else {
            "unknown".to_string()
        };

        // Casio CESG502 vendor interface handshake (0x41, bRequest=0x01)
        if mode == "protocol7" {
            let _ = self.control_out(
                m,
                0x41,
                0x01,
                0x0000,
                parsed_cfg.interface_number as u16,
                &[],
            );
        }

        let info = UsbDeviceInfo {
            vid,
            pid,
            bcd_device,
            device_class,
            device_subclass,
            device_protocol,
            manufacturer,
            product,
            serial,
            configuration_value: cfg_val,
            interface_number: parsed_cfg.interface_number,
            interface_class: parsed_cfg.interface_class,
            interface_subclass: parsed_cfg.interface_subclass,
            interface_protocol: parsed_cfg.interface_protocol,
            bulk_in_ep: parsed_cfg.bulk_in_ep,
            bulk_in_max_packet: parsed_cfg.bulk_in_max_packet,
            bulk_out_ep: parsed_cfg.bulk_out_ep,
            bulk_out_max_packet: parsed_cfg.bulk_out_max_packet,
            interrupt_in_ep: parsed_cfg.interrupt_in_ep,
            mode,
        };
        self.info = Some(info.clone());
        Ok(info)
    }

    fn read_string_descriptor(&mut self, m: &mut Machine, index: u8) -> Result<String, String> {
        let raw = self.control_in(m, 0x80, 0x06, 0x0300 | (index as u16), 0x0409, 64)?;
        if raw.len() < 2 || raw[1] != 0x03 {
            return Err("Invalid string descriptor".to_string());
        }
        let len = (raw[0] as usize).min(raw.len());
        let units: Vec<u16> = raw[2..len]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        Ok(String::from_utf16_lossy(&units)
            .trim_end_matches('\0')
            .to_string())
    }

    // -----------------------------------------------------------------------
    // Core USB control & bulk transfers
    // -----------------------------------------------------------------------

    /// Executes an EP0 Control Read (IN) transfer and returns the received data stage bytes.
    pub fn control_in(
        &mut self,
        m: &mut Machine,
        bm_request_type: u8,
        b_request: u8,
        w_value: u16,
        w_index: u16,
        w_length: u16,
    ) -> Result<Vec<u8>, String> {
        m.bus
            .usb
            .host_send_setup(bm_request_type, b_request, w_value, w_index, w_length)
            .map_err(|e| format!("Control IN setup error: {e:?}"))?;
        Self::sync_usb_irq(m);

        let maxp = m.bus.usb.dcp_max_packet_size();
        let mut out = Vec::with_capacity(w_length as usize);
        let mut elapsed = 0u64;

        while out.len() < w_length as usize {
            Self::step_host(m, STEP_QUANTUM_CYCLES);
            elapsed += STEP_QUANTUM_CYCLES as u64;

            match m.bus.usb.host_control_in_packet() {
                Ok(Some(pkt)) => {
                    Self::sync_usb_irq(m);
                    let pkt_len = pkt.len();
                    let take = pkt_len.min((w_length as usize).saturating_sub(out.len()));
                    out.extend_from_slice(&pkt[..take]);
                    if pkt_len < maxp {
                        break;
                    }
                }
                Ok(None) => {
                    if elapsed >= CTRL_TIMEOUT_CYCLES {
                        return Err(format!(
                            "USB control IN (req=0x{b_request:02X}, val=0x{w_value:04X}) timed out in data stage ({}/{w_length} bytes)",
                            out.len()
                        ));
                    }
                }
                Err(UsbHostError::Stall) => {
                    Self::sync_usb_irq(m);
                    return Err(format!(
                        "USB control IN (req=0x{b_request:02X}, val=0x{w_value:04X}) STALLed"
                    ));
                }
                Err(e) => return Err(format!("USB control IN error: {e:?}")),
            }
        }

        // Status stage (OUT ZLP)
        m.bus.usb.host_enter_control_status();
        Self::sync_usb_irq(m);
        let mut status_elapsed = 0u64;
        loop {
            match m.bus.usb.host_poll_control_status() {
                Ok(true) => {
                    Self::sync_usb_irq(m);
                    Self::step_host(m, STEP_QUANTUM_CYCLES);
                    return Ok(out);
                }
                Ok(false) => {
                    if status_elapsed >= CTRL_TIMEOUT_CYCLES {
                        return Err(format!(
                            "USB control IN (req=0x{b_request:02X}) timed out in status stage"
                        ));
                    }
                    Self::step_host(m, STEP_QUANTUM_CYCLES);
                    status_elapsed += STEP_QUANTUM_CYCLES as u64;
                }
                Err(UsbHostError::Stall) => {
                    Self::sync_usb_irq(m);
                    return Err(format!(
                        "USB control IN (req=0x{b_request:02X}) STALLed in status stage"
                    ));
                }
                Err(e) => return Err(format!("USB control IN status error: {e:?}")),
            }
        }
    }

    /// Executes an EP0 Control Write (OUT) or No-Data control transfer.
    pub fn control_out(
        &mut self,
        m: &mut Machine,
        bm_request_type: u8,
        b_request: u8,
        w_value: u16,
        w_index: u16,
        data: &[u8],
    ) -> Result<(), String> {
        let w_length = data.len() as u16;
        let auto_handled = m
            .bus
            .usb
            .host_send_setup(bm_request_type, b_request, w_value, w_index, w_length)
            .map_err(|e| format!("Control OUT setup error: {e:?}"))?;
        Self::sync_usb_irq(m);

        if auto_handled {
            for _ in 0..5 {
                Self::step_host(m, STEP_QUANTUM_CYCLES);
            }
            return Ok(());
        }

        // Optional OUT data stage
        if !data.is_empty() {
            let maxp = m.bus.usb.dcp_max_packet_size();
            let mut offset = 0usize;
            let mut elapsed = 0u64;
            while offset < data.len() {
                let end = (offset + maxp).min(data.len());
                match m.bus.usb.host_control_out_packet(&data[offset..end]) {
                    Ok(true) => {
                        Self::sync_usb_irq(m);
                        offset = end;
                        elapsed = 0;
                    }
                    Ok(false) => {
                        if elapsed >= CTRL_TIMEOUT_CYCLES {
                            return Err(format!(
                                "USB control OUT (req=0x{b_request:02X}) timed out sending data"
                            ));
                        }
                    }
                    Err(UsbHostError::Stall) => {
                        Self::sync_usb_irq(m);
                        return Err(format!("USB control OUT (req=0x{b_request:02X}) STALLed"));
                    }
                    Err(e) => return Err(format!("USB control OUT error: {e:?}")),
                }
                Self::step_host(m, STEP_QUANTUM_CYCLES);
                elapsed += STEP_QUANTUM_CYCLES as u64;
            }
            // Wait for firmware to drain the last OUT packet before entering status stage
            let mut drain_elapsed = 0u64;
            while m.bus.usb.host_control_out_pending() && drain_elapsed < CTRL_TIMEOUT_CYCLES {
                Self::step_host(m, STEP_QUANTUM_CYCLES);
                drain_elapsed += STEP_QUANTUM_CYCLES as u64;
            }
            m.bus.usb.host_enter_control_status();
            Self::sync_usb_irq(m);
        }

        // Status stage (IN ZLP)
        let mut status_elapsed = 0u64;
        loop {
            match m.bus.usb.host_poll_control_status() {
                Ok(true) => {
                    Self::sync_usb_irq(m);
                    for _ in 0..5 {
                        Self::step_host(m, STEP_QUANTUM_CYCLES);
                    }
                    return Ok(());
                }
                Ok(false) => {
                    if status_elapsed >= CTRL_TIMEOUT_CYCLES {
                        return Err(format!(
                            "USB control OUT (req=0x{b_request:02X}, val=0x{w_value:04X}) timed out in status stage"
                        ));
                    }
                    Self::step_host(m, STEP_QUANTUM_CYCLES);
                    status_elapsed += STEP_QUANTUM_CYCLES as u64;
                }
                Err(UsbHostError::Stall) => {
                    Self::sync_usb_irq(m);
                    return Err(format!(
                        "USB control OUT (req=0x{b_request:02X}, val=0x{w_value:04X}) STALLed"
                    ));
                }
                Err(e) => return Err(format!("USB control OUT status error: {e:?}")),
            }
        }
    }

    fn drain_interrupt_in(&self, m: &mut Machine) {
        if let Some(int_ep) = self.info.as_ref().and_then(|i| i.interrupt_in_ep)
            && let Ok(Some(_)) = m.bus.usb.host_bulk_in_packet(int_ep)
        {
            Self::sync_usb_irq(m);
        }
    }

    /// Sends `data` to a Bulk OUT endpoint, splitting into max-packet-size chunks.
    pub fn bulk_out(&mut self, m: &mut Machine, ep: u8, data: &[u8]) -> Result<(), String> {
        let maxp = m
            .bus
            .usb
            .endpoint_max_packet_size(ep, false)
            .unwrap_or_else(|| {
                self.info
                    .as_ref()
                    .map(|i| i.bulk_out_max_packet as usize)
                    .unwrap_or(64)
            })
            .max(1);

        let mut offset = 0usize;
        let mut elapsed = 0u64;
        let mut sent_empty = !data.is_empty();
        while offset < data.len() || !sent_empty {
            let end = (offset + maxp).min(data.len());
            let chunk = &data[offset..end];
            match m.bus.usb.host_bulk_out_packet(ep, chunk) {
                Ok(true) => {
                    Self::sync_usb_irq(m);
                    offset = end;
                    sent_empty = true;
                    elapsed = 0;
                    Self::step_host(m, STEP_QUANTUM_CYCLES);
                }
                Ok(false) => {
                    self.drain_interrupt_in(m);
                    if elapsed >= BULK_TIMEOUT_CYCLES {
                        return Err(format!(
                            "USB bulk OUT (EP{ep}) timed out after {offset}/{} bytes",
                            data.len()
                        ));
                    }
                    Self::step_host(m, STEP_QUANTUM_CYCLES);
                    elapsed += STEP_QUANTUM_CYCLES as u64;
                }
                Err(UsbHostError::Stall) => {
                    return Err(format!("USB bulk OUT (EP{ep}) STALLed"));
                }
                Err(e) => return Err(format!("USB bulk OUT (EP{ep}) error: {e:?}")),
            }
        }
        Ok(())
    }

    /// Receives a Bulk IN transfer up to `max_len` bytes (terminating early on a short non-empty packet).
    pub fn bulk_in(&mut self, m: &mut Machine, ep: u8, max_len: usize) -> Result<Vec<u8>, String> {
        let maxp = m
            .bus
            .usb
            .endpoint_max_packet_size(ep, true)
            .unwrap_or_else(|| {
                self.info
                    .as_ref()
                    .map(|i| i.bulk_in_max_packet as usize)
                    .unwrap_or(64)
            })
            .max(1);

        let mut out = Vec::with_capacity(max_len.min(4096));
        let mut elapsed = 0u64;
        while out.len() < max_len {
            self.drain_interrupt_in(m);
            match m.bus.usb.host_bulk_in_packet(ep) {
                Ok(Some(pkt)) => {
                    Self::sync_usb_irq(m);
                    elapsed = 0;
                    let pkt_len = pkt.len();
                    if pkt_len == 0 && out.is_empty() {
                        // Ignore leading ZLP notification packet (e.g. Casio CESG502 wakeup)
                        Self::step_host(m, STEP_QUANTUM_CYCLES);
                        continue;
                    }
                    out.extend_from_slice(&pkt);
                    if pkt_len < maxp {
                        break;
                    }
                }
                Ok(None) => {
                    if elapsed >= BULK_TIMEOUT_CYCLES {
                        return Err(format!(
                            "USB bulk IN (EP{ep}) timed out after {}/{max_len} bytes",
                            out.len()
                        ));
                    }
                    Self::step_host(m, STEP_QUANTUM_CYCLES);
                    elapsed += STEP_QUANTUM_CYCLES as u64;
                }
                Err(UsbHostError::Stall) => {
                    return Err(format!("USB bulk IN (EP{ep}) STALLed"));
                }
                Err(e) => return Err(format!("USB bulk IN (EP{ep}) error: {e:?}")),
            }
        }
        Ok(out)
    }

    fn bulk_endpoints(&self) -> Result<(u8, u8), String> {
        let info = self
            .info
            .as_ref()
            .ok_or_else(|| "USB device not enumerated yet".to_string())?;
        let ep_in = info
            .bulk_in_ep
            .ok_or_else(|| "USB device has no Bulk IN endpoint".to_string())?;
        let ep_out = info
            .bulk_out_ep
            .ok_or_else(|| "USB device has no Bulk OUT endpoint".to_string())?;
        Ok((ep_in, ep_out))
    }

    // -----------------------------------------------------------------------
    // Casio Protocol 7.00 Client
    // -----------------------------------------------------------------------

    fn p7_read_exact(&mut self, m: &mut Machine, len: usize) -> Result<Vec<u8>, String> {
        let (ep_in, _) = self.bulk_endpoints()?;
        let mut out = Vec::with_capacity(len);
        let mut elapsed = 0u64;
        while out.len() < len {
            if let Some(b) = self.p7_rx_buf.pop_front() {
                out.push(b);
                continue;
            }
            self.drain_interrupt_in(m);
            match m.bus.usb.host_bulk_in_packet(ep_in) {
                Ok(Some(pkt)) => {
                    Self::sync_usb_irq(m);
                    elapsed = 0;
                    if !pkt.is_empty() {
                        self.p7_rx_buf.extend(pkt);
                    }
                }
                Ok(None) => {
                    if elapsed >= BULK_TIMEOUT_CYCLES {
                        return Err(format!(
                            "Protocol 7.00 read timed out after {}/{len} bytes",
                            out.len()
                        ));
                    }
                    Self::step_host(m, STEP_QUANTUM_CYCLES);
                    elapsed += STEP_QUANTUM_CYCLES as u64;
                }
                Err(e) => return Err(format!("Protocol 7.00 bulk IN error: {e:?}")),
            }
        }
        Ok(out)
    }

    fn p7_write(&mut self, m: &mut Machine, packet: &[u8]) -> Result<(), String> {
        let (_, ep_out) = self.bulk_endpoints()?;
        self.bulk_out(m, ep_out, packet)
    }

    fn p7_read_packet(&mut self, m: &mut Machine) -> Result<P7Packet, String> {
        let mut pkt_type = 0u8;
        for _ in 0..64 {
            let b = self.p7_read_exact(m, 1)?[0];
            if matches!(
                b,
                P7_TYPE_CMD
                    | P7_TYPE_DATA
                    | P7_TYPE_CHECK
                    | P7_TYPE_ACK
                    | P7_TYPE_NAK
                    | P7_TYPE_TERM
            ) {
                pkt_type = b;
                break;
            }
        }
        if pkt_type == 0 {
            return Err("No valid Protocol 7.00 packet start byte received".to_string());
        }

        let hdr = self.p7_read_exact(m, 3)?;
        let subtype = [hdr[0].to_ascii_uppercase(), hdr[1].to_ascii_uppercase()];
        let ex = hdr[2];
        if ex != b'0' && ex != b'1' {
            return Err(format!("Invalid Protocol 7.00 EX flag: 0x{ex:02X}"));
        }
        let extended = ex == b'1';

        let mut check_buf = Vec::with_capacity(16);
        check_buf.extend_from_slice(&hdr);

        let wire_data = if extended {
            let ds_bytes = self.p7_read_exact(m, 4)?;
            check_buf.extend_from_slice(&ds_bytes);
            let ds_str = std::str::from_utf8(&ds_bytes)
                .map_err(|_| "Non-ASCII Protocol 7.00 data size".to_string())?;
            let data_len = usize::from_str_radix(ds_str, 16)
                .map_err(|_| format!("Invalid Protocol 7.00 data size '{ds_str}'"))?;
            if data_len > 0x4000 {
                return Err(format!("Protocol 7.00 data size too large: {data_len}"));
            }
            let data = self.p7_read_exact(m, data_len)?;
            check_buf.extend_from_slice(&data);
            data
        } else {
            Vec::new()
        };

        let cs_bytes = self.p7_read_exact(m, 2)?;
        let cs_str = std::str::from_utf8(&cs_bytes)
            .map_err(|_| "Non-ASCII Protocol 7.00 checksum".to_string())?;
        let got_cs = u8::from_str_radix(cs_str, 16)
            .map_err(|_| format!("Invalid Protocol 7.00 checksum '{cs_str}'"))?;
        let expected_cs = p7_checksum(&check_buf);
        if got_cs != expected_cs {
            return Err(format!(
                "Protocol 7.00 checksum mismatch (got {got_cs:02X}, expected {expected_cs:02X})"
            ));
        }

        let raw_data = if extended {
            p7_unescape(&wire_data)?
        } else {
            Vec::new()
        };

        Ok(P7Packet {
            pkt_type,
            subtype,
            extended,
            raw_data,
        })
    }

    /// Sends a Protocol 7.00 link check (`0x05` `"00"`) and verifies the calculator replies ACK (`0x06`).
    pub fn p7_check(&mut self, m: &mut Machine) -> Result<(), String> {
        let pkt = p7_build_packet(P7_TYPE_CHECK, *b"00", None, false);
        self.p7_write(m, &pkt)?;
        let resp = self.p7_read_packet(m)?;
        if resp.pkt_type != P7_TYPE_ACK {
            return Err(format!(
                "Protocol 7.00 check rejected (type=0x{:02X}, subtype={}{})",
                resp.pkt_type, resp.subtype[0] as char, resp.subtype[1] as char
            ));
        }
        Ok(())
    }

    /// Queries Casio OS device metadata via Protocol 7.00 Command `0x01` (`GetDeviceInfo`).
    pub fn p7_get_device_info(&mut self, m: &mut Machine) -> Result<P7DeviceInfo, String> {
        let pkt = p7_build_packet(P7_TYPE_CMD, *b"01", None, false);
        self.p7_write(m, &pkt)?;
        let resp = self.p7_read_packet(m)?;
        if resp.pkt_type != P7_TYPE_ACK {
            return Err(format!(
                "Protocol 7.00 GetDeviceInfo rejected (type=0x{:02X}, subtype={}{})",
                resp.pkt_type, resp.subtype[0] as char, resp.subtype[1] as char
            ));
        }
        Ok(parse_p7_device_info(&resp.raw_data))
    }

    /// Transfers a file into emulated Casio OS over USB Protocol 7.00.
    ///
    /// - `storage`: `"fls0"` (Storage Memory, Command `0x45`), `"crd0"` (SD Card, Command `0x45`),
    ///   or `"main"` (Main Memory, Command `0x25`).
    /// - `filename`: file name (e.g. `"TEST.TXT"` or `"FOLDER/TEST.TXT"` for `fls0`, or
    ///   `"system/PROG"` / `"PROG"` for `main`).
    /// - `data`: raw file contents.
    pub fn p7_send_file(
        &mut self,
        m: &mut Machine,
        storage: &str,
        filename: &str,
        data: &[u8],
    ) -> Result<(), String> {
        let storage_clean = storage.trim();
        let is_main = storage_clean.eq_ignore_ascii_case("main");
        let cmd_subtype: [u8; 2] = if is_main { *b"25" } else { *b"45" };

        let (dir1, item_name) = split_p7_path(filename, is_main);
        if item_name.is_empty() {
            return Err("Filename must not be empty".to_string());
        }

        // Command 0x45 / 0x25 extended payload:
        // OW(2)="02" (force overwrite) | DT(2)="00" | FS(8) |
        // SD1(2) | SD2(2) | SD3(2)="00" | SD4(2)="00" | SD5(2) | SD6(2)="00" |
        // D1(dir1) | D2(item_name) | D5(storage_device)
        let payload_str = format!(
            "0200{:08X}{:02X}{:02X}0000{:02X}00{}{}{}",
            data.len(),
            dir1.len(),
            item_name.len(),
            storage_clean.len(),
            dir1,
            item_name,
            storage_clean
        );

        let cmd_pkt = p7_build_packet(
            P7_TYPE_CMD,
            cmd_subtype,
            Some(payload_str.as_bytes()),
            false,
        );
        self.p7_write(m, &cmd_pkt)?;

        // Wait for ACK (or Check Overwrite 0x05 "01" -> reply ACK 0x06 "00")
        let mut resp = self.p7_read_packet(m)?;
        if resp.pkt_type == P7_TYPE_CHECK && resp.subtype == *b"01" {
            let overwrite_ack = p7_build_packet(P7_TYPE_ACK, *b"00", None, false);
            self.p7_write(m, &overwrite_ack)?;
            resp = self.p7_read_packet(m)?;
        }
        if resp.pkt_type != P7_TYPE_ACK {
            return Err(format!(
                "Protocol 7.00 send command {}{} rejected (type=0x{:02X}, subtype={}{})",
                cmd_subtype[0] as char,
                cmd_subtype[1] as char,
                resp.pkt_type,
                resp.subtype[0] as char,
                resp.subtype[1] as char
            ));
        }

        // Send Data packets (0x02, subtype "45" / "25") in 256-byte raw chunks.
        // Note: empty files still transmit 1 data packet with 0 bytes of payload.
        let total_packets = data.len().div_ceil(P7_CHUNK_RAW_BYTES).max(1);
        for cp in 1..=total_packets {
            let start = (cp - 1) * P7_CHUNK_RAW_BYTES;
            let end = (start + P7_CHUNK_RAW_BYTES).min(data.len());
            let chunk = if start < data.len() {
                &data[start..end]
            } else {
                &[]
            };
            let data_pkt =
                p7_build_data_packet(cmd_subtype, total_packets as u16, cp as u16, chunk);
            self.p7_write(m, &data_pkt)?;

            let ack = self.p7_read_packet(m)?;
            if ack.pkt_type != P7_TYPE_ACK {
                return Err(format!(
                    "Protocol 7.00 data packet {cp}/{total_packets} rejected (type=0x{:02X}, subtype={}{})",
                    ack.pkt_type, ack.subtype[0] as char, ack.subtype[1] as char
                ));
            }
        }
        Ok(())
    }

    /// Terminates the Protocol 7.00 session (`0x18` `"00"`).
    /// Succeeds when the calculator replies ACK (`0x06`) or cleanly detaches USB upon receiving `0x18`.
    pub fn p7_terminate(&mut self, m: &mut Machine) -> Result<(), String> {
        let pkt = p7_build_packet(P7_TYPE_TERM, *b"00", None, false);
        self.p7_write(m, &pkt)?;
        match self.p7_read_packet(m) {
            Ok(resp) if resp.pkt_type == P7_TYPE_ACK => Ok(()),
            Ok(resp) => Err(format!(
                "Protocol 7.00 terminate rejected (type=0x{:02X}, subtype={}{})",
                resp.pkt_type, resp.subtype[0] as char, resp.subtype[1] as char
            )),
            Err(e) if e.contains("Detached") => Ok(()),
            Err(e) => Err(e),
        }
    }

    // -----------------------------------------------------------------------
    // USB Mass Storage (Bulk-Only Transport / SCSI) Client
    // -----------------------------------------------------------------------

    fn msc_clear_halt(&mut self, m: &mut Machine, ep_addr: u8) {
        let _ = self.control_out(m, 0x02, 0x01, 0x0000, ep_addr as u16, &[]);
    }

    /// Executes one USB Mass Storage Bulk-Only Transport transaction (CBW -> Data -> CSW).
    fn msc_bot_command(
        &mut self,
        m: &mut Machine,
        cdb: &[u8],
        data_in: bool,
        transfer_len: u32,
        out_data: Option<&[u8]>,
    ) -> Result<(Vec<u8>, u8), String> {
        let (ep_in, ep_out) = self.bulk_endpoints()?;
        self.msc_tag = self.msc_tag.wrapping_add(1).max(1);
        let tag = self.msc_tag;

        let mut cbw = [0u8; 31];
        cbw[0..4].copy_from_slice(&MSC_CBW_SIGNATURE.to_le_bytes());
        cbw[4..8].copy_from_slice(&tag.to_le_bytes());
        cbw[8..12].copy_from_slice(&transfer_len.to_le_bytes());
        cbw[12] = if data_in { 0x80 } else { 0x00 };
        cbw[13] = 0; // LUN 0
        cbw[14] = (cdb.len().min(16)) as u8;
        cbw[15..15 + cdb.len().min(16)].copy_from_slice(&cdb[..cdb.len().min(16)]);

        self.bulk_out(m, ep_out, &cbw)?;

        let mut rx_data = Vec::new();
        if transfer_len > 0 {
            if data_in {
                match self.bulk_in(m, ep_in, transfer_len as usize) {
                    Ok(d) => rx_data = d,
                    Err(e) if e.contains("STALL") => {
                        self.msc_clear_halt(m, 0x80 | ep_in);
                    }
                    Err(e) => return Err(e),
                }
            } else if let Some(payload) = out_data {
                match self.bulk_out(m, ep_out, payload) {
                    Ok(()) => {}
                    Err(e) if e.contains("STALL") => {
                        self.msc_clear_halt(m, ep_out);
                    }
                    Err(e) => return Err(e),
                }
            }
        }

        // Read 13-byte CSW (retry once after CLEAR_FEATURE(ENDPOINT_HALT) on STALL)
        let csw = match self.bulk_in(m, ep_in, 13) {
            Ok(c) => c,
            Err(e) if e.contains("STALL") => {
                self.msc_clear_halt(m, 0x80 | ep_in);
                self.bulk_in(m, ep_in, 13)?
            }
            Err(e) => return Err(e),
        };
        if csw.len() < 13 {
            return Err(format!("Short USB MSC CSW ({} bytes)", csw.len()));
        }
        let sig = u32::from_le_bytes([csw[0], csw[1], csw[2], csw[3]]);
        let csw_tag = u32::from_le_bytes([csw[4], csw[5], csw[6], csw[7]]);
        let status = csw[12];
        if sig != MSC_CSW_SIGNATURE {
            return Err(format!("Invalid USB MSC CSW signature: 0x{sig:08X}"));
        }
        if csw_tag != tag {
            return Err(format!(
                "USB MSC CSW tag mismatch (got 0x{csw_tag:08X}, expected 0x{tag:08X})"
            ));
        }
        Ok((rx_data, status))
    }

    /// Sends SCSI `TEST UNIT READY` (`0x00`). Returns `Ok(true)` if ready, `Ok(false)` on Check Condition.
    pub fn msc_test_unit_ready(&mut self, m: &mut Machine) -> Result<bool, String> {
        let cdb = [0x00u8, 0, 0, 0, 0, 0];
        let (_, status) = self.msc_bot_command(m, &cdb, true, 0, None)?;
        Ok(status == 0)
    }

    /// Sends SCSI `REQUEST SENSE` (`0x03`, 18 bytes).
    pub fn msc_request_sense(&mut self, m: &mut Machine) -> Result<Vec<u8>, String> {
        let cdb = [0x03u8, 0, 0, 0, 18, 0];
        let (data, status) = self.msc_bot_command(m, &cdb, true, 18, None)?;
        if status != 0 {
            return Err(format!("SCSI REQUEST SENSE failed with status {status}"));
        }
        Ok(data)
    }

    /// Sends SCSI `INQUIRY` (`0x12`) and parses vendor, product, revision, and removable flag.
    pub fn msc_inquiry(&mut self, m: &mut Machine) -> Result<MscInquiry, String> {
        let cdb = [0x12u8, 0, 0, 0, 36, 0];
        let (data, status) = self.msc_bot_command(m, &cdb, true, 36, None)?;
        if status != 0 {
            return Err(format!("SCSI INQUIRY failed with status {status}"));
        }
        if data.len() < 36 {
            return Err(format!(
                "Short SCSI INQUIRY response ({} bytes)",
                data.len()
            ));
        }
        Ok(MscInquiry {
            peripheral_type: data[0] & 0x1F,
            removable: (data[1] & 0x80) != 0,
            vendor: ascii_trimmed(&data[8..16]),
            product: ascii_trimmed(&data[16..32]),
            revision: ascii_trimmed(&data[32..36]),
        })
    }

    /// Sends SCSI `READ CAPACITY (10)` (`0x25`) and returns `(block_count, block_size)`.
    pub fn msc_read_capacity(&mut self, m: &mut Machine) -> Result<(u32, u32), String> {
        let cdb = [0x25u8, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let (data, status) = self.msc_bot_command(m, &cdb, true, 8, None)?;
        if status != 0 {
            return Err(format!(
                "SCSI READ CAPACITY(10) failed with status {status}"
            ));
        }
        if data.len() < 8 {
            return Err(format!(
                "Short SCSI READ CAPACITY(10) response ({} bytes)",
                data.len()
            ));
        }
        let last_lba = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
        let block_size = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
        self.msc_block_size = Some(block_size);
        Ok((last_lba.saturating_add(1), block_size))
    }

    /// Reads `count` sectors starting at `lba` using SCSI `READ(10)` (`0x28`).
    pub fn msc_read_sectors(
        &mut self,
        m: &mut Machine,
        lba: u32,
        count: u16,
    ) -> Result<Vec<u8>, String> {
        let block_size = match self.msc_block_size {
            Some(bs) if bs > 0 => bs,
            _ => self.msc_read_capacity(m)?.1.max(512),
        };
        let byte_len = (count as u32)
            .checked_mul(block_size)
            .ok_or_else(|| "Sector read length overflow".to_string())?;
        let mut cdb = [0u8; 10];
        cdb[0] = 0x28; // READ(10)
        cdb[2..6].copy_from_slice(&lba.to_be_bytes());
        cdb[7..9].copy_from_slice(&count.to_be_bytes());

        let (data, status) = self.msc_bot_command(m, &cdb, true, byte_len, None)?;
        if status != 0 {
            return Err(format!(
                "SCSI READ(10) LBA={lba} count={count} failed (status {status})"
            ));
        }
        Ok(data)
    }

    /// Writes sectors starting at `lba` using SCSI `WRITE(10)` (`0x2A`).
    /// `data.len()` must be a non-zero multiple of the device block size (typically 512 bytes).
    pub fn msc_write_sectors(
        &mut self,
        m: &mut Machine,
        lba: u32,
        data: &[u8],
    ) -> Result<(), String> {
        let block_size = match self.msc_block_size {
            Some(bs) if bs > 0 => bs,
            _ => self.msc_read_capacity(m)?.1.max(512),
        } as usize;
        if data.is_empty() || !data.len().is_multiple_of(block_size) {
            return Err(format!(
                "SCSI WRITE(10) data length ({}) must be a non-zero multiple of block size ({block_size})",
                data.len()
            ));
        }
        let count = (data.len() / block_size) as u16;
        let mut cdb = [0u8; 10];
        cdb[0] = 0x2A; // WRITE(10)
        cdb[2..6].copy_from_slice(&lba.to_be_bytes());
        cdb[7..9].copy_from_slice(&count.to_be_bytes());

        let (_, status) = self.msc_bot_command(m, &cdb, false, data.len() as u32, Some(data))?;
        if status != 0 {
            return Err(format!(
                "SCSI WRITE(10) LBA={lba} count={count} failed (status {status})"
            ));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// High-level one-shot convenience APIs (ready for Machine / WASM wiring)
// ---------------------------------------------------------------------------

/// Enumerates the emulated USB device and returns its `UsbDeviceInfo` as JSON.
pub fn usb_enumerate_json(m: &mut Machine) -> Result<String, String> {
    let mut host = VirtualUsbHost::new();
    let info = host.attach_and_enumerate(m)?;
    Ok(info.to_json())
}

/// Enumerates a Protocol 7.00 device, checks the link, queries device info, terminates cleanly,
/// and returns `{ "device": ..., "p7": ... }` JSON.
pub fn usb_p7_device_info_json(m: &mut Machine) -> Result<String, String> {
    let mut host = VirtualUsbHost::new();
    let dev = host.attach_and_enumerate(m)?;
    host.p7_check(m)?;
    let p7 = host.p7_get_device_info(m)?;
    let _ = host.p7_terminate(m);
    Ok(format!(
        "{{\"device\":{},\"p7\":{}}}",
        dev.to_json(),
        p7.to_json()
    ))
}

/// Enumerates a Protocol 7.00 device, checks the link, sends a file into `storage` (`"fls0"` / `"main"`),
/// terminates the session cleanly, and returns a JSON summary.
pub fn usb_p7_send_file(
    m: &mut Machine,
    storage: &str,
    filename: &str,
    data: &[u8],
) -> Result<String, String> {
    let mut host = VirtualUsbHost::new();
    host.attach_and_enumerate(m)?;
    host.p7_check(m)?;
    host.p7_send_file(m, storage, filename, data)?;
    host.p7_terminate(m)?;
    let mut out = String::with_capacity(128);
    out.push_str("{\"ok\":true,\"storage\":");
    push_json_str(&mut out, storage);
    out.push_str(",\"filename\":");
    push_json_str(&mut out, filename);
    let _ = write!(out, ",\"bytes\":{}}}", data.len());
    Ok(out)
}

/// Enumerates a USB Mass Storage device, queries `INQUIRY` + `READ CAPACITY(10)`,
/// and returns `{ "device": ..., "inquiry": ..., "blockCount": ..., "blockSize": ... }` JSON.
pub fn usb_msc_info_json(m: &mut Machine) -> Result<String, String> {
    let mut host = VirtualUsbHost::new();
    let dev = host.attach_and_enumerate(m)?;
    let inq = host.msc_inquiry(m)?;
    let (block_count, block_size) = host.msc_read_capacity(m)?;
    Ok(format!(
        "{{\"device\":{},\"inquiry\":{},\"blockCount\":{},\"blockSize\":{}}}",
        dev.to_json(),
        inq.to_json(),
        block_count,
        block_size
    ))
}

/// Enumerates a USB Mass Storage device and reads `count` sectors starting at `lba`.
pub fn usb_msc_read_sectors(m: &mut Machine, lba: u32, count: u16) -> Result<Vec<u8>, String> {
    let mut host = VirtualUsbHost::new();
    host.attach_and_enumerate(m)?;
    host.msc_read_sectors(m, lba, count)
}

/// Enumerates a USB Mass Storage device and writes sectors starting at `lba`.
pub fn usb_msc_write_sectors(m: &mut Machine, lba: u32, data: &[u8]) -> Result<(), String> {
    let mut host = VirtualUsbHost::new();
    host.attach_and_enumerate(m)?;
    host.msc_write_sectors(m, lba, data)
}

// ---------------------------------------------------------------------------
// Pure Protocol 7.00 & USB descriptor helpers
// ---------------------------------------------------------------------------

/// Applies Casio Protocol 7.00 `0x5C` escaping (`0x00..=0x1F` -> `0x5C, b+0x20`; `0x5C` -> `0x5C, 0x5C`).
pub fn p7_escape(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 8);
    for &b in raw {
        if b <= 0x1F {
            out.push(0x5C);
            out.push(b + 0x20);
        } else if b == 0x5C {
            out.push(0x5C);
            out.push(0x5C);
        } else {
            out.push(b);
        }
    }
    out
}

/// Reverses Casio Protocol 7.00 `0x5C` escaping.
pub fn p7_unescape(escaped: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(escaped.len());
    let mut i = 0;
    while i < escaped.len() {
        let b = escaped[i];
        if b == 0x5C {
            i += 1;
            if i >= escaped.len() {
                return Err("Truncated 0x5C escape in Protocol 7.00 packet".to_string());
            }
            let next = escaped[i];
            out.push(if next == 0x5C {
                0x5C
            } else {
                next.wrapping_sub(0x20)
            });
        } else {
            out.push(b);
        }
        i += 1;
    }
    Ok(out)
}

/// Computes Casio Protocol 7.00 8-bit two's-complement checksum over `bytes`.
pub fn p7_checksum(bytes: &[u8]) -> u8 {
    let sum: u8 = bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    sum.wrapping_neg()
}

/// Builds a framed Protocol 7.00 packet with optional payload.
pub fn p7_build_packet(
    pkt_type: u8,
    subtype: [u8; 2],
    payload: Option<&[u8]>,
    already_escaped: bool,
) -> Vec<u8> {
    let wire_data = payload.filter(|p| !p.is_empty()).map(|p| {
        if already_escaped {
            p.to_vec()
        } else {
            p7_escape(p)
        }
    });
    let mut pkt = Vec::with_capacity(12 + wire_data.as_ref().map_or(0, Vec::len));
    pkt.push(pkt_type);
    pkt.push(subtype[0].to_ascii_uppercase());
    pkt.push(subtype[1].to_ascii_uppercase());
    if let Some(wd) = wire_data {
        pkt.push(b'1');
        let ds = format!("{:04X}", wd.len());
        pkt.extend_from_slice(ds.as_bytes());
        pkt.extend_from_slice(&wd);
    } else {
        pkt.push(b'0');
    }
    let cs = p7_checksum(&pkt[1..]);
    let cs_hex = format!("{cs:02X}");
    pkt.extend_from_slice(cs_hex.as_bytes());
    pkt
}

/// Builds a Protocol 7.00 Data (`0x02`) packet for 1-based packet `cp` of `tp`.
pub fn p7_build_data_packet(subtype: [u8; 2], tp: u16, cp: u16, raw_chunk: &[u8]) -> Vec<u8> {
    let mut wire = Vec::with_capacity(8 + raw_chunk.len() + 16);
    let hdr = format!("{tp:04X}{cp:04X}");
    wire.extend_from_slice(hdr.as_bytes());
    wire.extend_from_slice(&p7_escape(raw_chunk));
    p7_build_packet(P7_TYPE_DATA, subtype, Some(&wire), true)
}

fn split_p7_path(filename: &str, is_main: bool) -> (String, String) {
    let trimmed = filename.trim().trim_matches(['/', '\\']);
    if let Some((dir, file)) = trimmed.rsplit_once(['/', '\\']) {
        (dir.to_string(), file.to_string())
    } else if is_main {
        ("system".to_string(), trimmed.to_string())
    } else {
        (String::new(), trimmed.to_string())
    }
}

/// Parses a Casio Protocol 7.00 Device Information payload (`0x06` `"02"`).
pub fn parse_p7_device_info(raw: &[u8]) -> P7DeviceInfo {
    let mut raw_strings = Vec::new();
    let mut cur = String::new();
    for &b in raw {
        if (0x20..=0x7E).contains(&b) {
            cur.push(b as char);
        } else {
            let t = cur.trim();
            if t.len() >= 3 {
                raw_strings.push(t.to_string());
            }
            cur.clear();
        }
    }
    let t = cur.trim();
    if t.len() >= 3 {
        raw_strings.push(t.to_string());
    }

    let ascii_slice = |start: usize, end: usize| -> String {
        if raw.len() < end {
            return String::new();
        }
        raw[start..end]
            .iter()
            .filter(|&&b| (0x20..=0x7E).contains(&b))
            .map(|&b| b as char)
            .collect::<String>()
            .trim()
            .to_string()
    };

    // Standard Protocol 7.00 Device Info fixed offsets (164-byte payload):
    // 0..8: Hardware ID, 8..24: CPU ID, 24..32: ROM version/reserved,
    // 32..40: ROM capacity (KB), 40..48: RAM capacity (KB),
    // 88..98: OS version ("XX.YY.ZZZZ"), 118..122: Protocol version ("7.00")
    let hwid = ascii_slice(0, 8);
    let cpu = ascii_slice(8, 24);
    let rom_capacity_kb = ascii_slice(32, 40).parse::<u32>().unwrap_or(0);
    let ram_capacity_kb = ascii_slice(40, 48).parse::<u32>().unwrap_or(0);

    let os_version = raw_strings
        .iter()
        .rev()
        .find(|s| is_casio_version(s))
        .cloned()
        .unwrap_or_else(|| ascii_slice(88, 98));

    let protocol_version = if raw.len() >= 122 {
        let p = ascii_slice(118, 122);
        if p.contains('.') {
            p
        } else {
            "7.00".to_string()
        }
    } else {
        "7.00".to_string()
    };

    let model = if !hwid.is_empty() {
        format!("fx-9860GII ({hwid})")
    } else {
        "fx-9860GII".to_string()
    };

    P7DeviceInfo {
        hwid,
        cpu,
        rom_capacity_kb,
        ram_capacity_kb,
        os_version,
        protocol_version,
        model,
        raw_strings,
    }
}

fn is_casio_version(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[2] == b'.'
        && b[3].is_ascii_digit()
        && b[4].is_ascii_digit()
        && b[5] == b'.'
        && b[6..10].iter().all(u8::is_ascii_digit)
}

struct ParsedConfig {
    configuration_value: u8,
    interface_number: u8,
    interface_class: u8,
    interface_subclass: u8,
    interface_protocol: u8,
    bulk_in_ep: Option<u8>,
    bulk_in_max_packet: u16,
    bulk_out_ep: Option<u8>,
    bulk_out_max_packet: u16,
    interrupt_in_ep: Option<u8>,
}

fn parse_config_descriptor(buf: &[u8]) -> ParsedConfig {
    let mut res = ParsedConfig {
        configuration_value: if buf.len() >= 6 { buf[5] } else { 1 },
        interface_number: 0,
        interface_class: 0,
        interface_subclass: 0,
        interface_protocol: 0,
        bulk_in_ep: None,
        bulk_in_max_packet: 64,
        bulk_out_ep: None,
        bulk_out_max_packet: 64,
        interrupt_in_ep: None,
    };
    let mut pos = 0usize;
    let mut saw_iface = false;
    while pos + 2 <= buf.len() {
        let len = buf[pos] as usize;
        let dtype = buf[pos + 1];
        if len < 2 || pos + len > buf.len() {
            break;
        }
        match dtype {
            0x02 if len >= 6 => {
                res.configuration_value = buf[pos + 5];
            }
            0x04 if len >= 9 && !saw_iface => {
                saw_iface = true;
                res.interface_number = buf[pos + 2];
                res.interface_class = buf[pos + 5];
                res.interface_subclass = buf[pos + 6];
                res.interface_protocol = buf[pos + 7];
            }
            0x05 if len >= 7 => {
                let ep_addr = buf[pos + 2];
                let ep_num = ep_addr & 0x0F;
                let dir_in = (ep_addr & 0x80) != 0;
                let xfer_type = buf[pos + 3] & 0x03;
                let maxp = u16::from_le_bytes([buf[pos + 4], buf[pos + 5]]);
                match (xfer_type, dir_in) {
                    (2, true) if res.bulk_in_ep.is_none() => {
                        res.bulk_in_ep = Some(ep_num);
                        res.bulk_in_max_packet = maxp;
                    }
                    (2, false) if res.bulk_out_ep.is_none() => {
                        res.bulk_out_ep = Some(ep_num);
                        res.bulk_out_max_packet = maxp;
                    }
                    (3, true) if res.interrupt_in_ep.is_none() => {
                        res.interrupt_in_ep = Some(ep_num);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        pos += len;
    }
    res
}

fn ascii_trimmed(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&b| {
            if (0x20..=0x7E).contains(&b) {
                b as char
            } else {
                ' '
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::asm::Asm;

    const KEY_F2: (u8, u8) = (9, 5);
    const KEY_E: (u8, u8) = (6, 2); // LINK on fx-9860GII Main Menu

    fn load_real_rom() -> Option<Vec<u8>> {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../roms/fx9860gii.rom");
        std::fs::read(p).ok()
    }

    fn run_frames(m: &mut Machine, frames: usize) {
        for _ in 0..frames {
            let cyc = m.cpu_hz() / 60;
            m.step_cycles(cyc);
        }
    }

    fn tap_key(m: &mut Machine, key: (u8, u8), settle_frames: usize) {
        m.set_key(key.0, key.1, true);
        run_frames(m, 3);
        m.set_key(key.0, key.1, false);
        run_frames(m, settle_frames);
    }

    #[test]
    fn p7_escaping_checksum_and_framing_roundtrip() {
        let raw: Vec<u8> = (0..=0x60).collect();
        let esc = p7_escape(&raw);
        assert!(!esc.iter().any(|&b| b <= 0x1F));
        assert_eq!(p7_unescape(&esc).unwrap(), raw);

        let check = p7_build_packet(P7_TYPE_CHECK, *b"00", None, false);
        assert_eq!(check, b"\x0500070");

        let info_cmd = p7_build_packet(P7_TYPE_CMD, *b"01", None, false);
        assert_eq!(info_cmd, b"\x010106F");

        let data_pkt = p7_build_data_packet(*b"45", 1, 1, b"\x00\x5CAB");
        assert_eq!(data_pkt[0], P7_TYPE_DATA);
        assert_eq!(&data_pkt[1..4], b"451");
        assert_eq!(&data_pkt[4..8], b"000E"); // 8 header + 6 escaped bytes = 14 (0x000E)
        let cs = p7_checksum(&data_pkt[1..data_pkt.len() - 2]);
        assert_eq!(
            std::str::from_utf8(&data_pkt[data_pkt.len() - 2..]).unwrap(),
            format!("{cs:02X}")
        );
    }

    #[test]
    fn parse_config_and_json_serializers() {
        let cfg = [
            0x09, 0x02, 0x20, 0x00, 0x01, 0x01, 0x00, 0xC0, 0x32, // Config
            0x09, 0x04, 0x00, 0x00, 0x02, 0x08, 0x06, 0x50, 0x00, // MSC BOT/SCSI iface
            0x07, 0x05, 0x81, 0x02, 0x40, 0x00, 0x00, // Bulk IN EP1 64B
            0x07, 0x05, 0x02, 0x02, 0x40, 0x00, 0x00, // Bulk OUT EP2 64B
        ];
        let parsed = parse_config_descriptor(&cfg);
        assert_eq!(parsed.interface_class, 0x08);
        assert_eq!(parsed.interface_subclass, 0x06);
        assert_eq!(parsed.interface_protocol, 0x50);
        assert_eq!(parsed.bulk_in_ep, Some(1));
        assert_eq!(parsed.bulk_out_ep, Some(2));

        let inq = MscInquiry {
            peripheral_type: 0,
            removable: true,
            vendor: "CASIO".to_string(),
            product: "USB FLASH".to_string(),
            revision: "1.00".to_string(),
        };
        let json = inq.to_json();
        assert!(json.contains("\"vendor\":\"CASIO\""));
        assert!(json.contains("\"removable\":true"));
    }

    /// Clean-room SH-4A USB Mass Storage (BOT/SCSI) firmware running directly on the emulated
    /// SH7305 CPU + Bus + USB 2.0 Function Controller (`0xA4D8_0000`), verifying `VirtualUsbHost`
    /// enumeration, `msc_inquiry`, `msc_read_capacity`, `msc_write_sectors`, and `msc_read_sectors`
    /// end-to-end without any proprietary ROM!
    #[test]
    fn synthetic_sh7305_msc_firmware_end_to_end() {
        let mut m = Machine::new();
        // Place USB descriptors and a 4-sector (2 KiB) RAM disk at 0xA801_0000..
        const DESC_DEV: u32 = 0xA801_0000;
        const DESC_CFG: u32 = 0xA801_0020;
        const DESC_STR1: u32 = 0xA801_0060;
        const DESC_STR2: u32 = 0xA801_0080;
        const INQ_BUF: u32 = 0xA801_0100;
        const CAP_BUF: u32 = 0xA801_0140;
        const CBW_BUF: u32 = 0xA801_0200;
        const CSW_BUF: u32 = 0xA801_0240;
        const DISK_BASE: u32 = 0xA801_1000; // 4 x 512-byte sectors

        let dev_desc: [u8; 18] = [
            18, 0x01, 0x00, 0x02, 0x00, 0x00, 0x00, 64, 0xCF, 0x07, 0x02, 0x61, 0x00, 0x01, 1, 2,
            0, 1,
        ];
        let cfg_desc: [u8; 32] = [
            9, 0x02, 32, 0, 1, 1, 0, 0x80, 50, // Config
            9, 0x04, 0, 0, 2, 0x08, 0x06, 0x50, 0, // MSC BOT/SCSI interface
            7, 0x05, 0x81, 0x02, 64, 0, 0, // Bulk IN EP1
            7, 0x05, 0x02, 0x02, 64, 0, 0, // Bulk OUT EP2
        ];
        let str1: [u8; 12] = [12, 0x03, b'C', 0, b'A', 0, b'S', 0, b'I', 0, b'O', 0];
        let str2: [u8; 16] = [
            16, 0x03, b'M', 0, b'S', 0, b'C', 0, b'D', 0, b'I', 0, b'S', 0, b'K', 0,
        ];
        let mut inq = [0u8; 36];
        inq[0] = 0x00;
        inq[1] = 0x80; // removable
        inq[2] = 0x02;
        inq[3] = 0x02;
        inq[4] = 31;
        inq[8..16].copy_from_slice(b"CASIO   ");
        inq[16..32].copy_from_slice(b"VIRTUAL FLASH   ");
        inq[32..36].copy_from_slice(b"1.00");

        let cap: [u8; 8] = [0, 0, 0, 3, 0, 0, 2, 0]; // last_lba=3 (4 sectors), block_size=512

        for (i, &b) in dev_desc.iter().enumerate() {
            m.bus.ram[0x10000 + i] = b;
        }
        for (i, &b) in cfg_desc.iter().enumerate() {
            m.bus.ram[0x10020 + i] = b;
        }
        for (i, &b) in str1.iter().enumerate() {
            m.bus.ram[0x10060 + i] = b;
        }
        for (i, &b) in str2.iter().enumerate() {
            m.bus.ram[0x10080 + i] = b;
        }
        for (i, &b) in inq.iter().enumerate() {
            m.bus.ram[0x10100 + i] = b;
        }
        for (i, &b) in cap.iter().enumerate() {
            m.bus.ram[0x10140 + i] = b;
        }
        // Seed sector 0 with recognizable pattern
        m.bus.ram[0x11000..0x11010].copy_from_slice(b"SH7305_MSC_BOOT!");

        // Assemble a compact polling SH-4A USB MSC firmware at 0xA800_0000
        let mut a = Asm::new();
        let usb_w16 = |a: &mut Asm, off: u32, val_reg: u16| {
            a.mov_l_lit(13, 0xA4D8_0000 + off);
            a.mov_w_store(val_reg, 13);
        };
        let usb_r16 = |a: &mut Asm, off: u32, dst_reg: u16| {
            a.mov_l_lit(13, 0xA4D8_0000 + off);
            a.mov_w_load(13, dst_reg);
            a.extu_w(dst_reg, dst_reg);
        };
        let usb_w8 = |a: &mut Asm, off: u32, val_reg: u16| {
            a.mov_l_lit(13, 0xA4D8_0000 + off);
            a.mov_b_store(val_reg, 13);
        };
        let usb_r8 = |a: &mut Asm, off: u32, dst_reg: u16| {
            a.mov_l_lit(13, 0xA4D8_0000 + off);
            a.mov_b_load(13, dst_reg);
        };

        // Enable USB: SYSCFG = 0x0411 (SCKE | DPRPU | USBE)
        a.mov_l_lit(0, 0x0411);
        usb_w16(&mut a, 0x00, 0);

        // Configure PIPE1 = Bulk IN EP1 (0x4011, maxp=64), PIPE2 = Bulk OUT EP2 (0x4002, maxp=64)
        a.mov_imm(0, 1);
        usb_w16(&mut a, 0x64, 0); // PIPESEL=1
        a.mov_l_lit(0, 0x4011);
        usb_w16(&mut a, 0x68, 0); // PIPECFG
        a.mov_imm(0, 64);
        usb_w16(&mut a, 0x6C, 0); // PIPEMAXP

        a.mov_imm(0, 2);
        usb_w16(&mut a, 0x64, 0); // PIPESEL=2
        a.mov_l_lit(0, 0x4002);
        usb_w16(&mut a, 0x68, 0); // PIPECFG
        a.mov_imm(0, 64);
        usb_w16(&mut a, 0x6C, 0); // PIPEMAXP
        a.mov_imm(0, 1);
        usb_w16(&mut a, 0x70, 0); // PIPE1CTR = PID_BUF
        usb_w16(&mut a, 0x72, 0); // PIPE2CTR = PID_BUF

        // Main polling loop
        a.label("poll");
        // Check INTSTS0.VALID (bit 3 = 0x08)
        usb_r16(&mut a, 0x40, 0);
        a.mov_imm(1, 0x08);
        a.tst_reg(1, 0);
        a.bt_far("check_bulk");

        // Handle SETUP packet: clear VALID/CTRT/DVST
        a.mov_l_lit(0, 0xE000);
        usb_w16(&mut a, 0x40, 0);
        // Read USBREQ (+0x54) -> R1, USBVAL (+0x56) -> R2, USBLENG (+0x5A) -> R3
        usb_r16(&mut a, 0x54, 1);
        usb_r16(&mut a, 0x56, 2);
        usb_r16(&mut a, 0x5A, 3);

        // Is GET_DESCRIPTOR (USBREQ == 0x0680)?
        a.mov_l_lit(0, 0x0680);
        a.cmp_eq(0, 1);
        a.bf_far("ctrl_nodata");

        // Dispatch on high byte of USBVAL (R2 >> 8)
        a.mov_reg(2, 0);
        a.shlr8(0);
        a.cmp_eq_imm(0x01);
        a.bt("desc_dev");
        a.cmp_eq_imm(0x02);
        a.bt("desc_cfg");
        // String descriptor: check low byte of R2
        a.mov_reg(2, 0);
        a.extu_b(0, 0);
        a.cmp_eq_imm(0x01);
        a.bt("desc_str1");
        a.mov_l_lit(4, DESC_STR2);
        a.mov_imm(5, 16);
        a.bra("send_dcp");
        a.nop();

        a.label("desc_dev");
        a.mov_l_lit(4, DESC_DEV);
        a.mov_imm(5, 18);
        a.bra("send_dcp");
        a.nop();

        a.label("desc_cfg");
        a.mov_l_lit(4, DESC_CFG);
        a.mov_imm(5, 32);
        a.bra("send_dcp");
        a.nop();

        a.label("desc_str1");
        a.mov_l_lit(4, DESC_STR1);
        a.mov_imm(5, 12);

        // send_dcp(R4=src, R5=desc_len, R3=wLength)
        a.label("send_dcp");
        a.cmp_hi(5, 3); // T=1 if R3 > R5 (want min(R5, R3))
        a.bt("dcp_len_ok");
        a.mov_reg(3, 5);
        a.label("dcp_len_ok");
        // CFIFOSEL = 0x0020 (MBW=0 8-bit, ISEL=1, CURPIPE=0)
        a.mov_imm(0, 0x20);
        usb_w16(&mut a, 0x20, 0);
        a.label("dcp_copy");
        a.tst_reg(5, 5);
        a.bt("dcp_commit");
        a.mov_b_load(4, 0);
        usb_w8(&mut a, 0x14, 0); // CFIFO
        a.add_imm(4, 1);
        a.add_imm(5, -1);
        a.bra("dcp_copy");
        a.nop();

        a.label("dcp_commit");
        a.mov_l_lit(0, 0x8000);
        usb_w16(&mut a, 0x22, 0); // CFIFOCTR = BVAL
        a.mov_imm(0, 5); // CCPL | PID_BUF
        usb_w16(&mut a, 0x60, 0); // DCPCTR
        a.bra("poll");
        a.nop();

        a.label("ctrl_nodata");
        // Re-arm PIPE1/PIPE2 PID=BUF on SET_CONFIGURATION too
        a.mov_imm(0, 1);
        usb_w16(&mut a, 0x70, 0);
        usb_w16(&mut a, 0x72, 0);
        a.mov_imm(0, 5); // CCPL | PID_BUF
        usb_w16(&mut a, 0x60, 0);
        a.bra("poll");
        a.nop();

        // Check Bulk OUT PIPE2 (BRDYSTS bit 2 = 0x04)
        a.label("check_bulk");
        usb_r16(&mut a, 0x46, 0); // BRDYSTS
        a.mov_imm(1, 0x04);
        a.tst_reg(1, 0);
        a.bt_far("poll");

        // Clear BRDYSTS bit 2
        a.mov_l_lit(0, 0xFFFB);
        usb_w16(&mut a, 0x46, 0);

        // Read 31-byte CBW from D0FIFO (CURPIPE=2, MBW=0) into CBW_BUF
        a.mov_imm(0, 2);
        usb_w16(&mut a, 0x28, 0); // D0FIFOSEL = CURPIPE=2
        a.mov_l_lit(4, CBW_BUF);
        a.mov_imm(5, 31);
        a.label("cbw_read");
        usb_r8(&mut a, 0x18, 0); // D0FIFO
        a.mov_b_store(0, 4);
        a.add_imm(4, 1);
        a.add_imm(5, -1);
        a.tst_reg(5, 5);
        a.bf("cbw_read");

        // Prepare CSW at CSW_BUF: "USBS", copy tag from CBW+4, residue=0, status=0
        a.mov_l_lit(6, CSW_BUF);
        a.mov_l_lit(0, 0x5553_4253); // "USBS" BE bytes -> 'U','S','B','S' in memory!
        a.mov_l_store(0, 6);
        a.mov_l_lit(7, CBW_BUF);
        a.mov_l_load_disp(7, 1, 0); // CBW+4 (disp4 * 4 = 4)
        a.mov_l_store_disp(0, 6, 1); // CSW+4
        a.mov_imm(0, 0);
        a.mov_l_store_disp(0, 6, 2); // CSW+8 (residue=0)
        a.mov_b_store_disp_r0(6, 12); // CSW+12 (status=0)

        // Read SCSI opcode at CBW_BUF + 15 -> R0
        a.mov_b_load_disp_r0(7, 15);
        a.extu_b(0, 0);
        a.cmp_eq_imm(0x12);
        a.bt_far("scsi_inquiry");
        a.cmp_eq_imm(0x25);
        a.bt_far("scsi_read_cap");
        a.cmp_eq_imm(0x28);
        a.bt_far("scsi_read10");
        a.cmp_eq_imm(0x2A);
        a.bt_far("scsi_write10");
        a.bra("send_csw");
        a.nop();

        a.label("scsi_inquiry");
        a.mov_l_lit(4, INQ_BUF);
        a.mov_imm(5, 36);
        a.bsr("bulk_in_send");
        a.nop();
        a.bra("send_csw");
        a.nop();

        a.label("scsi_read_cap");
        a.mov_l_lit(4, CAP_BUF);
        a.mov_imm(5, 8);
        a.bsr("bulk_in_send");
        a.nop();
        a.bra("send_csw");
        a.nop();

        // READ(10): LBA low byte at CBW+20 (CDB[5]), sector count low byte at CBW+23 (CDB[8])
        a.label("scsi_read10");
        a.mov_l_lit(10, CBW_BUF + 20);
        a.mov_b_load(10, 4);
        a.extu_b(4, 4);
        a.shll8(4);
        a.shll(4); // R4 = lba * 512
        a.mov_l_lit(1, DISK_BASE);
        a.add_reg(1, 4);
        a.mov_l_lit(10, CBW_BUF + 23);
        a.mov_b_load(10, 5);
        a.extu_b(5, 5);
        a.shll8(5);
        a.shll(5); // R5 = count * 512
        a.bsr("bulk_in_send");
        a.nop();
        a.bra("send_csw");
        a.nop();

        // WRITE(10): read count * 512 bytes from Bulk OUT PIPE2 into DISK_BASE + lba*512
        a.label("scsi_write10");
        a.mov_l_lit(10, CBW_BUF + 20);
        a.mov_b_load(10, 4);
        a.extu_b(4, 4);
        a.shll8(4);
        a.shll(4);
        a.mov_l_lit(1, DISK_BASE);
        a.add_reg(1, 4);
        a.mov_l_lit(10, CBW_BUF + 23);
        a.mov_b_load(10, 5);
        a.extu_b(5, 5);
        a.shll8(5);
        a.shll(5); // R5 = remaining bytes

        a.label("wr10_wait");
        a.tst_reg(5, 5);
        a.bt("send_csw");
        // Wait for D0FIFOCTR.FRDY (bit 13 = 0x2000)
        usb_r16(&mut a, 0x2A, 0);
        a.mov_l_lit(1, 0x2000);
        a.tst_reg(1, 0);
        a.bt("wr10_wait");
        // DTLN = R0 & 0xFFF
        a.mov_l_lit(1, 0x0FFF);
        a.and_reg(1, 0);
        a.mov_reg(0, 8); // R8 = packet len
        a.label("wr10_pkt");
        a.tst_reg(8, 8);
        a.bt("wr10_pkt_done");
        usb_r8(&mut a, 0x18, 0);
        a.mov_b_store(0, 4);
        a.add_imm(4, 1);
        a.add_imm(5, -1);
        a.add_imm(8, -1);
        a.bra("wr10_pkt");
        a.nop();
        a.label("wr10_pkt_done");
        a.mov_l_lit(0, 0xFFFB);
        usb_w16(&mut a, 0x46, 0);
        a.bra("wr10_wait");
        a.nop();

        a.label("send_csw");
        a.mov_l_lit(4, CSW_BUF);
        a.mov_imm(5, 13);
        a.bsr("bulk_in_send");
        a.nop();
        a.bra("poll");
        a.nop();

        // Subroutine bulk_in_send(R4=src, R5=len) over D1FIFO (PIPE1, maxp=64)
        a.label("bulk_in_send");
        a.mov_imm(0, 1);
        usb_w16(&mut a, 0x2C, 0); // D1FIFOSEL = CURPIPE=1, MBW=0
        a.label("bin_chunk");
        a.tst_reg(5, 5);
        a.bt("bin_ret");
        // Wait for D1FIFOCTR.FRDY (0x2000)
        a.label("bin_wait_frdy");
        usb_r16(&mut a, 0x2E, 0);
        a.mov_l_lit(1, 0x2000);
        a.tst_reg(1, 0);
        a.bt("bin_wait_frdy");
        // Send min(R5, 64) bytes
        a.mov_imm(8, 64);
        a.cmp_hi(8, 5); // T=1 if R5 > 64
        a.bt("bin_use_64");
        a.mov_reg(5, 8);
        a.label("bin_use_64");
        a.mov_reg(8, 9); // save chunk len in R9
        a.label("bin_byte");
        a.mov_b_load(4, 0);
        usb_w8(&mut a, 0x1C, 0); // D1FIFO
        a.add_imm(4, 1);
        a.add_imm(5, -1);
        a.add_imm(8, -1);
        a.tst_reg(8, 8);
        a.bf("bin_byte");
        // If chunk len < 64, write BVAL (full 64-byte packets auto-commit!)
        a.mov_imm(0, 64);
        a.cmp_eq(0, 9);
        a.bt("bin_chunk");
        a.mov_l_lit(0, 0x8000);
        usb_w16(&mut a, 0x2E, 0); // D1FIFOCTR = BVAL
        a.bra("bin_chunk");
        a.nop();
        a.label("bin_ret");
        a.rts();
        a.nop();

        let code = a.finish(0xA800_0000);
        m.bus.ram[..code.len()].copy_from_slice(&code);
        m.cpu.pc = 0xA800_0000;
        m.cpu.set_sr(0x4000_0000);

        // Drive VirtualUsbHost against the running SH-4A MSC firmware!
        let mut host = VirtualUsbHost::new();
        let dev = host.attach_and_enumerate(&mut m).unwrap();
        assert_eq!(dev.vid, CASIO_VID);
        assert_eq!(dev.pid, CASIO_PID_MSC);
        assert_eq!(dev.mode, "mass_storage");
        assert_eq!(dev.manufacturer, "CASIO");
        assert_eq!(dev.product, "MSCDISK");
        assert_eq!(dev.bulk_in_ep, Some(1));
        assert_eq!(dev.bulk_out_ep, Some(2));

        let inq_res = host.msc_inquiry(&mut m).unwrap();
        assert_eq!(inq_res.vendor, "CASIO");
        assert_eq!(inq_res.product, "VIRTUAL FLASH");
        assert_eq!(inq_res.revision, "1.00");
        assert!(inq_res.removable);

        let (blocks, blk_size) = host.msc_read_capacity(&mut m).unwrap();
        assert_eq!((blocks, blk_size), (4, 512));

        let sec0 = host.msc_read_sectors(&mut m, 0, 1).unwrap();
        assert_eq!(sec0.len(), 512);
        assert_eq!(&sec0[..16], b"SH7305_MSC_BOOT!");

        // Write 2 sectors (1024 bytes) at LBA 1 and read them back!
        let mut payload = vec![0u8; 1024];
        for (i, b) in payload.iter_mut().enumerate() {
            *b = ((i * 37 + 13) & 0xFF) as u8;
        }
        host.msc_write_sectors(&mut m, 1, &payload).unwrap();
        let readback = host.msc_read_sectors(&mut m, 1, 2).unwrap();
        assert_eq!(readback, payload);

        // Verify high-level JSON convenience helper too
        let info_json = usb_msc_info_json(&mut m).unwrap();
        assert!(info_json.contains("\"blockCount\":4"));
        assert!(info_json.contains("\"blockSize\":512"));
    }

    #[test]
    fn real_rom_usb_enumerate_and_p7_device_info() {
        let Some(rom) = load_real_rom() else {
            return;
        };
        let mut m = Machine::new();
        m.load_rom(&rom);
        assert!(m.boot_to_idle(240), "ROM did not reach Main Menu");
        run_frames(&mut m, 10);

        // Enter LINK (E) -> F2 (RECV)
        tap_key(&mut m, KEY_E, 20);
        m.set_usb_vbus(true);
        tap_key(&mut m, KEY_F2, 40);

        let mut host = VirtualUsbHost::new();
        let dev = host.attach_and_enumerate(&mut m).unwrap();
        assert_eq!(dev.vid, CASIO_VID);
        assert_eq!(dev.pid, CASIO_PID_P7);
        assert_eq!(dev.mode, "protocol7");
        assert_eq!(dev.bulk_in_ep, Some(2));
        assert_eq!(dev.bulk_out_ep, Some(1));
        assert!(!dev.product.is_empty());

        host.p7_check(&mut m).unwrap();
        let p7 = host.p7_get_device_info(&mut m).unwrap();
        assert_eq!(p7.protocol_version, "7.00");
        assert!(!p7.os_version.is_empty());
        assert_eq!(p7.rom_capacity_kb, 4096);
        assert_eq!(p7.ram_capacity_kb, 512);

        host.p7_terminate(&mut m).unwrap();

        let json = dev.to_json();
        assert!(json.contains("\"mode\":\"protocol7\""));
        let p7_json = p7.to_json();
        assert!(p7_json.contains("\"protocolVersion\":\"7.00\""));
    }

    #[test]
    fn real_rom_usb_p7_send_file_to_fls0() {
        let Some(rom) = load_real_rom() else {
            return;
        };
        let mut m = Machine::new();
        m.load_rom(&rom);
        assert!(m.boot_to_idle(240), "ROM did not reach Main Menu");
        run_frames(&mut m, 10);

        // Enter LINK (E) -> F2 (RECV)
        tap_key(&mut m, KEY_E, 20);
        m.set_usb_vbus(true);
        tap_key(&mut m, KEY_F2, 40);

        // Send a file spanning multiple Protocol 7.00 256-byte chunks with bytes needing 0x5C escaping!
        let mut content = Vec::with_capacity(600);
        content.extend_from_slice(b"USB-P7-TEST:");
        for b in 0..=255u8 {
            content.push(b);
        }
        content.extend_from_slice(b":END-OF-PAYLOAD!");

        let res_json = usb_p7_send_file(&mut m, "fls0", "USBTEST.BIN", &content).unwrap();
        assert!(res_json.contains("\"ok\":true"));

        // Verify Casio OS actually wrote the file into NOR Flash Storage Memory (`fls0`)!
        let stored = m
            .fls0_read_file("USBTEST.BIN")
            .expect("USBTEST.BIN should exist in fls0 after Protocol 7.00 transfer");
        assert_eq!(stored, content);
    }
}
