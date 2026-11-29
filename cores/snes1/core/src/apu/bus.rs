//! The SPC700 memory map and the machine state behind it.
//!
//! [`ApuState`] holds everything the SPC700 talks to *except* the CPU
//! itself: the 64 KiB of ARAM, the four CPU mailbox ports (both
//! directions), the two auxiliary registers, the three timers, the
//! DSP register file, and the CONTROL register; its memory map takes no
//! time. [`ApuBus`] is the SPC700's bus for one instruction: it
//! implements [`Addressable`] over `&mut ApuState` so the SPC700 can be
//! stepped against it, and counts the instruction's cycles so that an
//! access to a timer lands on its own cycle.
//!
//! Splitting the state out of [`crate::apu::Apu`] is what makes the
//! borrow check work: `Apu::catch_up_to` steps `self.spc700` while
//! `ApuBus` holds `&mut self.state`, two disjoint fields of the same
//! struct, exactly like the 5A22 emulator steps its CPU against its
//! bus.
//!
//! ## Memory map
//!
//! | Range          | Contents                                     |
//! |----------------|----------------------------------------------|
//! | `$0000-$00EF`  | Zero/low page ARAM                           |
//! | `$00F0`        | TEST (write-only; reads open bus)            |
//! | `$00F1`        | CONTROL (write-only; timer enables + IPL)    |
//! | `$00F2`        | DSPADDR                                      |
//! | `$00F3`        | DSPDATA                                      |
//! | `$00F4-$00F7`  | CPU mailbox (read = CPU->APU, write = APU->CPU) |
//! | `$00F8-$00F9`  | AUX registers (plain R/W)                    |
//! | `$00FA-$00FC`  | Timer 0/1/2 targets (write-only)             |
//! | `$00FD-$00FF`  | Timer 0/1/2 outputs (read-clears)            |
//! | `$0100-$FFBF`  | ARAM                                         |
//! | `$FFC0-$FFFF`  | IPL ROM if CONTROL bit 7 set, else ARAM      |

use retro_core::audio::{
    AudioRingBuffer, SoundEvent, SoundLogContents, SoundLogEntry, SoundLogger,
};
use retro_core::cpu::Addressable;

use super::dsp::SDsp;
use super::ipl::{IPL_BASE, IPL_ROM};
use super::timers::{ApuTimer, DIVISOR_64KHZ, DIVISOR_8KHZ};
use super::ApuStems;

/// Size of the APU's audio RAM (64 KiB).
pub const ARAM_SIZE: usize = 0x10000;

/// CONTROL (`$F1`) bit that maps the IPL ROM over `$FFC0-$FFFF`. Set
/// at power-on so the chip boots into the IPL.
const CONTROL_IPL_ENABLE: u8 = 0x80;

/// Everything the SPC700 addresses, minus the SPC700 itself.
pub(super) struct ApuState {
    /// 64 KiB of audio RAM.
    pub(super) aram: Box<[u8; ARAM_SIZE]>,
    /// Mailbox latches the main CPU writes and the SPC700 reads
    /// (`$2140-$2143` on the 5A22 side, `$F4-$F7` reads on the APU
    /// side).
    pub(super) ports_cpu_to_apu: [u8; 4],
    /// Mailbox latches the SPC700 writes and the main CPU reads
    /// (`$F4-$F7` writes on the APU side, `$2140-$2143` reads on the
    /// 5A22 side).
    pub(super) ports_apu_to_cpu: [u8; 4],
    /// `$F8`/`$F9` auxiliary registers, plain read/write byte cells.
    pub(super) aux: [u8; 2],
    pub(super) timer0: ApuTimer,
    pub(super) timer1: ApuTimer,
    pub(super) timer2: ApuTimer,
    pub(super) dsp: SDsp,
    /// CONTROL (`$F1`). Only bit 7 (IPL-ROM enable) is read back here;
    /// the timer-enable bits live in the timers and the port-clear
    /// bits are edge-strobes handled at write time.
    pub(super) control: u8,
    /// When set, a `$F3` (DSPDATA) write appends the selected DSP
    /// register index to [`Self::dsp_write_events`] so the emulator can
    /// match a `DspRegisterWrite` event breakpoint. Armed by the
    /// debugger only when a watch/event breakpoint exists.
    pub(super) dsp_event_armed: bool,
    /// DSP register indices written since the last drain (newest last).
    /// Always empty unless [`Self::dsp_event_armed`] is set.
    pub(super) dsp_write_events: Vec<u8>,
    /// The sound log while the host logs. A host setting, not saved.
    pub(super) sound_log: Option<Box<DspLog>>,
    /// The key-on latch waits for a key-on write
    /// ([`crate::apu::Apu::arm_key_on_latch`]). A host setting, not saved.
    pub(super) key_on_armed: bool,
    /// While it waits, a write of KON with a voice's bit set came during
    /// the SPC700's instruction.
    pub(super) key_on_written: bool,
}

