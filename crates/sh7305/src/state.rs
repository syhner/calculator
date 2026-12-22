//! Versioned binary savestate serialization for instant browser resume.
//!
//! Captures full volatile machine state (CPU/DSP, RAM/on-chip RAMs, MMU/UTLB/ITLB,
//! CCN registers, LCD VRAM/registers, KEYSC config, TMU, ETMU, CMT, INTC, RTC,
//! BCD unit, CPG/WDT, GPIO, SCIF0, USB, PMU, SDHI, DMAC, and MMIO fallback state).
//! NOR Flash is persisted separately so savestates stay compact (~580 KiB).

use std::collections::BTreeMap;

use crate::Machine;

const MAGIC: &[u8; 8] = b"SH7305ST";
const VERSION: u32 = 5;

struct Writer(Vec<u8>);

impl Writer {
    fn new() -> Self {
        Self(Vec::with_capacity(600 * 1024))
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn bool(&mut self, v: bool) {
        self.0.push(if v { 1 } else { 0 });
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, data: &[u8]) {
        self.0.extend_from_slice(data);
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        let end = self.pos.checked_add(n).ok_or("savestate overflow")?;
        if end > self.buf.len() {
            return Err("savestate truncated");
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
    fn u8(&mut self) -> Result<u8, &'static str> {
        Ok(self.take(1)?[0])
    }
    fn bool(&mut self) -> Result<bool, &'static str> {
        Ok(self.u8()? != 0)
    }
    fn u16(&mut self) -> Result<u16, &'static str> {
        let b: [u8; 2] = self.take(2)?.try_into().unwrap();
        Ok(u16::from_le_bytes(b))
    }
    fn u32(&mut self) -> Result<u32, &'static str> {
        let b: [u8; 4] = self.take(4)?.try_into().unwrap();
        Ok(u32::from_le_bytes(b))
    }
    fn i32(&mut self) -> Result<i32, &'static str> {
        let b: [u8; 4] = self.take(4)?.try_into().unwrap();
        Ok(i32::from_le_bytes(b))
    }
    fn u64(&mut self) -> Result<u64, &'static str> {
        let b: [u8; 8] = self.take(8)?.try_into().unwrap();
        Ok(u64::from_le_bytes(b))
    }
}

