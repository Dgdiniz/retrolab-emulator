//! The machine step: one 68000 instruction, or a step of the 68000 a
//! transfer from its memory holds off its bus, and what its time does to
//! the rest of the machine (the Z80, the YM2612, the PSG, and the VDP's
//! FIFO, transfers and vertical interrupt delay), for every tier of the
//! frame driver and the step a host asks for, and the Z80's own step.

use super::frame::{LineRun, YmRatio, Z80Ratio};
use super::GenesisEmulator;
use crate::debugger::{record_z80_trace, SOUND_CPU};
use crate::timing::GenesisTiming;
use crate::z80_bus::{Z80Bus, BANK_HOLD_CYCLES, BANK_WAIT_CYCLES};
use retro_core::cpu::Clockable;
use retro_core::frame::{Flow, StepHooks, Stepped};
use retro_core::sub_clock::{ClockRatio, SubClock};

use retro_core::*;

impl GenesisEmulator {
    /// Step the Z80 CPU one instruction (debug path, 68K frozen): the Z80
    /// runs ahead of the present by the instruction's cycles, which its
    /// clock keeps as its lead, so the frame's steps pay them back when it
    /// goes on. The YM2612 keeps up with the Z80; the PSG keeps to the
    /// master clock. A read or write on the 68000's bus, through the bank
    /// window or at the VDP's window, waits as in a frame, for the end of a
    /// transfer that holds that bus too; the 68000, which the host holds
    /// still, loses nothing to it.
    pub(super) fn step_z80(&mut self) -> StepResult {
        self.release_z80_reset();

        // Can't step if Z80 is in reset or bus is requested by 68K
        if self.bus.is_z80_reset() || self.bus.is_z80_bus_requested() {
            self.refresh_debugger_state();
            return StepResult {
                cycles: 0,
                breakpoint_hit: false,
                instruction_executed: false,
            };
        }

        // Capture pre-execution state for trace and history
        let pre_pc = self.z80.pc;
        let z80_tracing = self.debugger.tracing(SOUND_CPU);
        let z80_history = self.debugger.is_history_enabled(SOUND_CPU);
        let scanline = self.bus.vdp().timing().scanline;

        // Check for interrupts before stepping
        let z80_irq = self.z80_irq_pending;
        let divider = u64::from(self.region.cpu_divider().max(1));
        let mut z80_bus = self.bus.create_z80_bus();
        let (processed, irq_cycles) = self.z80.check_interrupts(&mut z80_bus, z80_irq, false);
        let mut total_cycles = 0u32;
        // A take leaves the line as it is, low for the rest of its line.
        if processed {
            total_cycles += irq_cycles;
        }

        // The instruction's bytes at PC (up to 4), read without side effects
        // before the step, and disassembled for the history while it is on.
        let raw_bytes = z80_bus.instruction_bytes(pre_pc);
        let disasm_text =
            z80_history.then(|| crate::z80::disasm::disassemble_from_bytes(pre_pc, &raw_bytes).0);

        // Record Z80 trace BEFORE step (captures pre-execution state, as a
        // frame's Z80 runs record it)
        if z80_tracing {
            record_z80_trace(&mut self.debugger, &self.z80, scanline, raw_bytes);
        }

        // Coverage: mark the Z80 PC we are about to execute from.
        self.debugger.record_coverage(SOUND_CPU, u32::from(pre_pc));

        // Execute one Z80 instruction
        let cycles = self.z80.step(&mut z80_bus);
        let banked = z80_bus.take_bank_accesses();
        total_cycles += cycles + banked * BANK_WAIT_CYCLES;

        // The Z80 ran past the present, the YM2612 following it
        self.line.z80_clock.ran(total_cycles);
        if banked > 0 {
            let wait = Self::transfer_wait(
                &self.line.z80_clock,
                z80_bus.pending_dma_stall_mclks(),
                divider,
            );
            self.line.z80_clock.ran(wait);
            total_cycles += wait;
        }
        self.line.z80_executed += total_cycles;
        self.line.ym_clocked +=
            Self::ym_follows_z80(&mut self.line.ym_clock, &self.line.z80_clock, &mut z80_bus);

        // Record Z80 instruction history using pre-execution PC and disassembly
        if let Some(instruction) = disasm_text {
            self.debugger.record_history(
                SOUND_CPU,
                InstructionTrace {
                    address: u32::from(pre_pc),
                    instruction,
                    registers_before: Vec::new(),
                    cycle_count: total_cycles,
                },
            );
        }

        // A breakpoint where the Z80 goes next stops this step: the check its
        // own step makes, the only one any Z80 breakpoint gets.
        let bp_hit = self
            .debugger
            .check_execute_next(SOUND_CPU, u32::from(self.z80.pc), None);
        self.refresh_debugger_state();

        StepResult {
            cycles: total_cycles,
            breakpoint_hit: bp_hit,
            instruction_executed: true,
        }
    }
}

