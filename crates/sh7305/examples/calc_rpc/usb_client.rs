//! Dynamic `libusb-1.0` client for communicating with `RPC.g1a` on physical hardware.

use std::env;
use std::ffi::{CStr, CString, c_char, c_int, c_uchar, c_uint, c_void};
use std::process;

use crate::protocol::*;

// ---------------------------------------------------------------------------
// Dynamic libusb-1.0 client (zero Cargo dependencies, works inside nix develop)
// ---------------------------------------------------------------------------

const CASIO_VID: u16 = 0x07CF;
const CASIO_PID: u16 = 0x6101;

#[repr(C)]
struct LibusbDeviceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    bcd_usb: u16,
    b_device_class: u8,
    b_device_sub_class: u8,
    b_device_protocol: u8,
    b_max_packet_size0: u8,
    id_vendor: u16,
    id_product: u16,
    bcd_device: u16,
    i_manufacturer: u8,
    i_product: u8,
    i_serial_number: u8,
    b_num_configurations: u8,
}

#[repr(C)]
struct LibusbEndpointDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_endpoint_address: u8,
    bm_attributes: u8,
    w_max_packet_size: u16,
    b_interval: u8,
    b_refresh: u8,
    b_synch_address: u8,
    extra: *const u8,
    extra_length: c_int,
}

#[repr(C)]
struct LibusbInterfaceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_interface_number: u8,
    b_alternate_setting: u8,
    b_num_endpoints: u8,
    b_interface_class: u8,
    b_interface_sub_class: u8,
    b_interface_protocol: u8,
    i_interface: u8,
    endpoint: *const LibusbEndpointDescriptor,
    extra: *const u8,
    extra_length: c_int,
}

#[repr(C)]
struct LibusbInterface {
    altsetting: *const LibusbInterfaceDescriptor,
    num_altsetting: c_int,
}

#[repr(C)]
struct LibusbConfigDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    w_total_length: u16,
    b_num_interfaces: u8,
    b_configuration_value: u8,
    i_configuration: u8,
    bm_attributes: u8,
    max_power: u8,
    interface: *const LibusbInterface,
    extra: *const u8,
    extra_length: c_int,
}

const RTLD_NOW: c_int = 2;

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

struct LibusbApi {
    init: unsafe extern "C" fn(*mut *mut c_void) -> c_int,
    exit: unsafe extern "C" fn(*mut c_void),
    get_device_list: unsafe extern "C" fn(*mut c_void, *mut *mut *mut c_void) -> isize,
    free_device_list: unsafe extern "C" fn(*mut *mut c_void, c_int),
    get_device_descriptor: unsafe extern "C" fn(*mut c_void, *mut LibusbDeviceDescriptor) -> c_int,
    get_active_config_descriptor:
        unsafe extern "C" fn(*mut c_void, *mut *mut LibusbConfigDescriptor) -> c_int,
    free_config_descriptor: unsafe extern "C" fn(*mut LibusbConfigDescriptor),
    open: unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> c_int,
    close: unsafe extern "C" fn(*mut c_void),
    claim_interface: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    release_interface: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    control_transfer:
        unsafe extern "C" fn(*mut c_void, u8, u8, u16, u16, *mut c_uchar, u16, c_uint) -> c_int,
    bulk_transfer: unsafe extern "C" fn(
        *mut c_void,
        c_uchar,
        *mut c_uchar,
        c_int,
        *mut c_int,
        c_uint,
    ) -> c_int,
    error_name: unsafe extern "C" fn(c_int) -> *const c_char,
}

