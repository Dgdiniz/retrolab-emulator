// YM2612 FM Channel - Contains 4 Operators + Algorithm
//
// Each channel has:
// - 4 operators (configurable via registers)
// - 1 algorithm selection (0-7)
// - Feedback for operator 1 (0-7)
// - Its pan (L/R enable flags), which the chip's DAC reads for each side
// - Per-operator frequency and envelope settings

use super::algorithms::Algorithm;
use super::operator::Operator;
use super::tables::compute_lfo_pm_offset;

/// Stereo output control
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StereoFlags {
    pub left: bool,
    pub right: bool,
}

impl StereoFlags {
    pub fn new() -> Self {
        // Default to both channels enabled for compatibility.
        // While real hardware initializes registers to 0 (L=0, R=0),
        // many games (e.g. Sonic 1's SE-GA jingle) play DAC audio before
        // writing to $B4, expecting sound to be audible from the start.
        Self {
            left: true,
            right: true,
        }
    }

    pub fn both() -> Self {
        Self {
            left: true,
            right: true,
        }
    }

    pub fn left_only() -> Self {
        Self {
            left: true,
            right: false,
        }
    }

    pub fn right_only() -> Self {
        Self {
            left: false,
            right: true,
        }
    }

    pub fn muted() -> Self {
        Self {
            left: false,
            right: false,
        }
    }

    /// Parse from 2-bit register value (bit 7=L, bit 6=R)
    pub fn from_register(value: u8) -> Self {
        Self {
            left: (value & 0x80) != 0,
            right: (value & 0x40) != 0,
        }
    }

    /// Convert to register value (bit 7=L, bit 6=R)
    pub fn to_register(self) -> u8 {
        let mut value = 0;
        if self.left {
            value |= 0x80;
        }
        if self.right {
            value |= 0x40;
        }
        value
    }
}

impl Default for StereoFlags {
    fn default() -> Self {
        Self::new()
    }
}

/// YM2612 FM Channel
pub struct Channel {
    /// 4 operators, in register order: OP1, OP3, OP2, OP4 (see `clock_with_lfo_eg`)
    operators: [Operator; 4],

    /// Algorithm (0-7)
    algorithm: Algorithm,

    /// Feedback for OP1 (0-7)
    /// 0 = no feedback, 7 = maximum feedback
    feedback: u8,

    /// Slot 1's last two outputs: its feedback is their sum shifted down
    /// by 10 - FB, and slot 3 hears the last of them in algorithms 1 and 5
    /// (the chip computes its slots in the order 1, 3, 2, 4).
    op1_prev: [i16; 2],

    /// Slot 2's (the first carrier's) output of the sample before. The chip
    /// computes its slots in the order 1, 3, 2, 4, so an operator computed
    /// before its source hears the source's output of the sample before:
    /// slot 3 hears slot 2's in algorithms 0, 1 and 2, and slot 4 in
    /// algorithm 3 (Nuked-OPN2's reading of the die; MAME's older core
    /// calls it the memory). Machine state: a savestate's extension holds
    /// it.
    op2_prev: i16,

    /// Stereo output flags (L/R)
    stereo: StereoFlags,

    /// Pitch Modulation Sensitivity (0-7) - How much LFO affects pitch
    /// 0 = no modulation, 7 = maximum (+/-80 cents)
    pms: u8,

    /// Channel base F-number (11-bit) - used for LFO PM calculation
    /// On real hardware, PM modifies the F-number which changes phase increment
    fnum: u16,

    /// Channel base block/octave (3-bit) - used for LFO PM calculation
    block: u8,

    /// CH3 special mode flag. When true, each operator uses its own
    /// fnum/block for LFO PM instead of the channel-wide values.
    pub ch3_special: bool,

    /// Per-operator F-number for CH3 special mode LFO PM.
    /// Only used when `ch3_special` is true.
    pub op_fnum: [u16; 4],

    /// Per-operator block for CH3 special mode LFO PM.
    pub op_block: [u8; 4],

    /// Chip clock frequency
    _clock_freq: u32,
}

impl Channel {
    /// Create a new channel
    pub fn new(clock_freq: u32) -> Self {
        Self {
            operators: [
                Operator::new(clock_freq),
                Operator::new(clock_freq),
                Operator::new(clock_freq),
                Operator::new(clock_freq),
            ],
            algorithm: Algorithm::Algorithm0,
            feedback: 0,
            op1_prev: [0; 2],
            op2_prev: 0,
            stereo: StereoFlags::both(),
            pms: 0,
            fnum: 0,
            block: 0,
            ch3_special: false,
            op_fnum: [0; 4],
            op_block: [0; 4],
            _clock_freq: clock_freq,
        }
    }

