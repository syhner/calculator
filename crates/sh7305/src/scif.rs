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
            if loopback && rx_on {
                self.push_rx(b);
            }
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
    }
}
