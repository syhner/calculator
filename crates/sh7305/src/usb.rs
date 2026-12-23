//! SH7305 USB 2.0 Function Controller (`0xA4D8_0000..0xA4D8_00FF`, IRQ `0xA20`).
//!
//! Register layout verified against live physical fx-9860GII SH7305 silicon and
//! the Renesas SH-Mobile / SH7305 USB 2.0 Function Module architecture:
//! - `+0x00`: `SYSCFG`    (`SCKE` bit 10, `HSE` bit 7, `DPRPU` bit 4, `USBE` bit 0)
//! - `+0x02`: `BUSWAIT`
//! - `+0x04`: `SYSSTS`    (`LNST` bits 1..0)
//! - `+0x08`: `DVSTCTR`   (`RHST` bits 2..0: 0=detached, 2=Full-Speed, 3=High-Speed)
//! - `+0x0C`: `TESTMODE`
//! - `+0x14`: `CFIFO`     (8/16/32-bit FIFO data port)
//! - `+0x18`: `D0FIFO`    (8/16/32-bit FIFO data port)
//! - `+0x1C`: `D1FIFO`    (8/16/32-bit FIFO data port)
//! - `+0x20/+0x22`: `CFIFOSEL` / `CFIFOCTR`
//! - `+0x28/+0x2A`: `D0FIFOSEL` / `D0FIFOCTR`
//! - `+0x2C/+0x2E`: `D1FIFOSEL` / `D1FIFOCTR`
//! - `+0x30/+0x32`: `INTENB0` / `INTENB1`
//! - `+0x36..+0x3A`: `BRDYENB` / `NRDYENB` / `BEMPENB`
//! - `+0x40/+0x42`: `INTSTS0` / `INTSTS1`
//! - `+0x46..+0x4A`: `BRDYSTS` / `NRDYSTS` / `BEMPSTS` (W0C)
//! - `+0x4C`: `FRMNUM`
//! - `+0x50`: `USBADDR`
//! - `+0x54..+0x5A`: `USBREQ` / `USBVAL` / `USBINDX` / `USBLENG`
//! - `+0x5C..+0x60`: `DCPCFG` / `DCPMAXP` / `DCPCTR`
//! - `+0x64..+0x6E`: `PIPESEL` / `PIPECFG` / `PIPEBUF` / `PIPEMAXP` / `PIPEPERI`
//! - `+0x70..+0x80`: `PIPE1CTR`..`PIPE9CTR`
//! - `+0x90..+0xA2`: `PIPE1TRE`/`PIPE1TRN`..`PIPE5TRE`/`PIPE5TRN`

use std::collections::VecDeque;

const OFF_SYSCFG: usize = 0x00;
const OFF_BUSWAIT: usize = 0x02;
const OFF_SYSSTS: usize = 0x04;
const OFF_DVSTCTR: usize = 0x08;
const OFF_CFIFO: usize = 0x14;
const OFF_D0FIFO: usize = 0x18;
const OFF_D1FIFO: usize = 0x1C;
const OFF_CFIFOSEL: usize = 0x20;
const OFF_CFIFOCTR: usize = 0x22;
const OFF_D0FIFOSEL: usize = 0x28;
const OFF_D0FIFOCTR: usize = 0x2A;
const OFF_D1FIFOSEL: usize = 0x2C;
const OFF_D1FIFOCTR: usize = 0x2E;
const OFF_INTENB0: usize = 0x30;
const OFF_INTENB1: usize = 0x32;
const OFF_BRDYENB: usize = 0x36;
const OFF_NRDYENB: usize = 0x38;
const OFF_BEMPENB: usize = 0x3A;
const OFF_INTSTS0: usize = 0x40;
const OFF_INTSTS1: usize = 0x42;
const OFF_BRDYSTS: usize = 0x46;
const OFF_NRDYSTS: usize = 0x48;
const OFF_BEMPSTS: usize = 0x4A;
const OFF_FRMNUM: usize = 0x4C;
const OFF_USBADDR: usize = 0x50;
const OFF_USBREQ: usize = 0x54;
const OFF_USBVAL: usize = 0x56;
const OFF_USBINDX: usize = 0x58;
const OFF_USBLENG: usize = 0x5A;
const OFF_DCPCFG: usize = 0x5C;
const OFF_DCPMAXP: usize = 0x5E;
const OFF_DCPCTR: usize = 0x60;
const OFF_PIPESEL: usize = 0x64;
const OFF_PIPECFG: usize = 0x68;
const OFF_PIPEBUF: usize = 0x6A;
const OFF_PIPEMAXP: usize = 0x6C;
const OFF_PIPEPERI: usize = 0x6E;
const OFF_PIPE1CTR: usize = 0x70;
const OFF_PIPE9CTR: usize = 0x80;
const OFF_PIPE1TRE: usize = 0x90;
const OFF_PIPE5TRN: usize = 0xA2;

/// `INTSTS0` / `INTENB0` bit masks.
const INTSTS0_VBINT: u16 = 1 << 15;
const INTSTS0_DVST: u16 = 1 << 12;
const INTSTS0_CTRT: u16 = 1 << 11;
const INTSTS0_VBSTS: u16 = 1 << 7;
const INTSTS0_DVSQ_MASK: u16 = 0x0070;
const INTSTS0_VALID: u16 = 1 << 3;
const INTSTS0_CTSQ_MASK: u16 = 0x0007;
const INTSTS0_W0C_MASK: u16 = 0xF808; // VBINT, RESM, SOFR, DVST, CTRT, VALID
const INTSTS0_IRQ_MASK: u16 = 0xF800; // VBINT, RESM, SOFR, DVST, CTRT (matching INTENB0 bits 15..11)

/// `INTSTS0.DVSQ` device states (bits 6..4).
const DVSQ_POWERED: u16 = 0;
const DVSQ_DEFAULT: u16 = 1;
const DVSQ_ADDRESS: u16 = 2;
const DVSQ_CONFIGURED: u16 = 3;

/// `INTSTS0.CTSQ` control transfer stages (bits 2..0).
const CTSQ_IDLE: u16 = 0;
const CTSQ_RD_DATA: u16 = 1;
const CTSQ_RD_STATUS: u16 = 2;
const CTSQ_WR_DATA: u16 = 3;
const CTSQ_WR_STATUS: u16 = 4;
const CTSQ_WR_NODATA_STATUS: u16 = 5;

/// `DCPCTR` / `PIPEnCTR` bits.
const CTR_BSTS: u16 = 1 << 15;
const CTR_INBUFM: u16 = 1 << 14;
const CTR_ACLRM: u16 = 1 << 9;
const CTR_SQCLR: u16 = 1 << 8;
const CTR_SQSET: u16 = 1 << 7;
const CTR_SQMON: u16 = 1 << 6;
const CTR_CCPL: u16 = 1 << 2;
const CTR_PID_MASK: u16 = 0x0003;
const PID_NAK: u16 = 0;
const PID_BUF: u16 = 1;

/// `FIFOSEL` bits.
const FIFOSEL_RCNT: u16 = 1 << 15;
const FIFOSEL_REW: u16 = 1 << 14;
const FIFOSEL_MBW_SHIFT: u32 = 10;
const FIFOSEL_BIGEND: u16 = 1 << 8;
const FIFOSEL_ISEL: u16 = 1 << 5;
const FIFOSEL_CURPIPE_MASK: u16 = 0x000F;