    /// Run every operator on another clock ([`Operator::set_clock_freq`]).
    pub fn set_clock_freq(&mut self, clock_freq: u32) {
        for op in &mut self.operators {
            op.set_clock_freq(clock_freq);
        }
    }

    /// Set channel base frequency (used for LFO PM calculation)
    /// Should be called whenever frequency registers are written
    pub fn set_base_frequency(&mut self, fnum: u16, block: u8) {
        self.fnum = fnum;
        self.block = block;
    }

    /// Get channel base F-number
    pub fn get_fnum(&self) -> u16 {
        self.fnum
    }

    /// Get channel base block
    pub fn get_block(&self) -> u8 {
        self.block
    }

    /// Get mutable reference to an operator (0-3)
    pub fn operator_mut(&mut self, index: usize) -> &mut Operator {
        &mut self.operators[index]
    }

    /// Get reference to an operator (0-3)
    pub fn operator(&self, index: usize) -> &Operator {
        &self.operators[index]
    }

    /// Set algorithm (0-7)
    pub fn set_algorithm(&mut self, algorithm: u8) {
        self.algorithm = Algorithm::from_u8(algorithm);
    }

    /// Get current algorithm
    pub fn get_algorithm(&self) -> Algorithm {
        self.algorithm
    }

    /// Set feedback (0-7)
    pub fn set_feedback(&mut self, feedback: u8) {
        self.feedback = feedback & 0x07;
    }

    /// Get current feedback
    pub fn get_feedback(&self) -> u8 {
        self.feedback
    }

    /// Set stereo flags
    pub fn set_stereo(&mut self, stereo: StereoFlags) {
        self.stereo = stereo;
    }

    /// Get stereo flags
    pub fn get_stereo(&self) -> StereoFlags {
        self.stereo
    }

    /// Check if left channel is enabled
    pub fn is_left_enabled(&self) -> bool {
        self.stereo.left
    }

    /// Check if right channel is enabled
    pub fn is_right_enabled(&self) -> bool {
        self.stereo.right
    }

    /// Set Pitch Modulation Sensitivity (0-7)
    /// Controls how much LFO affects the pitch of this channel
    /// 0 = no modulation, 7 = maximum (+/-80 cents)
    pub fn set_pms(&mut self, pms: u8) {
        self.pms = pms & 0x07;
    }

    /// Get Pitch Modulation Sensitivity
    pub fn get_pms(&self) -> u8 {
        self.pms
    }

    /// Clock the channel once with no LFO: `clock_with_lfo(0, 0)`.
    pub fn clock(&mut self) -> i16 {
        self.clock_with_lfo(0, 0)
    }

    /// Clock the channel once, generating one sample with LFO modulation,
    /// its envelopes stepping at the count after their last: a channel
    /// with no chip around it.
    pub fn clock_with_lfo(&mut self, pm_step: u8, am_value: u8) -> i16 {
        let count = self.operators[0].envelope().next_count();
        self.clock_with_lfo_eg(pm_step, am_value, Some(count))
    }

