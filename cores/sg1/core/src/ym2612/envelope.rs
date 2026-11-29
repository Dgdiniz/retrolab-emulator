// YM2612 Envelope Generator - ADSR (Attack, Decay, Sustain, Release)
//
// Each operator has an envelope generator that controls its amplitude over time.
// The YM2612 uses a unique envelope system with:
// - 5-bit Attack Rate (AR): 0-31
// - 5-bit Decay Rate (D1R): 0-31
// - 4-bit Sustain Level (SL): 0-15
// - 5-bit Sustain Rate (D2R): 0-31 (secondary decay)
// - 4-bit Release Rate (RR): 0-15
//
// Envelope level: 0-1023 (0 = max volume, 1023 = silence)
// This is an ATTENUATION envelope, not amplitude!
//
// Hardware-accurate implementation using rate tables from YM2612 die analysis.

/// How often each effective rate (0-63) may step the envelope: at the
/// counts of the envelope clock whose lowest `shift` bits are clear, every
/// 2^shift clocks. A rate below 48, 4p + q, may step every 2^(11 - p)
/// clocks: the chip steps it one unit where the count's lowest set bit sits
/// at 11 - p, and where it sits at 12 - p or 13 - p as the rate's two low
/// bits say, 4 + q units every 2^(14 - p) clocks (Nuked-OPN2's reading of
/// the die, and ymfm's `clock_envelope`). From 48 up a rate may step on
/// every clock.
static EG_RATE_SHIFT: [u8; 64] = [
    11, 11, 11, 11, // 0-3
    10, 10, 10, 10, // 4-7
    9, 9, 9, 9, // 8-11
    8, 8, 8, 8, // 12-15
    7, 7, 7, 7, // 16-19
    6, 6, 6, 6, // 20-23
    5, 5, 5, 5, // 24-27
    4, 4, 4, 4, // 28-31
    3, 3, 3, 3, // 32-35
    2, 2, 2, 2, // 36-39
    1, 1, 1, 1, // 40-43
    0, 0, 0, 0, // 44-47
    0, 0, 0, 0, // 48-51
    0, 0, 0, 0, // 52-55
    0, 0, 0, 0, // 56-59
    0, 0, 0, 0, // 60-63
];

/// Envelope increment patterns, one hexadecimal digit per counter
/// position, position 0 in the lowest digit. A rate picks one of the four
/// patterns of its increment size: rates below 48 use the first group at
/// ever shorter intervals, rates 48-63 use the larger ones on every clock.
///
/// The patterns are those of ymfm's `s_increment_table` (`ymfm_fm.ipp`,
/// `attenuation_increment`), Copyright (c) 2021 Aaron Giles, BSD 3-Clause;
/// the notice is at the end of `LICENSE`.
const EG_INC_PATTERNS: [u32; 19] = [
    0x0000_0000, // row 0: rates 0 and 1 (no step)
    0x1010_1010, // row 1: rates 2-5, and x mod 4 == 0
    0x1011_1010, // row 2: x mod 4 == 1
    0x1110_1110, // row 3: rates 6 and 7, and x mod 4 == 2
    0x1111_1110, // row 4: x mod 4 == 3
    0x1111_1111, // row 5: rates 48+ base
    0x2111_2111, // row 6
    0x2121_2121, // row 7
    0x2221_2221, // row 8
    0x2222_2222, // row 9
    0x4222_4222, // row 10
    0x4242_4242, // row 11
    0x4442_4442, // row 12
    0x4444_4444, // row 13
    0x8444_8444, // row 14
    0x8484_8484, // row 15
    0x8884_8884, // row 16
    0x8888_8888, // row 17: maximum rate
    0x8888_8888, // row 18: overflow safety
];

/// Envelope increment table: each row has 8 entries, one per counter
/// position. [`EG_RATE_SELECT`] maps an effective rate to its row.
static EG_INC: [[u8; 8]; 19] = unpack_eg_inc();

const fn unpack_eg_inc() -> [[u8; 8]; 19] {
    let mut table = [[0u8; 8]; 19];
    let mut row = 0;
    while row < 19 {
        let mut position = 0;
        while position < 8 {
            table[row][position] = ((EG_INC_PATTERNS[row] >> (4 * position)) & 0xF) as u8;
            position += 1;
        }
        row += 1;
    }
    table
}

/// Maps an effective rate to its [`EG_INC`] row. Rates 0 and 1 never step.
/// The envelope clock's count has twelve bits, so below rate 8 the steps a
/// rate's low bits add where the count's lowest set bit sits at 12 or 13
/// never come: rates 2 to 5 step as the first pattern does, 6 and 7 as the
/// third (ymfm's table).
static EG_RATE_SELECT: [u8; 64] = [
    //  0   1   2   3
    0, 0, 1, 1, // rates 0-3: 0 and 1 never step
    //  4   5   6   7
    1, 1, 3, 3, // rates 4-7
    1, 2, 3, 4, // rates 8-11
    1, 2, 3, 4, // rates 12-15
    1, 2, 3, 4, // rates 16-19
    1, 2, 3, 4, // rates 20-23
    1, 2, 3, 4, // rates 24-27
    1, 2, 3, 4, // rates 28-31
    1, 2, 3, 4, // rates 32-35
    1, 2, 3, 4, // rates 36-39
    1, 2, 3, 4, // rates 40-43
    1, 2, 3, 4, // rates 44-47
    //  48  49  50  51
    5, 6, 7, 8, // rates 48-51: enhanced
    9, 10, 11, 12, // rates 52-55
    13, 14, 15, 16, // rates 56-59
    17, 17, 17, 17, // rates 60-63: maximum
];

/// Envelope state machine
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvelopeState {
    /// Attack phase - envelope decreasing (volume increasing)
    Attack,
    /// Decay phase - envelope increasing to sustain level
    Decay,
    /// Sustain phase - envelope slowly increasing (secondary decay)
    Sustain,
    /// Release phase - envelope increasing to silence
    Release,
    /// Off - no sound, waiting for key on: the release at its end, the key
    /// off
    Off,
}