/// `FIFOCTR` bits.
const FIFOCTR_BVAL: u16 = 1 << 15;
const FIFOCTR_BCLR: u16 = 1 << 14;
const FIFOCTR_FRDY: u16 = 1 << 13;
const FIFOCTR_DTLN_MASK: u16 = 0x0FFF;

/// `PIPECFG` bits.
const PIPECFG_DBLB: u16 = 1 << 9;
const PIPECFG_SHTNAK: u16 = 1 << 7;
const PIPECFG_DIR: u16 = 1 << 4;
const PIPECFG_EPNUM_MASK: u16 = 0x000F;

/// Result of a host-side USB packet transaction on EP0 or a Bulk/Interrupt pipe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsbHostError {
    /// Device responded with STALL on the endpoint.
    Stall,
    /// No configured pipe matches the target endpoint number & direction.
    NoEndpoint,
    /// Device is not attached or D+ pull-up is not enabled.
    Detached,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FifoPort {
    C,
    D0,
    D1,
}

impl FifoPort {
    fn sel_off(self) -> usize {
        match self {
            FifoPort::C => OFF_CFIFOSEL,
            FifoPort::D0 => OFF_D0FIFOSEL,
            FifoPort::D1 => OFF_D1FIFOSEL,
        }
    }
}

#[derive(Clone, Default)]
struct PipeBuffer {
    /// Queued OUT (host -> device) packets waiting behind `rx_cur`.
    rx_queue: VecDeque<Vec<u8>>,
    /// Active OUT packet currently exposed to CPU FIFO reads.
    rx_cur: Vec<u8>,
    /// True when `rx_cur` holds a valid packet (including 0-length packets).
    rx_valid: bool,
    /// Current read cursor within `rx_cur`.
    rx_pos: usize,
    /// CPU-side staging buffer for IN (device -> host) writes before commit.
    tx_staging: Vec<u8>,
    /// Committed IN packets ready for the host to read.
    tx_ready: VecDeque<Vec<u8>>,
}

impl PipeBuffer {
    fn clear_all(&mut self) {
        self.rx_queue.clear();
        self.rx_cur.clear();
        self.rx_valid = false;
        self.rx_pos = 0;
        self.tx_staging.clear();
        self.tx_ready.clear();
    }

    fn clear_rx(&mut self) {
        self.rx_cur.clear();
        self.rx_valid = false;
        self.rx_pos = 0;
        if let Some(next) = self.rx_queue.pop_front() {
            self.rx_cur = next;
            self.rx_valid = true;
        }
    }

    fn clear_tx_staging(&mut self) {
        self.tx_staging.clear();
    }
}

#[derive(Clone)]
pub struct Usb {
    /// 16-bit register backing store for offsets `0x00..0xFE` (`index = offset >> 1`).
    pub(crate) regs: [u16; 128],
    /// Live USB VBUS sense state (false = cable unplugged, true = host VBUS present).
    pub vbus_connected: bool,
    /// Per-pipe configuration registers for PIPE1..PIPE9 (indexed 1..=9; index 0 mirrors DCP).
    pipe_cfg: [u16; 10],
    pipe_buf: [u16; 10],
    pipe_maxp: [u16; 10],
    pipe_peri: [u16; 10],
    /// Per-pipe packet buffers (0 = DCP/EP0, 1..=9 = PIPE1..PIPE9).
    pipes: [PipeBuffer; 10],
    /// Pending `SET_CONFIGURATION` value latched on SETUP to update `DVSQ` on status completion.
    pending_set_config: Option<u8>,
}

impl Default for Usb {
    fn default() -> Self {
        Self::new()
    }
}

impl Usb {
    pub fn new() -> Self {
        let mut u = Self {
            regs: [0; 128],
            vbus_connected: false,
            pipe_cfg: [0; 10],
            pipe_buf: [0; 10],
            pipe_maxp: [0; 10],
            pipe_peri: [0; 10],
            pipes: std::array::from_fn(|_| PipeBuffer::default()),
            pending_set_config: None,
        };
        u.regs[OFF_DCPMAXP >> 1] = 0x0040; // Default EP0 max packet size = 64 bytes
        u.pipe_maxp[0] = 0x0040;
        u.update_all_pipe_status();
        u
    }

    pub fn reset(&mut self) {
        let vbus = self.vbus_connected;
        *self = Self::new();
        self.vbus_connected = vbus;
        self.refresh_status();
    }

    /// Updates live VBUS attachment state and latches `INTSTS0.VBINT` on any edge.
    pub fn set_vbus(&mut self, connected: bool) {
        if self.vbus_connected != connected {
            self.vbus_connected = connected;
            self.regs[OFF_INTSTS0 >> 1] |= INTSTS0_VBINT;
            if !connected {
                self.set_dvsq(DVSQ_POWERED);
                self.set_ctsq(CTSQ_IDLE);
                self.regs[OFF_INTSTS0 >> 1] &= !INTSTS0_VALID;
                self.regs[OFF_USBADDR >> 1] = 0;
                for p in &mut self.pipes {
                    p.clear_all();
                }
            }
        }
        self.refresh_status();
    }

    /// Returns true when VBUS is present and the device has enabled `SYSCFG.USBE` and `SYSCFG.DPRPU`.
    pub fn is_pulled_up(&self) -> bool {
        let syscfg = self.regs[OFF_SYSCFG >> 1];
        self.vbus_connected && (syscfg & 0x0001) != 0 && (syscfg & 0x0010) != 0
    }

    /// Returns current `USBADDR` (0..=127).
    pub fn device_address(&self) -> u8 {
        (self.regs[OFF_USBADDR >> 1] & 0x007F) as u8
    }

    /// Returns current `INTSTS0.DVSQ` (0=Powered, 1=Default, 2=Address, 3=Configured).
    pub fn device_state(&self) -> u8 {
        ((self.regs[OFF_INTSTS0 >> 1] & INTSTS0_DVSQ_MASK) >> 4) as u8
    }

    /// Returns configured EP0 maximum packet size (typically 64).
    pub fn dcp_max_packet_size(&self) -> usize {
        let mxps = (self.regs[OFF_DCPMAXP >> 1] & 0x007F) as usize;
        if mxps == 0 { 64 } else { mxps }
    }

    fn pipe_max_packet_size(&self, pipe: usize) -> usize {
        if pipe == 0 {
            return self.dcp_max_packet_size();
        }
        let mxps = (self.pipe_maxp[pipe] & 0x07FF) as usize;
        if mxps == 0 { 64 } else { mxps }
    }

    fn pipe_is_in(&self, pipe: usize, port: Option<FifoPort>) -> bool {
        if pipe == 0 {
            if let Some(FifoPort::C) = port {
                return (self.regs[OFF_CFIFOSEL >> 1] & FIFOSEL_ISEL) != 0;
            }
            let ctsq = self.ctsq();
            if ctsq == CTSQ_RD_DATA || ctsq == CTSQ_RD_STATUS {
                return true;
            }
            if ctsq == CTSQ_WR_DATA || ctsq == CTSQ_WR_STATUS {
                return false;
            }
            return (self.regs[OFF_CFIFOSEL >> 1] & FIFOSEL_ISEL) != 0
                || (self.regs[OFF_DCPCFG >> 1] & PIPECFG_DIR) != 0;
        }
        (self.pipe_cfg[pipe] & PIPECFG_DIR) != 0
    }

