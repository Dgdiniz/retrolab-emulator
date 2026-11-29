//! YM2612 Low Frequency Oscillator (LFO)
//!
//! The LFO provides vibrato (PM - Pitch Modulation) and tremolo (AM - Amplitude Modulation).
//! It's a global effect that can be applied to all channels.
//!
//! Register 0x22:
//! - Bit 3: LFO Enable (0 = off, 1 = on)
//! - Bits 2-0: LFO Frequency (0-7)
//!
//! LFO Frequencies (Hz):
//! - 0: 3.98 Hz
//! - 1: 5.56 Hz
//! - 2: 6.02 Hz
//! - 3: 6.37 Hz
//! - 4: 6.88 Hz
//! - 5: 9.63 Hz
//! - 6: 48.1 Hz
//! - 7: 72.2 Hz

/// One of the chip's own samples in the unit a savestate holds the LFO's
/// count in, 1/65536ths of a sample, as older builds kept the count.
pub const CHIP_SAMPLE: u32 = 1 << 16;

/// LFO (Low Frequency Oscillator)
///
/// Provides vibrato (PM) and tremolo (AM) modulation.
pub struct Lfo {
    /// LFO enabled flag
    enabled: bool,

    /// LFO frequency index (0-7)
    frequency: u8,

    /// LFO phase accumulator (0-127): held at 0 while the LFO is off.
    phase: u8,

    /// The LFO's divider: an eight-bit count of the chip's samples, run
    /// from the chip's reset whether the LFO runs or not, which comes round
    /// to 0, a step of the LFO, when it holds every bit of the rate's
    /// pattern ([`Self::clock`]).
    counter: u8,

    /// Each rate's pattern: the divider comes round where it holds every bit
    /// of it, which from 0 is that many of the chip's samples (see `new`).
    frequency_dividers: [u8; 8],
}

impl Lfo {
    /// Create a new LFO
    pub fn new() -> Self {
        Self {
            enabled: false,
            frequency: 0,
            phase: 0,
            counter: 0,
            // Samples each LFO step lasts, per rate setting. The chip's LFO is
            // clocked once per FM sample (one each 144 input clocks), not per
            // chip clock, and a cycle is 128 steps: on the Mega Drive's 53,267
            // samples a second (NTSC), rate 0's 108 a step make a cycle of 3.85 Hz.
            // The chip's own figures (ymfm lists them as counts of 109, 78, ...,
            // one more by its convention), and the patterns its divider holds
            // when it comes round (Nuked-OPN2's reading of the die).
            frequency_dividers: [
                108, // 0: 3.98 Hz
                77,  // 1: 5.56 Hz
                71,  // 2: 6.02 Hz
                67,  // 3: 6.37 Hz
                62,  // 4: 6.88 Hz
                44,  // 5: 9.63 Hz
                8,   // 6: 48.1 Hz
                5,   // 7: 72.2 Hz
            ],
        }
    }

    /// Set LFO enable and frequency (register 0x22)
    ///
    /// Off, the LFO rests at its first step. Its divider runs on whether
    /// it is on or not (Nuked-OPN2's reading of the die; ymfm holds it
    /// while the LFO is off), so turned on, the LFO's first step comes when
    /// the divider next comes round, and a new rate takes the divider as it
    /// stands: it comes round when it next holds every bit of the new
    /// rate's pattern.
    pub fn set_control(&mut self, value: u8) {
        self.enabled = (value & 0x08) != 0;
        self.frequency = value & 0x07;
        if !self.enabled {
            self.phase = 0;
        }
    }

    /// Get LFO enabled status
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Get LFO frequency index
    pub fn get_frequency(&self) -> u8 {
        self.frequency
    }

    /// Run the LFO for one of the chip's samples (`Ym2612::generate_one_sample`
    /// calls this once a sample): where the divider holds every bit of the
    /// rate's pattern it comes round to 0 and the LFO steps (while it runs);
    /// then it counts the sample. From 0 a pattern's bits first all hold at
    /// the pattern itself, so a step comes every pattern's count of samples
    /// (108, 77, 71, 67, 62, 44, 8 and 5).
    #[inline]
    pub fn clock(&mut self) {
        let pattern = self.frequency_dividers[self.frequency as usize];
        if self.counter & pattern == pattern {
            self.counter = 0;
            if self.enabled {
                self.phase = (self.phase + 1) & 0x7F; // 0-127
            }
        }
        self.counter = self.counter.wrapping_add(1);
    }