/// ADSR Envelope Generator
pub struct EnvelopeGenerator {
    // ===== Envelope Parameters =====
    /// Attack Rate (5-bit): 0-31
    pub attack_rate: u8,

    /// Decay Rate / D1R (5-bit): 0-31
    pub decay_rate: u8,

    /// Sustain Level (4-bit): 0-15
    /// Internal 10-bit: SL * 32 (SL=15 maps to 992)
    pub sustain_level: u8,

    /// Sustain Rate / D2R (5-bit): 0-31
    pub sustain_rate: u8,

    /// Release Rate (4-bit): 0-15
    pub release_rate: u8,

    // ===== State =====
    /// Current envelope state
    state: EnvelopeState,

    /// Current envelope level (10-bit: 0-1023)
    /// 0 = maximum volume (no attenuation)
    /// 1023 = silence (maximum attenuation)
    level: u16,

    /// The envelope clock's count at the envelope's last step: the chip has
    /// one envelope counter, which every operator steps on
    /// ([`Self::sample`]), so where a note's first step falls in its rate's
    /// period is where the counter stands, not where the note began.
    counter: u32,

    /// The key the envelope is given: the next sample takes a change of it,
    /// a key-on where the key was off, a key-off where it was on.
    key_on: bool,

    /// The key as the envelope's last sample took it, which the next sample
    /// compares the key with. Machine state: a savestate's extension holds
    /// where it differs from the key.
    key_was_on: bool,

    // ===== Key Scaling (set by Operator) =====
    /// The operator's key code (0-31), which the rate scaling reads.
    key_code: u8,

    /// Rate scaling factor (0-3)
    rate_scaling: u8,

    // ===== SSG-EG Mode =====
    /// SSG-EG enable (bit 3 of register 0x90)
    ssg_eg_enable: bool,

    /// SSG-EG mode (4-bit value from register 0x90)
    ssg_eg_mode: u8,

    /// SSG-EG's direction: whether its cycle runs upside down. The
    /// alternating shapes turn it over at each cycle's end; the output is
    /// turned over where it and the mode's attack bit differ, while the key
    /// is on; with SSG-EG off it is clear.
    ssg_eg_inverted: bool,

    /// The attenuation the envelope gave its last output: the level the
    /// sample before left, turned over where SSG-EG inverts it.
    out_level: u16,
}

impl EnvelopeGenerator {
    /// Create new envelope generator
    pub fn new() -> Self {
        Self {
            attack_rate: 31,  // Fast attack by default
            decay_rate: 0,    // No decay
            sustain_level: 0, // Max sustain level
            sustain_rate: 0,  // No secondary decay
            release_rate: 7,  // Medium release
            state: EnvelopeState::Off,
            level: 1023, // Start at silence
            counter: 0,
            key_on: false,
            key_was_on: false,
            key_code: 0,
            rate_scaling: 0,
            ssg_eg_enable: false,
            ssg_eg_mode: 0,
            ssg_eg_inverted: false,
            out_level: 1023,
        }
    }

    /// Set key code and rate scaling (called by Operator when frequency changes)
    pub fn set_key_scaling(&mut self, key_code: u8, rate_scaling: u8) {
        self.key_code = key_code;
        self.rate_scaling = rate_scaling;
    }

    /// Calculate effective rate from base rate + key scaling
    /// Formula: min(63, base_rate * 2 + (key_code >> (3 - rate_scaling)))
    fn effective_rate(&self, base_rate: u8) -> u8 {
        if base_rate == 0 {
            return 0;
        }

        let ks_shift = 3_u8.saturating_sub(self.rate_scaling);
        let ks_offset = self.key_code >> ks_shift;
        let rate = (base_rate as u16) * 2 + (ks_offset as u16);
        rate.min(63) as u8
    }

    /// Calculate effective rate for release phase
    /// Hardware formula: RR * 4 + 2 + key_scaling (direct, not through effective_rate)
    fn effective_rate_release(&self) -> u8 {
        let base = (self.release_rate as u16) * 4 + 2;
        let ks_shift = 3_u8.saturating_sub(self.rate_scaling);
        let ks_offset = self.key_code >> ks_shift;
        (base + ks_offset as u16).min(63) as u8
    }

    /// The increment an effective rate steps the envelope by at the
    /// envelope clock's count `count`: 0 where the rate does not step there.
    #[inline(always)]
    fn increment_at(rate: u8, count: u32) -> u8 {
        if rate < 2 {
            return 0; // Rates 0-1 never step
        }
        let shift = u32::from(EG_RATE_SHIFT[usize::from(rate)]);
        if count & ((1u32 << shift) - 1) != 0 {
            return 0;
        }
        EG_INC[usize::from(EG_RATE_SELECT[usize::from(rate)])][((count >> shift) & 7) as usize]
    }

    /// The key goes on: the next sample takes it, an attack where the key
    /// was off. A key-on of an envelope already keyed on changes nothing:
    /// the chip takes a key-on only from off.
    pub fn key_on(&mut self) {
        self.key_on = true;
    }

    /// The key goes off: the next sample takes it, a release.
    pub fn key_off(&mut self) {
        self.key_on = false;
    }

    /// The envelope clock's count after the envelope's last step, as the
    /// chip's twelve-bit counter runs: 1 to 4095, never 0. An envelope with
    /// no chip around it, a test's or a tool's, steps at it.
    pub fn next_count(&self) -> u32 {
        if self.counter >= 4095 {
            1
        } else {
            self.counter + 1
        }
    }