    fn pipe_ctr_off(pipe: usize) -> usize {
        if pipe == 0 {
            OFF_DCPCTR
        } else {
            OFF_PIPE1CTR + (pipe - 1) * 2
        }
    }

    fn pipe_pid(&self, pipe: usize) -> u16 {
        self.regs[Self::pipe_ctr_off(pipe) >> 1] & CTR_PID_MASK
    }

    fn set_pipe_pid(&mut self, pipe: usize, pid: u16) {
        let idx = Self::pipe_ctr_off(pipe) >> 1;
        self.regs[idx] = (self.regs[idx] & !CTR_PID_MASK) | (pid & CTR_PID_MASK);
    }

    fn pipe_is_double_buffered(&self, pipe: usize) -> bool {
        pipe != 0 && (self.pipe_cfg[pipe] & PIPECFG_DBLB) != 0
    }

    fn set_dvsq(&mut self, dvsq: u16) {
        self.regs[OFF_INTSTS0 >> 1] =
            (self.regs[OFF_INTSTS0 >> 1] & !INTSTS0_DVSQ_MASK) | ((dvsq & 7) << 4);
    }

    fn ctsq(&self) -> u16 {
        self.regs[OFF_INTSTS0 >> 1] & INTSTS0_CTSQ_MASK
    }

    fn set_ctsq(&mut self, ctsq: u16) {
        self.regs[OFF_INTSTS0 >> 1] =
            (self.regs[OFF_INTSTS0 >> 1] & !INTSTS0_CTSQ_MASK) | (ctsq & INTSTS0_CTSQ_MASK);
    }

    fn refresh_status(&mut self) {
        let syscfg = self.regs[OFF_SYSCFG >> 1];
        let usbe = (syscfg & 0x0001) != 0;
        let dprpu = (syscfg & 0x0010) != 0;
        let hse = (syscfg & 0x0080) != 0;

        if self.vbus_connected {
            self.regs[OFF_INTSTS0 >> 1] |= INTSTS0_VBSTS;
            if usbe && dprpu {
                self.regs[OFF_SYSSTS >> 1] = (self.regs[OFF_SYSSTS >> 1] & !3) | 1; // J-state
                let speed = if hse { 3 } else { 2 }; // High-Speed or Full-Speed
                self.regs[OFF_DVSTCTR >> 1] = (self.regs[OFF_DVSTCTR >> 1] & !7) | speed;
            } else {
                self.regs[OFF_SYSSTS >> 1] &= !3;
                self.regs[OFF_DVSTCTR >> 1] &= !7;
            }
        } else {
            self.regs[OFF_INTSTS0 >> 1] &= !INTSTS0_VBSTS;
            self.regs[OFF_SYSSTS >> 1] &= !3;
            self.regs[OFF_DVSTCTR >> 1] &= !7;
        }
        self.update_all_pipe_status();
    }

    fn update_pipe_status(&mut self, pipe: usize) {
        let idx = Self::pipe_ctr_off(pipe) >> 1;
        let mut ctr = self.regs[idx];
        let is_in = self.pipe_is_in(pipe, if pipe == 0 { Some(FifoPort::C) } else { None });
        let max_tx_bufs = if self.pipe_is_double_buffered(pipe) {
            2
        } else {
            1
        };

        let bsts = if is_in {
            self.pipes[pipe].tx_ready.len() < max_tx_bufs
        } else {
            self.pipes[pipe].rx_valid
        };
        if bsts {
            ctr |= CTR_BSTS;
        } else {
            ctr &= !CTR_BSTS;
        }
        if pipe != 0 {
            if is_in && !self.pipes[pipe].tx_ready.is_empty() {
                ctr |= CTR_INBUFM;
            } else {
                ctr &= !CTR_INBUFM;
            }
        }
        self.regs[idx] = ctr;
    }

    fn update_all_pipe_status(&mut self) {
        for p in 0..10 {
            self.update_pipe_status(p);
        }
    }

    /// Commits the CPU's TX staging buffer for `pipe` into `tx_ready`.
    fn commit_tx_packet(&mut self, pipe: usize) {
        let pkt = std::mem::take(&mut self.pipes[pipe].tx_staging);
        self.pipes[pipe].tx_ready.push_back(pkt);
        self.update_pipe_status(pipe);
    }

    /// Returns true when any enabled USB interrupt status bit is active (routes to INTC `0xA20`).
    pub fn is_irq_pending(&self) -> bool {
        let intenb0 = self.regs[OFF_INTENB0 >> 1];
        let intsts0 = self.regs[OFF_INTSTS0 >> 1];
        if (intenb0 & intsts0 & INTSTS0_IRQ_MASK) != 0 {
            return true;
        }
        if (self.regs[OFF_INTENB1 >> 1] & self.regs[OFF_INTSTS1 >> 1]) != 0 {
            return true;
        }
        if (intenb0 & (1 << 8)) != 0
            && (self.regs[OFF_BRDYENB >> 1] & self.regs[OFF_BRDYSTS >> 1]) != 0
        {
            return true;
        }
        if (intenb0 & (1 << 9)) != 0
            && (self.regs[OFF_NRDYENB >> 1] & self.regs[OFF_NRDYSTS >> 1]) != 0
        {
            return true;
        }
        if (intenb0 & (1 << 10)) != 0
            && (self.regs[OFF_BEMPENB >> 1] & self.regs[OFF_BEMPSTS >> 1]) != 0
        {
            return true;
        }
        false
    }

    // -----------------------------------------------------------------------
    // Host-side simulation interface (used by `usb_host::VirtualUsbHost`)
    // -----------------------------------------------------------------------

    /// Issues a USB Bus Reset from the virtual host:
    /// clears device address & pipe state, transitions `DVSQ` to Default (`1`),
    /// sets `DVSTCTR.RHST`, and asserts `INTSTS0.DVST`.
    pub fn host_bus_reset(&mut self) -> Result<(), UsbHostError> {
        if !self.is_pulled_up() {
            return Err(UsbHostError::Detached);
        }
        self.regs[OFF_USBADDR >> 1] = 0;
        self.regs[OFF_BRDYSTS >> 1] = 0;
        self.regs[OFF_NRDYSTS >> 1] = 0;
        self.regs[OFF_BEMPSTS >> 1] = 0;
        self.pending_set_config = None;
        for p in 0..10 {
            self.pipes[p].clear_all();
            let idx = Self::pipe_ctr_off(p) >> 1;
            self.regs[idx] &= !(CTR_PID_MASK | CTR_CCPL | CTR_SQMON);
        }
        self.set_dvsq(DVSQ_DEFAULT);
        self.set_ctsq(CTSQ_IDLE);
        self.regs[OFF_INTSTS0 >> 1] &= !INTSTS0_VALID;
        self.regs[OFF_INTSTS0 >> 1] |= INTSTS0_DVST;
        self.refresh_status();
        Ok(())
    }

    /// Advances the USB 1 ms frame counter (`FRMNUM` bits 10..0).
    pub fn host_advance_frame(&mut self) {
        let cur = self.regs[OFF_FRMNUM >> 1] & 0x07FF;
        let next = (cur + 1) & 0x07FF;
        self.regs[OFF_FRMNUM >> 1] = (self.regs[OFF_FRMNUM >> 1] & !0x07FF) | next;
    }