    /// Clock the channel once, generating one sample with LFO modulation.
    ///
    /// The envelopes step every third sample (clock/144/3 ~ 17,756 Hz),
    /// while the phases and the output run every sample.
    ///
    /// # Arguments
    /// * `pm_step` - LFO PM step (0-31: the LFO's step divided by four)
    /// * `am_value` - LFO amplitude modulation value (0-126, triangle wave)
    /// * `envelope_clock` - the envelope clock's count on a sample where the
    ///   envelopes step, every operator at the chip's one count; none on
    ///   the others, where the envelopes hold
    ///
    /// # Returns
    /// The channel's 14-bit output, whatever its pan: the chip's DAC gives
    /// each side its level from it, with the pan's flags (`get_stereo`).
    pub fn clock_with_lfo_eg(
        &mut self,
        pm_step: u8,
        am_value: u8,
        envelope_clock: Option<u32>,
    ) -> i16 {
        let fb_mod = self.feedback_modulation();

        // The LFO's vibrato: an offset to the F-number, from its upper seven
        // bits, the PMS and the LFO's step (the table of LFO_PM_OUTPUT),
        // which each operator adds to its F-number ahead of its block, its
        // detune and its multiple, so the depth is a share of the note on
        // every operator. None while the PMS is 0. In CH3 special mode each
        // operator's offset comes from its own F-number.
        let vibrato_fnum: [Option<i32>; 4] = if self.pms > 0 {
            if self.ch3_special {
                self.op_fnum
                    .map(|fnum| Some(compute_lfo_pm_offset(fnum, self.pms, pm_step)))
            } else {
                // Normal mode: all operators share channel-wide fnum/block
                [Some(compute_lfo_pm_offset(self.fnum, self.pms, pm_step)); 4]
            }
        } else {
            [None; 4]
        };

        // Calculate per-operator AM attenuation
        // AM is only applied to operators with am_enable flag set (register 0x60 bit 7)
        // AMS sensitivity (register 0xB4 bits 5-4) controls depth per channel:
        // AMS 0: 0 (off)
        // AMS 1: max ~15 (~1.4 dB)
        // AMS 2: max ~63 (~5.9 dB)
        // AMS 3: max ~126 (~11.8 dB)
        // An operator's attenuation is its envelope output plus the LFO's
        // tremolo, and the tremolo only counts on an operator with AM on.
        let am_attenuation: [u16; 4] = [
            if self.operators[0].am_enable {
                Self::calc_am_attenuation(am_value, self.operators[0].ams)
            } else {
                0
            },
            if self.operators[1].am_enable {
                Self::calc_am_attenuation(am_value, self.operators[1].ams)
            } else {
                0
            },
            if self.operators[2].am_enable {
                Self::calc_am_attenuation(am_value, self.operators[2].ams)
            } else {
                0
            },
            if self.operators[3].am_enable {
                Self::calc_am_attenuation(am_value, self.operators[3].ams)
            } else {
                0
            },
        ];

        // Feedback modulation for OP1 only (PM is applied via the phase increment)
        let fb_with_pm = fb_mod;

        // The chip's four slots and where each sits in `operators`:
        //   slot 1 = first modulator  (M1) = operators[0]
        //   slot 2 = first carrier    (C1) = operators[2]
        //   slot 3 = second modulator (M2) = operators[1]
        //   slot 4 = second carrier   (C2) = operators[3]
        //
        // Register offset 0->[0]=M1, offset 4->[1]=M2, offset 8->[2]=C1, offset 12->[3]=C2
        // Key-on: bit4->[0]=M1, bit5->[2]=C1, bit6->[1]=M2, bit7->[3]=C2
        //
        // Algorithm 0 flow: M1(0)->C1(2)->MEM->M2(1)->C2(3)->out
        const M1: usize = 0;
        const C1: usize = 2;
        const M2: usize = 1;
        const C2: usize = 3;

        // Clock operators per algorithm with correct routing
        // Outside CH3 special mode all operators receive the same vibrato
        // (LFO PM modifies all equally); in it each operator has its own.
        //
        // IMPORTANT: the two kinds of operator take their modulation differently:
        // - the feedback operator uses its modulation as it is;
        // - every other operator uses half of the modulation it is given.
        //
        // We apply >> 1 to all inter-operator modulation (non-feedback).
        // Feedback (fb_with_pm) is already correctly scaled and used directly by M1.
        // When 0 modulation is passed, >> 1 has no effect.
        //
        // The eight algorithms, as the chip's manual draws them and ymfm
        // lists them (M1=OP1, C1=OP2, M2=OP3, C2=OP4); checked against
        // Genesis Plus GX:
        // Per-operator PM for CH3 special mode support.
        let eg = envelope_clock;
        let output = match self.algorithm {
            // Alg 0: M1 -> C1 -> M2 -> C2 -> out (M2 hears C1 a sample late)
            Algorithm::Algorithm0 => {
                let m1 = self.operators[M1].clock_full(
                    fb_with_pm,
                    am_attenuation[M1],
                    vibrato_fnum[M1],
                    eg,
                );
                let c1 = self.operators[C1].clock_full(
                    m1 >> 1,
                    am_attenuation[C1],
                    vibrato_fnum[C1],
                    eg,
                );
                let m2 = self.operators[M2].clock_full(
                    self.op2_prev >> 1,
                    am_attenuation[M2],
                    vibrato_fnum[M2],
                    eg,
                );
                let c2 = self.operators[C2].clock_full(
                    m2 >> 1,
                    am_attenuation[C2],
                    vibrato_fnum[C2],
                    eg,
                );
                self.op1_prev = [m1, self.op1_prev[0]];
                self.op2_prev = c1;
                c2
            }
            // Alg 1: (M1 + C1) -> M2 -> C2 -> out (M2 hears both a sample
            // late)
            Algorithm::Algorithm1 => {
                let m1 = self.operators[M1].clock_full(
                    fb_with_pm,
                    am_attenuation[M1],
                    vibrato_fnum[M1],
                    eg,
                );
                let c1 = self.operators[C1].clock_full(0, am_attenuation[C1], vibrato_fnum[C1], eg);
                let sum = (i32::from(self.op1_prev[0]) + i32::from(self.op2_prev)) as i16;
                let m2 = self.operators[M2].clock_full(
                    sum >> 1,
                    am_attenuation[M2],
                    vibrato_fnum[M2],
                    eg,
                );
                let c2 = self.operators[C2].clock_full(
                    m2 >> 1,
                    am_attenuation[C2],
                    vibrato_fnum[C2],
                    eg,
                );
                self.op1_prev = [m1, self.op1_prev[0]];
                self.op2_prev = c1;
                c2
            }
            // Alg 2: M1 + (C1 -> M2) -> C2 -> out (M2 hears C1 a sample
            // late)
            Algorithm::Algorithm2 => {
                let m1 = self.operators[M1].clock_full(
                    fb_with_pm,
                    am_attenuation[M1],
                    vibrato_fnum[M1],
                    eg,
                );
                let c1 = self.operators[C1].clock_full(0, am_attenuation[C1], vibrato_fnum[C1], eg);
                let m2 = self.operators[M2].clock_full(
                    self.op2_prev >> 1,
                    am_attenuation[M2],
                    vibrato_fnum[M2],
                    eg,
                );
                let sum = (m1 as i32 + m2 as i32).clamp(-32768, 32767) as i16;
                let c2 = self.operators[C2].clock_full(
                    sum >> 1,
                    am_attenuation[C2],
                    vibrato_fnum[C2],
                    eg,
                );
                self.op1_prev = [m1, self.op1_prev[0]];
                self.op2_prev = c1;
                c2
            }
            // Alg 3: (M1 -> C1) + M2 -> C2 -> out (C2 hears C1 a sample
            // late)
            Algorithm::Algorithm3 => {
                let m1 = self.operators[M1].clock_full(
                    fb_with_pm,
                    am_attenuation[M1],
                    vibrato_fnum[M1],
                    eg,
                );
                let c1 = self.operators[C1].clock_full(
                    m1 >> 1,
                    am_attenuation[C1],
                    vibrato_fnum[C1],
                    eg,
                );
                let m2 = self.operators[M2].clock_full(0, am_attenuation[M2], vibrato_fnum[M2], eg);
                let sum = (i32::from(self.op2_prev) + i32::from(m2)) as i16;
                let c2 = self.operators[C2].clock_full(
                    sum >> 1,
                    am_attenuation[C2],
                    vibrato_fnum[C2],
                    eg,
                );
                self.op1_prev = [m1, self.op1_prev[0]];
                self.op2_prev = c1;
                c2
            }
            // Alg 4: (M1 -> C1) + (M2 -> C2) -> out
            Algorithm::Algorithm4 => {
                let m1 = self.operators[M1].clock_full(
                    fb_with_pm,
                    am_attenuation[M1],
                    vibrato_fnum[M1],
                    eg,
                );
                let c1 = self.operators[C1].clock_full(
                    m1 >> 1,
                    am_attenuation[C1],
                    vibrato_fnum[C1],
                    eg,
                );
                let m2 = self.operators[M2].clock_full(0, am_attenuation[M2], vibrato_fnum[M2], eg);
                let c2 = self.operators[C2].clock_full(
                    m2 >> 1,
                    am_attenuation[C2],
                    vibrato_fnum[C2],
                    eg,
                );
                self.op1_prev = [m1, self.op1_prev[0]];
                self.op2_prev = c1;
                Self::carriers_sum(&[c1, c2])
            }
            // Alg 5: M1 -> (C1 + M2 + C2) -> out (M2 hears M1 a sample late)
            Algorithm::Algorithm5 => {
                let m1 = self.operators[M1].clock_full(
                    fb_with_pm,
                    am_attenuation[M1],
                    vibrato_fnum[M1],
                    eg,
                );
                let m1_mod = m1 >> 1; // halved for non-feedback modulation
                let c1 =
                    self.operators[C1].clock_full(m1_mod, am_attenuation[C1], vibrato_fnum[C1], eg);
                let m2 = self.operators[M2].clock_full(
                    self.op1_prev[0] >> 1,
                    am_attenuation[M2],
                    vibrato_fnum[M2],
                    eg,
                );
                let c2 =
                    self.operators[C2].clock_full(m1_mod, am_attenuation[C2], vibrato_fnum[C2], eg);
                self.op1_prev = [m1, self.op1_prev[0]];
                self.op2_prev = c1;
                Self::carriers_sum(&[m2, c1, c2])
            }
            // Alg 6: (M1 -> C1) + M2 + C2 -> out
            Algorithm::Algorithm6 => {
                let m1 = self.operators[M1].clock_full(
                    fb_with_pm,
                    am_attenuation[M1],
                    vibrato_fnum[M1],
                    eg,
                );
                let c1 = self.operators[C1].clock_full(
                    m1 >> 1,
                    am_attenuation[C1],
                    vibrato_fnum[C1],
                    eg,
                );
                let m2 = self.operators[M2].clock_full(0, am_attenuation[M2], vibrato_fnum[M2], eg);
                let c2 = self.operators[C2].clock_full(0, am_attenuation[C2], vibrato_fnum[C2], eg);
                self.op1_prev = [m1, self.op1_prev[0]];
                self.op2_prev = c1;
                Self::carriers_sum(&[m2, c1, c2])
            }
            // Alg 7: M1 + C1 + M2 + C2 -> out (all carriers, no modulation)
            Algorithm::Algorithm7 => {
                let m1 = self.operators[M1].clock_full(
                    fb_with_pm,
                    am_attenuation[M1],
                    vibrato_fnum[M1],
                    eg,
                );
                let c1 = self.operators[C1].clock_full(0, am_attenuation[C1], vibrato_fnum[C1], eg);
                let m2 = self.operators[M2].clock_full(0, am_attenuation[M2], vibrato_fnum[M2], eg);
                let c2 = self.operators[C2].clock_full(0, am_attenuation[C2], vibrato_fnum[C2], eg);
                self.op1_prev = [m1, self.op1_prev[0]];
                self.op2_prev = c1;
                Self::carriers_sum(&[m1, m2, c1, c2])
            }
        };

        // A channel's output is 14 bits; the DAC takes its top 9, the sum of
        // several carriers 9 bits already.
        output.clamp(-8192, 8191)
    }

