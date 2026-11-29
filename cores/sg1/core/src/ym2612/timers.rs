//! YM2612 timers A and B.
//!
//! Two counters that raise status flags; a sound driver polls the flags to
//! keep time. Both count the chip's internal samples (one every 144 input
//! clocks, about 53.3 kHz):
//!
//! - **Timer A** has a ten-bit period register TA (`$24` holds its upper
//!   eight bits, `$25` the lower two) and overflows every `1024 - TA`
//!   samples.
//! - **Timer B** has an eight-bit period register TB (`$26`) behind a
//!   divide-by-sixteen, so it overflows every `(256 - TB) * 16` samples.
//!   The divide-by-sixteen counts every sample from the chip's reset,
//!   whether timer B runs or not, and a start reloads timer B's count but
//!   not the divider: the first period after a start is short by the
//!   samples the divider had counted (Nuked-OPN2's reading of the die;
//!   ymfm says the same).
//!
//! `$27` controls both: bits 0 and 1 run the counters (a counter reloads
//! when its bit goes from 0 to 1), bits 2 and 3 let an overflow set the
//! status flag, bits 4 and 5 clear the flags, and bits 6 and 7 are the
//! channel-3 mode. The status register's bit 0 is timer A's flag and bit 1
//! timer B's.
//!
//! Written from the chip's documented behaviour (Yamaha's application
//! manual, ymfm); checked against Genesis Plus GX.

/// `$27` bits: the counters run.
const RUN_A: u8 = 0x01;
const RUN_B: u8 = 0x02;
/// `$27` bits: an overflow sets the status flag.
const FLAG_ON_OVERFLOW_A: u8 = 0x04;
const FLAG_ON_OVERFLOW_B: u8 = 0x08;
/// The status register's two flags.
const STATUS_A: u8 = 0x01;
const STATUS_B: u8 = 0x02;

/// Samples in timer A's longest period (TA = 0).
const TIMER_A_SPAN: i32 = 1024;
/// Timer B's longest count (TB = 0), and the samples one count lasts: the
/// turn of its divide-by-sixteen.
const TIMER_B_SPAN: i32 = 256;
const TIMER_B_SAMPLES_PER_COUNT: i32 = 16;

/// The two timers, their control byte and the status flags.
///
/// The timers are clocked per internal sample (by `Ym2612::clock_timers`,
/// every 144 input clocks), not per input clock.
#[derive(Debug, Clone)]
pub struct Timers {
    // --- Timer A state ---
    /// Timer A period register (10-bit: 0-1023)
    ta_period: u16,
    /// Samples in one timer A period: `1024 - ta_period`
    ta_load: i32,
    /// Samples left in the current timer A period (counts down from `ta_load`)
    ta_counter: i32,

    // --- Timer B state ---
    /// Timer B period register (8-bit: 0-255)
    tb_period: u8,
    /// Timer B's counts left in the current period, each a turn of the
    /// divide-by-sixteen (counts down from `256 - tb_period`, 1 or more).
    tb_counts: i32,
    /// The divide-by-sixteen's count, 0 to 15: one each sample from the
    /// chip's reset, and timer B counts once each time it comes round to
    /// 0. A savestate's layout holds it in timer B's samples left
    /// ([`Self::timer_b_samples_left`]).
    tb_divider: i32,

    // --- Control state (register 0x27) ---
    /// The last byte written to register 0x27.
    /// Bits 0-1: run, bits 2-3: flag on overflow, bits 4-5: clear, bits 6-7: CH3 mode
    mode: u8,

    /// Status register (bits 0-1: Timer A/B overflow flags)
    status: u8,

    /// Tracks whether timer A overflowed since last check (for CSM mode).
    timer_a_overflowed_since_check: bool,
}

impl Timers {
    pub fn new() -> Self {
        Self {
            ta_period: 0,
            ta_load: TIMER_A_SPAN,
            ta_counter: TIMER_A_SPAN,
            tb_period: 0,
            tb_counts: TIMER_B_SPAN,
            tb_divider: 0,
            mode: 0,
            status: 0,
            timer_a_overflowed_since_check: false,
        }
    }

    // ========================
    // Register writes
    // ========================

    /// Register 0x24: the upper eight bits of timer A's period.
    pub fn set_timer_a_high(&mut self, value: u8) {
        self.set_timer_a_period((u16::from(value) << 2) | (self.ta_period & 0x003));
    }