    /// Delivers an 8-byte USB SETUP packet from the host to EP0 (`DCP`).
    ///
    /// Per the Renesas SH7305 USB20F hardware specification, standard `SET_ADDRESS`
    /// (`bmRequestType == 0x00, bRequest == 0x05`) is processed automatically by hardware:
    /// `USBADDR` is updated, `DVSQ` transitions to Address (`2`) (or Default if address 0),
    /// and `INTSTS0.DVST` is asserted without triggering `VALID`/`CTRT`.
    /// Returns `Ok(true)` if handled automatically by hardware (`SET_ADDRESS`), or
    /// `Ok(false)` if delivered to firmware (`VALID` + `CTRT`).
    pub fn host_send_setup(
        &mut self,
        bm_request_type: u8,
        b_request: u8,
        w_value: u16,
        w_index: u16,
        w_length: u16,
    ) -> Result<bool, UsbHostError> {
        if !self.is_pulled_up() {
            return Err(UsbHostError::Detached);
        }

        // Hardware-handled SET_ADDRESS on Renesas SH7305 USB 2.0 Function Controller
        if bm_request_type == 0x00 && b_request == 0x05 && w_length == 0 {
            let addr = w_value & 0x007F;
            self.regs[OFF_USBADDR >> 1] = (self.regs[OFF_USBADDR >> 1] & !0x007F) | addr;
            self.set_dvsq(if addr != 0 {
                DVSQ_ADDRESS
            } else {
                DVSQ_DEFAULT
            });
            self.set_ctsq(CTSQ_IDLE);
            self.regs[OFF_INTSTS0 >> 1] |= INTSTS0_DVST;
            return Ok(true);
        }

        self.regs[OFF_USBREQ >> 1] = ((b_request as u16) << 8) | (bm_request_type as u16);
        self.regs[OFF_USBVAL >> 1] = w_value;
        self.regs[OFF_USBINDX >> 1] = w_index;
        self.regs[OFF_USBLENG >> 1] = w_length;

        // Track SET_CONFIGURATION so DVSQ transitions cleanly when firmware sets CCPL=1.
        if bm_request_type == 0x00 && b_request == 0x09 && w_length == 0 {
            self.pending_set_config = Some((w_value & 0xFF) as u8);
        } else {
            self.pending_set_config = None;
        }

        // Reset DCP buffers & PID=NAK, CCPL=0, DATA1 toggle for upcoming data/status stage
        self.pipes[0].clear_all();
        self.regs[OFF_DCPCTR >> 1] =
            (self.regs[OFF_DCPCTR >> 1] & !(CTR_PID_MASK | CTR_CCPL)) | CTR_SQMON;
        self.regs[OFF_BRDYSTS >> 1] &= !1;
        self.regs[OFF_BEMPSTS >> 1] &= !1;

        let ctsq = if w_length == 0 {
            CTSQ_WR_NODATA_STATUS
        } else if (bm_request_type & 0x80) != 0 {
            CTSQ_RD_DATA
        } else {
            CTSQ_WR_DATA
        };
        self.set_ctsq(ctsq);
        self.regs[OFF_INTSTS0 >> 1] |= INTSTS0_VALID | INTSTS0_CTRT;
        self.update_pipe_status(0);
        Ok(false)
    }

    /// Polls EP0 (DCP) for one IN data packet during a Control Read Data stage.
    /// Returns `Ok(Some(pkt))` when a packet is transmitted, `Ok(None)` on NAK (not ready yet),
    /// or `Err(Stall)` if firmware stalled EP0.
    pub fn host_control_in_packet(&mut self) -> Result<Option<Vec<u8>>, UsbHostError> {
        if !self.is_pulled_up() {
            return Err(UsbHostError::Detached);
        }
        let pid = self.pipe_pid(0);
        if pid >= 2 {
            self.set_ctsq(CTSQ_IDLE);
            return Err(UsbHostError::Stall);
        }
        if pid != PID_BUF {
            return Ok(None);
        }
        let Some(pkt) = self.pipes[0].tx_ready.pop_front() else {
            return Ok(None);
        };
        // Toggle DATA0/DATA1
        self.regs[OFF_DCPCTR >> 1] ^= CTR_SQMON;
        if self.pipes[0].tx_ready.is_empty() {
            self.regs[OFF_BEMPSTS >> 1] |= 1;
        }
        self.regs[OFF_BRDYSTS >> 1] |= 1;
        self.update_pipe_status(0);
        Ok(Some(pkt))
    }

    /// Delivers one OUT data packet to EP0 (DCP) during a Control Write Data stage.
    /// Returns `Ok(true)` if accepted, `Ok(false)` on NAK, or `Err(Stall)`.
    pub fn host_control_out_packet(&mut self, data: &[u8]) -> Result<bool, UsbHostError> {
        if !self.is_pulled_up() {
            return Err(UsbHostError::Detached);
        }
        let pid = self.pipe_pid(0);
        if pid >= 2 {
            self.set_ctsq(CTSQ_IDLE);
            return Err(UsbHostError::Stall);
        }
        if pid != PID_BUF || self.pipes[0].rx_valid {
            return Ok(false);
        }
        self.pipes[0].rx_cur = data.to_vec();
        self.pipes[0].rx_valid = true;
        self.pipes[0].rx_pos = 0;
        self.regs[OFF_DCPCTR >> 1] ^= CTR_SQMON;
        if (self.regs[OFF_DCPCFG >> 1] & PIPECFG_SHTNAK) != 0
            && data.len() < self.dcp_max_packet_size()
        {
            self.set_pipe_pid(0, PID_NAK);
        }
        self.regs[OFF_BRDYSTS >> 1] |= 1;
        self.update_pipe_status(0);
        Ok(true)
    }

    /// Returns true if EP0 has unread RX data still waiting for firmware to drain.
    pub fn host_control_out_pending(&self) -> bool {
        self.pipes[0].rx_valid
    }

    /// Advances EP0 to the Control Read Status stage (`CTSQ = 2`) if still in Read Data (`1`),
    /// or Control Write Status stage (`CTSQ = 4`) if still in Write Data (`3`).
    pub fn host_enter_control_status(&mut self) {
        match self.ctsq() {
            CTSQ_RD_DATA => {
                self.set_ctsq(CTSQ_RD_STATUS);
                self.regs[OFF_INTSTS0 >> 1] |= INTSTS0_CTRT;
            }
            CTSQ_WR_DATA => {
                self.set_ctsq(CTSQ_WR_STATUS);
                self.regs[OFF_INTSTS0 >> 1] |= INTSTS0_CTRT;
            }
            _ => {}
        }
    }

    /// Polls completion of the EP0 Control Status stage (`CCPL == 1 && PID == BUF`).
    /// Returns `Ok(true)` when status completes, `Ok(false)` on NAK, or `Err(Stall)`.
    pub fn host_poll_control_status(&mut self) -> Result<bool, UsbHostError> {
        if !self.is_pulled_up() {
            return Err(UsbHostError::Detached);
        }
        let ctr = self.regs[OFF_DCPCTR >> 1];
        let pid = ctr & CTR_PID_MASK;
        if pid >= 2 {
            self.regs[OFF_DCPCTR >> 1] &= !CTR_CCPL;
            self.set_ctsq(CTSQ_IDLE);
            return Err(UsbHostError::Stall);
        }
        let ccpl = (ctr & CTR_CCPL) != 0;
        if ccpl && pid == PID_BUF {
            self.regs[OFF_DCPCTR >> 1] &= !(CTR_CCPL | CTR_PID_MASK);
            self.set_ctsq(CTSQ_IDLE);
            if let Some(cfg_val) = self.pending_set_config.take() {
                self.set_dvsq(if cfg_val != 0 {
                    DVSQ_CONFIGURED
                } else {
                    DVSQ_ADDRESS
                });
                self.regs[OFF_INTSTS0 >> 1] |= INTSTS0_DVST;
            }
            self.update_pipe_status(0);
            return Ok(true);
        }
        Ok(false)
    }