    /// Slot 1's feedback: the sum of its last two outputs shifted down by
    /// 10 - FB as one arithmetic shift (odd negative sums rounding toward
    /// minus infinity, as the chip shifts them: Nuked-OPN2's reading of the
    /// die); none at FB 0.
    #[inline(always)]
    fn feedback_modulation(&self) -> i16 {
        if self.feedback == 0 {
            return 0;
        }
        let sum = i32::from(self.op1_prev[0]) + i32::from(self.op1_prev[1]);
        (sum >> (10 - i32::from(self.feedback))) as i16
    }

    /// The carriers' sum as the chip adds them: each carrier cut to 9 bits
    /// (its 5 low bits dropped, toward minus infinity), added in the order
    /// the chip computes its slots (1, 3, 2, 4) with the running sum held
    /// to 9 bits, -256 to 255, after each (Nuked-OPN2's reading of the
    /// die), so a carrier can bring back a partial sum that clipped. At 14
    /// bits, the 5 low bits clear.
    #[inline(always)]
    fn carriers_sum(carriers: &[i16]) -> i16 {
        let mut sum = 0i32;
        for &carrier in carriers {
            sum = (sum + (i32::from(carrier) >> 5)).clamp(-256, 255);
        }
        (sum << 5) as i16
    }

    /// Slot 2's output of the sample before, which the slots the chip
    /// computes before slot 2 hear (the one-sample memory): a savestate's
    /// extension.
    pub(super) fn slot2_output(&self) -> i16 {
        self.op2_prev
    }