    /// Register 0x25: the lower two bits of timer A's period.
    pub fn set_timer_a_low(&mut self, value: u8) {
        self.set_timer_a_period((self.ta_period & 0x3FC) | u16::from(value & 0x03));
    }

    fn set_timer_a_period(&mut self, period: u16) {
        self.ta_period = period;
        self.ta_load = TIMER_A_SPAN - i32::from(period);
    }

    /// Register 0x26: timer B's period, which its next start or overflow
    /// takes.
    pub fn set_timer_b_period(&mut self, value: u8) {
        self.tb_period = value;
    }

    /// Timer B's counts in one period: `256 - TB`.
    fn timer_b_load(&self) -> i32 {
        TIMER_B_SPAN - i32::from(self.tb_period)
    }

    /// The samples left before timer B overflows, if it runs: its counts
    /// left, each a turn of the divide-by-sixteen, less the turn the
    /// divider has run of the first.
    fn timer_b_samples_left(&self) -> i32 {
        self.tb_counts * TIMER_B_SAMPLES_PER_COUNT - self.tb_divider
    }

    /// Register 0x27: run and flag bits, flag clears, and the CH3 mode.
    pub fn set_control(&mut self, value: u8) {
        // A counter starts a fresh period when its run bit goes from 0 to 1.
        let started = value & !self.mode;
        if started & RUN_A != 0 {
            self.ta_counter = self.ta_load;
        }
        if started & RUN_B != 0 {
            // The count reloads; the divider runs on as it was.
            self.tb_counts = self.timer_b_load();
        }
        // Bits 4 and 5 clear timer A's and timer B's flag.
        self.status &= !((value >> 4) & (STATUS_A | STATUS_B));
        self.mode = value;
    }

    // ========================
    // Timer clocking (per internal sample)
    // ========================

    /// Clock Timer A for one internal sample.
    /// Called by `Ym2612::clock_timers` once per internal sample (144 input clocks).
    /// Returns true if Timer A overflowed this sample (for CSM mode).
    pub fn clock_timer_a(&mut self) -> bool {
        if self.mode & RUN_A == 0 {
            return false;
        }
        self.ta_counter -= 1;
        if self.ta_counter > 0 {
            return false;
        }
        // The period ran out: start the next one and report it.
        self.ta_counter = self.ta_load;
        if self.mode & FLAG_ON_OVERFLOW_A != 0 {
            self.status |= STATUS_A;
        }
        self.timer_a_overflowed_since_check = true;
        true
    }

    /// Clock Timer B for `samples` internal samples: the divide-by-sixteen
    /// counts each, and timer B, while it runs, counts each time the
    /// divider comes round to 0, overflowing where its count runs out.
    /// Called once per sample batch in the YM2612 clock cycle.
    pub fn clock_timer_b(&mut self, samples: i32) {
        let total = self.tb_divider + samples.max(0);
        self.tb_divider = total % TIMER_B_SAMPLES_PER_COUNT;
        let turns = total / TIMER_B_SAMPLES_PER_COUNT;
        if self.mode & RUN_B == 0 || turns == 0 {
            return;
        }
        self.tb_counts -= turns;
        if self.tb_counts > 0 {
            return;
        }
        if self.mode & FLAG_ON_OVERFLOW_B != 0 {
            self.status |= STATUS_B;
        }
        // A batch can run past more than one period: move on by whole
        // periods until counts are left in the current one.
        let period = self.timer_b_load();
        self.tb_counts += period * (1 + (-self.tb_counts) / period);
    }

    // ========================
    // Status and mode queries
    // ========================

    /// Get status register value.
    /// Bit 0: Timer A overflow, Bit 1: Timer B overflow.
    pub fn get_status(&self) -> u8 {
        self.status
    }

    /// Get CH3 mode (bits 7-6 of control register)
    pub fn get_ch3_mode(&self) -> u8 {
        self.mode & 0xC0
    }

    /// Whether channel 3 runs in the CSM mode: bits 7-6 of the mode are 10
    /// (the bits 11 run its own frequencies alone, as 01 does).
    pub fn is_csm_mode(&self) -> bool {
        (self.mode & 0xC0) == 0x80
    }