    /// One chip sample of the envelope, in the chip's order (Nuked-OPN2's
    /// reading of the die): SSG-EG looks at the level the last sample left
    /// and at the key as the last sample took it; the output takes that
    /// level, turned over where SSG-EG inverts it; then the envelope steps.
    /// A key-on where the key was off, or SSG-EG's restart, starts the
    /// attack (an instant one at rate 62 or 63, on any sample); a key-off
    /// releases; on a sample where the envelopes step (`envelope_clock`,
    /// the envelope clock's count, none on the others) the rate's increment
    /// moves the level. With SSG-EG on the envelope goes off once its level
    /// reaches 512, without it once the level reaches 1008; the decay ends
    /// where the level's top six bits equal the sustain level's, checked
    /// before the step. A CSM key-on (`csm`, the operator's total level)
    /// keys the envelope on for this sample alone, on top of the registers'
    /// key, and the level the sample leaves takes the total level's bits,
    /// ORed in: an instant attack starts the note at the total level's
    /// loudness. Returns the attenuation the output takes, and whether the
    /// phase starts again after this sample.
    #[inline(always)]
    pub fn sample(&mut self, envelope_clock: Option<u32>, csm: Option<u8>) -> (u16, bool) {
        if envelope_clock.is_none()
            && !self.ssg_eg_enable
            && self.key_on == self.key_was_on
            && csm.is_none()
        {
            return (self.quiet_sample(), false);
        }
        self.full_sample(envelope_clock, csm)
    }

    /// The sample of most samples: no envelope step, no key change, no
    /// SSG-EG, no CSM key-on. The output is the level, and the only moves
    /// are those a level the last step reached makes: the attack's end, the
    /// sustain level, the envelope going off. The whole sample
    /// ([`Self::full_sample`]) gives the same, state and all.
    #[inline(always)]
    fn quiet_sample(&mut self) -> u16 {
        let level = self.level;
        self.out_level = level;
        self.ssg_eg_inverted = false;
        let state = self.state;
        let mut next_state = match state {
            EnvelopeState::Attack if level == 0 => EnvelopeState::Decay,
            EnvelopeState::Decay if level >> 4 == self.sustain_level_10bit() >> 4 => {
                EnvelopeState::Sustain
            }
            _ => state,
        };
        if !self.key_on {
            next_state = EnvelopeState::Release;
        }
        let mut next_level = level;
        if state != EnvelopeState::Attack && level & 0x3F0 == 0x3F0 {
            next_state = EnvelopeState::Release;
            next_level = 0x3FF;
        }
        self.level = next_level;
        self.state = Self::settled(next_state, next_level, self.key_on);
        level
    }

    /// The whole sample ([`Self::sample`]).
    #[inline(always)]
    fn full_sample(&mut self, envelope_clock: Option<u32>, csm: Option<u8>) -> (u16, bool) {
        let mode = self.ssg_eg_mode;
        let key = self.key_on || csm.is_some();
        // SSG-EG, on the level the last sample left and the key as it took
        // it: at or past 512 a cycle ends: it starts again unless the mode
        // holds, its phase starting again in the plain repeating shapes;
        // the alternating shape turns over and the alternating shape that
        // holds stays turned; and the two shapes that hold loud keep their
        // level while the key is on.
        let mut ssg_restart = false;
        let mut ssg_phase_restart = false;
        let mut hold_loud = false;
        let mut direction = false;
        if self.ssg_eg_enable {
            direction = self.ssg_eg_inverted;
            if self.level & 0x200 != 0 {
                ssg_phase_restart = mode & 0x03 == 0x00;
                ssg_restart = mode & 0x01 == 0;
                match mode & 0x03 {
                    0x02 => direction = !direction,
                    0x03 => direction = true,
                    _ => {}
                }
            }
            hold_loud = key && matches!(mode & 0x07, 0x03 | 0x05);
            direction &= self.key_was_on;
        }
        self.ssg_eg_inverted = direction;
        let inverted = (direction ^ (self.ssg_eg_enable && mode & 0x04 != 0)) && self.key_was_on;

        // The output: the level the last sample left.
        let mut level = self.level;
        let turned = 512u16.wrapping_sub(level) & 0x3FF;
        self.out_level = if inverted { turned } else { level };

        // The step. A key-off first makes the turned level the real one.
        let key_on_event = (key && !self.key_was_on) || (self.key_was_on && ssg_restart);
        if self.key_was_on && !key && inverted {
            level = turned;
        }
        let off = if self.ssg_eg_enable {
            level & 0x200 != 0
        } else {
            level & 0x3F0 == 0x3F0
        };
        let state = self.state;
        // The rate matters to a key-on's instant attack and to a step.
        let rate = if key_on_event {
            self.effective_rate(self.attack_rate)
        } else if envelope_clock.is_some() {
            match state {
                EnvelopeState::Attack => self.effective_rate(self.attack_rate),
                EnvelopeState::Decay => self.effective_rate(self.decay_rate),
                EnvelopeState::Sustain => self.effective_rate(self.sustain_rate),
                EnvelopeState::Release | EnvelopeState::Off => self.effective_rate_release(),
            }
        } else {
            0
        };
        let instant = rate >= 62;
        let amount = match envelope_clock {
            Some(count) => {
                self.counter = count;
                i32::from(Self::increment_at(rate, count))
            }
            None => 0,
        };
        // The attack adds the level's complement times the increment, a
        // sixteenth of it rounded down: the level falls by
        // (level + 1) x inc / 16 rounded up (Nuked-OPN2 and ymfm agree).
        let attack_step = |level: u16| ((!i32::from(level)) * amount) >> 4;
        // With SSG-EG a decay, a sustain and a release move four times as
        // fast.
        let times = if self.ssg_eg_enable { 4 } else { 1 };
        let mut next_state = state;
        let mut next_level = level;
        let mut step = 0;
        if key_on_event {
            next_state = EnvelopeState::Attack;
            if instant {
                next_level = 0;
            } else if state == EnvelopeState::Attack && level != 0 && amount != 0 && key {
                step = attack_step(level);
            }
        } else {
            match state {
                EnvelopeState::Attack => {
                    if level == 0 {
                        next_state = EnvelopeState::Decay;
                    } else if amount != 0 && !instant && key {
                        step = attack_step(level);
                    }
                }
                EnvelopeState::Decay => {
                    if level >> 4 == self.sustain_level_10bit() >> 4 {
                        next_state = EnvelopeState::Sustain;
                    } else if !off {
                        step = amount * times;
                    }
                }
                EnvelopeState::Sustain | EnvelopeState::Release | EnvelopeState::Off => {
                    if !off {
                        step = amount * times;
                    }
                }
            }
            if !key {
                next_state = EnvelopeState::Release;
            }
        }
        // A CSM key-on takes the total level's bits into the level.
        if let Some(total_level) = csm {
            next_level |= u16::from(total_level) << 3;
        }
        // Off once the level reaches the end of its range: not at a
        // key-on, in the attack, or while a shape holds loud.
        if !key_on_event && !hold_loud && state != EnvelopeState::Attack && off {
            next_state = EnvelopeState::Release;
            next_level = 0x3FF;
        }
        next_level = ((i32::from(next_level) + step) & 0x3FF) as u16;
        let phase_restart = (key && !self.key_was_on) || ssg_phase_restart;
        self.key_was_on = key;
        self.level = next_level;
        self.state = Self::settled(next_state, next_level, key);
        (self.out_level, phase_restart)
    }