    /// Make slot 2's output of the sample before `output` (a savestate's
    /// extension, after [`Self::from_savestate`]).
    pub(super) fn set_slot2_output(&mut self, output: i16) {
        self.op2_prev = output;
    }

    /// Calculate AM attenuation for an operator based on LFO AM value and operator AMS
    /// Calculate AM attenuation using hardware-accurate depth shifts
    /// The LFO's tremolo value shifted right by 8, 3, 1 or 0 for AMS 0-3.
    /// LFO_AM range is 0-126 (triangle wave)
    fn calc_am_attenuation(am_value: u8, ams: u8) -> u16 {
        // The chip's AMS depths, as shifts (checked against Genesis Plus GX)
        // AMS 0: shift 8 -> max 0 (effectively off)
        // AMS 1: shift 3 -> max 15 (~1.4 dB)
        // AMS 2: shift 1 -> max 63 (~5.9 dB)
        // AMS 3: shift 0 -> max 126 (~11.8 dB)
        const AMS_DEPTH_SHIFT: [u8; 4] = [8, 3, 1, 0];
        let shift = AMS_DEPTH_SHIFT[ams as usize & 3];
        (am_value as u16) >> shift
    }

    /// Put the channel's operators in the CSM mode, or out of it (channel
    /// 3, as `$27` sets it): their total levels the level a CSM key-on
    /// starts from, not an attenuation of their output.
    pub(super) fn set_csm_mode(&mut self, csm: bool) {
        for op in &mut self.operators {
            op.set_csm_mode(csm);
        }
    }