impl GenesisEmulator {
    /// Refresh the 68K pending interrupt level from the current VDP state.
    ///
    /// Refresh the VINT interrupt level from VDP state (level-triggered).
    ///
    /// The Genesis VDP's /INT output is level-triggered:
    ///   /INT_ACTIVE = F_FLAG (vblank_pending) AND VINT_ENABLE (register 1 bit 5)
    ///
    /// The F flag is cleared by IACK (interrupt acknowledge) when the 68K takes
    /// the VINT, NOT by reading the VDP status register (MAME and Genesis Plus
    /// GX agree).
    pub(super) fn refresh_vdp_interrupt_level(&mut self) {
        let vblank_pending = self.bus.vdp().timing().vblank_pending;
        let vint_enabled = (self.bus.vdp().registers()[1] & 0x20) != 0;
        // The F flag may be set while the 68K IRQ request is still being held
        // off part-way into line 224; don't assert level 6
        // until that delay has elapsed.
        let vint_active = vblank_pending && vint_enabled && !self.bus.vdp().vint_request_delayed();
        if vint_active {
            self.cpu.pending_irq_level = self.cpu.pending_irq_level.max(6);
        } else if self.cpu.pending_irq_level == 6 {
            self.cpu.pending_irq_level = 0;
        }
    }

    /// Handle interrupt acknowledge (IACK) after the 68K takes an interrupt.
    /// Clears the appropriate VDP flags based on the acknowledged interrupt level.
    /// (MAME and Genesis Plus GX clear them at the same point.)
    pub(super) fn handle_interrupt_ack(&mut self, level: u8) {
        if level >= 6 {
            self.bus.vdp_mut().ack_vint_iack();
        }
    }