    /// Finds the configured pipe index (`1..=9`) matching USB endpoint number and direction.
    pub fn find_pipe(&self, ep_num: u8, dir_in: bool) -> Option<usize> {
        let ep = (ep_num & 0x0F) as u16;
        if ep == 0 {
            return None;
        }
        for (p, &cfg) in self.pipe_cfg.iter().enumerate().skip(1) {
            let pipe_type = (cfg >> 14) & 3;
            let pipe_dir = (cfg & PIPECFG_DIR) != 0;
            let pipe_ep = cfg & PIPECFG_EPNUM_MASK;
            if pipe_type != 0 && pipe_ep == ep && pipe_dir == dir_in {
                return Some(p);
            }
        }
        None
    }

    /// Returns the configured max packet size for a non-zero endpoint, if configured.
    pub fn endpoint_max_packet_size(&self, ep_num: u8, dir_in: bool) -> Option<usize> {
        self.find_pipe(ep_num, dir_in)
            .map(|p| self.pipe_max_packet_size(p))
    }

    /// Delivers one OUT packet from the host to a configured OUT endpoint (`1..=15`).
    /// Returns `Ok(true)` if accepted, `Ok(false)` on NAK (pipe busy or PID=NAK),
    /// `Err(Stall)` if stalled, or `Err(NoEndpoint)` if no pipe matches.
    pub fn host_bulk_out_packet(&mut self, ep_num: u8, data: &[u8]) -> Result<bool, UsbHostError> {
        if !self.is_pulled_up() {
            return Err(UsbHostError::Detached);
        }
        let Some(p) = self.find_pipe(ep_num, false) else {
            return Err(UsbHostError::NoEndpoint);
        };
        let pid = self.pipe_pid(p);
        if pid >= 2 {
            return Err(UsbHostError::Stall);
        }
        if pid != PID_BUF {
            return Ok(false);
        }
        let dblb = self.pipe_is_double_buffered(p);
        if self.pipes[p].rx_valid && (!dblb || !self.pipes[p].rx_queue.is_empty()) {
            return Ok(false);
        }

        if !self.pipes[p].rx_valid {
            self.pipes[p].rx_cur = data.to_vec();
            self.pipes[p].rx_valid = true;
            self.pipes[p].rx_pos = 0;
        } else {
            self.pipes[p].rx_queue.push_back(data.to_vec());
        }

        let ctr_idx = Self::pipe_ctr_off(p) >> 1;
        self.regs[ctr_idx] ^= CTR_SQMON;

        let maxp = self.pipe_max_packet_size(p);
        let short_pkt = data.len() < maxp;
        if short_pkt && (self.pipe_cfg[p] & PIPECFG_SHTNAK) != 0 {
            self.set_pipe_pid(p, PID_NAK);
        }

        // Decrement PIPE1..5 transaction counter if TRENB (bit 9) is enabled.
        if (1..=5).contains(&p) {
            let tre_idx = (OFF_PIPE1TRE + (p - 1) * 4) >> 1;
            let trn_idx = tre_idx + 1;
            if (self.regs[tre_idx] & (1 << 9)) != 0 && self.regs[trn_idx] > 0 {
                self.regs[trn_idx] -= 1;
                if self.regs[trn_idx] == 0 {
                    self.set_pipe_pid(p, PID_NAK);
                }
            }
        }

        self.regs[OFF_BRDYSTS >> 1] |= 1 << p;
        self.update_pipe_status(p);
        Ok(true)
    }

    /// Polls one IN packet from a configured IN endpoint (`1..=15`).
    /// Returns `Ok(Some(pkt))` when data is ready, `Ok(None)` on NAK,
    /// `Err(Stall)` if stalled, or `Err(NoEndpoint)` if no pipe matches.
    pub fn host_bulk_in_packet(&mut self, ep_num: u8) -> Result<Option<Vec<u8>>, UsbHostError> {
        if !self.is_pulled_up() {
            return Err(UsbHostError::Detached);
        }
        let Some(p) = self.find_pipe(ep_num, true) else {
            return Err(UsbHostError::NoEndpoint);
        };
        let pid = self.pipe_pid(p);
        if pid >= 2 {
            return Err(UsbHostError::Stall);
        }
        if pid != PID_BUF {
            return Ok(None);
        }
        let Some(pkt) = self.pipes[p].tx_ready.pop_front() else {
            return Ok(None);
        };

        let ctr_idx = Self::pipe_ctr_off(p) >> 1;
        self.regs[ctr_idx] ^= CTR_SQMON;

        if self.pipes[p].tx_ready.is_empty() {
            self.regs[OFF_BEMPSTS >> 1] |= 1 << p;
        }
        self.regs[OFF_BRDYSTS >> 1] |= 1 << p;
        self.update_pipe_status(p);
        Ok(Some(pkt))
    }

    // -----------------------------------------------------------------------
    // FIFO port helpers (CFIFO / D0FIFO / D1FIFO)
    // -----------------------------------------------------------------------

    fn fifo_port_for_offset(off: usize) -> Option<FifoPort> {
        match off & !3 {
            OFF_CFIFO => Some(FifoPort::C),
            OFF_D0FIFO => Some(FifoPort::D0),
            OFF_D1FIFO => Some(FifoPort::D1),
            _ => None,
        }
    }

    fn fifo_pipe(&self, port: FifoPort) -> usize {
        let p = (self.regs[port.sel_off() >> 1] & FIFOSEL_CURPIPE_MASK) as usize;
        if p < 10 { p } else { 0 }
    }

    fn fifo_ctr_value(&self, port: FifoPort) -> u16 {
        let sel = self.regs[port.sel_off() >> 1];
        let pipe = (sel & FIFOSEL_CURPIPE_MASK) as usize;
        if pipe >= 10 {
            return 0;
        }
        let is_in = self.pipe_is_in(pipe, Some(port));
        let max_tx_bufs = if self.pipe_is_double_buffered(pipe) {
            2
        } else {
            1
        };
        let frdy = if is_in {
            self.pipes[pipe].tx_ready.len() < max_tx_bufs
        } else {
            self.pipes[pipe].rx_valid
        };

        let mut ctr = 0u16;
        if frdy {
            ctr |= FIFOCTR_FRDY;
        }
        if !is_in && self.pipes[pipe].rx_valid {
            let dtln = if (sel & FIFOSEL_RCNT) != 0 {
                self.pipes[pipe]
                    .rx_cur
                    .len()
                    .saturating_sub(self.pipes[pipe].rx_pos)
            } else {
                self.pipes[pipe].rx_cur.len()
            };
            ctr |= (dtln as u16) & FIFOCTR_DTLN_MASK;
        }
        ctr
    }

    fn write_fifo_ctr(&mut self, port: FifoPort, value: u16) {
        let pipe = self.fifo_pipe(port);
        let is_in = self.pipe_is_in(pipe, Some(port));

        if (value & FIFOCTR_BCLR) != 0 {
            if is_in {
                self.pipes[pipe].clear_tx_staging();
            } else {
                self.pipes[pipe].clear_rx();
                if self.pipes[pipe].rx_valid {
                    self.regs[OFF_BRDYSTS >> 1] |= 1 << pipe;
                }
            }
            self.update_pipe_status(pipe);
        }
        if (value & FIFOCTR_BVAL) != 0 && is_in {
            self.commit_tx_packet(pipe);
        }
    }