impl LibusbApi {
    fn load() -> Result<Self, String> {
        let mut candidates: Vec<String> = Vec::new();
        if let Ok(p) = env::var("LIBUSB_PATH") {
            candidates.push(p);
        }
        // Query pkg-config inside nix develop
        if let Ok(out) = process::Command::new("pkg-config")
            .args(["--variable=libdir", "libusb-1.0"])
            .output()
            && out.status.success()
        {
            let dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !dir.is_empty() {
                candidates.push(format!("{dir}/libusb-1.0.dylib"));
                candidates.push(format!("{dir}/libusb-1.0.0.dylib"));
                candidates.push(format!("{dir}/libusb-1.0.so.0"));
                candidates.push(format!("{dir}/libusb-1.0.so"));
            }
        }
        candidates.extend([
            "libusb-1.0.0.dylib".to_string(),
            "libusb-1.0.dylib".to_string(),
            "/opt/homebrew/lib/libusb-1.0.dylib".to_string(),
            "/usr/local/lib/libusb-1.0.dylib".to_string(),
            "libusb-1.0.so.0".to_string(),
            "libusb-1.0.so".to_string(),
        ]);

        let mut handle = std::ptr::null_mut();
        for c in &candidates {
            let Ok(cs) = CString::new(c.as_str()) else {
                continue;
            };
            let h = unsafe { dlopen(cs.as_ptr(), RTLD_NOW) };
            if !h.is_null() {
                handle = h;
                break;
            }
        }
        if handle.is_null() {
            return Err(
                "Could not load libusb-1.0 (run inside `nix develop` or set LIBUSB_PATH)"
                    .to_string(),
            );
        }

        macro_rules! sym {
            ($name:literal) => {{
                let cs = CString::new($name).unwrap();
                let ptr = unsafe { dlsym(handle, cs.as_ptr()) };
                if ptr.is_null() {
                    return Err(format!("missing libusb symbol: {}", $name));
                }
                #[allow(clippy::missing_transmute_annotations)]
                unsafe {
                    std::mem::transmute(ptr)
                }
            }};
        }

        Ok(Self {
            init: sym!("libusb_init"),
            exit: sym!("libusb_exit"),
            get_device_list: sym!("libusb_get_device_list"),
            free_device_list: sym!("libusb_free_device_list"),
            get_device_descriptor: sym!("libusb_get_device_descriptor"),
            get_active_config_descriptor: sym!("libusb_get_active_config_descriptor"),
            free_config_descriptor: sym!("libusb_free_config_descriptor"),
            open: sym!("libusb_open"),
            close: sym!("libusb_close"),
            claim_interface: sym!("libusb_claim_interface"),
            release_interface: sym!("libusb_release_interface"),
            control_transfer: sym!("libusb_control_transfer"),
            bulk_transfer: sym!("libusb_bulk_transfer"),
            error_name: sym!("libusb_error_name"),
        })
    }

    fn err_str(&self, code: c_int) -> String {
        unsafe {
            let p = (self.error_name)(code);
            if p.is_null() {
                format!("error {code}")
            } else {
                format!("{} ({code})", CStr::from_ptr(p).to_string_lossy())
            }
        }
    }
}

pub(crate) struct UsbRpcClient {
    api: LibusbApi,
    ctx: *mut c_void,
    dev_handle: *mut c_void,
    iface: c_int,
    ep_in: u8,
    ep_out: u8,
    rx_buf: Vec<u8>,
    rx_pos: usize,
}

impl Drop for UsbRpcClient {
    fn drop(&mut self) {
        unsafe {
            if !self.dev_handle.is_null() {
                let _ = (self.api.release_interface)(self.dev_handle, self.iface);
                (self.api.close)(self.dev_handle);
            }
            if !self.ctx.is_null() {
                (self.api.exit)(self.ctx);
            }
        }
    }
}

pub(crate) struct RpcResponse {
    pub(crate) status: u8,
    pub(crate) cmd: u8,
    pub(crate) ret_val: u32,
    pub(crate) payload: Vec<u8>,
}

impl UsbRpcClient {
    pub(crate) fn open() -> Result<Self, String> {
        let mut last_err = String::new();
        for attempt in 0..8 {
            match Self::open_once() {
                Ok(c) => return Ok(c),
                Err(e) => {
                    last_err = e;
                    if attempt < 7 && last_err.contains("No Casio") {
                        std::thread::sleep(std::time::Duration::from_millis(250));
                        continue;
                    }
                    break;
                }
            }
        }
        Err(last_err)
    }