    /// Check and clear timer A overflow (for CSM mode checking).
    /// Returns true if timer A has overflowed since last check.
    pub fn take_timer_a_overflow(&mut self) -> bool {
        let overflowed = self.timer_a_overflowed_since_check;
        self.timer_a_overflowed_since_check = false;
        overflowed
    }

    // ========================
    // Batch clock (a no-op), display queries, reset
    // ========================

    /// Batch-clock the timers: a no-op, since they are clocked per internal
    /// sample (see `clock_timers` in `mod.rs`), not per input clock.
    pub fn clock_cycles(&mut self, _cycles: u32) {
        // The timers are clocked in `clock_timers` via clock_timer_a/b.
        // This method is kept for API compatibility but does nothing.
    }

    /// Get Timer A period register value (for audio-info display)
    pub fn get_timer_a_period(&self) -> u16 {
        self.ta_period
    }

    /// Get Timer B period register value (for audio-info display)
    pub fn get_timer_b_period(&self) -> u8 {
        self.tb_period
    }

    /// The last byte written to register 0x27.
    pub fn control(&self) -> u8 {
        self.mode
    }

    /// Check if Timer A is running (bit 0 of mode)
    pub fn is_timer_a_running(&self) -> bool {
        self.mode & RUN_A != 0
    }

    /// Check if Timer B is running (bit 1 of mode)
    pub fn is_timer_b_running(&self) -> bool {
        self.mode & RUN_B != 0
    }

    /// Reset all timers
    pub fn reset(&mut self) {
        *self = Self::new();
    }
}

impl Default for Timers {
    fn default() -> Self {
        Self::new()
    }
}

impl Timers {
    /// The timers as the layout holds them. Timer B's divider has no field
    /// there: `tb_counter` holds timer B's samples left, as older builds
    /// held them ([`Self::timer_b_samples_left`]), from which a load works
    /// out both the divider and the counts left; and `tb_load` the samples
    /// in a period.
    pub fn to_savestate(&self) -> crate::savestate::Ym2612TimerState {
        crate::savestate::Ym2612TimerState {
            ta_period: self.ta_period,
            ta_load: self.ta_load,
            ta_counter: self.ta_counter,
            tb_period: self.tb_period,
            tb_load: self.timer_b_load() * TIMER_B_SAMPLES_PER_COUNT,
            tb_counter: self.timer_b_samples_left(),
            mode: self.mode,
            status: self.status,
            timer_a_overflowed_since_check: self.timer_a_overflowed_since_check,
        }
    }