impl Machine {
    /// Serializes full volatile emulator state into a compact versioned binary blob.
    pub fn export_state(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.bytes(MAGIC);
        w.u32(VERSION);
        w.u64(self.pphi_acc);

        // CPU
        for &r in &self.cpu.r {
            w.u32(r);
        }
        for &rb in &self.cpu.r_bank {
            w.u32(rb);
        }
        w.u32(self.cpu.pc);
        w.u32(self.cpu.pr);
        w.u32(self.cpu.gbr);
        w.u32(self.cpu.vbr);
        w.u32(self.cpu.sgr);
        w.u32(self.cpu.dbr);
        w.u32(self.cpu.tbr);
        w.u32(self.cpu.mod_reg);
        w.u32(self.cpu.rs);
        w.u32(self.cpu.re);
        w.u32(self.cpu.ssr);
        w.u32(self.cpu.spc);
        w.u32(self.cpu.sr);
        w.u32(self.cpu.mach);
        w.u32(self.cpu.macl);
        w.u64(self.cpu.dsp.a0 as u64);
        w.u64(self.cpu.dsp.a1 as u64);
        w.u32(self.cpu.dsp.x0);
        w.u32(self.cpu.dsp.x1);
        w.u32(self.cpu.dsp.y0);
        w.u32(self.cpu.dsp.y1);
        w.u32(self.cpu.dsp.m0);
        w.u32(self.cpu.dsp.m1);
        w.u32(self.cpu.dsp.dsr);
        w.bool(self.cpu.sleeping);
        w.bool(self.cpu.halted);
        w.u64(self.cpu.cycles);
        w.bool(self.cpu.ll_active);
        w.u8(self.cpu.repeat_arm_delay);
        match self.cpu.delayed_target {
            Some(t) => {
                w.bool(true);
                w.u32(t);
            }
            None => {
                w.bool(false);
                w.u32(0);
            }
        }
        match self.cpu.pending_rte_sr {
            Some(sr) => {
                w.bool(true);
                w.u32(sr);
            }
            None => {
                w.bool(false);
                w.u32(0);
            }
        }
        w.u32(self.cpu.branch_pc);

        // Volatile memories (flush dirty O-Cache copy-back lines into RAM view so savestate is 100% coherent)
        let mut ram_snapshot = self.bus.ram.clone();
        self.bus.ocache.writeback_all(|line_paddr, line| {
            if (0x0800_0000..0x0810_0000).contains(&line_paddr) {
                let off = ((line_paddr - 0x0800_0000) as usize) % ram_snapshot.len();
                if off + line.len() <= ram_snapshot.len() {
                    ram_snapshot[off..off + line.len()].copy_from_slice(line);
                }
            }
        });
        w.bytes(&ram_snapshot);
        w.bytes(&self.bus.xram);
        w.bytes(&self.bus.yram);
        w.bytes(&self.bus.ilram);
        w.bytes(&self.bus.rsram);
        w.bytes(&self.bus.sq);

        // CCN & MMU/UTLB
        w.u32(self.bus.pteh);
        w.u32(self.bus.ptel);
        w.u32(self.bus.ttb);
        w.u32(self.bus.tea);
        w.u32(self.bus.mmucr);
        w.u32(self.bus.ccr);
        w.u32(self.bus.tra);
        w.u32(self.bus.expevt);
        w.u32(self.bus.intevt);
        w.u32(self.bus.ptea);
        w.u32(self.bus.qacr0);
        w.u32(self.bus.qacr1);
        w.u32(self.bus.pascr);
        w.u32(self.bus.irmcr);
        w.bool(self.bus.privileged);
        for e in &self.bus.utlb {
            w.u32(e.vpn);
            w.u8(e.asid);
            w.bool(e.valid);
            w.bool(e.shared);
            w.u32(e.ppn);
            w.u8(e.size);
            w.bool(e.dirty);
            w.u8(e.pr);
            w.bool(e.c);
            w.bool(e.wt);
        }
        for e in &self.bus.itlb {
            w.u32(e.vpn);
            w.u8(e.asid);
            w.bool(e.valid);
            w.bool(e.shared);
            w.u32(e.ppn);
            w.u8(e.size);
            w.bool(e.dirty);
            w.u8(e.pr);
            w.bool(e.c);
            w.bool(e.wt);
        }

        // GPIO/PFC
        w.u32(self.bus.gpio.ctrl16.len() as u32);
        for (&k, &v) in &self.bus.gpio.ctrl16 {
            w.u32(k);
            w.u16(v);
        }
        w.u32(self.bus.gpio.out8.len() as u32);
        for (&k, &v) in &self.bus.gpio.out8 {
            w.u32(k);
            w.u8(v);
        }
        w.u32(self.bus.gpio.ext_in8.len() as u32);
        for (&k, &v) in &self.bus.gpio.ext_in8 {
            w.u32(k);
            w.u8(v);
        }

        // MMIO fallback map
        w.u32(self.bus.mmio_fallback.len() as u32);
        for (&k, &v) in &self.bus.mmio_fallback {
            w.u32(k);
            w.u32(v);
        }

        // LCD
        w.bytes(&self.bus.lcd.ram);
        w.u8(self.bus.lcd.reg_sel);
        w.u8(self.bus.lcd.row);
        w.u8(self.bus.lcd.col);
        w.u8(self.bus.lcd.counter_mode);
        w.bool(self.bus.lcd.display_on);
        w.u8(self.bus.lcd.start_line);
        w.bytes(&self.bus.lcd.regs);
        w.u8(0); // reserved
        w.u8(self.bus.lcd.contrast);

        // KEYSC (save control regs only; release live pressed keys on restore)
        for &r in &self.bus.keysc.regs {
            w.u16(r);
        }

        // TMU
        w.u8(self.bus.tmu.tstr);
        for ch in &self.bus.tmu.channels {
            w.u32(ch.tcor);
            w.u32(ch.tcnt);
            w.u16(ch.tcr);
            w.u32(ch.prescale_acc);
        }

        // ETMU
        w.u64(self.bus.etmu.cycle_acc);
        for ch in &self.bus.etmu.channels {
            w.u8(ch.tstr);
            w.u32(ch.tcor);
            w.u32(ch.tcnt);
            w.u8(ch.tcr);
        }

        // CMT
        w.u16(self.bus.cmt.cmstr);
        for ch in &self.bus.cmt.channels {
            w.u16(ch.cmcsr);
            w.u32(ch.cmcnt);
            w.u32(ch.cmcor);
            w.u32(ch.prescale_acc);
        }

        // INTC
        w.u32(self.bus.intc.ipr.len() as u32);
        for (&k, &v) in &self.bus.intc.ipr {
            w.u32(k);
            w.u16(v);
        }
        w.bytes(&self.bus.intc.imr);
        w.u8(self.bus.intc.intreq00);
        w.u8(self.bus.intc.intmsk00);
        w.u32(self.bus.intc.ctrl.len() as u32);
        for (&k, &v) in &self.bus.intc.ctrl {
            w.u32(k);
            w.u32(v);
        }
        w.u32(self.bus.intc.pending.len() as u32);
        for (&k, &v) in &self.bus.intc.pending {
            w.u32(k);
            w.u8(v);
        }

        // RTC
        w.u8(self.bus.rtc.r64cnt);
        w.u8(self.bus.rtc.sub256);
        w.u8(self.bus.rtc.sec);
        w.u8(self.bus.rtc.min);
        w.u8(self.bus.rtc.hour);
        w.u8(self.bus.rtc.weekday);
        w.u8(self.bus.rtc.day);
        w.u8(self.bus.rtc.month);
        w.u16(self.bus.rtc.year);
        w.u8(self.bus.rtc.alarm_sec);
        w.u8(self.bus.rtc.alarm_min);
        w.u8(self.bus.rtc.alarm_hour);
        w.u8(self.bus.rtc.alarm_weekday);
        w.u8(self.bus.rtc.alarm_day);
        w.u8(self.bus.rtc.alarm_month);
        w.u8(self.bus.rtc.rcr1);
        w.u8(self.bus.rtc.rcr2);
        w.u64(self.bus.rtc.cycle_acc);

        // BCD
        w.u16(self.bus.bcd.fascr);
        w.u32(self.bus.bcd.fassra);
        w.u32(self.bus.bcd.fassrb);
        w.u32(self.bus.bcd.fasdr);
        w.i32(self.bus.bcd.carry);

        // CPG & WDT
        w.u32(self.bus.cpg.frqcr);
        w.u32(self.bus.cpg.pllcr);
        w.u32(self.bus.cpg.fllfrq);
        w.u32(self.bus.cpg.stbcr);
        w.u32(self.bus.cpg.mstpcr0);
        w.u32(self.bus.cpg.mstpcr2);
        w.u32(self.bus.cpg.extra.len() as u32);
        for (&k, &v) in &self.bus.cpg.extra {
            w.u32(k);
            w.u32(v);
        }
        w.u8(self.bus.wdt_cnt);
        w.u8(self.bus.wdt_csr);
        w.u64(self.bus.wdt_acc);

        // SCIF0
        w.u16(self.bus.scif.scsmr);
        w.u8(self.bus.scif.scbrr);
        w.u16(self.bus.scif.scscr);
        w.u16(self.bus.scif.scfsr);
        w.u16(self.bus.scif.scfcr);
        w.u16(self.bus.scif.scsptr);
        w.u16(self.bus.scif.sclsr);
        w.u8(self.bus.scif.tx_fifo.len() as u8);
        for &b in &self.bus.scif.tx_fifo {
            w.u8(b);
        }
        w.u8(self.bus.scif.rx_fifo.len() as u8);
        for &b in &self.bus.scif.rx_fifo {
            w.u8(b);
        }

        // USB 2.0 Function Controller
        for &reg in &self.bus.usb.regs {
            w.u16(reg);
        }
        w.bool(self.bus.usb.vbus_connected);

        // PMU, SDHI, and DMAC TE-read tracking
        w.u16(self.bus.pmu_ctrl0);
        w.u16(self.bus.pmu_ctrl4);
        w.u8(self.bus.pmu_ctrl6);
        w.u8(self.bus.pmu_mode);
        for &reg in &self.bus.sdhi_regs {
            w.u16(reg);
        }
        w.u8(self.bus.dmac_te_read);

        w.0
    }