    /// The state a sample leaves: a release that has reached silence with
    /// the key off is off.
    #[inline(always)]
    fn settled(state: EnvelopeState, level: u16, key: bool) -> EnvelopeState {
        if state == EnvelopeState::Release && level == 0x3FF && !key {
            EnvelopeState::Off
        } else {
            state
        }
    }

    /// Where the decay ends: at a level whose top six bits equal twice the
    /// sustain level (SL 15 counting as 31), the 16 levels from SL x 32
    /// (from 992 for SL 15).
    fn sustain_level_10bit(&self) -> u16 {
        if self.sustain_level >= 15 {
            992 // 31 * 32
        } else {
            (self.sustain_level as u16) * 32
        }
    }

    /// The attenuation the envelope gave its last output (0-1023): the
    /// level the sample before left, turned over where SSG-EG inverted it.
    pub fn get_level(&self) -> u16 {
        self.out_level
    }

    /// Get current envelope state
    pub fn get_state(&self) -> EnvelopeState {
        self.state
    }

    pub fn is_key_on(&self) -> bool {
        self.key_on
    }

    /// Whether the envelope has a change of its key the next sample takes.
    pub(super) fn key_untaken(&self) -> bool {
        self.key_on != self.key_was_on
    }

    /// Make the key as the last sample took it differ from the key, or
    /// not (a savestate's extension, after [`Self::from_savestate`]).
    pub(super) fn set_key_untaken(&mut self, untaken: bool) {
        self.key_was_on = self.key_on != untaken;
    }

    /// Get attack rate
    pub fn get_attack_rate(&self) -> u8 {
        self.attack_rate
    }

    /// Get decay rate (D1R)
    pub fn get_decay_rate(&self) -> u8 {
        self.decay_rate
    }

    /// Get sustain rate (D2R)
    pub fn get_sustain_rate(&self) -> u8 {
        self.sustain_rate
    }

    /// Get release rate
    pub fn get_release_rate(&self) -> u8 {
        self.release_rate
    }

    /// Get sustain level
    pub fn get_sustain_level(&self) -> u8 {
        self.sustain_level
    }

    /// Reset envelope to initial state
    pub fn reset(&mut self) {
        self.state = EnvelopeState::Off;
        self.level = 1023;
        self.counter = 0;
        self.key_on = false;
        self.key_was_on = false;
        self.ssg_eg_enable = false;
        self.ssg_eg_mode = 0;
        self.ssg_eg_inverted = false;
        self.out_level = 1023;
    }

    /// Set SSG-EG mode (register 0x90-0x9F). The direction it runs in is
    /// the envelope's, kept as it is: the chip's samples clear it while
    /// SSG-EG is off.
    pub fn set_ssg_eg(&mut self, value: u8) {
        self.ssg_eg_mode = value & 0x0F;
        self.ssg_eg_enable = (value & 0x08) != 0;
    }

    /// Get SSG-EG mode
    pub fn get_ssg_eg(&self) -> u8 {
        self.ssg_eg_mode
    }

    /// Check if SSG-EG is enabled
    pub fn is_ssg_eg_enabled(&self) -> bool {
        self.ssg_eg_enable
    }
}

impl Default for EnvelopeGenerator {
    fn default() -> Self {
        Self::new()
    }
}

impl EnvelopeGenerator {
    pub fn to_savestate(&self) -> crate::savestate::EnvelopeState {
        crate::savestate::EnvelopeState {
            attack_rate: self.attack_rate,
            decay_rate: self.decay_rate,
            sustain_level: self.sustain_level,
            sustain_rate: self.sustain_rate,
            release_rate: self.release_rate,
            state: self.state as u8,
            level: self.level,
            counter: self.counter,
            key_on: self.key_on,
            key_code: self.key_code,
            rate_scaling: self.rate_scaling,
            ssg_eg_enable: self.ssg_eg_enable,
            ssg_eg_mode: self.ssg_eg_mode,
            ssg_eg_inverted: self.ssg_eg_inverted,
            // An older build's flag for a phase restart within its sample;
            // a sample now returns it, so it is never up between samples.
            ssg_phase_reset: false,
        }
    }