    /// A CSM key-on: every operator keyed on for the next sample alone.
    pub(super) fn csm_key_on(&mut self) {
        for op in &mut self.operators {
            op.csm_key_on();
        }
    }

    /// Trigger key on for all operators
    pub fn key_on_all(&mut self) {
        for op in &mut self.operators {
            op.key_on();
        }
    }

    /// Trigger key off for all operators
    pub fn key_off_all(&mut self) {
        for op in &mut self.operators {
            op.key_off();
        }
    }

    /// Trigger key on for specific operators (bitmask: bit i for `operators[i]`)
    pub fn key_on(&mut self, operators: u8) {
        for i in 0..4 {
            if (operators & (1 << i)) != 0 {
                self.operators[i].key_on();
            }
        }
    }

    /// Trigger key off for specific operators (bitmask: bit i for `operators[i]`)
    pub fn key_off(&mut self, operators: u8) {
        for i in 0..4 {
            if (operators & (1 << i)) != 0 {
                self.operators[i].key_off();
            }
        }
    }

    /// Reset channel state
    pub fn reset(&mut self) {
        for op in &mut self.operators {
            op.reset();
        }
        self.op1_prev = [0; 2];
        self.op2_prev = 0;
        // Keep stereo flags as-is on reset for compatibility.
        // Games may not re-write $B4 after reset and expect sound to continue.
        self.ch3_special = false;
        self.op_fnum = [0; 4];
        self.op_block = [0; 4];
    }
}

impl Channel {
    pub fn to_savestate(&self) -> crate::savestate::Ym2612ChannelState {
        crate::savestate::Ym2612ChannelState {
            operators: [
                self.operators[0].to_savestate(),
                self.operators[1].to_savestate(),
                self.operators[2].to_savestate(),
                self.operators[3].to_savestate(),
            ],
            algorithm: self.algorithm as u8,
            feedback: self.feedback,
            op1_prev: self.op1_prev,
            stereo: self.stereo.to_register(),
            pms: self.pms,
            fnum: self.fnum,
            block: self.block,
            ch3_special: self.ch3_special,
            op_fnum: self.op_fnum,
            op_block: self.op_block,
        }
    }