    /// Restores full volatile emulator state from a blob created by `export_state`.
    /// On error, the existing machine state is left untouched.
    pub fn import_state(&mut self, data: &[u8]) -> Result<(), &'static str> {
        let mut r = Reader::new(data);
        if r.take(8)? != MAGIC {
            return Err("invalid savestate magic");
        }
        if r.u32()? != VERSION {
            return Err("unsupported savestate version");
        }

        let mut next = self.clone();
        next.pphi_acc = r.u64()?;

        // CPU
        for reg in &mut next.cpu.r {
            *reg = r.u32()?;
        }
        for reg in &mut next.cpu.r_bank {
            *reg = r.u32()?;
        }
        next.cpu.pc = r.u32()?;
        next.cpu.pr = r.u32()?;
        next.cpu.gbr = r.u32()?;
        next.cpu.vbr = r.u32()?;
        next.cpu.sgr = r.u32()?;
        next.cpu.dbr = r.u32()?;
        next.cpu.tbr = r.u32()?;
        next.cpu.mod_reg = r.u32()?;
        next.cpu.rs = r.u32()?;
        next.cpu.re = r.u32()?;
        next.cpu.ssr = r.u32()?;
        next.cpu.spc = r.u32()?;
        next.cpu.sr = r.u32()?;
        next.cpu.mach = r.u32()?;
        next.cpu.macl = r.u32()?;
        next.cpu.dsp.a0 = r.u64()? as i64;
        next.cpu.dsp.a1 = r.u64()? as i64;
        next.cpu.dsp.x0 = r.u32()?;
        next.cpu.dsp.x1 = r.u32()?;
        next.cpu.dsp.y0 = r.u32()?;
        next.cpu.dsp.y1 = r.u32()?;
        next.cpu.dsp.m0 = r.u32()?;
        next.cpu.dsp.m1 = r.u32()?;
        next.cpu.dsp.dsr = r.u32()?;
        next.cpu.sleeping = r.bool()?;
        next.cpu.halted = r.bool()?;
        next.cpu.cycles = r.u64()?;
        next.cpu.ll_active = r.bool()?;
        next.cpu.repeat_arm_delay = r.u8()?;
        let has_delay = r.bool()?;
        let delay_val = r.u32()?;
        next.cpu.delayed_target = if has_delay { Some(delay_val) } else { None };
        let has_rte_sr = r.bool()?;
        let rte_sr_val = r.u32()?;
        next.cpu.pending_rte_sr = if has_rte_sr { Some(rte_sr_val) } else { None };
        next.cpu.branch_pc = r.u32()?;
        next.cpu.last_illegal = None;