    fn fifo_read_bytes(&mut self, port: FifoPort, count: usize) -> [u8; 4] {
        let pipe = self.fifo_pipe(port);
        let mut out = [0u8; 4];
        if !self.pipes[pipe].rx_valid {
            return out;
        }
        let mut consumed = 0usize;
        while consumed < count && self.pipes[pipe].rx_pos < self.pipes[pipe].rx_cur.len() {
            out[consumed] = self.pipes[pipe].rx_cur[self.pipes[pipe].rx_pos];
            self.pipes[pipe].rx_pos += 1;
            consumed += 1;
        }
        if self.pipes[pipe].rx_pos >= self.pipes[pipe].rx_cur.len() {
            // Finished reading this packet: retire and promote next queued packet if present.
            self.pipes[pipe].clear_rx();
            if self.pipes[pipe].rx_valid {
                self.regs[OFF_BRDYSTS >> 1] |= 1 << pipe;
            }
            self.update_pipe_status(pipe);
        }
        out
    }

    fn fifo_write_bytes(&mut self, port: FifoPort, bytes: &[u8]) {
        let pipe = self.fifo_pipe(port);
        if !self.pipe_is_in(pipe, Some(port)) {
            return;
        }
        let maxp = self.pipe_max_packet_size(pipe);
        for &b in bytes {
            self.pipes[pipe].tx_staging.push(b);
            if self.pipes[pipe].tx_staging.len() >= maxp {
                self.commit_tx_packet(pipe);
            }
        }
        self.update_pipe_status(pipe);
    }

    fn fifo_mbw_bytes(&self, port: FifoPort) -> usize {
        match (self.regs[port.sel_off() >> 1] >> FIFOSEL_MBW_SHIFT) & 3 {
            0 => 1,
            1 => 2,
            2 => 4,
            _ => 2,
        }
    }

    fn fifo_bigend(&self, port: FifoPort) -> bool {
        (self.regs[port.sel_off() >> 1] & FIFOSEL_BIGEND) != 0
    }

    // -----------------------------------------------------------------------
    // CPU MMIO interface (`0xA4D8_0000..=0xA4D8_00FF`)
    // -----------------------------------------------------------------------

    pub fn read16(&mut self, offset: u32) -> u16 {
        let off = (offset & 0xFE) as usize;
        if let Some(port) = Self::fifo_port_for_offset(off) {
            let mbw = self.fifo_mbw_bytes(port).min(2);
            let b = self.fifo_read_bytes(port, mbw);
            return if mbw == 1 {
                if self.fifo_bigend(port) {
                    (b[0] as u16) << 8
                } else {
                    b[0] as u16
                }
            } else if self.fifo_bigend(port) {
                u16::from_be_bytes([b[0], b[1]])
            } else {
                u16::from_le_bytes([b[0], b[1]])
            };
        }

        let idx = (off >> 1) & 0x7F;
        match off {
            OFF_CFIFOCTR => self.fifo_ctr_value(FifoPort::C),
            OFF_D0FIFOCTR => self.fifo_ctr_value(FifoPort::D0),
            OFF_D1FIFOCTR => self.fifo_ctr_value(FifoPort::D1),
            OFF_INTSTS0 => {
                let mut v = self.regs[idx] & !0x0700;
                if (self.regs[OFF_BRDYSTS >> 1] & self.regs[OFF_BRDYENB >> 1]) != 0 {
                    v |= 1 << 8;
                }
                if (self.regs[OFF_NRDYSTS >> 1] & self.regs[OFF_NRDYENB >> 1]) != 0 {
                    v |= 1 << 9;
                }
                if (self.regs[OFF_BEMPSTS >> 1] & self.regs[OFF_BEMPENB >> 1]) != 0 {
                    v |= 1 << 10;
                }
                v
            }
            OFF_PIPECFG => {
                let p = (self.regs[OFF_PIPESEL >> 1] & 0x0F) as usize;
                if (1..=9).contains(&p) {
                    self.pipe_cfg[p]
                } else {
                    0
                }
            }
            OFF_PIPEBUF => {
                let p = (self.regs[OFF_PIPESEL >> 1] & 0x0F) as usize;
                if (1..=9).contains(&p) {
                    self.pipe_buf[p]
                } else {
                    0
                }
            }
            OFF_PIPEMAXP => {
                let p = (self.regs[OFF_PIPESEL >> 1] & 0x0F) as usize;
                if (1..=9).contains(&p) {
                    self.pipe_maxp[p]
                } else {
                    0
                }
            }
            OFF_PIPEPERI => {
                let p = (self.regs[OFF_PIPESEL >> 1] & 0x0F) as usize;
                if (1..=9).contains(&p) {
                    self.pipe_peri[p]
                } else {
                    0
                }
            }
            OFF_DCPCTR => {
                self.update_pipe_status(0);
                self.regs[idx]
            }
            OFF_PIPE1CTR..=OFF_PIPE9CTR => {
                let p = ((off - OFF_PIPE1CTR) >> 1) + 1;
                self.update_pipe_status(p);
                self.regs[idx]
            }
            _ => self.regs[idx],
        }
    }