/// The sound log of the S-DSP: each register write the DSP takes, and each
/// voice's keys, stamped with the samples the DSP made since the log began
/// (a key at the sample its output joins). The log keeps its own count, so
/// the APU's own, which a reset starts again, cannot take its time back.
#[derive(Debug, Default)]
pub(crate) struct DspLog {
    pub(super) logger: SoundLogger,
    /// Samples made since the log began.
    pub(super) samples: u64,
}

impl DspLog {
    /// The DSP as entries at the log's time, what the log holds of it: the
    /// registers, with the writes; a key-on for each voice sounding, with
    /// the keys.
    pub(super) fn image(&self, dsp: &SDsp, contents: SoundLogContents) -> Vec<SoundLogEntry> {
        let time = self.samples;
        let entry = |event| SoundLogEntry {
            time,
            chip: 0,
            event,
        };
        let mut image = Vec::new();
        if contents.writes {
            image.extend(dsp.regs().iter().enumerate().map(|(register, &value)| {
                entry(SoundEvent::Write {
                    register: register as u16,
                    value,
                })
            }));
        }
        if contents.keys {
            image.extend(dsp.key_image().into_iter().map(entry));
        }
        image
    }
}

impl ApuState {
    /// Power-on state: zeroed ARAM, cleared ports, IPL ROM mapped in.
    pub(super) fn new() -> Self {
        Self {
            aram: Box::new([0u8; ARAM_SIZE]),
            ports_cpu_to_apu: [0; 4],
            ports_apu_to_cpu: [0; 4],
            aux: [0; 2],
            timer0: ApuTimer::new(DIVISOR_8KHZ),
            timer1: ApuTimer::new(DIVISOR_8KHZ),
            timer2: ApuTimer::new(DIVISOR_64KHZ),
            dsp: SDsp::new(),
            control: CONTROL_IPL_ENABLE,
            dsp_event_armed: false,
            dsp_write_events: Vec::new(),
            sound_log: None,
            key_on_armed: false,
            key_on_written: false,
        }
    }

    /// Reset the register-level state (ports, timers, DSP, CONTROL)
    /// while preserving ARAM, matching how a console reset leaves the
    /// audio RAM intact.
    pub(super) fn reset_registers(&mut self) {
        self.ports_cpu_to_apu = [0; 4];
        self.ports_apu_to_cpu = [0; 4];
        self.aux = [0; 2];
        self.timer0 = ApuTimer::new(DIVISOR_8KHZ);
        self.timer1 = ApuTimer::new(DIVISOR_8KHZ);
        self.timer2 = ApuTimer::new(DIVISOR_64KHZ);
        self.dsp.reset();
        self.control = CONTROL_IPL_ENABLE;
        // Drop any captured DSP-write events; the debugger re-arms each
        // frame. `dsp_event_armed` is left as-is, the next sync sets it.
        self.dsp_write_events.clear();
    }

    /// Whether the IPL ROM is currently mapped over `$FFC0-$FFFF`.
    pub(super) fn ipl_enabled(&self) -> bool {
        self.control & CONTROL_IPL_ENABLE != 0
    }