    /// The timers a layout holds. Timer B's samples left are the counts
    /// left, each sixteen samples, less the divider's count: as the counts
    /// are 1 or more, the divider is the samples left's shortfall from a
    /// multiple of sixteen. An older build's samples left, which it kept
    /// with no divider, read so give the divider and counts that overflow
    /// timer B after those samples, as that build would have, and each
    /// period after at its length.
    pub fn from_savestate(&mut self, s: &crate::savestate::Ym2612TimerState) {
        self.ta_period = s.ta_period;
        self.ta_load = s.ta_load;
        self.ta_counter = s.ta_counter;
        self.tb_period = s.tb_period;
        let samples_left = s.tb_counter.max(1);
        self.tb_divider = (-samples_left).rem_euclid(TIMER_B_SAMPLES_PER_COUNT);
        self.tb_counts = (samples_left + self.tb_divider) / TIMER_B_SAMPLES_PER_COUNT;
        self.mode = s.mode;
        self.status = s.status;
        self.timer_a_overflowed_since_check = s.timer_a_overflowed_since_check;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_timers_creation() {
        let timers = Timers::new();
        assert_eq!(timers.get_timer_a_period(), 0);
        assert_eq!(timers.get_timer_b_period(), 0);
        assert_eq!(timers.get_ch3_mode(), 0);
        assert_eq!(timers.get_status(), 0);
    }

    #[test]
    fn test_timer_a_period_registers() {
        let mut timers = Timers::new();

        // Set Timer A to 0x2AB (high=0xAA, low=0x03)
        // high bits: value << 2 = 0xAA << 2 = 0x2A8
        // low bits: value & 0x03 = 0x03
        // TA = 0x2A8 | 0x03 = 0x2AB
        timers.set_timer_a_high(0xAA);
        timers.set_timer_a_low(0x03);
        assert_eq!(timers.get_timer_a_period(), 0x2AB);
    }

    #[test]
    fn test_timer_a_overflow() {
        let mut timers = Timers::new();

        // Timer A with period 1023 -> load = 1024 - 1023 = 1
        // Should overflow after 1 sample
        timers.set_timer_a_high(0xFF); // high = 0xFF << 2 = 0x3FC
        timers.set_timer_a_low(0x03); // low = 0x03 -> TA = 0x3FF = 1023
        assert_eq!(timers.get_timer_a_period(), 1023);

        // Enable Timer A run (bit 0) + status enable (bit 2)
        timers.set_control(0x05);

        // Clock one sample -> should overflow
        let overflowed = timers.clock_timer_a();
        assert!(
            overflowed,
            "Timer A should overflow after 1 sample with period 1023"
        );
        assert_eq!(
            timers.get_status() & 0x01,
            0x01,
            "Status bit 0 should be set"
        );
    }

    #[test]
    fn test_timer_a_period_0() {
        let mut timers = Timers::new();

        // Timer A with period 0 -> load = 1024
        // Should overflow after 1024 samples
        // Enable Timer A run (bit 0) + status enable (bit 2)
        timers.set_control(0x05);

        let mut overflowed = false;
        for i in 0..1025 {
            if timers.clock_timer_a() {
                assert_eq!(i, 1023, "Timer A should overflow at sample 1024");
                overflowed = true;
                break;
            }
        }
        assert!(overflowed, "Timer A should have overflowed");
        assert_eq!(timers.get_status() & 0x01, 0x01);
    }

    #[test]
    fn test_timer_b_overflow() {
        let mut timers = Timers::new();

        // Timer B with period 255 -> load = (256-255) << 4 = 16
        // Should overflow after 16 sample-steps
        timers.set_timer_b_period(255);

        // Enable Timer B run (bit 1) + status enable (bit 3)
        timers.set_control(0x0A);

        // Clock 15 samples -> no overflow yet
        timers.clock_timer_b(15);
        assert_eq!(timers.get_status() & 0x02, 0x00);

        // Clock 1 more -> overflow
        timers.clock_timer_b(1);
        assert_eq!(
            timers.get_status() & 0x02,
            0x02,
            "Status bit 1 should be set"
        );
    }

    #[test]
    fn test_timer_b_period_0() {
        let mut timers = Timers::new();

        // Timer B with period 0 -> load = 256 << 4 = 4096
        timers.set_timer_b_period(0);

        // Enable Timer B run + status enable
        timers.set_control(0x0A);

        // Clock 4095 samples -> no overflow yet
        timers.clock_timer_b(4095);
        assert_eq!(timers.get_status() & 0x02, 0x00);

        // Clock 1 more -> overflow
        timers.clock_timer_b(1);
        assert_eq!(timers.get_status() & 0x02, 0x02);
    }

    #[test]
    fn test_control_register_bits() {
        let mut timers = Timers::new();

        // Set period first
        timers.set_timer_a_high(0xFF);
        timers.set_timer_a_low(0x03); // TA = 1023, load = 1

        // Only run (bit 0), no status enable (bit 2 clear)
        timers.set_control(0x01);
        timers.clock_timer_a(); // should overflow
        assert_eq!(
            timers.get_status() & 0x01,
            0x00,
            "Status should NOT be set without enable"
        );

        // Now enable status (bit 2)
        timers.set_control(0x05);
        timers.clock_timer_a(); // should overflow and set status
        assert_eq!(
            timers.get_status() & 0x01,
            0x01,
            "Status SHOULD be set with enable"
        );
    }

    #[test]
    fn test_status_reset() {
        let mut timers = Timers::new();

        // Force both status flags
        timers.set_timer_a_high(0xFF);
        timers.set_timer_a_low(0x03);
        timers.set_timer_b_period(255);
        timers.set_control(0x0F); // run + enable both
        timers.clock_timer_a();
        timers.clock_timer_b(16);
        assert_eq!(timers.get_status(), 0x03, "Both flags should be set");

        // Reset Timer A flag (bit 4)
        timers.set_control(0x1F); // 0x10 | 0x0F
        assert_eq!(
            timers.get_status() & 0x01,
            0x00,
            "Timer A flag should be cleared"
        );
        assert_eq!(
            timers.get_status() & 0x02,
            0x02,
            "Timer B flag should remain"
        );

        // Reset Timer B flag (bit 5)
        timers.set_control(0x2F); // 0x20 | 0x0F
        assert_eq!(
            timers.get_status() & 0x02,
            0x00,
            "Timer B flag should be cleared"
        );
    }

    #[test]
    fn test_timer_reload_on_rising_edge() {
        let mut timers = Timers::new();

        timers.set_timer_a_high(0xFF);
        timers.set_timer_a_low(0x03); // TA = 1023, load = 1

        // Start with run + enable
        timers.set_control(0x05);
        timers.clock_timer_a(); // overflow, counter reloaded to 1

        // Clear and re-set run bit -> rising edge should reload
        timers.set_control(0x04); // clear bit 0
        timers.set_control(0x05); // set bit 0 -> rising edge -> reload

        // Counter should be freshly reloaded
        let overflowed = timers.clock_timer_a();
        assert!(
            overflowed,
            "Timer A should overflow immediately after reload"
        );
    }

    #[test]
    fn test_ch3_mode() {
        let mut timers = Timers::new();

        timers.set_control(0x00);
        assert_eq!(timers.get_ch3_mode(), 0x00);
        assert!(!timers.is_csm_mode());

        timers.set_control(0x80);
        assert_eq!(timers.get_ch3_mode(), 0x80);
        assert!(timers.is_csm_mode());

        timers.set_control(0x40);
        assert_eq!(timers.get_ch3_mode(), 0x40);
        assert!(!timers.is_csm_mode());

        timers.set_control(0xC0);
        assert_eq!(timers.get_ch3_mode(), 0xC0);
        assert!(!timers.is_csm_mode(), "the bits 11 are not the CSM mode");
    }

    #[test]
    fn test_csm_overflow_tracking() {
        let mut timers = Timers::new();
        timers.set_timer_a_high(0xFF);
        timers.set_timer_a_low(0x03);
        timers.set_control(0x81); // CSM mode + Timer A run

        timers.clock_timer_a();
        assert!(timers.take_timer_a_overflow());
        assert!(!timers.take_timer_a_overflow()); // cleared after take
    }

    #[test]
    fn test_timer_not_running_doesnt_count() {
        let mut timers = Timers::new();
        timers.set_timer_a_high(0xFF);
        timers.set_timer_a_low(0x03); // load = 1

        // Don't set run bit (bit 0)
        timers.set_control(0x04); // only status enable, no run

        for _ in 0..100 {
            timers.clock_timer_a();
        }
        assert_eq!(
            timers.get_status(),
            0x00,
            "Timer should not count without run bit"
        );
    }

    #[test]
    fn test_reset() {
        let mut timers = Timers::new();
        timers.set_timer_a_high(0xFF);
        timers.set_timer_b_period(128);
        timers.set_control(0x8F);

        timers.reset();

        assert_eq!(timers.get_timer_a_period(), 0);
        assert_eq!(timers.get_timer_b_period(), 0);
        assert_eq!(timers.get_ch3_mode(), 0);
        assert_eq!(timers.get_status(), 0);
    }

    #[test]
    fn timer_b_moves_on_by_whole_periods_as_it_would_one_sample_at_a_time() {
        for period in [0u8, 1, 128, 254, 255] {
            for samples in [1, 7, 16, 100, 4096, 10_000] {
                let mut batched = Timers::new();
                batched.set_timer_b_period(period);
                batched.set_control(RUN_B | FLAG_ON_OVERFLOW_B);
                let mut alone = batched.clone();
                for _ in 0..50 {
                    batched.clock_timer_b(samples);
                    for _ in 0..samples {
                        alone.clock_timer_b(1);
                    }
                    let state = |timers: &Timers| (timers.tb_counts, timers.tb_divider);
                    assert_eq!(
                        state(&batched),
                        state(&alone),
                        "TB={period} batch={samples}"
                    );
                    assert_eq!(batched.get_status(), alone.get_status());
                }
            }
        }
    }

    /// Timer B's divide-by-sixteen counts every sample from the reset,
    /// whether timer B runs or not, and a start reloads timer B's count,
    /// not the divider: the first period after a start is short by the
    /// samples the divider had counted (Nuked-OPN2's reading of the die;
    /// ymfm says the same).
    #[test]
    fn a_start_of_timer_b_leaves_its_divider_running() {
        let mut timers = Timers::new();
        timers.set_timer_b_period(0xFF); // one count: sixteen samples
        timers.clock_timer_b(5); // stopped: the divider counts all the same
        timers.set_control(RUN_B | FLAG_ON_OVERFLOW_B);
        timers.clock_timer_b(10);
        assert_eq!(timers.get_status(), 0, "15 samples counted");
        timers.clock_timer_b(1);
        assert_eq!(timers.get_status(), STATUS_B, "the divider came round");
        // Stopped and started again mid-turn: the first period is the
        // turn's rest, every one after it sixteen samples.
        timers.set_control(0x20);
        timers.clock_timer_b(9);
        timers.set_control(RUN_B | FLAG_ON_OVERFLOW_B);
        timers.clock_timer_b(6);
        assert_eq!(timers.get_status(), 0);
        timers.clock_timer_b(1);
        assert_eq!(timers.get_status(), STATUS_B, "7 samples after the start");
        timers.set_control(0x20 | RUN_B | FLAG_ON_OVERFLOW_B);
        timers.clock_timer_b(15);
        assert_eq!(timers.get_status(), 0);
        timers.clock_timer_b(1);
        assert_eq!(timers.get_status(), STATUS_B);
    }

    /// The layout holds timer B's samples left, as older builds did, from
    /// which a load works out the divider and the counts: a state reads
    /// back as written, and an older build's samples left overflow timer B
    /// after as many samples, then every period at its length.
    #[test]
    fn timer_b_s_divider_reads_back_from_its_samples_left() {
        let mut timers = Timers::new();
        timers.set_timer_b_period(0xF3); // 13 counts, 208 samples
        timers.set_control(RUN_B | FLAG_ON_OVERFLOW_B);
        for samples in [1, 5, 16, 40, 100] {
            timers.clock_timer_b(samples);
            let mut loaded = Timers::new();
            loaded.from_savestate(&timers.to_savestate());
            assert_eq!(
                (loaded.tb_counts, loaded.tb_divider),
                (timers.tb_counts, timers.tb_divider)
            );
        }
        // An older build's state: 100 samples left, no divider.
        let mut older = timers.to_savestate();
        older.tb_counter = 100;
        let mut loaded = Timers::new();
        loaded.from_savestate(&older);
        loaded.clock_timer_b(99);
        assert_eq!(loaded.get_status() & STATUS_B, 0);
        loaded.clock_timer_b(1);
        assert_eq!(loaded.get_status() & STATUS_B, STATUS_B, "after its 100");
        loaded.set_control(0x20 | RUN_B | FLAG_ON_OVERFLOW_B);
        loaded.clock_timer_b(207);
        assert_eq!(loaded.get_status() & STATUS_B, 0);
        loaded.clock_timer_b(1);
        assert_eq!(loaded.get_status() & STATUS_B, STATUS_B, "a period on");
    }

    #[test]
    fn the_control_byte_reloads_on_a_start_and_clears_only_the_flags_it_names() {
        let mut timers = Timers::new();
        timers.set_timer_a_high(0xFF);
        timers.set_timer_a_low(0x03); // TA = 1023: one sample a period
        timers.set_timer_b_period(0xFF); // TB = 255: sixteen samples a period
        timers.set_control(RUN_A | RUN_B | FLAG_ON_OVERFLOW_A | FLAG_ON_OVERFLOW_B);
        assert!(timers.clock_timer_a());
        timers.clock_timer_b(16);
        assert_eq!(timers.get_status(), STATUS_A | STATUS_B);
        // Bit 4 clears timer A's flag and leaves timer B's; the CH3 mode
        // bits (6-7) clear nothing.
        timers.set_control(0xC0 | 0x10 | RUN_A | RUN_B);
        assert_eq!(timers.get_status(), STATUS_B);
        timers.set_control(0x20 | RUN_A | RUN_B);
        assert_eq!(timers.get_status(), 0);
        // Still running: no reload. Stopped and started again: the count
        // reloads, the divider runs on.
        timers.set_timer_b_period(0xF0);
        timers.clock_timer_b(3);
        let mid_period = timers.tb_counts;
        timers.set_control(RUN_A | RUN_B);
        assert_eq!(timers.tb_counts, mid_period);
        timers.set_control(RUN_A);
        timers.set_control(RUN_A | RUN_B);
        assert_eq!((timers.tb_counts, timers.tb_divider), (16, 3));
    }
}