        // Volatile memories
        let ram_len = next.bus.ram.len();
        next.bus.ram.copy_from_slice(r.take(ram_len)?);
        let xram_len = next.bus.xram.len();
        next.bus.xram.copy_from_slice(r.take(xram_len)?);
        let yram_len = next.bus.yram.len();
        next.bus.yram.copy_from_slice(r.take(yram_len)?);
        let ilram_len = next.bus.ilram.len();
        next.bus.ilram.copy_from_slice(r.take(ilram_len)?);
        let rsram_len = next.bus.rsram.len();
        next.bus.rsram.copy_from_slice(r.take(rsram_len)?);
        next.bus.sq.copy_from_slice(r.take(64)?);

        // CCN & MMU/UTLB
        next.bus.pteh = r.u32()?;
        next.bus.ptel = r.u32()?;
        next.bus.ttb = r.u32()?;
        next.bus.tea = r.u32()?;
        next.bus.mmucr = r.u32()?;
        next.bus.ccr = r.u32()?;
        next.bus.tra = r.u32()?;
        next.bus.expevt = r.u32()?;
        next.bus.intevt = r.u32()?;
        next.bus.ptea = r.u32()?;
        next.bus.qacr0 = r.u32()?;
        next.bus.qacr1 = r.u32()?;
        next.bus.pascr = r.u32()?;
        next.bus.irmcr = r.u32()?;
        next.bus.privileged = r.bool()?;
        for e in &mut next.bus.utlb {
            e.vpn = r.u32()?;
            e.asid = r.u8()?;
            e.valid = r.bool()?;
            e.shared = r.bool()?;
            e.ppn = r.u32()?;
            e.size = r.u8()?;
            e.dirty = r.bool()?;
            e.pr = r.u8()?;
            e.c = r.bool()?;
            e.wt = r.bool()?;
        }
        for e in &mut next.bus.itlb {
            e.vpn = r.u32()?;
            e.asid = r.u8()?;
            e.valid = r.bool()?;
            e.shared = r.bool()?;
            e.ppn = r.u32()?;
            e.size = r.u8()?;
            e.dirty = r.bool()?;
            e.pr = r.u8()?;
            e.c = r.bool()?;
            e.wt = r.bool()?;
        }