    pub fn write16(&mut self, offset: u32, value: u16) {
        let off = (offset & 0xFE) as usize;

        if let Some(port) = Self::fifo_port_for_offset(off) {
            let mbw = self.fifo_mbw_bytes(port).min(2);
            if mbw == 1 {
                let byte = if self.fifo_bigend(port) {
                    (value >> 8) as u8
                } else {
                    value as u8
                };
                self.fifo_write_bytes(port, &[byte]);
            } else {
                let bytes = if self.fifo_bigend(port) {
                    value.to_be_bytes()
                } else {
                    value.to_le_bytes()
                };
                self.fifo_write_bytes(port, &bytes);
            }
            return;
        }

        let idx = (off >> 1) & 0x7F;
        match off {
            OFF_SYSCFG => {
                self.regs[idx] = value;
                self.refresh_status();
            }
            OFF_BUSWAIT => {
                self.regs[idx] = value & 0x000F;
            }
            OFF_SYSSTS => {} // Read-only line status
            OFF_DVSTCTR => {
                // RHST (bits 2..0) is hardware-managed read-only status
                self.regs[idx] = (value & !0x0007) | (self.regs[idx] & 0x0007);
            }
            OFF_CFIFOSEL | OFF_D0FIFOSEL | OFF_D1FIFOSEL => {
                let port = match off {
                    OFF_CFIFOSEL => FifoPort::C,
                    OFF_D0FIFOSEL => FifoPort::D0,
                    _ => FifoPort::D1,
                };
                // REW (bit 14) is self-clearing and rewinds the active FIFO pointer.
                if (value & FIFOSEL_REW) != 0 {
                    let pipe = (value & FIFOSEL_CURPIPE_MASK) as usize;
                    if pipe < 10 {
                        self.pipes[pipe].rx_pos = 0;
                        self.pipes[pipe].tx_staging.clear();
                    }
                }
                self.regs[idx] = value & !FIFOSEL_REW;
                let pipe = self.fifo_pipe(port);
                self.update_pipe_status(pipe);
            }
            OFF_CFIFOCTR => self.write_fifo_ctr(FifoPort::C, value),
            OFF_D0FIFOCTR => self.write_fifo_ctr(FifoPort::D0, value),
            OFF_D1FIFOCTR => self.write_fifo_ctr(FifoPort::D1, value),
            OFF_INTSTS0 => {
                // W0C for bits 15..11 and bit 3 (VALID); preserve read-only status bits
                let cleared = (self.regs[idx] & INTSTS0_W0C_MASK) & value;
                self.regs[idx] = cleared | (self.regs[idx] & !INTSTS0_W0C_MASK);
            }
            OFF_INTSTS1 | OFF_BRDYSTS | OFF_NRDYSTS | OFF_BEMPSTS => {
                // Write-0-to-clear status flags
                self.regs[idx] &= value;
            }
            OFF_FRMNUM | OFF_USBADDR | OFF_USBREQ | OFF_USBVAL | OFF_USBINDX | OFF_USBLENG => {
                // Read-only hardware-managed USB request / frame / address registers
            }
            OFF_DCPCFG => {
                self.regs[idx] = value;
                self.pipe_cfg[0] = value;
                self.update_pipe_status(0);
            }
            OFF_DCPMAXP => {
                self.regs[idx] = value;
                self.pipe_maxp[0] = value;
            }
            OFF_DCPCTR => {
                let mut cur = self.regs[idx];
                // Update PID (bits 1..0) and CCPL (bit 2; software can only set CCPL=1).
                cur = (cur & !CTR_PID_MASK) | (value & CTR_PID_MASK);
                if (value & CTR_CCPL) != 0 {
                    cur |= CTR_CCPL;
                }
                if (value & CTR_SQCLR) != 0 {
                    cur &= !CTR_SQMON;
                }
                if (value & CTR_SQSET) != 0 {
                    cur |= CTR_SQMON;
                }
                // Keep writable control bits outside RO/W1 bits
                let writable_misc = 0x1818; // SUREQ/SUREQCLR/CSSTS/CSCLR/etc.
                cur = (cur & !writable_misc) | (value & writable_misc);
                self.regs[idx] = cur;
                self.update_pipe_status(0);
            }
            OFF_PIPESEL => {
                self.regs[idx] = value & 0x000F;
            }
            OFF_PIPECFG => {
                let p = (self.regs[OFF_PIPESEL >> 1] & 0x0F) as usize;
                if (1..=9).contains(&p) {
                    self.pipe_cfg[p] = value;
                    self.update_pipe_status(p);
                }
            }
            OFF_PIPEBUF => {
                let p = (self.regs[OFF_PIPESEL >> 1] & 0x0F) as usize;
                if (1..=9).contains(&p) {
                    self.pipe_buf[p] = value;
                }
            }
            OFF_PIPEMAXP => {
                let p = (self.regs[OFF_PIPESEL >> 1] & 0x0F) as usize;
                if (1..=9).contains(&p) {
                    self.pipe_maxp[p] = value;
                }
            }
            OFF_PIPEPERI => {
                let p = (self.regs[OFF_PIPESEL >> 1] & 0x0F) as usize;
                if (1..=9).contains(&p) {
                    self.pipe_peri[p] = value;
                }
            }
            OFF_PIPE1CTR..=OFF_PIPE9CTR => {
                let p = ((off - OFF_PIPE1CTR) >> 1) + 1;
                let mut cur = self.regs[idx];
                cur = (cur & !CTR_PID_MASK) | (value & CTR_PID_MASK);
                if (value & CTR_ACLRM) != 0 {
                    cur |= CTR_ACLRM;
                    self.pipes[p].clear_all();
                    self.regs[OFF_BRDYSTS >> 1] &= !(1 << p);
                    self.regs[OFF_BEMPSTS >> 1] &= !(1 << p);
                } else {
                    cur &= !CTR_ACLRM;
                }
                if (value & CTR_SQCLR) != 0 {
                    cur &= !CTR_SQMON;
                }
                if (value & CTR_SQSET) != 0 {
                    cur |= CTR_SQMON;
                }
                // Preserve ATREPM (bit 10)
                cur = (cur & !(1 << 10)) | (value & (1 << 10));
                self.regs[idx] = cur;
                self.update_pipe_status(p);
            }
            OFF_PIPE1TRE..=OFF_PIPE5TRN => {
                let rel = off - OFF_PIPE1TRE;
                if (rel & 2) == 0 {
                    // PIPEnTRE: bit 8 = TRCLR (clears TRN), bit 9 = TRENB
                    if (value & (1 << 8)) != 0 {
                        self.regs[idx + 1] = 0;
                    }
                    self.regs[idx] = value & (1 << 9);
                } else {
                    self.regs[idx] = value;
                }
            }
            _ => {
                self.regs[idx] = value;
            }
        }
    }

    pub fn read8(&mut self, offset: u32) -> u8 {
        let off = (offset & 0xFF) as usize;
        if let Some(port) = Self::fifo_port_for_offset(off) {
            return self.fifo_read_bytes(port, 1)[0];
        }
        let w = self.read16(offset & !1);
        if (offset & 1) == 0 {
            (w >> 8) as u8
        } else {
            w as u8
        }
    }

    pub fn write8(&mut self, offset: u32, value: u8) {
        let off = (offset & 0xFF) as usize;
        if let Some(port) = Self::fifo_port_for_offset(off) {
            self.fifo_write_bytes(port, &[value]);
            return;
        }
        let aligned = offset & !1;
        let cur = self.read16(aligned);
        let next = if (offset & 1) == 0 {
            (cur & 0x00FF) | ((value as u16) << 8)
        } else {
            (cur & 0xFF00) | (value as u16)
        };
        self.write16(aligned, next);
    }

    pub fn read32(&mut self, offset: u32) -> u32 {
        let off = (offset & 0xFC) as usize;
        if let Some(port) = Self::fifo_port_for_offset(off) {
            let mbw = self.fifo_mbw_bytes(port).min(4);
            let b = self.fifo_read_bytes(port, mbw);
            return match mbw {
                1 => {
                    if self.fifo_bigend(port) {
                        (b[0] as u32) << 24
                    } else {
                        b[0] as u32
                    }
                }
                2 => {
                    let w = if self.fifo_bigend(port) {
                        u16::from_be_bytes([b[0], b[1]])
                    } else {
                        u16::from_le_bytes([b[0], b[1]])
                    };
                    if self.fifo_bigend(port) {
                        (w as u32) << 16
                    } else {
                        w as u32
                    }
                }
                _ => {
                    if self.fifo_bigend(port) {
                        u32::from_be_bytes(b)
                    } else {
                        u32::from_le_bytes(b)
                    }
                }
            };
        }
        let hi = self.read16(offset) as u32;
        let lo = if offset + 2 < 0x100 {
            self.read16(offset + 2) as u32
        } else {
            0
        };
        (hi << 16) | lo
    }