    fn open_once() -> Result<Self, String> {
        let api = LibusbApi::load()?;
        let mut ctx = std::ptr::null_mut();
        let rc = unsafe { (api.init)(&mut ctx) };
        if rc != 0 {
            return Err(format!("libusb_init failed: {}", api.err_str(rc)));
        }

        let mut list = std::ptr::null_mut();
        let n = unsafe { (api.get_device_list)(ctx, &mut list) };
        if n < 0 {
            unsafe { (api.exit)(ctx) };
            return Err(format!(
                "libusb_get_device_list failed: {}",
                api.err_str(n as c_int)
            ));
        }

        let mut found: Option<(*mut c_void, c_int, u8, u8)> = None;
        for i in 0..n {
            let dev = unsafe { *list.offset(i) };
            let mut desc = std::mem::MaybeUninit::<LibusbDeviceDescriptor>::zeroed();
            if unsafe { (api.get_device_descriptor)(dev, desc.as_mut_ptr()) } != 0 {
                continue;
            }
            let desc = unsafe { desc.assume_init() };
            if desc.id_vendor != CASIO_VID || desc.id_product != CASIO_PID {
                continue;
            }
            let mut cfg_ptr = std::ptr::null_mut();
            if unsafe { (api.get_active_config_descriptor)(dev, &mut cfg_ptr) } != 0
                || cfg_ptr.is_null()
            {
                continue;
            }
            let cfg = unsafe { &*cfg_ptr };
            let mut ep_in = 0u8;
            let mut ep_out = 0u8;
            let mut iface_num = 0 as c_int;
            for iface_idx in 0..cfg.b_num_interfaces as usize {
                let iface = unsafe { &*cfg.interface.add(iface_idx) };
                if iface.num_altsetting <= 0 {
                    continue;
                }
                let alt = unsafe { &*iface.altsetting };
                for ep_idx in 0..alt.b_num_endpoints as usize {
                    let ep = unsafe { &*alt.endpoint.add(ep_idx) };
                    if (ep.bm_attributes & 0x03) == 2 {
                        if (ep.b_endpoint_address & 0x80) != 0 {
                            ep_in = ep.b_endpoint_address;
                        } else {
                            ep_out = ep.b_endpoint_address;
                        }
                        iface_num = alt.b_interface_number as c_int;
                    }
                }
            }
            unsafe { (api.free_config_descriptor)(cfg_ptr) };
            if ep_in != 0 && ep_out != 0 {
                let mut h = std::ptr::null_mut();
                let orc = unsafe { (api.open)(dev, &mut h) };
                if orc != 0 {
                    unsafe {
                        (api.free_device_list)(list, 1);
                        (api.exit)(ctx);
                    }
                    return Err(format!(
                        "libusb_open(07cf:6101) failed: {}",
                        api.err_str(orc)
                    ));
                }
                found = Some((h, iface_num, ep_in, ep_out));
                break;
            }
        }
        unsafe { (api.free_device_list)(list, 1) };

        let Some((dev_handle, iface, ep_in, ep_out)) = found else {
            unsafe { (api.exit)(ctx) };
            return Err(
                "No Casio fx-9860GII (07cf:6101) found on USB. Launch @RPC on the calculator and plug in USB."
                    .to_string(),
            );
        };

        let crc = unsafe { (api.claim_interface)(dev_handle, iface) };
        if crc != 0 {
            unsafe {
                (api.close)(dev_handle);
                (api.exit)(ctx);
            }
            return Err(format!(
                "libusb_claim_interface failed: {}",
                api.err_str(crc)
            ));
        }

        // Casio CESG502 vendor-specific interface request 0x01 (same handshake as cahute)
        let ctrl_rc = unsafe {
            (api.control_transfer)(
                dev_handle,
                0x41,
                0x01,
                0x0000,
                iface as u16,
                std::ptr::null_mut(),
                0,
                500,
            )
        };
        if ctrl_rc < 0 {
            eprintln!(
                "Note: CESG502 vendor control request 0x01 returned {} (continuing)",
                api.err_str(ctrl_rc)
            );
        }

        Ok(Self {
            api,
            ctx,
            dev_handle,
            iface,
            ep_in,
            ep_out,
            rx_buf: Vec::new(),
            rx_pos: 0,
        })
    }

    fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        let mut off = 0;
        while off < data.len() {
            let chunk = (data.len() - off).min(512);
            let mut transferred: c_int = 0;
            let rc = unsafe {
                (self.api.bulk_transfer)(
                    self.dev_handle,
                    self.ep_out,
                    data.as_ptr().add(off) as *mut c_uchar,
                    chunk as c_int,
                    &mut transferred,
                    5000,
                )
            };
            if rc != 0 {
                return Err(format!("USB bulk OUT failed: {}", self.api.err_str(rc)));
            }
            if transferred <= 0 {
                return Err("USB bulk OUT transferred 0 bytes".to_string());
            }
            off += transferred as usize;
        }
        Ok(())
    }

    fn read_exact(&mut self, out: &mut [u8], timeout_ms: u32) -> Result<(), String> {
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64);
        let mut filled = 0;
        while filled < out.len() {
            if self.rx_pos < self.rx_buf.len() {
                let avail = self.rx_buf.len() - self.rx_pos;
                let take = avail.min(out.len() - filled);
                out[filled..filled + take]
                    .copy_from_slice(&self.rx_buf[self.rx_pos..self.rx_pos + take]);
                self.rx_pos += take;
                filled += take;
                continue;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err(format!(
                    "USB bulk IN timed out after {filled}/{} bytes (device only sent ZLPs)",
                    out.len()
                ));
            }
            let rem_ms = deadline
                .duration_since(now)
                .as_millis()
                .clamp(1, u32::MAX as u128) as u32;
            let mut tmp = [0u8; 512];
            let mut transferred: c_int = 0;
            let rc = unsafe {
                (self.api.bulk_transfer)(
                    self.dev_handle,
                    self.ep_in,
                    tmp.as_mut_ptr(),
                    tmp.len() as c_int,
                    &mut transferred,
                    rem_ms,
                )
            };
            if rc != 0 {
                return Err(format!(
                    "USB bulk IN failed after {filled}/{} bytes: {}",
                    out.len(),
                    self.api.err_str(rc)
                ));
            }
            if transferred > 0 {
                self.rx_buf.clear();
                self.rx_buf.extend_from_slice(&tmp[..transferred as usize]);
                self.rx_pos = 0;
            }
        }
        Ok(())
    }

    fn call(&mut self, cmd: u8, payload: &[u8], timeout_ms: u32) -> Result<RpcResponse, String> {
        let mut req = Vec::with_capacity(9 + payload.len());
        req.extend_from_slice(&REQ_MAGIC);
        req.push(cmd);
        req.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        req.extend_from_slice(payload);
        self.write_all(&req)?;

        let mut hdr = [0u8; 16];
        self.read_exact(&mut hdr, timeout_ms)?;
        if hdr[0..4] != RESP_MAGIC {
            return Err(format!("Bad response magic: {:02X?}", &hdr[0..4]));
        }
        let status = hdr[4];
        let resp_cmd = hdr[5];
        let ret_val = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
        let payload_len = u32::from_be_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
        let mut resp_payload = vec![0u8; payload_len];
        if payload_len > 0 {
            self.read_exact(&mut resp_payload, timeout_ms)?;
        }
        Ok(RpcResponse {
            status,
            cmd: resp_cmd,
            ret_val,
            payload: resp_payload,
        })
    }

    pub(crate) fn ping(&mut self) -> Result<u32, String> {
        let r = self.call(CMD_PING, &[], 5000)?;
        if r.status != STATUS_OK {
            return Err(format!("PING failed: status={}", r.status));
        }
        Ok(r.ret_val)
    }

    pub(crate) fn info(&mut self) -> Result<[u32; 6], String> {
        let r = self.call(CMD_INFO, &[], 5000)?;
        if r.status != STATUS_OK || r.payload.len() != 24 {
            return Err(format!(
                "INFO failed: status={} len={}",
                r.status,
                r.payload.len()
            ));
        }
        let mut out = [0u32; 6];
        for (i, chunk) in r.payload.as_chunks::<4>().0.iter().enumerate() {
            out[i] = u32::from_be_bytes(*chunk);
        }
        Ok(out)
    }

    pub(crate) fn read_mem(
        &mut self,
        addr: u32,
        width: u16,
        count: u16,
    ) -> Result<Vec<u8>, String> {
        let mut p = Vec::with_capacity(8);
        p.extend_from_slice(&addr.to_be_bytes());
        p.extend_from_slice(&width.to_be_bytes());
        p.extend_from_slice(&count.to_be_bytes());
        let r = self.call(CMD_READ_MEM, &p, 5000)?;
        if r.status != STATUS_OK {
            return Err(format!("READ_MEM failed: status={}", r.status));
        }
        Ok(r.payload)
    }

    pub(crate) fn write_mem(&mut self, addr: u32, width: u16, data: &[u8]) -> Result<(), String> {
        assert_eq!(data.len() % (width as usize), 0);
        let count = (data.len() / (width as usize)) as u16;
        let mut p = Vec::with_capacity(8 + data.len());
        p.extend_from_slice(&addr.to_be_bytes());
        p.extend_from_slice(&width.to_be_bytes());
        p.extend_from_slice(&count.to_be_bytes());
        p.extend_from_slice(data);
        let r = self.call(CMD_WRITE_MEM, &p, 5000)?;
        if r.status != STATUS_OK {
            return Err(format!("WRITE_MEM failed: status={}", r.status));
        }
        Ok(())
    }

    pub(crate) fn exec(
        &mut self,
        flags: u32,
        out_len: u32,
        code: &[u8],
    ) -> Result<RpcResponse, String> {
        let mut p = Vec::with_capacity(8 + code.len());
        p.extend_from_slice(&flags.to_be_bytes());
        p.extend_from_slice(&out_len.to_be_bytes());
        p.extend_from_slice(code);
        self.call(CMD_EXEC, &p, 15_000)
    }

    pub(crate) fn quit(&mut self) -> Result<(), String> {
        let r = self.call(CMD_QUIT, &[], 5000)?;
        if r.status != STATUS_OK {
            return Err(format!("QUIT failed: status={}", r.status));
        }
        Ok(())
    }
}