    /// Read an instruction byte for the debugger/trace **without any
    /// MMIO side effects**. Unlike [`ApuBus::read`], this resolves only
    /// the IPL ROM window and the underlying ARAM, it never touches a
    /// DSP data port or a read-clearing timer output, so capturing a
    /// trace can never perturb the running program. Code never executes
    /// from the `$F0-$FF` register page, so reading ARAM there (rather
    /// than the registers) is both safe and the natural disassembly
    /// view.
    pub(super) fn read_code_byte(&self, addr: u16) -> u8 {
        if addr >= IPL_BASE && self.ipl_enabled() {
            IPL_ROM[(addr - IPL_BASE) as usize]
        } else {
            self.aram[addr as usize]
        }
    }

    /// Generate `samples` stereo 32 kHz samples and push them to `ring`,
    /// to `stems` while the host takes stems, and the voices' keys to the
    /// sound log while it takes them.
    ///
    /// The DSP reads its BRR data and sample directory straight from
    /// ARAM, so `dsp` and `aram` are borrowed disjointly here (two
    /// fields of the same state). `aram` is taken mutably because the
    /// echo unit writes its ring back into it.
    pub(super) fn run_dsp(
        &mut self,
        samples: u64,
        ring: &mut AudioRingBuffer<i16>,
        mut stems: Option<&mut ApuStems>,
    ) {
        let keys = self.dsp.keys_logged();
        for sample in 0..samples {
            let (l, r) = self.dsp.run_sample(&mut self.aram[..]);
            ring.push_slice(&[l, r]);
            if let Some(stems) = stems.as_deref_mut() {
                stems.record(&self.dsp, (l, r));
            }
            if keys {
                if let Some(log) = self.sound_log.as_deref_mut() {
                    let time = log.samples + sample;
                    for (later, event) in self.dsp.drain_key_events() {
                        log.logger.extend([SoundLogEntry {
                            time: time + u64::from(later),
                            chip: 0,
                            event,
                        }]);
                    }
                }
            }
        }
        if let Some(log) = self.sound_log.as_deref_mut() {
            log.samples += samples;
        }
    }

    /// Advance the three timers by `spc_cycles` SPC700 cycles.
    pub(super) fn tick_timers(&mut self, spc_cycles: u32) {
        self.timer0.tick(spc_cycles);
        self.timer1.tick(spc_cycles);
        self.timer2.tick(spc_cycles);
    }

    /// The byte the SPC700 reads at `a`, with what the read does (a timer
    /// output it clears, the DSP register it reads), taking no time: what
    /// [`ApuBus`] reads, and the debugger through
    /// [`crate::apu::Apu::spc_read`].
    pub(super) fn read(&mut self, a: u16) -> u8 {
        match a {
            0x00F0 => 0,                    // TEST: write-only
            0x00F1 => 0,                    // CONTROL: write-only
            0x00F2 => self.dsp.addr(),      // DSPADDR
            0x00F3 => self.dsp.read_data(), // DSPDATA
            0x00F4..=0x00F7 => self.ports_cpu_to_apu[(a - 0x00F4) as usize],
            0x00F8 => self.aux[0],
            0x00F9 => self.aux[1],
            0x00FA..=0x00FC => 0, // timer targets: write-only
            0x00FD => self.timer0.read_output(),
            0x00FE => self.timer1.read_output(),
            0x00FF => self.timer2.read_output(),
            IPL_BASE..=0xFFFF if self.ipl_enabled() => IPL_ROM[(a - IPL_BASE) as usize],
            // Everything else (including the IPL window when disabled)
            // is plain ARAM.
            _ => self.aram[a as usize],
        }
    }