    /// The envelope as the layout holds it. The key as the last sample
    /// took it is the key, no change waiting, until the extension says
    /// otherwise ([`Self::set_key_untaken`]).
    pub fn from_savestate(&mut self, s: &crate::savestate::EnvelopeState) {
        self.attack_rate = s.attack_rate;
        self.decay_rate = s.decay_rate;
        self.sustain_level = s.sustain_level;
        self.sustain_rate = s.sustain_rate;
        self.release_rate = s.release_rate;
        self.state = match s.state {
            0 => EnvelopeState::Attack,
            1 => EnvelopeState::Decay,
            2 => EnvelopeState::Sustain,
            3 => EnvelopeState::Release,
            _ => EnvelopeState::Off,
        };
        self.level = s.level;
        self.counter = s.counter;
        self.key_on = s.key_on;
        self.key_was_on = s.key_on;
        self.key_code = s.key_code;
        self.rate_scaling = s.rate_scaling;
        self.ssg_eg_enable = s.ssg_eg_enable;
        self.ssg_eg_mode = s.ssg_eg_mode;
        self.ssg_eg_inverted = s.ssg_eg_inverted;
        self.out_level = s.level;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ym2612::tables::table_checksum;

    /// `samples` samples of a lone envelope, each a step of the envelope
    /// clock at the count after its last.
    fn run(eg: &mut EnvelopeGenerator, samples: usize) {
        for _ in 0..samples {
            let count = eg.next_count();
            eg.sample(Some(count), None);
        }
    }

    #[test]
    fn eg_inc_is_unpacked_entry_for_entry() {
        assert_eq!(
            table_checksum(EG_INC.iter().flatten().copied()),
            0xb673_5ef3_98e4_22c5
        );
        assert_eq!(EG_INC[0], [0; 8]);
        assert_eq!(EG_INC[2], [0, 1, 0, 1, 1, 1, 0, 1]);
        assert_eq!(EG_INC[16], [4, 8, 8, 8, 4, 8, 8, 8]);
    }

    /// The chip's step for a rate below 48, 4p + q, at a count of its
    /// twelve-bit envelope clock: one unit where the count's lowest set bit
    /// sits at 11 - p, one where it sits at 12 - p when bit 1 of q is set
    /// and at 13 - p when bit 0 is, none elsewhere; rates 0 and 1 never
    /// step.
    fn chip_step(rate: u8, count: u32) -> u8 {
        if rate < 2 || count == 0 {
            return 0;
        }
        let (p, q) = (u32::from(rate >> 2), rate & 3);
        match count.trailing_zeros() + p {
            11 => 1,
            12 => (q >> 1) & 1,
            13 => q & 1,
            _ => 0,
        }
    }

    /// Every rate below 48 steps where the chip's rule steps it, at every
    /// count of the envelope clock.
    #[test]
    fn a_rate_below_48_steps_on_the_chip_s_schedule() {
        for rate in 0..48 {
            for count in 1..4096 {
                assert_eq!(
                    EnvelopeGenerator::increment_at(rate, count),
                    chip_step(rate, count),
                    "rate {rate}, count {count:#05x}"
                );
            }
        }
    }

    /// A decay and a release take the chip's time: from rate 8 on, a rate
    /// below 48, 4p + q, moves the level 4 + q units every 2^(14 - p)
    /// envelope clocks, the count running from 1 to 4095 and again. A decay
    /// at D1R 10 with no key scaling (rate 20) falls 64 units, 6 dB, in
    /// 8,192 clocks, 0.46 s on the console's clock (an envelope clock every
    /// 432 input clocks); a release at RR 7 (rate 30) 96 units, 9 dB, in
    /// 2,048.
    #[test]
    fn a_decay_and_a_release_take_the_chip_s_time() {
        let mut eg = EnvelopeGenerator::new();
        eg.attack_rate = 31;
        eg.decay_rate = 10;
        eg.sustain_level = 15;
        eg.release_rate = 7;
        eg.key_on();
        // The key-on's instant attack, then the attack's end at level 0.
        run(&mut eg, 2);
        assert_eq!((eg.state, eg.level), (EnvelopeState::Decay, 0));
        run(&mut eg, 8192);
        assert_eq!(eg.level, 64);
        eg.key_off();
        run(&mut eg, 2048);
        assert_eq!(eg.level, 64 + 96);
    }

    /// The attack's step at each increment: the level falls by
    /// (level + 1) x inc / 16 rounded up, from every level.
    #[test]
    fn the_attack_falls_by_the_chip_s_step() {
        // AR 24, 26, 28 and 30 with no key scaling are rates 48, 52, 56 and
        // 60, which step on every clock by 1, 2, 4 and 8.
        for (attack_rate, increment) in [(24, 1), (26, 2), (28, 4), (30, 8)] {
            for level in 1..1024u16 {
                let mut eg = EnvelopeGenerator::new();
                eg.attack_rate = attack_rate;
                eg.key_on = true;
                eg.key_was_on = true;
                eg.state = EnvelopeState::Attack;
                eg.level = level;
                eg.sample(Some(1), None);
                let fall = ((u32::from(level) + 1) * increment).div_ceil(16);
                assert_eq!(
                    u32::from(eg.level),
                    u32::from(level) - fall,
                    "AR {attack_rate}, level {level}"
                );
            }
        }
    }

    /// A key-on leaves the envelope clock's count where it stands: a note's
    /// first steps fall where the chip's one counter puts them, not where
    /// the note began.
    #[test]
    fn a_key_on_leaves_the_envelope_clock_where_it_stands() {
        let mut eg = EnvelopeGenerator::new();
        eg.attack_rate = 31;
        eg.decay_rate = 10;
        eg.sustain_level = 15;
        eg.key_on();
        eg.sample(Some(100), None);
        assert_eq!((eg.state, eg.level), (EnvelopeState::Attack, 0));
        eg.key_off();
        eg.key_on();
        assert_eq!(eg.counter, 100);
        assert_eq!(eg.next_count(), 101);
        eg.sample(Some(4095), None);
        assert_eq!(eg.next_count(), 1, "the count skips 0 as it wraps");
    }

    /// A key-on is taken at the next sample, and only from off: a key-on of
    /// an envelope already keyed on changes nothing, its decay going on.
    #[test]
    fn a_key_on_is_taken_at_the_next_sample_and_only_from_off() {
        let mut eg = EnvelopeGenerator::new();
        eg.attack_rate = 31;
        eg.decay_rate = 20;
        eg.sustain_level = 15;
        eg.key_on();
        assert_eq!(eg.state, EnvelopeState::Off, "not before the sample");
        run(&mut eg, 1);
        assert_eq!(eg.state, EnvelopeState::Attack);
        run(&mut eg, 400);
        let (state, level) = (eg.state, eg.level);
        assert_eq!(state, EnvelopeState::Decay);
        assert!(level > 0);
        eg.key_on();
        run(&mut eg, 1);
        assert_eq!(eg.state, EnvelopeState::Decay, "no attack again");
        assert!(eg.level >= level, "the decay goes on");
    }

    /// The instant attack (rate 62 or 63) comes at the key-on itself, on
    /// any sample, an envelope step or not; the output of that sample is
    /// still the level the last one left.
    #[test]
    fn the_instant_attack_comes_at_the_key_on_itself() {
        let mut eg = EnvelopeGenerator::new();
        eg.attack_rate = 31;
        eg.key_on();
        let (output, restart) = eg.sample(None, None);
        assert_eq!((output, restart), (1023, true));
        assert_eq!((eg.state, eg.level), (EnvelopeState::Attack, 0));
        assert_eq!(eg.sample(None, None), (0, false));
        assert_eq!(eg.state, EnvelopeState::Decay);
    }

    /// Without SSG-EG the envelope goes off once its level reaches 1008,
    /// past the attack: at 1007 the release goes on.
    #[test]
    fn without_ssg_eg_the_envelope_goes_off_at_1008() {
        let releasing = |level: u16| {
            let mut eg = EnvelopeGenerator::new();
            eg.state = EnvelopeState::Release;
            eg.level = level;
            eg.sample(None, None);
            (eg.state, eg.level)
        };
        assert_eq!(releasing(1007), (EnvelopeState::Release, 1007));
        assert_eq!(releasing(1008), (EnvelopeState::Off, 1023));
    }

    /// With SSG-EG the envelope goes off once its level reaches 512, the
    /// end of the SSG-EG range: no tail on to 1023.
    #[test]
    fn with_ssg_eg_the_envelope_goes_off_at_512() {
        let releasing = |level: u16| {
            let mut eg = EnvelopeGenerator::new();
            eg.set_ssg_eg(0x08);
            eg.state = EnvelopeState::Release;
            eg.level = level;
            eg.sample(None, None);
            (eg.state, eg.level)
        };
        assert_eq!(releasing(511), (EnvelopeState::Release, 511));
        assert_eq!(releasing(512), (EnvelopeState::Off, 1023));
    }

    /// The decay ends where the level's top six bits equal twice the
    /// sustain level, checked before the step: a level the step has moved
    /// past that window decays on (SSG-EG's fourfold steps at a decay rate
    /// of 56 or more step over it).
    #[test]
    fn the_decay_ends_in_the_sustain_level_s_window() {
        let decaying = |level: u16| {
            let mut eg = EnvelopeGenerator::new();
            eg.decay_rate = 31;
            eg.sustain_level = 8;
            eg.key_on = true;
            eg.key_was_on = true;
            eg.state = EnvelopeState::Decay;
            eg.level = level;
            eg.sample(Some(1), None);
            (eg.state, eg.level)
        };
        assert_eq!(decaying(250), (EnvelopeState::Decay, 258));
        assert_eq!(decaying(258), (EnvelopeState::Sustain, 258));
        assert_eq!(decaying(271), (EnvelopeState::Sustain, 271));
        assert_eq!(decaying(272), (EnvelopeState::Decay, 280));
    }

    /// The short path gives what the whole sample gives, state and all.
    /// A CSM key-on keys the envelope on for its sample alone, and the
    /// level that sample leaves takes the total level's bits: an instant
    /// attack starts at the total level's loudness, and the next sample,
    /// the key off, releases it (Nuked-OPN2's reading of the die).
    #[test]
    fn a_csm_key_on_keys_one_sample_from_the_total_level() {
        let mut eg = EnvelopeGenerator::new();
        eg.attack_rate = 31;
        assert_eq!(
            eg.sample(None, Some(0x20)),
            (1023, true),
            "silent, the phase restarts"
        );
        assert_eq!(eg.get_state(), EnvelopeState::Attack);
        assert_eq!(
            eg.sample(None, None),
            (0x100, false),
            "the total level's attenuation"
        );
        assert_eq!(eg.get_state(), EnvelopeState::Release);
        // Keyed by the registers as well, the key-on changes no key, and the
        // level still takes the total level's bits.
        let mut held = EnvelopeGenerator::new();
        held.attack_rate = 31;
        held.key_on();
        held.sample(None, None);
        assert_eq!(held.sample(None, Some(0x08)), (0, false));
        assert_eq!(held.sample(None, None), (0x40, false));
        assert_eq!(held.get_state(), EnvelopeState::Decay);
    }

    #[test]
    fn the_quiet_sample_is_the_whole_sample() {
        for state in [
            EnvelopeState::Attack,
            EnvelopeState::Decay,
            EnvelopeState::Sustain,
            EnvelopeState::Release,
            EnvelopeState::Off,
        ] {
            for key in [false, true] {
                for level in [0, 1, 255, 256, 271, 1007, 1008, 1023] {
                    let mut eg = EnvelopeGenerator::new();
                    eg.sustain_level = 8;
                    eg.state = state;
                    eg.level = level;
                    eg.key_on = key;
                    eg.key_was_on = key;
                    let mut whole = EnvelopeGenerator::new();
                    whole.sustain_level = 8;
                    whole.state = state;
                    whole.level = level;
                    whole.key_on = key;
                    whole.key_was_on = key;
                    let quiet = eg.sample(None, None);
                    let full = whole.full_sample(None, None);
                    assert_eq!(quiet, full, "{state:?}, key {key}, level {level}");
                    assert_eq!(
                        (eg.state, eg.level, eg.key_was_on, eg.ssg_eg_inverted),
                        (
                            whole.state,
                            whole.level,
                            whole.key_was_on,
                            whole.ssg_eg_inverted
                        ),
                        "{state:?}, key {key}, level {level}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_envelope_creation() {
        let eg = EnvelopeGenerator::new();

        assert_eq!(eg.state, EnvelopeState::Off);
        assert_eq!(eg.level, 1023); // Starts at silence
        assert!(!eg.key_on);
    }

    #[test]
    fn test_key_on_triggers_attack() {
        let mut eg = EnvelopeGenerator::new();
        eg.key_on();
        assert!(eg.is_key_on());

        // The next sample takes the key.
        run(&mut eg, 1);
        assert_eq!(eg.state, EnvelopeState::Attack);
    }

    #[test]
    fn test_attack_phase() {
        let mut eg = EnvelopeGenerator::new();
        eg.attack_rate = 31; // Very fast attack
        eg.key_on();

        let initial_level = eg.level;

        // Clock until attack completes
        for _ in 0..100000 {
            run(&mut eg, 1);
            if eg.state != EnvelopeState::Attack {
                break;
            }
        }

        // Level should have decreased (volume increased)
        assert!(
            eg.level < initial_level,
            "Level should decrease during attack"
        );

        // Should transition to decay
        assert_eq!(
            eg.state,
            EnvelopeState::Decay,
            "Should transition to decay after attack"
        );
        assert_eq!(eg.level, 0, "Should reach level 0");
    }

    #[test]
    fn test_attack_rate_affects_speed() {
        // The clocks from the key-on to the attack's end.
        let attack_clocks = |attack_rate: u8| {
            let mut eg = EnvelopeGenerator::new();
            eg.attack_rate = attack_rate;
            eg.key_on();
            let mut clocks = 0;
            while eg.state != EnvelopeState::Decay && clocks < 1_000_000 {
                run(&mut eg, 1);
                clocks += 1;
            }
            clocks
        };
        let clocks_fast = attack_clocks(31);
        let clocks_slow = attack_clocks(10);

        println!(
            "Fast attack: {} clocks, Slow attack: {} clocks",
            clocks_fast, clocks_slow
        );

        // Fast should complete sooner
        assert!(
            clocks_fast < clocks_slow,
            "Fast attack ({}) should complete faster than slow ({})",
            clocks_fast,
            clocks_slow
        );
    }

    #[test]
    fn test_decay_phase() {
        let mut eg = EnvelopeGenerator::new();
        eg.attack_rate = 31;
        eg.decay_rate = 20;
        eg.sustain_level = 8; // SL=8 -> 8*32 = 256 in 10-bit
        eg.key_on();

        // Complete attack
        for _ in 0..100000 {
            run(&mut eg, 1);
            if eg.state != EnvelopeState::Attack {
                break;
            }
        }

        assert_eq!(eg.state, EnvelopeState::Decay);

        // Clock through decay
        for _ in 0..500000 {
            run(&mut eg, 1);
            if eg.state != EnvelopeState::Decay {
                break;
            }
        }

        // Should reach sustain
        assert_eq!(
            eg.state,
            EnvelopeState::Sustain,
            "Should reach sustain after decay"
        );

        // Level should be at or above sustain level (8 * 32 = 256)
        let expected_sl = 8_u16 * 32;
        assert!(
            eg.level >= expected_sl,
            "Level {} should be at sustain level {}",
            eg.level,
            expected_sl
        );
    }

    #[test]
    fn test_sustain_level_affects_decay_target() {
        let mut eg_low = EnvelopeGenerator::new();
        eg_low.attack_rate = 31;
        eg_low.decay_rate = 31;
        eg_low.sustain_level = 2; // Low sustain (loud)
        eg_low.key_on();

        for _ in 0..500000 {
            run(&mut eg_low, 1);
            if eg_low.state == EnvelopeState::Sustain {
                break;
            }
        }

        let level_low = eg_low.level;

        let mut eg_high = EnvelopeGenerator::new();
        eg_high.attack_rate = 31;
        eg_high.decay_rate = 31;
        eg_high.sustain_level = 14; // High sustain (quiet)
        eg_high.key_on();

        for _ in 0..500000 {
            run(&mut eg_high, 1);
            if eg_high.state == EnvelopeState::Sustain {
                break;
            }
        }

        let level_high = eg_high.level;

        println!("Low SL={}, High SL={}", level_low, level_high);

        assert!(
            level_high > level_low,
            "Higher sustain level = more attenuation"
        );
    }

    #[test]
    fn test_sustain_phase_with_d2r() {
        let mut eg = EnvelopeGenerator::new();
        eg.attack_rate = 31;
        eg.decay_rate = 31;
        eg.sustain_level = 4;
        eg.sustain_rate = 15;
        eg.key_on();

        for _ in 0..500000 {
            run(&mut eg, 1);
            if eg.state == EnvelopeState::Sustain {
                break;
            }
        }

        let level_start = eg.level;

        run(&mut eg, 500000);

        assert!(
            eg.level > level_start,
            "Sustain with D2R should increase level"
        );
    }

    #[test]
    fn test_sustain_without_d2r() {
        let mut eg = EnvelopeGenerator::new();
        eg.attack_rate = 31;
        eg.decay_rate = 31;
        eg.sustain_level = 4;
        eg.sustain_rate = 0; // No secondary decay
        eg.key_on();

        for _ in 0..500000 {
            run(&mut eg, 1);
            if eg.state == EnvelopeState::Sustain {
                break;
            }
        }

        let level_sustain = eg.level;

        run(&mut eg, 10000);

        assert_eq!(
            eg.level, level_sustain,
            "Sustain with D2R=0 should stay constant"
        );
    }

    #[test]
    fn test_release_phase() {
        let mut eg = EnvelopeGenerator::new();
        eg.attack_rate = 31;
        eg.release_rate = 15;
        eg.key_on();

        // Complete attack
        for _ in 0..100000 {
            run(&mut eg, 1);
            if eg.state != EnvelopeState::Attack {
                break;
            }
        }

        // The next sample takes the key-off.
        eg.key_off();
        assert!(!eg.is_key_on());
        run(&mut eg, 1);
        assert_eq!(eg.state, EnvelopeState::Release);

        let level_start = eg.level;

        for _ in 0..500000 {
            run(&mut eg, 1);
            if eg.state == EnvelopeState::Off {
                break;
            }
        }

        assert!(eg.level > level_start, "Release should increase level");
        assert_eq!(eg.state, EnvelopeState::Off);
        assert_eq!(eg.level, 1023, "Should reach silence");
    }

    #[test]
    fn test_release_rate_affects_speed() {
        // The clocks from the key-off to silence.
        let release_clocks = |release_rate: u8| {
            let mut eg = EnvelopeGenerator::new();
            eg.attack_rate = 31;
            eg.release_rate = release_rate;
            eg.key_on();
            run(&mut eg, 10000);
            eg.key_off();
            let mut clocks = 0;
            while eg.state != EnvelopeState::Off && clocks < 5_000_000 {
                run(&mut eg, 1);
                clocks += 1;
            }
            clocks
        };
        let clocks_fast = release_clocks(15);
        let clocks_slow = release_clocks(5);

        println!(
            "Fast release: {} clocks, Slow release: {} clocks",
            clocks_fast, clocks_slow
        );

        assert!(
            clocks_fast < clocks_slow,
            "Fast release ({}) should complete faster than slow ({})",
            clocks_fast,
            clocks_slow
        );
    }

    #[test]
    fn test_full_envelope_cycle() {
        let mut eg = EnvelopeGenerator::new();
        eg.attack_rate = 31;
        eg.decay_rate = 25;
        eg.sustain_level = 8;
        eg.sustain_rate = 10;
        eg.release_rate = 12;

        assert_eq!(eg.state, EnvelopeState::Off);

        // Key on -> Attack, at the next sample
        eg.key_on();
        run(&mut eg, 1);
        assert_eq!(eg.state, EnvelopeState::Attack);

        // Complete attack -> Decay
        for _ in 0..100000 {
            run(&mut eg, 1);
            if eg.state != EnvelopeState::Attack {
                break;
            }
        }
        assert_eq!(eg.state, EnvelopeState::Decay);

        // Complete decay -> Sustain
        for _ in 0..500000 {
            run(&mut eg, 1);
            if eg.state != EnvelopeState::Decay {
                break;
            }
        }
        assert_eq!(
            eg.state,
            EnvelopeState::Sustain,
            "Should reach sustain after decay"
        );

        // Stay in sustain for a while
        run(&mut eg, 10000);
        assert_eq!(eg.state, EnvelopeState::Sustain);

        // Key off -> Release, at the next sample
        eg.key_off();
        run(&mut eg, 1);
        assert_eq!(eg.state, EnvelopeState::Release);

        // Complete release -> Off
        for _ in 0..500000 {
            run(&mut eg, 1);
            if eg.state == EnvelopeState::Off {
                break;
            }
        }
        assert_eq!(eg.state, EnvelopeState::Off);
    }

    #[test]
    fn test_key_off_during_attack() {
        let mut eg = EnvelopeGenerator::new();
        eg.attack_rate = 20;
        eg.release_rate = 15;
        eg.key_on();

        run(&mut eg, 100);
        assert_eq!(eg.state, EnvelopeState::Attack);

        // The next sample takes the key-off.
        eg.key_off();
        run(&mut eg, 1);
        assert_eq!(eg.state, EnvelopeState::Release);
    }

    #[test]
    fn test_envelope_reset() {
        let mut eg = EnvelopeGenerator::new();
        eg.attack_rate = 31;
        eg.key_on();

        run(&mut eg, 100);

        eg.reset();

        assert_eq!(eg.state, EnvelopeState::Off);
        assert_eq!(eg.level, 1023);
        assert!(!eg.is_key_on());
    }

    #[test]
    fn test_envelope_level_range() {
        let mut eg = EnvelopeGenerator::new();
        eg.attack_rate = 31;
        eg.decay_rate = 31;
        eg.sustain_level = 0;
        eg.sustain_rate = 20;
        eg.release_rate = 15;
        eg.key_on();

        for _ in 0..1000000 {
            run(&mut eg, 1);
            assert!(eg.level <= 1023, "Level should not exceed 1023");
            if eg.state == EnvelopeState::Off {
                break;
            }
        }
    }

    #[test]
    fn test_effective_rate_calculation() {
        let mut eg = EnvelopeGenerator::new();

        // No key scaling
        eg.key_code = 0;
        eg.rate_scaling = 0;
        assert_eq!(eg.effective_rate(15), 30);

        // With key scaling
        eg.key_code = 14; // high note
        eg.rate_scaling = 3; // max scaling
        let rate = eg.effective_rate(15);
        assert!(rate > 30, "Key scaling should increase rate: got {}", rate);
        assert!(rate <= 63, "Rate should be clamped to 63");
    }

    #[test]
    fn test_sustain_level_conversion() {
        let mut eg = EnvelopeGenerator::new();

        eg.sustain_level = 0;
        assert_eq!(eg.sustain_level_10bit(), 0);

        eg.sustain_level = 8;
        assert_eq!(eg.sustain_level_10bit(), 256);

        eg.sustain_level = 15;
        assert_eq!(eg.sustain_level_10bit(), 992);
    }
}