    /// Get current LFO PM step for hardware-accurate PM table lookup
    ///
    /// Returns a value from 0 to 31: pitch modulation moves once every four
    /// LFO steps. `compute_lfo_pm_offset` uses it as an index into
    /// `LFO_PM_OUTPUT` along with PMS and F-number.
    pub fn get_pm_step(&self) -> u8 {
        if !self.enabled {
            return 0;
        }

        self.phase >> 2 // 0-31
    }

    /// Get current LFO value for PM (Pitch Modulation); the FM path reads `get_pm_step`
    ///
    /// Returns a value from 0 to 63 (triangle wave)
    pub fn get_pm_value(&self) -> i16 {
        if !self.enabled {
            return 0;
        }

        // Triangle wave: up from 0 to 63, then back down to 0
        let phase = self.phase;
        if phase < 64 {
            phase as i16 // 0 to 63
        } else {
            (127 - phase) as i16 // 63 down to 0
        }
    }

    /// Get current LFO value for AM (Amplitude Modulation)
    ///
    /// Returns a value from 0 to 126 in steps of two: a triangle over the
    /// LFO's 128 steps that starts at its peak, comes down to 0 over the
    /// first half and climbs back over the second. (The chip's own shape, as
    /// ymfm describes it; checked against Genesis Plus GX.) Off, the LFO
    /// rests at its first step, whose tremolo is the deepest: an operator
    /// with AM on takes 126, shifted by its channel's AMS, whether the LFO
    /// runs or not (Nuked-OPN2's reading of the die; ymfm notes that Venom
    /// plays notes so).
    pub fn get_am_value(&self) -> u8 {
        let from_the_valley = if self.phase < 64 {
            63 - self.phase
        } else {
            self.phase - 64
        };
        from_the_valley << 1
    }

    /// Get current phase (for debugging)
    pub fn get_phase(&self) -> u8 {
        self.phase
    }

    /// Reset LFO
    pub fn reset(&mut self) {
        self.enabled = false;
        self.frequency = 0;
        self.phase = 0;
        self.counter = 0;
    }
}

impl Default for Lfo {
    fn default() -> Self {
        Self::new()
    }
}

impl Lfo {
    /// The LFO as the layout holds it: the divider's count in
    /// [`CHIP_SAMPLE`]ths, the unit older builds kept their count of
    /// samples since the last step in, so a build that reads it as such
    /// steps when this one does, give or take a sample, once.
    pub fn to_savestate(&self) -> (bool, u8, u8, u32) {
        (
            self.enabled,
            self.frequency,
            self.phase,
            u32::from(self.counter) * CHIP_SAMPLE,
        )
    }