        // GPIO/PFC
        let ctrl_len = r.u32()? as usize;
        if ctrl_len > 1024 {
            return Err("invalid gpio ctrl length");
        }
        let mut g_ctrl = BTreeMap::new();
        for _ in 0..ctrl_len {
            let k = r.u32()?;
            let v = r.u16()?;
            g_ctrl.insert(k, v);
        }
        next.bus.gpio.ctrl16 = g_ctrl;
        let out_len = r.u32()? as usize;
        if out_len > 1024 {
            return Err("invalid gpio out length");
        }
        let mut g_out = BTreeMap::new();
        for _ in 0..out_len {
            let k = r.u32()?;
            let v = r.u8()?;
            g_out.insert(k, v);
        }
        next.bus.gpio.out8 = g_out;
        let ext_len = r.u32()? as usize;
        if ext_len > 1024 {
            return Err("invalid gpio ext length");
        }
        let mut g_ext = BTreeMap::new();
        for _ in 0..ext_len {
            let k = r.u32()?;
            let v = r.u8()?;
            g_ext.insert(k, v);
        }
        next.bus.gpio.ext_in8 = g_ext;

        // MMIO fallback
        let mmio_len = r.u32()? as usize;
        if mmio_len > 65_536 {
            return Err("invalid mmio map length");
        }
        let mut mmio = BTreeMap::new();
        for _ in 0..mmio_len {
            let k = r.u32()?;
            let v = r.u32()?;
            mmio.insert(k, v);
        }
        next.bus.mmio_fallback = mmio;

        // LCD
        let lcd_ram_len = next.bus.lcd.ram.len();
        next.bus.lcd.ram.copy_from_slice(r.take(lcd_ram_len)?);
        next.bus.lcd.reg_sel = r.u8()?;
        next.bus.lcd.row = r.u8()?;
        next.bus.lcd.col = r.u8()?;
        next.bus.lcd.counter_mode = r.u8()?;
        next.bus.lcd.display_on = r.bool()?;
        next.bus.lcd.start_line = r.u8()?;
        next.bus.lcd.regs.copy_from_slice(r.take(16)?);
        let _ = r.u8()?; // reserved
        next.bus.lcd.contrast = r.u8()?;
        next.bus.lcd.dirty = true;

        // KEYSC (release any previously pressed keys so nothing sticks)
        next.bus.keysc.data.fill(0);
        next.bus.keysc.irq_pending = false;
        next.bus.keysc.scan_acc = 0;
        next.bus.keysc.manual_scan_rem = 0;
        for reg in &mut next.bus.keysc.regs {
            *reg = r.u16()?;
        }
        next.bus.keysc.update_irq();

        // TMU
        next.bus.tmu.tstr = r.u8()?;
        for ch in &mut next.bus.tmu.channels {
            ch.tcor = r.u32()?;
            ch.tcnt = r.u32()?;
            ch.tcr = r.u16()?;
            ch.prescale_acc = r.u32()?;
        }

        // ETMU
        next.bus.etmu.cycle_acc = r.u64()?;
        for ch in &mut next.bus.etmu.channels {
            ch.tstr = r.u8()?;
            ch.tcor = r.u32()?;
            ch.tcnt = r.u32()?;
            ch.tcr = r.u8()?;
        }

        // CMT
        next.bus.cmt.cmstr = r.u16()?;
        for ch in &mut next.bus.cmt.channels {
            ch.cmcsr = r.u16()?;
            ch.cmcnt = r.u32()?;
            ch.cmcor = r.u32()?;
            ch.prescale_acc = r.u32()?;
        }