    /// Write `value` where the SPC700 writes `a`, taking no time: what
    /// [`ApuBus`] writes, and the debugger through
    /// [`crate::apu::Apu::spc_write`].
    pub(super) fn write(&mut self, a: u16, value: u8) {
        match a {
            0x00F0 => { /* TEST: timing/waitstate control we don't model */ }
            0x00F1 => self.write_control(value),
            0x00F2 => self.dsp.set_addr(value),
            0x00F3 => self.write_dsp_data(value),
            0x00F4..=0x00F7 => self.ports_apu_to_cpu[(a - 0x00F4) as usize] = value,
            0x00F8 => self.aux[0] = value,
            0x00F9 => self.aux[1] = value,
            0x00FA => self.timer0.set_target(value),
            0x00FB => self.timer1.set_target(value),
            0x00FC => self.timer2.set_target(value),
            0x00FD..=0x00FF => { /* timer outputs are read-only */ }
            // ARAM, including writes that fall under the IPL window,
            // the ROM shadows reads but the underlying ARAM is still
            // written.
            _ => self.aram[a as usize] = value,
        }
    }

    /// A DSPDATA (`$F3`) write: the selected DSP register takes `value`.
    fn write_dsp_data(&mut self, value: u8) {
        // Record the *selected* DSP register before the write so a
        // `DspRegisterWrite` event breakpoint can match it. The S-DSP
        // address register does not auto-increment, so the index is
        // stable across the write.
        if self.dsp_event_armed {
            self.dsp_write_events.push(self.dsp.addr() & 0x7F);
        }
        // The sound log takes the writes the DSP takes: an address with
        // bit 7 set reads the register file and writes none.
        let register = self.dsp.addr();
        if let Some(log) = self.sound_log.as_deref_mut() {
            if register & 0x80 == 0 && log.logger.logs_writes() {
                log.logger.extend([SoundLogEntry {
                    time: log.samples,
                    chip: 0,
                    event: SoundEvent::Write {
                        register: u16::from(register),
                        value,
                    },
                }]);
            }
        }
        if self.key_on_armed && self.dsp.writes_key_on(value) {
            self.key_on_written = true;
        }
        self.dsp.write_data(value);
    }

    /// Apply a CONTROL (`$F1`) write: timer enable edges, the two
    /// port-clear strobes, and the persistent IPL-enable bit.
    fn write_control(&mut self, value: u8) {
        self.timer0.set_enabled(value & 0x01 != 0);
        self.timer1.set_enabled(value & 0x02 != 0);
        self.timer2.set_enabled(value & 0x04 != 0);
        // Bit 4 clears the CPU->APU latches for ports 0/1, bit 5 for
        // ports 2/3. These are write-strobes: they clear the latch
        // the SPC700 reads, they are not stored.
        if value & 0x10 != 0 {
            self.ports_cpu_to_apu[0] = 0;
            self.ports_cpu_to_apu[1] = 0;
        }
        if value & 0x20 != 0 {
            self.ports_cpu_to_apu[2] = 0;
            self.ports_cpu_to_apu[3] = 0;
        }
        self.control = value;
    }
}

/// The SPC700's bus for one instruction ([`crate::apu::Apu::catch_up_to`]
/// steps it against one): [`ApuState`]'s memory map, and the
/// instruction's time. It counts the cycles the SPC700 makes, each read,
/// write and idle cycle its own (the CPU reports them in the chip's
/// order), and an access that reaches a timer, a read of its output or a
/// write of CONTROL or of a target, ticks the timers through its own
/// cycle first: the chip's timers run while the instruction does, and an
/// access takes its data at the end of its cycle (ares steps a cycle's
/// timers before its data). The cycles after the last such access are
/// ticked when the instruction ends ([`Self::timers_cycle`]).
pub(super) struct ApuBus<'a> {
    pub(super) state: &'a mut ApuState,
    /// The cycles of the instruction the bus has seen.
    cycle: u32,
    /// The cycle of the instruction the timers have been ticked through.
    timers_cycle: u32,
}

impl<'a> ApuBus<'a> {
    /// The bus at the start of an instruction.
    pub(super) fn new(state: &'a mut ApuState) -> Self {
        Self {
            state,
            cycle: 0,
            timers_cycle: 0,
        }
    }

    /// The cycle of the instruction the timers have been ticked through:
    /// its cycles after it are still to tick.
    pub(super) fn timers_cycle(&self) -> u32 {
        self.timers_cycle
    }