    /// The LFO a layout holds: the divider's count from its
    /// [`CHIP_SAMPLE`]ths (an older build's count of samples since the last
    /// step reads as the divider's, a sample short); the step at 0 while the
    /// LFO is off.
    pub fn from_savestate(&mut self, enabled: bool, frequency: u8, phase: u8, counter: u32) {
        self.enabled = enabled;
        self.frequency = frequency & 0x07;
        self.phase = if enabled { phase & 0x7F } else { 0 };
        self.counter = (counter / CHIP_SAMPLE) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lfo_creation() {
        let lfo = Lfo::new();

        assert!(!lfo.is_enabled());
        assert_eq!(lfo.get_frequency(), 0);
        assert_eq!(lfo.get_phase(), 0);
    }

    #[test]
    fn test_lfo_enable() {
        let mut lfo = Lfo::new();

        // Disable LFO
        lfo.set_control(0x00);
        assert!(!lfo.is_enabled());

        // Enable LFO, frequency 3
        lfo.set_control(0x0B); // 0b00001011
        assert!(lfo.is_enabled());
        assert_eq!(lfo.get_frequency(), 3);
    }

    #[test]
    fn test_lfo_frequency_setting() {
        let mut lfo = Lfo::new();

        for freq in 0..8 {
            lfo.set_control(0x08 | freq);
            assert_eq!(lfo.get_frequency(), freq);
            assert!(lfo.is_enabled());
        }
    }

    #[test]
    fn test_lfo_clock_disabled() {
        let mut lfo = Lfo::new();

        // LFO disabled, phase should not advance
        for _ in 0..10000 {
            lfo.clock();
        }

        assert_eq!(lfo.get_phase(), 0);
    }

    #[test]
    fn test_lfo_clock_enabled() {
        let mut lfo = Lfo::new();
        lfo.set_control(0x0F); // Enable, max frequency

        // Clock many times
        for _ in 0..10000 {
            lfo.clock();
        }

        // Phase should have advanced
        assert!(lfo.get_phase() > 0, "Phase should advance when enabled");
    }

    #[test]
    fn test_lfo_phase_wraparound() {
        let mut lfo = Lfo::new();
        lfo.set_control(0x0F); // Enable, max frequency

        let mut prev_phase = 0;
        let mut wrapped = false;

        // Clock until phase wraps around
        for _ in 0..100000 {
            lfo.clock();
            let current_phase = lfo.get_phase();

            if current_phase < prev_phase {
                wrapped = true;
                break;
            }

            prev_phase = current_phase;
        }

        assert!(wrapped, "Phase should wrap around from 127 to 0");
    }

    #[test]
    fn test_lfo_pm_value() {
        let mut lfo = Lfo::new();
        lfo.set_control(0x08); // Enable, frequency 0

        // Disabled: should return 0
        lfo.enabled = false;
        assert_eq!(lfo.get_pm_value(), 0);

        // Enabled: check triangle wave
        lfo.enabled = true;

        lfo.phase = 0;
        assert_eq!(lfo.get_pm_value(), 0);

        lfo.phase = 32;
        assert_eq!(lfo.get_pm_value(), 32);

        lfo.phase = 63;
        assert_eq!(lfo.get_pm_value(), 63);

        lfo.phase = 64;
        assert_eq!(lfo.get_pm_value(), 63);

        lfo.phase = 96;
        assert_eq!(lfo.get_pm_value(), 31);

        lfo.phase = 127;
        assert_eq!(lfo.get_pm_value(), 0);
    }

    #[test]
    fn test_lfo_am_value() {
        let mut lfo = Lfo::new();
        lfo.set_control(0x08); // Enable

        // Off, the LFO rests at its first step, whose tremolo is the
        // deepest
        lfo.set_control(0x00);
        assert_eq!(lfo.get_am_value(), 126);

        // Enabled: the triangle, peak first
        // Phase 0-63: (phase ^ 63) << 1 (126 down to 0)
        // Phase 64-127: (phase & 63) << 1 (0 up to 126)
        lfo.enabled = true;

        lfo.phase = 0;
        assert_eq!(lfo.get_am_value(), 126); // Start at max

        lfo.phase = 32;
        assert_eq!(lfo.get_am_value(), 62); // Midway descending

        lfo.phase = 63;
        assert_eq!(lfo.get_am_value(), 0); // Bottom

        lfo.phase = 64;
        assert_eq!(lfo.get_am_value(), 0); // Start ascending

        lfo.phase = 96;
        assert_eq!(lfo.get_am_value(), 64); // Midway ascending

        lfo.phase = 127;
        assert_eq!(lfo.get_am_value(), 126); // Back to max
    }

    #[test]
    fn test_lfo_reset() {
        let mut lfo = Lfo::new();
        lfo.set_control(0x0F);

        // Advance phase
        for _ in 0..10000 {
            lfo.clock();
        }

        assert!(lfo.get_phase() > 0);
        assert!(lfo.is_enabled());

        // Reset
        lfo.reset();

        assert!(!lfo.is_enabled());
        assert_eq!(lfo.get_frequency(), 0);
        assert_eq!(lfo.get_phase(), 0);
    }

    /// From the reset the divider comes round at the rate's count: it steps
    /// where it holds the pattern and then counts that sample, so the first
    /// step comes a sample after the count, and each after it the count
    /// later.
    #[test]
    fn a_step_lasts_the_rate_s_count_of_the_chip_s_samples() {
        let mut lfo = Lfo::new();
        lfo.set_control(0x08); // Enable, rate 0: 108 samples a step

        for _ in 0..108 {
            lfo.clock();
        }
        assert_eq!(lfo.get_phase(), 0);
        lfo.clock();
        assert_eq!(lfo.get_phase(), 1);
        for _ in 0..107 {
            lfo.clock();
        }
        assert_eq!(lfo.get_phase(), 1);
        lfo.clock();
        assert_eq!(lfo.get_phase(), 2);
    }

    /// The divider counts the chip's samples from the reset whether the LFO
    /// runs or not (Nuked-OPN2's reading of the die), so turned on, the
    /// LFO's first step comes when the divider next comes round, not a
    /// whole step later.
    #[test]
    fn the_divider_runs_while_the_lfo_is_off() {
        let mut lfo = Lfo::new();
        for _ in 0..60 {
            lfo.clock(); // off: the divider counts all the same
        }
        lfo.set_control(0x08); // On, rate 0: 108 samples a step
        for _ in 0..48 {
            lfo.clock();
        }
        assert_eq!(lfo.get_phase(), 0);
        lfo.clock();
        assert_eq!(lfo.get_phase(), 1);
    }

    #[test]
    fn a_write_that_leaves_the_lfo_on_does_not_restart_it() {
        let mut lfo = Lfo::new();
        lfo.set_control(0x08); // On, rate 0: 108 samples a step
        for _ in 0..(108 * 3 + 50) {
            lfo.clock();
        }
        assert_eq!(lfo.get_phase(), 3);

        // The same value again: the LFO goes on, and its count with it
        lfo.set_control(0x08);
        assert_eq!(lfo.get_phase(), 3);
        for _ in 0..58 {
            lfo.clock();
        }
        assert_eq!(lfo.get_phase(), 3);
        lfo.clock();
        assert_eq!(lfo.get_phase(), 4);
    }

    /// Off, the LFO rests at its first step; on again, it starts there, and
    /// its first step comes when the divider, which ran on, next comes
    /// round.
    #[test]
    fn turning_the_lfo_on_from_off_starts_it_from_its_first_step() {
        let mut lfo = Lfo::new();
        lfo.set_control(0x08);
        for _ in 0..(108 * 3 + 50) {
            lfo.clock();
        }
        lfo.set_control(0x00); // Off
        assert_eq!(lfo.get_phase(), 0);
        assert_eq!(lfo.get_pm_step(), 0);
        lfo.set_control(0x08); // On again
        assert_eq!(lfo.get_phase(), 0);
        for _ in 0..58 {
            lfo.clock();
        }
        assert_eq!(lfo.get_phase(), 0);
        lfo.clock();
        assert_eq!(lfo.get_phase(), 1);
    }

    /// A new rate takes the divider as it stands: it comes round when it
    /// next holds every bit of the new rate's pattern, then every count of
    /// the new rate.
    #[test]
    fn a_new_rate_takes_the_divider_as_it_stands() {
        let mut lfo = Lfo::new();
        lfo.set_control(0x08); // On, rate 0: 108 samples a step
        for _ in 0..100 {
            lfo.clock();
        }
        assert_eq!(lfo.get_phase(), 0); // 100 counted, 0b1100100

        // Rate 7's pattern is 5, 0b101: 100 lacks its bit 0, 101 holds both
        lfo.set_control(0x0F);
        lfo.clock();
        assert_eq!(lfo.get_phase(), 0);
        lfo.clock();
        assert_eq!(lfo.get_phase(), 1);
        for _ in 0..4 {
            lfo.clock();
        }
        assert_eq!(lfo.get_phase(), 1);
        lfo.clock();
        assert_eq!(lfo.get_phase(), 2);
    }

    /// The layout holds the divider's count in 1/65536ths of a sample, the
    /// unit older builds kept their count in: it reads back as written, and
    /// an older build's count of samples since a step reads as the
    /// divider's.
    #[test]
    fn the_divider_s_count_goes_into_the_layout_in_the_older_unit() {
        let mut lfo = Lfo::new();
        lfo.set_control(0x0B); // On, rate 3: 67 samples a step
        for _ in 0..50 {
            lfo.clock();
        }
        let (enabled, frequency, phase, counter) = lfo.to_savestate();
        assert_eq!(counter, u32::from(lfo.counter) * CHIP_SAMPLE);
        let mut loaded = Lfo::new();
        loaded.from_savestate(enabled, frequency, phase, counter);
        for _ in 0..500 {
            lfo.clock();
            loaded.clock();
            assert_eq!(loaded.get_phase(), lfo.get_phase());
        }
        // An older build's 40 and a half samples since its last step
        loaded.from_savestate(true, 3, 9, 40 * CHIP_SAMPLE + CHIP_SAMPLE / 2);
        assert_eq!(loaded.counter, 40);
        assert_eq!(loaded.get_phase(), 9);
        // Off, the LFO rests at its first step
        loaded.from_savestate(false, 3, 9, 0);
        assert_eq!(loaded.get_phase(), 0);
    }

    #[test]
    fn test_lfo_frequency_dividers() {
        let lfo = Lfo::new();

        // The rates' patterns, the chip's (Nuked-OPN2's reading of the
        // die): from 0 the divider first holds every bit of one at the
        // pattern itself, so a step lasts that many samples.
        assert_eq!(lfo.frequency_dividers, [108, 77, 71, 67, 62, 44, 8, 5]);
        for pattern in lfo.frequency_dividers {
            assert!((0..pattern).all(|count| count & pattern != pattern));
        }
    }
}