        // INTC
        let ipr_len = r.u32()? as usize;
        if ipr_len > 1024 {
            return Err("invalid intc ipr length");
        }
        let mut ipr = BTreeMap::new();
        for _ in 0..ipr_len {
            let k = r.u32()?;
            let v = r.u16()?;
            ipr.insert(k, v);
        }
        next.bus.intc.ipr = ipr;
        next.bus.intc.imr.copy_from_slice(r.take(13)?);
        next.bus.intc.intreq00 = r.u8()?;
        next.bus.intc.intmsk00 = r.u8()?;
        let ctrl_len = r.u32()? as usize;
        if ctrl_len > 1024 {
            return Err("invalid intc ctrl length");
        }
        let mut ctrl = BTreeMap::new();
        for _ in 0..ctrl_len {
            let k = r.u32()?;
            let v = r.u32()?;
            ctrl.insert(k, v);
        }
        next.bus.intc.ctrl = ctrl;
        let pend_len = r.u32()? as usize;
        if pend_len > 1024 {
            return Err("invalid intc pending length");
        }
        let mut pending = BTreeMap::new();
        for _ in 0..pend_len {
            let k = r.u32()?;
            let v = r.u8()?;
            pending.insert(k, v);
        }
        next.bus.intc.pending = pending;

        // RTC
        next.bus.rtc.r64cnt = r.u8()?;
        next.bus.rtc.sub256 = r.u8()?;
        next.bus.rtc.sec = r.u8()?;
        next.bus.rtc.min = r.u8()?;
        next.bus.rtc.hour = r.u8()?;
        next.bus.rtc.weekday = r.u8()?;
        next.bus.rtc.day = r.u8()?;
        next.bus.rtc.month = r.u8()?;
        next.bus.rtc.year = r.u16()?;
        next.bus.rtc.alarm_sec = r.u8()?;
        next.bus.rtc.alarm_min = r.u8()?;
        next.bus.rtc.alarm_hour = r.u8()?;
        next.bus.rtc.alarm_weekday = r.u8()?;
        next.bus.rtc.alarm_day = r.u8()?;
        next.bus.rtc.alarm_month = r.u8()?;
        next.bus.rtc.rcr1 = r.u8()?;
        next.bus.rtc.rcr2 = r.u8()?;
        next.bus.rtc.cycle_acc = r.u64()?;

        // BCD
        next.bus.bcd.fascr = r.u16()?;
        next.bus.bcd.fassra = r.u32()?;
        next.bus.bcd.fassrb = r.u32()?;
        next.bus.bcd.fasdr = r.u32()?;
        next.bus.bcd.carry = r.i32()?;

        // CPG & WDT
        next.bus.cpg.frqcr = r.u32()?;
        next.bus.cpg.pllcr = r.u32()?;
        next.bus.cpg.fllfrq = r.u32()?;
        next.bus.cpg.stbcr = r.u32()?;
        next.bus.cpg.mstpcr0 = r.u32()?;
        next.bus.cpg.mstpcr2 = r.u32()?;
        let cpg_extra_len = r.u32()? as usize;
        if cpg_extra_len > 1024 {
            return Err("invalid cpg map length");
        }
        let mut cpg_extra = BTreeMap::new();
        for _ in 0..cpg_extra_len {
            let k = r.u32()?;
            let v = r.u32()?;
            cpg_extra.insert(k, v);
        }
        next.bus.cpg.extra = cpg_extra;
        next.bus.wdt_cnt = r.u8()?;
        next.bus.wdt_csr = r.u8()?;
        next.bus.wdt_acc = r.u64()?;

        // SCIF0
        next.bus.scif.scsmr = r.u16()?;
        next.bus.scif.scbrr = r.u8()?;
        next.bus.scif.scscr = r.u16()?;
        next.bus.scif.scfsr = r.u16()?;
        next.bus.scif.scfcr = r.u16()?;
        next.bus.scif.scsptr = r.u16()?;
        next.bus.scif.sclsr = r.u16()?;
        let tx_len = r.u8()? as usize;
        if tx_len > 16 {
            return Err("invalid scif tx fifo length");
        }
        next.bus.scif.tx_fifo.clear();
        for _ in 0..tx_len {
            next.bus.scif.tx_fifo.push_back(r.u8()?);
        }
        let rx_len = r.u8()? as usize;
        if rx_len > 16 {
            return Err("invalid scif rx fifo length");
        }
        next.bus.scif.rx_fifo.clear();
        for _ in 0..rx_len {
            next.bus.scif.rx_fifo.push_back(r.u8()?);
        }