    /// One step of the 68000 and what its time does to the rest of the
    /// machine, for every tier of the frame driver and the step a host asks
    /// for (`retro_core::frame::FrameMachine::machine_step`).
    ///
    /// In its order: the VDP's FIFO drained by the previous step's time and
    /// the pending interrupt taken (once an instruction: a step stopped in
    /// front of its instruction goes on from after them); the bus's counters
    /// cleared and the clock stamped; the instruction, with the hooks around
    /// it, or a stopped 68000's idle step (4 cycles, nothing run, no hook);
    /// the vertical interrupt a register write re-asserted, the FIFO's and
    /// the Z80 bus's waits, the DRAM refresh, the step's total cycles
    /// (the interrupt's among them, once) on the clock, the transfers and
    /// the vertical interrupt's delay counted down by them; then the step's
    /// share of the line for the PSG, the beam, the Z80 and the YM2612. A
    /// 68000 that a transfer from its memory holds off its bus takes a held
    /// step instead ([`Self::held_by_transfer`]).
    ///
    /// Returns `None` when an execute breakpoint stopped it in front of its
    /// instruction.
    #[inline(always)]
    pub(super) fn step_main_cpu<H: StepHooks<Self>>(
        &mut self,
        run: &mut LineRun,
        hooks: &mut H,
    ) -> Option<Stepped> {
        if !run.has_rom {
            return Some(Stepped {
                elapsed: 0,
                instruction: false,
            });
        }

        if !run.resume {
            // A transfer from 68000 memory holds the 68000 off its bus from
            // the command's second word to the transfer's end: the step
            // runs no instruction and takes no interrupt, and spends the
            // transfer's time.
            if self.bus.vdp().pending_dma_stall_mclks() > 0 {
                return Some(self.held_by_transfer(run, hooks));
            }

            // Tick VDP FIFO drain based on previous step's cycles
            if self.last_step_cycles > 0 {
                let elapsed_mclks =
                    u64::from(self.last_step_cycles) * u64::from(self.region.cpu_divider());
                self.bus.vdp_mut().tick_fifo(elapsed_mclks);
            }

            // Process pending interrupts between instructions (68000 checks
            // IPL at every instruction boundary, not just at scanline
            // boundaries). This is critical for instructions like
            // ANDI/ORI/EORI to SR and RTE that change the interrupt mask
            // mid-scanline. The interrupt's cycles join the step's total.
            self.refresh_vdp_interrupt_level();
            let interrupted = self.cpu.pc;
            let level = self.cpu.pending_irq_level;
            let irq_cycles = self.cpu.process_pending_interrupts(&mut self.bus);
            self.interrupt_cycles = irq_cycles;
            if irq_cycles > 0 {
                self.handle_interrupt_ack(level);
                hooks.interrupt_taken(self, interrupted);
                hooks.raised(self, move |m| m.interrupt_event_hit(level));
            }
        }
        run.resume = false;

        // Reset bus cycles and the stalls the instruction charges: a stall
        // counted before it (a host's write through the 68000's bus, between
        // two steps) is no instruction's.
        self.bus.cycles_executed = 0;
        self.bus.vdp_wait_cycles = 0;
        self.bus.z80_bus_wait_cycles = 0;

        // Set YM2612 CPU cycle for timestamp-based busy flag. The stamp is
        // the time before the instruction, its interrupt not counted yet.
        self.bus.ym2612_mut().current_cpu_cycle = self.master_cycles;
        self.bus.m68k_cycle = self.master_cycles;

        // A taken interrupt wakes the CPU, so a stopped one took none here:
        // it idles, running no instruction.
        let instruction = !self.cpu.stopped;
        let cycles = if instruction {
            let pc = self.cpu.pc;
            let start = match hooks.before_instruction(self, pc) {
                Flow::Run(start) => start,
                Flow::StopBefore => {
                    run.resume = true;
                    return None;
                }
            };
            hooks.chip_start("68000");
            let cycles = self.cpu.step(&mut self.bus);
            hooks.chip_finish(1);
            hooks.after_instruction(self, start, cycles);
            cycles
        } else {
            self.cpu.step(&mut self.bus)
        };

        // Check if a VDP register write caused VINT re-assertion
        if self.bus.vdp().should_trigger_vint() {
            let vint_enabled = (self.bus.vdp().registers()[1] & 0x20) != 0;
            if vint_enabled && !self.bus.vdp().vint_request_delayed() {
                self.cpu.request_interrupt(6);
            }
            self.bus.vdp_mut().ack_vint();
        }

        // Add VDP FIFO wait cycles
        let fifo_wait = self.bus.vdp_wait_cycles;
        self.bus.vdp_wait_cycles = 0;

        // Add 68K stall cycles for Z80-bus ($A00000-$A0FFFF) accesses this step.
        let z80_wait = self.bus.z80_bus_wait_cycles;
        self.bus.z80_bus_wait_cycles = 0;

        let refresh = self.bus_refresh_penalty();
        let total = self.interrupt_cycles + cycles + fifo_wait + refresh + z80_wait;
        self.master_cycles += u64::from(total);

        // Accumulate master clocks for VDP timing
        let total_mclks = u64::from(total) * u64::from(self.region.cpu_divider());
        self.step_master_clocks_accumulated += total_mclks;

        // Update DMA progress
        self.bus.vdp_mut().tick_dma(total_mclks);
        // Advance the deferred-VINT countdown (the request lands part-way into the line)
        self.bus.vdp_mut().tick_vint_delay(total_mclks);

        // Save total cycles for FIFO drain timing in next step
        self.last_step_cycles = total;
        hooks.raised(self, Self::video_event_hit);

        // Update HBLANK approximation based on 68K cycle position
        let spent = (self.master_cycles - run.grid) as u32;
        self.bus.vdp_mut().set_hblank_approx(spent, run.budget);

        // Handle Z80 reset-release transition per-instruction
        self.release_z80_reset();

        // Interleaved 68K + Z80 + YM2612 execution for this scanline.
        // Running the Z80 after each 68K instruction ensures the Z80 can
        // execute even when the bus is only briefly free mid-scanline (e.g.
        // Gaiares checks a Z80 init flag shortly after releasing the Z80 from
        // reset).
        //
        // Clock ratios (from master clock):
        //   Z80: master / 15, 68K/YM2612: master / 7
        //   So Z80_cycles = 68K_cycles * 7 / 15

        // The step's time on the sound clocks: the PSG has it at once, so a
        // register write lands on the output sample of its own time, and
        // the Z80 owes it. Once the Z80 owes more than 3 cycles it runs to
        // the present, its last instruction's overshoot kept as its lead,
        // which the next steps pay back; the YM2612 follows it, and then
        // has the rest of the step's time.
        let mut held = 0;
        if self.sound_time_passes(run, hooks) && run.z80_clock.owes_more_than(3) {
            held = self.catch_up_z80(run, hooks);
        }
        self.ym_to_present(run, hooks);

        Some(Stepped {
            elapsed: u64::from(total + held),
            instruction,
        })
    }

