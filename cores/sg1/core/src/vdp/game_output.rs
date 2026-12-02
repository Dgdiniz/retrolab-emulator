//! Registers 29, 30 and 31, which the VDP does not have: a game writes its
//! output for its developer there, as register-write words to the control
//! port. Each write to register 30 is a character of a line (`$9Exx`), and
//! a 0 ends the line (`$9E00`); any write to register 29 asks the debugger
//! to stop; register 31 starts a timer (`$9F80`) and stops it (`$9F40`),
//! counted in 68000 cycles. The VDP itself reads none of them: what the
//! game writes there is the host's, recorded in retro-core's `GameOutput`,
//! and is in no savestate and no state hash.

use retro_core::debug::{ClockReading, GameOutput};

use super::Vdp;
use crate::timing::GenesisTiming;

/// The first of the registers the game's output is written to: none below
/// it is one.
pub(super) const FIRST_OUTPUT_REGISTER: usize = STOP_REGISTER;
/// A write of any value asks the debugger to stop.
const STOP_REGISTER: usize = 29;
/// Each value written is a character of a line; a 0 ends the line.
const TEXT_REGISTER: usize = 30;
/// The timer: started by `$80`, stopped by `$40`; any other value does
/// nothing.
const TIMER_REGISTER: usize = 31;
const TIMER_START: u8 = 0x80;
const TIMER_STOP: u8 = 0x40;

impl Vdp {
    /// A write of `value` to register `reg_num`, one the game's output is
    /// written to ([`FIRST_OUTPUT_REGISTER`] and above), in either display
    /// mode.
    pub(super) fn write_output_register(&mut self, reg_num: usize, value: u8) {
        let frame = self.frame_being_drawn;
        match reg_num {
            STOP_REGISTER => self.game_output.halt(frame),
            TEXT_REGISTER if value == 0 => self.game_output.end_line(frame),
            TEXT_REGISTER => self.game_output.write_char(value),
            TIMER_REGISTER if value == TIMER_START => {
                let now = self.port_clock();
                self.game_output.start_timer(frame, now);
            }
            TIMER_REGISTER if value == TIMER_STOP => {
                let now = self.port_clock();
                self.game_output.stop_timer(frame, now);
            }
            _ => {}
        }
    }

    /// The 68000's cycle count where the instruction writing a port began,
    /// as the bus gives it before each port write: the clock the output's
    /// timer reads. Not part of the savestate.
    #[inline]
    pub fn note_port_cycle(&mut self, cycle: u64) {
        self.port_cycle = cycle;
    }

    /// The clocks where the instruction writing a port began: the 68000's
    /// cycles, and the master clocks, seven of them a cycle.
    fn port_clock(&self) -> ClockReading {
        let divider = u64::from(self.timing.region.cpu_divider());
        ClockReading {
            master_clocks: self.port_cycle * divider,
            cpu_cycles: self.port_cycle,
        }
    }

    /// What the game wrote to registers 29 to 31, waiting for the host.
    pub fn game_output(&self) -> &GameOutput {
        &self.game_output
    }

    /// The recorder of what the game writes to registers 29 to 31.
    pub fn game_output_mut(&mut self) -> &mut GameOutput {
        &mut self.game_output
    }
}