    pub fn from_savestate(&mut self, s: &crate::savestate::Ym2612ChannelState) {
        for i in 0..4 {
            self.operators[i].from_savestate(&s.operators[i]);
        }
        self.algorithm = Algorithm::from_u8(s.algorithm);
        self.feedback = s.feedback;
        self.op1_prev = s.op1_prev;
        // The layout holds no slot 2 output: 0, as an older build had none,
        // until the extension says.
        self.op2_prev = 0;
        self.stereo = StereoFlags::from_register(s.stereo);
        self.pms = s.pms;
        self.fnum = s.fnum;
        self.block = s.block;
        self.ch3_special = s.ch3_special;
        self.op_fnum = s.op_fnum;
        self.op_block = s.op_block;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ym2612::tables::compute_operator_output;

    #[test]
    fn test_channel_creation() {
        let channel = Channel::new(7_670_454);

        assert_eq!(channel.algorithm, Algorithm::Algorithm0);
        assert_eq!(channel.feedback, 0);
        assert!(channel.stereo.left);
        assert!(channel.stereo.right);
    }

    #[test]
    fn test_operator_access() {
        let mut channel = Channel::new(7_670_454);

        // Set frequency on OP1
        channel.operator_mut(0).set_frequency(0x2CE, 4, 1);

        // Verify
        assert_eq!(channel.operator(0).freq_number, 0x2CE);
    }

    #[test]
    fn test_algorithm_setting() {
        let mut channel = Channel::new(7_670_454);

        channel.set_algorithm(7);
        assert_eq!(channel.get_algorithm(), Algorithm::Algorithm7);

        channel.set_algorithm(0);
        assert_eq!(channel.get_algorithm(), Algorithm::Algorithm0);
    }

    #[test]
    fn test_feedback_setting() {
        let mut channel = Channel::new(7_670_454);

        channel.set_feedback(7);
        assert_eq!(channel.get_feedback(), 7);

        channel.set_feedback(3);
        assert_eq!(channel.get_feedback(), 3);

        // Should wrap to 3 bits
        channel.set_feedback(15);
        assert_eq!(channel.get_feedback(), 7);
    }

    #[test]
    fn test_stereo_flags() {
        let both = StereoFlags::both();
        assert!(both.left && both.right);

        let left = StereoFlags::left_only();
        assert!(left.left && !left.right);

        let right = StereoFlags::right_only();
        assert!(!right.left && right.right);

        let muted = StereoFlags::muted();
        assert!(!muted.left && !muted.right);
    }

    #[test]
    fn test_stereo_register_conversion() {
        // Both enabled: 0xC0 (bit7=L, bit6=R)
        let both = StereoFlags::from_register(0xC0);
        assert!(both.left && both.right);
        assert_eq!(both.to_register(), 0xC0);

        // Left only: 0x80 (bit7=L set, bit6=R clear)
        let left = StereoFlags::from_register(0x80);
        assert!(left.left && !left.right);
        assert_eq!(left.to_register(), 0x80);

        // Right only: 0x40 (bit7=L clear, bit6=R set)
        let right = StereoFlags::from_register(0x40);
        assert!(!right.left && right.right);
        assert_eq!(right.to_register(), 0x40);

        // Muted: 0x00
        let muted = StereoFlags::from_register(0x00);
        assert!(!muted.left && !muted.right);
        assert_eq!(muted.to_register(), 0x00);
    }

    /// The pan leaves the channel's output alone: the chip's DAC reads it
    /// to give each side its level.
    #[test]
    fn the_pan_leaves_the_channel_s_output_alone() {
        let tone = |stereo: StereoFlags| {
            let mut channel = Channel::new(7_670_454);
            for i in 0..4 {
                channel.operator_mut(i).set_frequency(0x2CE, 4, 1);
                channel.operator_mut(i).total_level = 0;
                channel.operator_mut(i).envelope_mut().attack_rate = 31;
                channel.operator_mut(i).key_on();
            }
            channel.set_stereo(stereo);
            channel
        };
        let mut centred = tone(StereoFlags::both());
        let mut panned = [
            tone(StereoFlags::left_only()),
            tone(StereoFlags::right_only()),
            tone(StereoFlags::muted()),
        ];
        let mut heard = false;
        for _ in 0..1000 {
            let output = centred.clock();
            heard |= output != 0;
            for channel in &mut panned {
                assert_eq!(channel.clock(), output);
            }
        }
        assert!(heard, "the tone plays");
    }

    #[test]
    fn test_key_on_off() {
        let mut channel = Channel::new(7_670_454);

        // Setup operators
        for i in 0..4 {
            channel.operator_mut(i).set_frequency(0x2CE, 4, 1);
            channel.operator_mut(i).total_level = 0;
            channel.operator_mut(i).envelope_mut().attack_rate = 31;
        }

        // Key on all
        channel.key_on_all();
        for i in 0..4 {
            assert!(channel.operator(i).envelope().is_key_on());
        }

        // Key off all
        channel.key_off_all();
        for i in 0..4 {
            assert!(!channel.operator(i).envelope().is_key_on());
        }
    }

    #[test]
    fn test_selective_key_on_off() {
        let mut channel = Channel::new(7_670_454);

        // Setup operators
        for i in 0..4 {
            channel.operator_mut(i).set_frequency(0x2CE, 4, 1);
            channel.operator_mut(i).total_level = 0;
            channel.operator_mut(i).envelope_mut().attack_rate = 31;
        }

        // Key on operators 0 and 2 (bitmask: 0b0101 = 0x05)
        channel.key_on(0x05);
        assert!(channel.operator(0).envelope().is_key_on());
        assert!(!channel.operator(1).envelope().is_key_on());
        assert!(channel.operator(2).envelope().is_key_on());
        assert!(!channel.operator(3).envelope().is_key_on());

        // Key off OP1 (bitmask: 0x01)
        channel.key_off(0x01);
        assert!(!channel.operator(0).envelope().is_key_on());
        assert!(channel.operator(2).envelope().is_key_on());
    }

    #[test]
    fn test_algorithm7_additive() {
        let mut channel = Channel::new(7_670_454);
        channel.set_algorithm(7); // All parallel

        // Setup all operators with different frequencies
        for i in 0..4 {
            channel
                .operator_mut(i)
                .set_frequency(0x100 * (i as u16 + 1), 4, 1);
            channel.operator_mut(i).total_level = 0;
            channel.operator_mut(i).envelope_mut().attack_rate = 31;
            channel.operator_mut(i).envelope_mut().decay_rate = 0;
            channel.operator_mut(i).envelope_mut().sustain_level = 0;
        }

        // Key on all
        channel.key_on_all();

        // Clock to build up volume
        for _ in 0..5000 {
            channel.clock();
        }

        // Should have output (additive synthesis)
        let output = channel.clock();
        println!("Algorithm 7 output: {}", output);

        // With 4 operators, should have significant output
        assert!(
            output.abs() > 100,
            "Should have output from additive synthesis"
        );
    }

    /// The chip computes a channel's slots in the order 1, 3, 2, 4, so an
    /// operator computed before its source hears the source's output of
    /// the sample before (Nuked-OPN2's reading of the die): slot 3 hears
    /// slot 2 a sample late in algorithms 0, 1 and 2, and slot 1 in
    /// algorithms 1 and 5; slot 4 hears slot 2 a sample late in algorithm
    /// 3. The listening operator stands at phase 0 here, so its output is
    /// its modulation's alone.
    #[test]
    fn an_operator_computed_before_its_source_hears_it_a_sample_late() {
        // A source: an operator, and whether it is heard a sample late.
        type Source = (usize, bool);
        // The algorithm, the operator listening, and its sources.
        let cases: [(u8, usize, &[Source]); 5] = [
            (0, 1, &[(2, true)]),
            (1, 1, &[(0, true), (2, true)]),
            (2, 1, &[(2, true)]),
            (3, 3, &[(2, true), (1, false)]),
            (5, 1, &[(0, true)]),
        ];
        for (algorithm, listener, sources) in cases {
            let mut channel = Channel::new(7_670_454);
            channel.set_algorithm(algorithm);
            for i in 0..4 {
                let number = if i == listener {
                    0
                } else {
                    0x2CE + 0x40 * i as u16
                };
                let op = channel.operator_mut(i);
                op.set_frequency(number, 4, 1 + i as u8);
                op.total_level = 0;
                op.envelope_mut().attack_rate = 31;
                op.key_on();
            }
            let mut outputs: Vec<[i16; 4]> = Vec::new();
            for _ in 0..64 {
                channel.clock();
                outputs.push(std::array::from_fn(|i| channel.operator(i).get_output()));
            }
            for n in 2..outputs.len() {
                let modulation: i32 = sources
                    .iter()
                    .map(|&(source, late)| i32::from(outputs[n - usize::from(late)][source]))
                    .sum();
                let heard = compute_operator_output(0, (modulation >> 1) as i16, 0, 0);
                assert_eq!(
                    outputs[n][listener], heard,
                    "algorithm {algorithm}, sample {n}"
                );
            }
        }
    }

    /// Slot 1's feedback is the sum of its last two outputs shifted down by
    /// 10 - FB as one arithmetic shift (Nuked-OPN2's reading of the die):
    /// an odd negative sum rounds toward minus infinity, where halving it
    /// first rounded it toward 0.
    #[test]
    fn the_feedback_shifts_the_sum_of_the_last_two_outputs() {
        let mut channel = Channel::new(7_670_454);
        for (feedback, outputs, modulation) in [
            (7, [-1, 0], -1),
            (7, [-3, -4], -1),
            (6, [5, -6], -1),
            (6, [100, 37], 8),
            (1, [8191, 8191], 31),
            (1, [-8192, -8191], -32),
        ] {
            channel.set_feedback(feedback);
            channel.op1_prev = outputs;
            assert_eq!(
                channel.feedback_modulation(),
                modulation,
                "{outputs:?} at FB {feedback}"
            );
        }
        channel.set_feedback(0);
        assert_eq!(channel.feedback_modulation(), 0, "none at FB 0");
    }

    /// The carriers reach the channel as 9 bits each, added in the order
    /// the chip computes its slots with the running sum held to 9 bits
    /// after each (Nuked-OPN2's reading of the die): a carrier can bring
    /// back a sum that clipped.
    #[test]
    fn the_carriers_add_as_9_bits_held_after_each() {
        // Each cut to 9 bits, toward minus infinity.
        assert_eq!(Channel::carriers_sum(&[31, -1]), -32);
        // 255 and 255 hold at 255, and -256 brings the sum to -1, where
        // clipping once at the end would give 254.
        assert_eq!(Channel::carriers_sum(&[8191, 8191, -8192, 0]), -32);
        // A sum that stays in range is the plain sum of the 9-bit values.
        assert_eq!(
            Channel::carriers_sum(&[1000, 2000, -500]),
            ((1000 >> 5) + (2000 >> 5) + (-500 >> 5)) << 5
        );
    }

    #[test]
    fn test_channel_reset() {
        let mut channel = Channel::new(7_670_454);

        // Setup and key on
        channel.operator_mut(0).set_frequency(0x2CE, 4, 1);
        channel.operator_mut(0).key_on();

        // Clock
        for _ in 0..100 {
            channel.clock();
        }

        // Reset
        channel.reset();

        // Operators should be reset
        assert_eq!(channel.operator(0).get_output(), 0);
        assert_eq!(channel.op1_prev, [0, 0]);
    }
}