    /// A step of the 68000 while a transfer from its memory holds it off
    /// its bus (Charles MacDonald's VDP documentation: "When doing 68K ->
    /// VDP RAM transfers, the 68000 is frozen", from the command's second
    /// word until the transfer ends): no instruction and no interrupt, the
    /// transfer's time spent up to the line's end, its last part rounded up
    /// to a whole 68000 cycle, as the 68000 resumes on its own clock. The
    /// time passes as a step's does: on the master clock, the VDP's FIFO,
    /// transfers and vertical interrupt delay, the beam and the sound
    /// clocks, the Z80 running through it unless it is held.
    fn held_by_transfer<H: StepHooks<Self>>(
        &mut self,
        run: &mut LineRun,
        hooks: &mut H,
    ) -> Stepped {
        let divider = u64::from(self.region.cpu_divider().max(1));
        // The FIFO drains by the previous step's time, as at any step.
        if self.last_step_cycles > 0 {
            self.bus
                .vdp_mut()
                .tick_fifo(u64::from(self.last_step_cycles) * divider);
        }
        let pending = self.bus.vdp().pending_dma_stall_mclks();
        let line_rest = (run.grid + u64::from(run.budget))
            .saturating_sub(self.master_cycles)
            .max(1);
        let cycles = pending.div_ceil(divider).min(line_rest);
        self.bus
            .vdp_mut()
            .drain_dma_stall_mclks((cycles * divider).min(pending));
        let cycles = cycles as u32;
        self.master_cycles += u64::from(cycles);
        let mclks = u64::from(cycles) * divider;
        self.step_master_clocks_accumulated += mclks;
        self.bus.vdp_mut().tick_dma(mclks);
        self.bus.vdp_mut().tick_vint_delay(mclks);
        self.last_step_cycles = cycles;
        hooks.raised(self, Self::video_event_hit);
        let spent = (self.master_cycles - run.grid) as u32;
        self.bus.vdp_mut().set_hblank_approx(spent, run.budget);
        let mut held = 0;
        if self.sound_time_passes(run, hooks) && run.z80_clock.owes_more_than(3) {
            held = self.catch_up_z80(run, hooks);
        }
        self.ym_to_present(run, hooks);
        Stepped {
            elapsed: u64::from(cycles + held),
            instruction: false,
        }
    }

    /// Master time passes to the present on the sound clocks: the PSG runs
    /// every whole clock of it at once, at master/15 whether or not the Z80
    /// has its bus, and the Z80 owes them, unless it is held (in reset, off
    /// its bus, or with no cartridge to run), when it owes nothing; the
    /// YM2612 owes the time too, until it is brought to the present.
    /// Returns whether the Z80 runs.
    #[inline(always)]
    pub(super) fn sound_time_passes<H: StepHooks<Self>>(
        &mut self,
        run: &mut LineRun,
        hooks: &mut H,
    ) -> bool {
        let clocks = run.z80_clock.pass_to(self.master_cycles) as u32;
        run.ym_clock.pass_to(self.master_cycles);
        if clocks > 0 {
            hooks.chip_start("PSG");
            self.bus.psg_mut().clock(clocks);
            hooks.chip_finish(0);
            run.psg_clocked += clocks;
        }
        let runs = run.has_rom && !self.bus.is_z80_reset() && !self.bus.is_z80_bus_requested();
        if !runs {
            run.z80_clock.hold();
        }
        runs
    }