        // USB 2.0 Function Controller
        for reg in &mut next.bus.usb.regs {
            *reg = r.u16()?;
        }
        next.bus.usb.vbus_connected = r.bool()?;

        // PMU, SDHI, and DMAC TE-read tracking
        next.bus.pmu_ctrl0 = r.u16()?;
        next.bus.pmu_ctrl4 = r.u16()?;
        next.bus.pmu_ctrl6 = r.u8()?;
        next.bus.pmu_mode = r.u8()?;
        for reg in &mut next.bus.sdhi_regs {
            *reg = r.u16()?;
        }
        next.bus.dmac_te_read = r.u8()?;

        // Invalidate caches so restored RAM is coherent
        next.bus.ocache.invalidate_all();
        next.bus.icache.invalidate_all();

        *self = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn savestate_roundtrip_preserves_cpu_ram_and_lcd() {
        let mut m1 = Machine::new();
        m1.load_test_rom();
        m1.step_cycles(10_000);
        m1.bus.ram[0x1234] = 0x7A;
        m1.set_rtc_datetime(2026, 12, 21, 1, 19, 45, 30);

        let blob = m1.export_state();
        let mut fb1 = [0u8; 1024];
        m1.copy_framebuffer(&mut fb1);

        let mut m2 = Machine::new();
        m2.load_test_rom();
        m2.import_state(&blob).unwrap();

        let mut fb2 = [0u8; 1024];
        m2.copy_framebuffer(&mut fb2);
        assert_eq!(fb1, fb2);
        assert_eq!(m2.cpu.pc, m1.cpu.pc);
        assert_eq!(m2.cpu.r, m1.cpu.r);
        assert_eq!(m2.bus.ram[0x1234], 0x7A);
        assert_eq!(
            (m2.bus.rtc.year, m2.bus.rtc.month, m2.bus.rtc.day),
            (2026, 12, 21)
        );
        assert!(m2.import_state(b"bad").is_err());
    }

    #[test]
    fn savestate_v5_roundtrip_preserves_usb_pmu_sdhi_dmac_and_cpu_slot_state() {
        let mut m1 = Machine::new();
        m1.load_test_rom();
        m1.cpu.repeat_arm_delay = 2;
        m1.cpu.pending_rte_sr = Some(0x0000_00F0);
        m1.bus.usb.write16(0x00, 0x0411);
        m1.bus.usb.write16(0x30, 0x8000);
        m1.bus.usb.set_vbus(true);
        m1.bus.pmu_ctrl0 = 0x1234;
        m1.bus.pmu_ctrl4 = 0xC000;
        m1.bus.pmu_ctrl6 = 0x20;
        m1.bus.pmu_mode = 0x05;
        m1.bus.sdhi_regs[0x10] = 0x031D;
        m1.bus.dmac_te_read = 0x15;

        let blob = m1.export_state();

        let mut m2 = Machine::new();
        m2.load_test_rom();
        m2.import_state(&blob).unwrap();

        assert_eq!(m2.cpu.repeat_arm_delay, 2);
        assert_eq!(m2.cpu.pending_rte_sr, Some(0x0000_00F0));
        assert!(m2.bus.usb.vbus_connected);
        assert_eq!(m2.bus.usb.read16(0x00), 0x0411);
        assert_eq!(m2.bus.usb.read16(0x30), 0x8000);
        assert!(m2.bus.usb.is_irq_pending());
        assert_eq!(m2.bus.pmu_ctrl0, 0x1234);
        assert_eq!(m2.bus.pmu_ctrl4, 0xC000);
        assert_eq!(m2.bus.pmu_ctrl6, 0x20);
        assert_eq!(m2.bus.pmu_mode, 0x05);
        assert_eq!(m2.bus.sdhi_regs[0x10], 0x031D);
        assert_eq!(m2.bus.dmac_te_read, 0x15);
    }
}
