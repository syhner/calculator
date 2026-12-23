//! SH7305 Serial Communication Interface with FIFO (SCIF0) mapped at `0xA441_0000..0xA441_002F`.
//!
//! Register map:
//! - `+0x00`: `SCSMR`  (16-bit) Serial Mode Register
//! - `+0x04`: `SCBRR`  (8-bit)  Bit Rate Register (reset `0xFF`)
//! - `+0x08`: `SCSCR`  (16-bit) Serial Control Register (`TIE/RIE/TE/RE/REIE/CKE`)
//! - `+0x0C`: `SCFTDR` (8-bit)  Transmit FIFO Data Register (16-byte TX FIFO)
//! - `+0x10`: `SCFSR`  (16-bit) Serial Status Register (`ER/TEND/TDFE/BRK/FER/PER/RDF/DR`)
//! - `+0x14`: `SCFRDR` (8-bit)  Receive FIFO Data Register (16-byte RX FIFO)
//! - `+0x18`: `SCFCR`  (16-bit) FIFO Control Register (`RSTRG/RTRG/TTRG/MCE/TFRST/RFRST/LOOP`)
//! - `+0x1C`: `SCFDR`  (16-bit) FIFO Data Count Register (`T[12:8]`, `R[4:0]`)
//! - `+0x20`: `SCSPTR` (16-bit) Serial Port Register
//! - `+0x24`: `SCLSR`  (16-bit) Line Status Register (`ORER`)

use std::collections::VecDeque;

const FIFO_CAP: usize = 16;
const HOST_TX_CAP: usize = 4096;

const SCSCR_TIE: u16 = 1 << 7;
const SCSCR_RIE: u16 = 1 << 6;
const SCSCR_TE: u16 = 1 << 5;
const SCSCR_RE: u16 = 1 << 4;

const SCFSR_TEND: u16 = 1 << 6;
const SCFSR_TDFE: u16 = 1 << 5;
const SCFSR_RDF: u16 = 1 << 1;
const SCFSR_DR: u16 = 1 << 0;

const SCFCR_TFRST: u16 = 1 << 2;
const SCFCR_RFRST: u16 = 1 << 1;
const SCFCR_LOOP: u16 = 1 << 0;

#[derive(Clone)]
pub struct Scif {
    pub(crate) scsmr: u16,
    pub(crate) scbrr: u8,
    pub(crate) scscr: u16,
    pub(crate) scfsr: u16,
    pub(crate) scfcr: u16,
    pub(crate) scsptr: u16,
    pub(crate) sclsr: u16,
    pub(crate) tx_fifo: VecDeque<u8>,
    pub(crate) rx_fifo: VecDeque<u8>,
    host_tx: VecDeque<u8>,
}

impl Default for Scif {
    fn default() -> Self {
        Self::new()
    }
}