    /// The YM2612 brought to the present where it stands behind it.
    #[inline(always)]
    pub(super) fn ym_to_present<H: StepHooks<Self>>(&mut self, run: &mut LineRun, hooks: &mut H) {
        if run.ym_clock.owes() {
            let clocks = (-run.ym_clock.lead()) as u32;
            hooks.chip_start("YM2612");
            self.bus.ym2612_mut().clock(clocks);
            hooks.chip_finish(0);
            run.ym_clock.ran(clocks);
            run.ym_clocked += clocks;
        }
    }

    /// The Z80's cycles still to wait after an access it made to the
    /// 68000's bus, its clock `clock` standing where the access ended, while
    /// a transfer from 68000 memory holds that bus for `rest_mclks` master
    /// clocks more: the access completes when the transfer ends (Kabuto's
    /// measurements, md.railgun.works and Mask of Destiny: the Z80 is not
    /// granted the 68000's bus until the transfer is done), so the Z80
    /// stands at the 68000 cycle the held 68000 resumes on.
    #[inline(always)]
    pub(super) fn transfer_wait(clock: &SubClock<Z80Ratio>, rest_mclks: u64, divider: u64) -> u32 {
        if rest_mclks == 0 {
            return 0;
        }
        let rest = rest_mclks.div_ceil(divider);
        let (due, _) = Z80Ratio::default().split(rest, clock.credit());
        (due as i64 - clock.lead()).max(0) as u32
    }

    /// The YM2612 brought to the Z80's place where it stands behind it, so
    /// a write the Z80 makes lands at the Z80's own time. Returns the
    /// clocks it was given.
    #[inline(always)]
    fn ym_follows_z80(
        ym: &mut SubClock<YmRatio>,
        z80: &SubClock<Z80Ratio>,
        bus: &mut Z80Bus<'_>,
    ) -> u32 {
        let behind = z80.master_lead() - ym.lead();
        if behind <= 0 {
            return 0;
        }
        let clocks = behind as u32;
        bus.clock_ym2612(clocks);
        ym.ran(clocks);
        clocks
    }