    /// Tick the timers through the cycle just counted, the access's own.
    fn tick_timers_to_access(&mut self) {
        self.state.tick_timers(self.cycle - self.timers_cycle);
        self.timers_cycle = self.cycle;
    }
}

impl Addressable for ApuBus<'_> {
    fn read(&mut self, addr: u32) -> u8 {
        let a = (addr & 0xFFFF) as u16;
        self.cycle += 1;
        if matches!(a, 0x00FD..=0x00FF) {
            self.tick_timers_to_access();
        }
        self.state.read(a)
    }

    fn write(&mut self, addr: u32, value: u8) {
        let a = (addr & 0xFFFF) as u16;
        self.cycle += 1;
        if matches!(a, 0x00F1 | 0x00FA..=0x00FC) {
            self.tick_timers_to_access();
        }
        self.state.write(a, value);
    }

    fn idle_cycle(&mut self) {
        self.cycle += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> ApuState {
        ApuState::new()
    }

    #[test]
    fn ipl_window_reads_rom_when_enabled() {
        let mut s = state();
        let mut bus = ApuBus::new(&mut s);
        assert_eq!(bus.read(0xFFC0), IPL_ROM[0]);
        assert_eq!(bus.read(0xFFFF), IPL_ROM[63]);
    }

    #[test]
    fn ipl_window_reads_aram_when_disabled() {
        let mut s = state();
        s.aram[0xFFC0] = 0x5A;
        s.control = 0; // IPL disabled
        let mut bus = ApuBus::new(&mut s);
        assert_eq!(bus.read(0xFFC0), 0x5A);
    }

    #[test]
    fn writes_under_ipl_window_hit_aram() {
        let mut s = state();
        {
            let mut bus = ApuBus::new(&mut s);
            bus.write(0xFFC0, 0x77);
            // Read still shadows the ROM while enabled.
            assert_eq!(bus.read(0xFFC0), IPL_ROM[0]);
        }
        assert_eq!(s.aram[0xFFC0], 0x77);
    }

    #[test]
    fn cpu_to_apu_ports_are_read_only_to_the_spc() {
        let mut s = state();
        s.ports_cpu_to_apu = [0x11, 0x22, 0x33, 0x44];
        let mut bus = ApuBus::new(&mut s);
        assert_eq!(bus.read(0x00F4), 0x11);
        assert_eq!(bus.read(0x00F7), 0x44);
        // A SPC write to $F4-$F7 lands in the *other* direction.
        bus.write(0x00F4, 0xEE);
        assert_eq!(bus.read(0x00F4), 0x11); // unchanged input latch
        assert_eq!(bus.state.ports_apu_to_cpu[0], 0xEE);
    }

    #[test]
    fn aux_registers_round_trip() {
        let mut s = state();
        let mut bus = ApuBus::new(&mut s);
        bus.write(0x00F8, 0xA1);
        bus.write(0x00F9, 0xB2);
        assert_eq!(bus.read(0x00F8), 0xA1);
        assert_eq!(bus.read(0x00F9), 0xB2);
    }

    #[test]
    fn control_bit4_clears_input_ports_0_and_1() {
        let mut s = state();
        s.ports_cpu_to_apu = [0x11, 0x22, 0x33, 0x44];
        let mut bus = ApuBus::new(&mut s);
        bus.write(0x00F1, 0x10);
        assert_eq!(bus.state.ports_cpu_to_apu, [0, 0, 0x33, 0x44]);
    }

    #[test]
    fn control_bit5_clears_input_ports_2_and_3() {
        let mut s = state();
        s.ports_cpu_to_apu = [0x11, 0x22, 0x33, 0x44];
        let mut bus = ApuBus::new(&mut s);
        bus.write(0x00F1, 0x20);
        assert_eq!(bus.state.ports_cpu_to_apu, [0x11, 0x22, 0, 0]);
    }

    #[test]
    fn control_enables_timers_and_keeps_ipl_bit() {
        let mut s = state();
        let mut bus = ApuBus::new(&mut s);
        bus.write(0x00F1, 0x81); // IPL + timer0
        assert!(bus.state.timer0.enabled());
        assert!(!bus.state.timer1.enabled());
        assert!(bus.state.ipl_enabled());
    }

    /// `state` with `program` at `$0200`, and the SPC700 there with the
    /// direct page at 0.
    fn at_0200(state: &mut ApuState, program: &[u8]) -> spc700::Spc700 {
        state.aram[0x200..0x200 + program.len()].copy_from_slice(program);
        let mut cpu = spc700::Spc700::new();
        cpu.pc = 0x0200;
        cpu.psw = 0;
        cpu
    }

    /// Timer 2 (64 kHz) enabled with a target of 1, `left` SPC700 cycles
    /// short of its next prescaler tick.
    fn timer2_ticking_in(state: &mut ApuState, left: u32) {
        state.timer2.set_enabled(true);
        state.timer2.set_target(1);
        state.timer2.tick(DIVISOR_64KHZ - left);
    }

    #[test]
    fn a_timer_output_read_sees_the_timer_through_its_own_cycle() {
        // MOV A, !$00FF reads on its fourth cycle: the tick four cycles
        // after the instruction's start is in what it reads.
        let mut s = state();
        timer2_ticking_in(&mut s, 4);
        let mut cpu = at_0200(&mut s, &[0xE5, 0xFF, 0x00]);
        let mut bus = ApuBus::new(&mut s);
        assert_eq!(cpu.step(&mut bus), 4);
        assert_eq!(bus.timers_cycle(), 4);
        assert_eq!(cpu.a, 1);
        assert_eq!(s.timer2.peek_output(), 0, "the read cleared it");

        // MOV A, $FF reads on its third: the same tick is not yet in it,
        // and the timer owes the instruction no cycle after the read.
        let mut s = state();
        timer2_ticking_in(&mut s, 4);
        let mut cpu = at_0200(&mut s, &[0xE4, 0xFF]);
        let mut bus = ApuBus::new(&mut s);
        assert_eq!(cpu.step(&mut bus), 3);
        assert_eq!(bus.timers_cycle(), 3);
        assert_eq!(cpu.a, 0);
        s.tick_timers(1);
        assert_eq!(s.timer2.peek_output(), 1);
    }

    #[test]
    fn a_store_to_a_timer_output_clears_it() {
        // MOV $FF, A reads its destination before the write, which the
        // output ignores.
        let mut s = state();
        timer2_ticking_in(&mut s, DIVISOR_64KHZ);
        s.tick_timers(DIVISOR_64KHZ);
        assert_eq!(s.timer2.peek_output(), 1);
        let mut cpu = at_0200(&mut s, &[0xC4, 0xFF]);
        cpu.a = 0x5A;
        let mut bus = ApuBus::new(&mut s);
        cpu.step(&mut bus);
        assert_eq!(s.timer2.peek_output(), 0);
    }

    #[test]
    fn a_control_write_takes_effect_on_its_cycle() {
        // MOV $F1, #$01 enables timer 0 on its fifth and last cycle; its
        // prescaler ticks on the first, while the timer is still off.
        let mut s = state();
        s.timer0.tick(DIVISOR_8KHZ - 1);
        s.timer0.set_target(1);
        let mut cpu = at_0200(&mut s, &[0x8F, 0x01, 0xF1]);
        let (cycles, ticked) = {
            let mut bus = ApuBus::new(&mut s);
            (cpu.step(&mut bus), bus.timers_cycle())
        };
        assert_eq!((cycles, ticked), (5, 5));
        assert!(s.timer0.enabled());
        assert_eq!(s.timer0.peek_output(), 0);
    }

    #[test]
    fn dsp_addr_data_through_bus() {
        let mut s = state();
        let mut bus = ApuBus::new(&mut s);
        bus.write(0x00F2, 0x10);
        bus.write(0x00F3, 0xC3);
        assert_eq!(bus.read(0x00F2), 0x10);
        assert_eq!(bus.read(0x00F3), 0xC3);
    }
}