impl Scif {
    pub fn new() -> Self {
        let mut s = Self {
            scsmr: 0,
            scbrr: 0xFF,
            scscr: 0,
            scfsr: SCFSR_TEND | SCFSR_TDFE,
            scfcr: 0,
            scsptr: 0,
            sclsr: 0,
            tx_fifo: VecDeque::with_capacity(FIFO_CAP),
            rx_fifo: VecDeque::with_capacity(FIFO_CAP),
            host_tx: VecDeque::new(),
        };
        s.refresh_flags();
        s
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    fn tx_trigger(&self) -> usize {
        match (self.scfcr >> 4) & 3 {
            0 => 8,
            1 => 4,
            2 => 2,
            _ => 0,
        }
    }

    fn rx_trigger(&self) -> usize {
        match (self.scfcr >> 6) & 3 {
            0 => 1,
            1 => 4,
            2 => 8,
            _ => 14,
        }
    }

    fn refresh_flags(&mut self) {
        if self.tx_fifo.len() <= self.tx_trigger() {
            self.scfsr |= SCFSR_TDFE;
        } else {
            self.scfsr &= !SCFSR_TDFE;
        }
        if self.tx_fifo.is_empty() {
            self.scfsr |= SCFSR_TEND;
        } else {
            self.scfsr &= !SCFSR_TEND;
        }
        if self.rx_fifo.len() >= self.rx_trigger() {
            self.scfsr |= SCFSR_RDF;
        }
        if !self.rx_fifo.is_empty() {
            self.scfsr |= SCFSR_DR;
        }
    }

    fn push_rx(&mut self, byte: u8) {
        if (self.scfcr & SCFCR_RFRST) != 0 {
            return;
        }
        if self.rx_fifo.len() >= FIFO_CAP {
            self.sclsr |= 1; // ORER
        } else {
            self.rx_fifo.push_back(byte);
        }
    }

    fn drain_tx(&mut self) {
        if (self.scscr & SCSCR_TE) == 0 {
            return;
        }
        let loopback = (self.scfcr & SCFCR_LOOP) != 0;
        let rx_on = (self.scscr & SCSCR_RE) != 0;
        while let Some(b) = self.tx_fifo.pop_front() {
            if loopback {
                if rx_on {
                    self.push_rx(b);
                }
            } else {
                if self.host_tx.len() >= HOST_TX_CAP {
                    self.host_tx.pop_front();
                }
                self.host_tx.push_back(b);
            }
        }
        self.refresh_flags();
    }

    /// Drains all bytes transmitted out of SCIF0 since the last call.
    pub fn drain_host_tx(&mut self) -> Vec<u8> {
        self.host_tx.drain(..).collect()
    }

    /// Injects externally received bytes into the SCIF0 RX FIFO (respecting `RE=1` and `RFRST=0`)
    /// and updates `SCFSR` (`RDF`/`DR`) and `SCLSR` (`ORER`).
    pub fn inject_host_rx(&mut self, bytes: &[u8]) {
        if bytes.is_empty() || (self.scscr & SCSCR_RE) == 0 {
            return;
        }
        for &byte in bytes {
            self.push_rx(byte);
        }
        self.refresh_flags();
    }

    /// Injects an external received byte (e.g. from a serial link peer).
    pub fn receive_byte(&mut self, byte: u8) {
        if (self.scscr & SCSCR_RE) != 0 {
            self.push_rx(byte);
            self.refresh_flags();
        }
    }

    pub fn is_irq_pending(&self) -> bool {
        let tx_irq = (self.scscr & SCSCR_TIE) != 0 && (self.scfsr & SCFSR_TDFE) != 0;
        let rx_irq = (self.scscr & SCSCR_RIE) != 0 && (self.scfsr & (SCFSR_RDF | SCFSR_DR)) != 0;
        tx_irq || rx_irq
    }

    pub fn read8(&mut self, offset: u32) -> u8 {
        match offset {
            0x04 => self.scbrr,
            0x14 => self.rx_fifo.pop_front().unwrap_or(0),
            _ => (self.read16(offset & !1) >> if (offset & 1) == 0 { 8 } else { 0 }) as u8,
        }
    }

    pub fn read16(&self, offset: u32) -> u16 {
        match offset {
            0x00 => self.scsmr,
            0x04 => self.scbrr as u16,
            0x08 => self.scscr,
            0x10 => self.scfsr,
            0x14 => self.rx_fifo.front().copied().unwrap_or(0) as u16,
            0x18 => self.scfcr,
            0x1C => ((self.tx_fifo.len() as u16) << 8) | (self.rx_fifo.len() as u16),
            0x20 => self.scsptr,
            0x24 => self.sclsr,
            _ => 0,
        }
    }

    pub fn write8(&mut self, offset: u32, value: u8) {
        match offset {
            0x04 => self.scbrr = value,
            0x0C => {
                if (self.scfcr & SCFCR_TFRST) == 0 && self.tx_fifo.len() < FIFO_CAP {
                    self.tx_fifo.push_back(value);
                }
                self.drain_tx();
                self.refresh_flags();
            }
            _ => {
                let aligned = offset & !1;
                let cur = self.read16(aligned);
                let next = if (offset & 1) == 0 {
                    // For W0C SCFSR/SCLSR, writing the high byte preserves low-byte flags via 0xFF.
                    let lo = if aligned == 0x10 || aligned == 0x24 {
                        0x00FF
                    } else {
                        cur & 0x00FF
                    };
                    ((value as u16) << 8) | lo
                } else {
                    (cur & 0xFF00) | (value as u16)
                };
                self.write16(aligned, next);
            }
        }
    }

    pub fn write16(&mut self, offset: u32, value: u16) {
        match offset {
            0x00 => self.scsmr = value & 0x007B,
            0x04 => self.scbrr = value as u8,
            0x08 => {
                self.scscr = value & 0x00FB;
                self.drain_tx();
            }
            0x0C => self.write8(0x0C, value as u8),
            0x10 => {
                // Status flags (ER, TEND, TDFE, BRK, FER, PER, RDF, DR) are write-0-to-clear;
                // live FIFO threshold conditions re-assert.
                self.scfsr &= value | !0x00FF;
                self.refresh_flags();
            }
            0x18 => {
                self.scfcr = value & 0x07FF;
                if (self.scfcr & SCFCR_TFRST) != 0 {
                    self.tx_fifo.clear();
                }
                if (self.scfcr & SCFCR_RFRST) != 0 {
                    self.rx_fifo.clear();
                    self.scfsr &= !(SCFSR_RDF | SCFSR_DR);
                }
                self.refresh_flags();
            }
            0x20 => self.scsptr = value & 0x00FF,
            0x24 => self.sclsr &= value | !0x0001,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scif_loopback_transfers_fifo_bytes_and_updates_status() {
        let mut s = Scif::new();
        assert_eq!(s.read16(0x10), SCFSR_TEND | SCFSR_TDFE);
        assert_eq!(s.read16(0x1C), 0);

        // Enable loopback, TX, and RX
        s.write16(0x18, SCFCR_LOOP);
        s.write16(0x08, SCSCR_TE | SCSCR_RE);
        s.write8(0x0C, 0x5A);
        s.write8(0x0C, 0xA5);

        assert_eq!(s.read16(0x1C), 0x0002); // 0 TX pending, 2 RX ready
        assert_ne!(s.read16(0x10) & SCFSR_RDF, 0);
        assert_eq!(s.read8(0x14), 0x5A);
        assert_eq!(s.read8(0x14), 0xA5);
        assert_eq!(s.read16(0x1C), 0x0000);
        // Verified on real SH7305 silicon: RDF/DR remain latched until cleared by writing 0 to SCFSR
        assert_ne!(s.read16(0x10) & (SCFSR_RDF | SCFSR_DR), 0);
        s.write16(0x10, 0x0000);
        assert_eq!(s.read16(0x10) & (SCFSR_RDF | SCFSR_DR), 0);
        // Loopback traffic stays internal and is not captured on the external TX line
        assert!(s.drain_host_tx().is_empty());
    }

    #[test]
    fn scif_host_tx_capture_respects_te_loopback_and_cap() {
        let mut s = Scif::new();

        // Writes while TE=0 stay in TX FIFO and are not emitted yet
        s.write8(0x0C, b'H');
        s.write8(0x0C, b'i');
        assert_eq!(s.read16(0x1C), 0x0200);
        assert!(s.drain_host_tx().is_empty());

        // Enabling TE flushes queued TX FIFO bytes out to host_tx
        s.write16(0x08, SCSCR_TE);
        assert_eq!(s.read16(0x1C), 0x0000);
        assert_eq!(s.drain_host_tx(), b"Hi");
        assert!(s.drain_host_tx().is_empty());

        // Subsequent writes while TE=1 and LOOP=0 are captured immediately
        for &b in b"CASIO" {
            s.write8(0x0C, b);
        }
        assert_eq!(s.drain_host_tx(), b"CASIO");

        // Cap prevents unbounded growth and keeps the most recent HOST_TX_CAP bytes
        for i in 0..(HOST_TX_CAP + 32) {
            s.write8(0x0C, (i & 0xFF) as u8);
        }
        let drained = s.drain_host_tx();
        assert_eq!(drained.len(), HOST_TX_CAP);
        assert_eq!(drained[0], 32);
        assert_eq!(drained[HOST_TX_CAP - 1], ((HOST_TX_CAP + 31) & 0xFF) as u8);
    }

    #[test]
    fn scif_inject_host_rx_delivers_bytes_sets_irq_and_handles_overflow() {
        let mut s = Scif::new();

        // Ignored while RE=0
        s.inject_host_rx(b"NOPE");
        assert_eq!(s.read16(0x1C) & 0x1F, 0);
        assert!(!s.is_irq_pending());

        // Enable RX + RIE -> injected bytes populate SCFRDR and raise IRQ
        s.write16(0x08, SCSCR_RE | SCSCR_RIE);
        s.inject_host_rx(b"OK!");
        assert_eq!(s.read16(0x1C) & 0x1F, 3);
        assert_ne!(s.read16(0x10) & SCFSR_RDF, 0);
        assert_ne!(s.read16(0x10) & SCFSR_DR, 0);
        assert!(s.is_irq_pending());

        assert_eq!(s.read8(0x14), b'O');
        assert_eq!(s.read8(0x14), b'K');
        assert_eq!(s.read8(0x14), b'!');
        assert_eq!(s.read16(0x1C) & 0x1F, 0);

        // Overflow past 16-byte RX FIFO sets SCLSR.ORER
        s.inject_host_rx(&[0xAA; 20]);
        assert_eq!(s.read16(0x1C) & 0x1F, FIFO_CAP as u16);
        assert_eq!(s.read16(0x24) & 1, 1);

        // RFRST=1 drops incoming bytes
        s.write16(0x18, SCFCR_RFRST);
        s.inject_host_rx(b"X");
        assert_eq!(s.read16(0x1C) & 0x1F, 0);
    }

    #[test]
    fn two_machines_exchange_bytes_over_virtual_scif0_link() {
        let mut a = crate::Machine::new();
        let mut b = crate::Machine::new();

        // Enable SCIF0 TX+RX+RIE on both machines
        a.bus
            .write16(0xA441_0008, SCSCR_TE | SCSCR_RE | SCSCR_RIE)
            .unwrap();
        b.bus
            .write16(0xA441_0008, SCSCR_TE | SCSCR_RE | SCSCR_RIE)
            .unwrap();

        // A sends a packet -> virtual cable delivers to B
        let msg_a = b"PING\r\n";
        for &byte in msg_a {
            a.bus.write8(0xA441_000C, byte).unwrap();
        }
        let wire_a_to_b = a.scif_drain_tx();
        assert_eq!(wire_a_to_b, msg_a);
        b.scif_inject_rx(&wire_a_to_b);

        // B sees SCIF0 INTC 0xC00 pending and reads exact bytes from SCFRDR
        assert!(b.bus.intc.pending.contains_key(&0xC00));
        let mut recv_b = Vec::new();
        for _ in 0..msg_a.len() {
            recv_b.push(b.bus.read8(0xA441_0014).unwrap());
        }
        assert_eq!(recv_b, msg_a);

        // B replies -> virtual cable delivers to A
        let msg_b = b"PONG\r\n";
        for &byte in msg_b {
            b.bus.write8(0xA441_000C, byte).unwrap();
        }
        let wire_b_to_a = b.scif_drain_tx();
        assert_eq!(wire_b_to_a, msg_b);
        a.scif_inject_rx(&wire_b_to_a);

        assert!(a.bus.intc.pending.contains_key(&0xC00));
        let mut recv_a = Vec::new();
        for _ in 0..msg_b.len() {
            recv_a.push(a.bus.read8(0xA441_0014).unwrap());
        }
        assert_eq!(recv_a, msg_b);
    }
}