    /// Run the Z80 to the present, the cycles its clock says it owes: its
    /// interrupt line, its trace while it is traced, its coverage, and the
    /// YM2612 brought along to its place. The Z80's work after a 68000
    /// instruction and at a line's start and end. Each read or write it
    /// makes on the 68000's bus, through the bank window or at the VDP's
    /// window, waits for that bus, and holds the 68000 off it: that time
    /// passes on the master clock once the
    /// Z80 has run, the 68000 running none of it. While a transfer from
    /// 68000 memory holds that bus, the access waits for the transfer's
    /// end, and the Z80 runs nothing more before it ([`Self::transfer_wait`]).
    /// Returns the 68000's cycles held.
    #[inline(always)]
    pub(super) fn catch_up_z80<H: StepHooks<Self>>(
        &mut self,
        run: &mut LineRun,
        hooks: &mut H,
    ) -> u32 {
        let tracing = run.z80_tracing;
        // Only the trace reads the line; the run never crosses one.
        let scanline = if tracing {
            self.bus.vdp().timing().scanline
        } else {
            0
        };
        let irq = run.z80_irq;
        let mut clock = run.z80_clock;
        let mut ym = run.ym_clock;
        let mut executed = run.z80_executed;
        let mut ym_clocked = run.ym_clocked;
        let mut instructions = 0u32;
        let mut held = 0u32;
        let divider = u64::from(self.region.cpu_divider().max(1));
        hooks.chip_start("Z80");
        {
            let mut z80_bus = self.bus.create_z80_bus();
            while clock.owes() {
                if tracing {
                    let raw_bytes = z80_bus.instruction_bytes(self.z80.pc);
                    record_z80_trace(&mut self.debugger, &self.z80, scanline, raw_bytes);
                }
                let (processed, irq_cycles) = self.z80.check_interrupts(&mut z80_bus, irq, false);
                // A take leaves the line low for the rest of its line: a
                // handler that returns within it is entered again (Charles
                // MacDonald: a short handler "would be triggered multiple
                // times").
                if processed {
                    executed += irq_cycles;
                    clock.ran(irq_cycles);
                    ym_clocked += Self::ym_follows_z80(&mut ym, &clock, &mut z80_bus);
                }
                self.debugger
                    .record_coverage(SOUND_CPU, u32::from(self.z80.pc));
                let zc = self.z80.step(&mut z80_bus);
                // The reads and writes the instruction (and an interrupt
                // it took) made on the 68000's bus.
                let banked = z80_bus.take_bank_accesses();
                let zc = zc + banked * BANK_WAIT_CYCLES;
                held += banked * BANK_HOLD_CYCLES;
                clock.ran(zc);
                let wait = if banked > 0 {
                    Self::transfer_wait(&clock, z80_bus.pending_dma_stall_mclks(), divider)
                } else {
                    0
                };
                clock.ran(wait);
                executed += zc + wait;
                ym_clocked += Self::ym_follows_z80(&mut ym, &clock, &mut z80_bus);
                instructions += 1;
            }
        }
        hooks.chip_finish(instructions);
        run.z80_irq = irq;
        run.z80_clock = clock;
        run.ym_clock = ym;
        run.z80_executed = executed;
        run.ym_clocked = ym_clocked;
        if held > 0 {
            // The held time is the sound clocks' too: the PSG has it at
            // once and the Z80 owes it, as after any of the 68000's time,
            // and the YM2612 is brought to the present it now stands
            // behind, so a save between two steps finds every clock where
            // a load derives it.
            self.hold_68000(held);
            self.sound_time_passes(run, hooks);
            self.ym_to_present(run, hooks);
        }
        held
    }

    /// The 68000 held off its bus for `cycles` of its own: the time passes
    /// as an instruction's would, on the master clock, the VDP's transfers
    /// and interrupt delay and its FIFO, and the line's budget, with no
    /// instruction run.
    fn hold_68000(&mut self, cycles: u32) {
        self.master_cycles += u64::from(cycles);
        let mclks = u64::from(cycles) * u64::from(self.region.cpu_divider());
        self.step_master_clocks_accumulated += mclks;
        self.bus.vdp_mut().tick_dma(mclks);
        self.bus.vdp_mut().tick_vint_delay(mclks);
        self.last_step_cycles += cycles;
    }

    /// The Z80 let out of reset by the 68000: it starts at address 0, its
    /// stack at the top, interrupts off, mode 0.
    #[inline(always)]
    fn release_z80_reset(&mut self) {
        if self.bus.take_z80_reset_release() {
            self.z80.pc = 0x0000;
            self.z80.sp = 0xFFFF;
            self.z80.iff1 = false;
            self.z80.iff2 = false;
            self.z80.im = 0;
            self.z80.halted = false;
            self.z80.ei = 0;
        }
    }

    /// 68K DRAM-refresh bus-steal penalty, in 68K cycles, for the instruction
    /// about to be accounted. The Mega Drive steals the 68000 bus for DRAM
    /// refresh roughly every `128` CPU cycles, stalling the CPU `+2` cycles.
    /// It is checked once per instruction against the absolute cycle counter
    /// (the period and the penalty are the ones Genesis Plus GX uses).
    /// Returns `2` when `master_cycles` has reached the next refresh slot
    /// (advancing the slot), `0` otherwise. Folding the result into the
    /// instruction's `total_cycles` charges it to the line budget, `master_cycles`,
    /// and the VDP master-clock accumulator at once.
    fn bus_refresh_penalty(&mut self) -> u32 {
        const REFRESH_PERIOD_CYCLES: u64 = 128;
        const REFRESH_PENALTY_CYCLES: u32 = 2;
        if self.master_cycles >= self.bus_refresh_target {
            self.bus_refresh_target += REFRESH_PERIOD_CYCLES;
            REFRESH_PENALTY_CYCLES
        } else {
            0
        }
    }
}