    pub fn write32(&mut self, offset: u32, value: u32) {
        let off = (offset & 0xFC) as usize;
        if let Some(port) = Self::fifo_port_for_offset(off) {
            let mbw = self.fifo_mbw_bytes(port).min(4);
            match mbw {
                1 => {
                    let b = if self.fifo_bigend(port) {
                        (value >> 24) as u8
                    } else {
                        value as u8
                    };
                    self.fifo_write_bytes(port, &[b]);
                }
                2 => {
                    let w = if self.fifo_bigend(port) {
                        (value >> 16) as u16
                    } else {
                        value as u16
                    };
                    let bytes = if self.fifo_bigend(port) {
                        w.to_be_bytes()
                    } else {
                        w.to_le_bytes()
                    };
                    self.fifo_write_bytes(port, &bytes);
                }
                _ => {
                    let bytes = if self.fifo_bigend(port) {
                        value.to_be_bytes()
                    } else {
                        value.to_le_bytes()
                    };
                    self.fifo_write_bytes(port, &bytes);
                }
            }
            return;
        }
        self.write16(offset, (value >> 16) as u16);
        if offset + 2 < 0x100 {
            self.write16(offset + 2, value as u16);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_vbus_attach_sets_vbsts_and_raises_irq() {
        let mut usb = Usb::new();
        assert_eq!(usb.read16(0x40) & INTSTS0_VBSTS, 0);
        assert!(!usb.is_irq_pending());

        // Enable SYSCFG (SCKE | DPRPU | USBE) and VBSE interrupt
        usb.write16(0x00, 0x0411);
        usb.write16(0x30, 0x8000);
        usb.set_vbus(true);

        assert_ne!(usb.read16(0x40) & INTSTS0_VBSTS, 0);
        assert_ne!(usb.read16(0x40) & INTSTS0_VBINT, 0);
        assert_eq!(usb.read16(0x08) & 7, 2); // Full-Speed
        assert!(usb.is_irq_pending());

        // Write-0-to-clear VBINT while preserving VBSTS
        usb.write16(0x40, !INTSTS0_VBINT);
        assert_eq!(usb.read16(0x40) & INTSTS0_VBINT, 0);
        assert_ne!(usb.read16(0x40) & INTSTS0_VBSTS, 0);
        assert!(!usb.is_irq_pending());
    }

    #[test]
    fn usb_control_read_and_set_address_flow() {
        let mut usb = Usb::new();
        usb.write16(0x00, 0x0411);
        usb.write16(0x30, 0x9D00); // VBSE | DVSE | CTRE | BEMPE | BRDYE
        usb.set_vbus(true);
        usb.write16(0x40, !INTSTS0_VBINT);

        // Bus Reset -> DVSQ=Default(1), DVST asserted
        usb.host_bus_reset().unwrap();
        assert_eq!(usb.device_state(), 1);
        assert_ne!(usb.read16(0x40) & INTSTS0_DVST, 0);
        usb.write16(0x40, !INTSTS0_DVST);

        // Hardware SET_ADDRESS(7) -> USBADDR=7, DVSQ=Address(2), DVST asserted
        assert!(usb.host_send_setup(0x00, 0x05, 7, 0, 0).unwrap());
        assert_eq!(usb.device_address(), 7);
        assert_eq!(usb.device_state(), 2);
        assert_ne!(usb.read16(0x40) & INTSTS0_DVST, 0);
        usb.write16(0x40, !INTSTS0_DVST);

        // GET_DESCRIPTOR(Device, len=4)
        assert!(!usb.host_send_setup(0x80, 0x06, 0x0100, 0, 4).unwrap());
        assert_eq!(usb.read16(0x54), 0x0680);
        assert_eq!(usb.read16(0x56), 0x0100);
        assert_eq!(usb.read16(0x5A), 0x0004);
        assert_ne!(usb.read16(0x40) & INTSTS0_VALID, 0);
        assert_eq!(usb.read16(0x40) & 7, CTSQ_RD_DATA);

        // Firmware writes 4-byte response via CFIFO (16-bit LE) + BVAL + PID=BUF
        usb.write16(0x40, !(INTSTS0_VALID | INTSTS0_CTRT));
        usb.write16(0x20, 0x0420); // MBW=1 (16-bit), BIGEND=0, ISEL=1, CURPIPE=0
        assert_ne!(usb.read16(0x22) & FIFOCTR_FRDY, 0);
        usb.write16(0x14, 0x0112); // bytes 0x12, 0x01
        usb.write16(0x14, 0x0200); // bytes 0x00, 0x02
        usb.write16(0x22, FIFOCTR_BVAL);
        usb.write16(0x60, PID_BUF);

        let pkt = usb.host_control_in_packet().unwrap().unwrap();
        assert_eq!(pkt, vec![0x12, 0x01, 0x00, 0x02]);
        assert_ne!(usb.read16(0x4A) & 1, 0); // BEMPSTS bit 0

        // Status stage
        usb.host_enter_control_status();
        assert_eq!(usb.read16(0x40) & 7, CTSQ_RD_STATUS);
        assert!(!usb.host_poll_control_status().unwrap());
        usb.write16(0x60, CTR_CCPL | PID_BUF);
        assert!(usb.host_poll_control_status().unwrap());
        assert_eq!(usb.read16(0x40) & 7, CTSQ_IDLE);
    }

    #[test]
    fn usb_bulk_pipes_fifo_endianness_and_dtln() {
        let mut usb = Usb::new();
        usb.write16(0x00, 0x0411);
        usb.set_vbus(true);
        usb.host_bus_reset().unwrap();

        // Configure PIPE1 = Bulk OUT EP2 (maxp=64), PIPE2 = Bulk IN EP1 (maxp=64)
        usb.write16(0x64, 1); // PIPESEL=1
        usb.write16(0x68, 0x4002); // TYPE=Bulk(01), DIR=OUT(0), EPNUM=2
        usb.write16(0x6C, 64);
        usb.write16(0x70, PID_BUF); // PIPE1CTR PID=BUF

        usb.write16(0x64, 2); // PIPESEL=2
        usb.write16(0x68, 0x4011); // TYPE=Bulk(01), DIR=IN(1), EPNUM=1
        usb.write16(0x6C, 64);
        usb.write16(0x72, PID_BUF); // PIPE2CTR PID=BUF

        // Host sends 5 bytes on EP2 OUT
        assert!(usb.host_bulk_out_packet(2, b"HELLO").unwrap());
        assert_ne!(usb.read16(0x46) & (1 << 1), 0); // BRDYSTS PIPE1

        // Firmware reads via D0FIFO with RCNT=1, MBW=1 (16-bit), BIGEND=1
        usb.write16(0x28, FIFOSEL_RCNT | (1 << 10) | FIFOSEL_BIGEND | 1);
        assert_eq!(usb.read16(0x2A) & FIFOCTR_DTLN_MASK, 5);
        assert_eq!(usb.read16(0x18), u16::from_be_bytes(*b"HE"));
        assert_eq!(usb.read16(0x2A) & FIFOCTR_DTLN_MASK, 3);
        assert_eq!(usb.read16(0x18), u16::from_be_bytes(*b"LL"));
        assert_eq!(usb.read16(0x2A) & FIFOCTR_DTLN_MASK, 1);
        assert_eq!(usb.read8(0x18), b'O');
        assert_eq!(usb.read16(0x2A) & FIFOCTR_DTLN_MASK, 0);

        // Firmware writes 3 bytes on PIPE2 via D1FIFO (BIGEND=0, MBW=1) + 8-bit last byte + BVAL
        usb.write16(0x2C, (1 << 10) | 2);
        usb.write16(0x1C, u16::from_le_bytes(*b"OK"));
        usb.write8(0x1C, b'!');
        usb.write16(0x2E, FIFOCTR_BVAL);

        let resp = usb.host_bulk_in_packet(1).unwrap().unwrap();
        assert_eq!(resp, b"OK!");
        assert_ne!(usb.read16(0x4A) & (1 << 2), 0); // BEMPSTS PIPE2
    }
}
