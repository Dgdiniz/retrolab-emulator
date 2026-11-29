//! The chip's unit tests.

use retro_core::audio::{AudioChip, AudioDebugger, ChannelType};
use retro_core::cpu::Clockable;

use super::*;
use retro_core::audio::{SoundEvent, SoundLogContents};

/// A log of the writes alone, of the keys alone.
const WRITES: SoundLogContents = SoundLogContents {
    writes: true,
    keys: false,
    mailbox: false,
};
const KEYS: SoundLogContents = SoundLogContents {
    writes: false,
    keys: true,
    mailbox: false,
};

#[test]
fn test_ym2612_creation() {
    let ym = Ym2612::new(7_670_454, 44100);

    assert_eq!(ym.clock_freq, 7_670_454);
    assert_eq!(ym.sample_rate, 44100);
    assert!(!ym.lfo().is_enabled());
    assert!(!ym.is_dac_enabled());
}

#[test]
fn test_channel_access() {
    let ym = Ym2612::new(7_670_454, 44100);

    // Should have 6 channels
    for i in 0..6 {
        assert!(ym.channel(i).is_some());
    }

    assert!(ym.channel(6).is_none());
}

#[test]
fn test_lfo_register_write() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Write to LFO register (0x22)
    ym.write_register(0, 0x22, 0x0F); // Enable LFO, freq 7

    assert!(ym.lfo().is_enabled());
    assert_eq!(ym.lfo().get_frequency(), 7);

    // Disable LFO
    ym.write_register(0, 0x22, 0x03);
    assert!(!ym.lfo().is_enabled());
    assert_eq!(ym.lfo().get_frequency(), 3);
}

// A savestate holds each operator's increment scaled for 44.1 kHz, as
// builds that made the chip's samples at the host's rate hold it: every
// increment the chip can work out comes back exactly on both consoles'
// clocks, and the scale is the one those builds applied.
#[test]
fn a_saved_increment_reads_back_as_the_chip_s_own() {
    for clock in [53_693_175 / 7, 53_203_424 / 7] {
        let scale = state::increment_scale(clock);
        assert_eq!(scale, (u64::from(clock) << 16) / (144 * 44_100));
        for increment in 0..(1u32 << 22) {
            let saved = state::saved_increment(increment, scale);
            assert_eq!(
                state::own_increment(saved, scale),
                increment,
                "{increment} on {clock} Hz"
            );
        }
    }
}

#[test]
fn the_lfo_cycles_in_steps_of_the_chip_s_own_samples() {
    // A cycle is 128 steps, at rate 0 of 108 of the chip's own samples
    // each, and the chip makes one sample each 144 input clocks: counted
    // from a step, as the divider runs from the chip's reset.
    let mut ym = Ym2612::new(7_670_454, 44_100);
    ym.write_register(0, 0x22, 0x08); // LFO on, rate 0

    let mut samples = 0u32;
    let mut steps = 0u32;
    let mut phase = ym.lfo().get_phase();
    while steps < 129 {
        // A sample's clocks a call, so the phase is read after each.
        ym.clock(CLOCKS_PER_SAMPLE);
        ym.catch_up();
        if steps > 0 {
            samples += 1;
        }
        if ym.lfo().get_phase() != phase {
            phase = ym.lfo().get_phase();
            steps += 1;
        }
    }

    assert_eq!(samples, 128 * 108, "the chip's samples a cycle takes");
}

// The mode registers ($21-$2C) are part 0's alone: a part-1 write to them
// sets nothing (Nuked-OPN2's reading of the die).
#[test]
fn the_mode_registers_take_no_part_1_write() {
    let mut ym = Ym2612::new(7_670_454, 44_100);
    for (register, value) in [
        (0x22, 0x0F),
        (0x24, 0xFF),
        (0x26, 0xC6),
        (0x27, 0x4F),
        (0x28, 0xF6),
        (0x2B, 0x80),
        (0x2A, 0x40),
        (0x2C, 0x08),
    ] {
        ym.write_register(1, register, value);
    }
    let fresh = Ym2612::new(7_670_454, 44_100);
    assert_eq!(ym.register_image(), fresh.register_image());
    assert_eq!(ym.internals(), fresh.internals());
    // In part 0 they do.
    ym.write_register(0, 0x28, 0xF6);
    assert!(ym.channel(5).unwrap().operator(3).is_key_on());
}

// An operator or channel address whose low bits are 3 names no slot or
// channel: the chip takes no write there, in either part.
#[test]
fn an_address_with_low_bits_3_names_nothing() {
    let mut ym = Ym2612::new(7_670_454, 44_100);
    for part in 0..2 {
        for register in (0x33..=0xB7).step_by(4) {
            ym.write_register(part, register, 0x5A);
        }
    }
    let fresh = Ym2612::new(7_670_454, 44_100);
    assert_eq!(ym.register_image(), fresh.register_image());
}

// With the LFO off its count rests at its first step, whose tremolo is the
// deepest: an operator with AM on is attenuated by 126, shifted by its
// channel's AMS, whether the LFO runs or not.
#[test]
fn an_operator_with_am_on_takes_the_deepest_tremolo_while_the_lfo_is_off() {
    let note = |am: u8| {
        let mut ym = Ym2612::new(7_670_454, 44_100);
        write(&mut ym, 0, 0xB0, 0x07); // channel 1, algorithm 7
        write(&mut ym, 0, 0xB4, 0xF0); // both sides, AMS 3
        write(&mut ym, 0, 0x4C, 0x00); // slot 4: total level 0
        write(&mut ym, 0, 0x5C, 0x1F); // attack rate 31
        write(&mut ym, 0, 0x6C, am); // AM, decay rate 0
        for slot in [0x40, 0x44, 0x48] {
            write(&mut ym, 0, slot, 0x7F); // the others silent
        }
        write(&mut ym, 0, 0xA4, 0x22);
        write(&mut ym, 0, 0xA0, 0x69);
        write(&mut ym, 0, 0x28, 0x80); // slot 4 on
        ym.clock(4 * CLOCKS_PER_SAMPLE);
        ym.catch_up();
        ym.channel(0).unwrap().operator(3).get_output()
    };
    let (plain, tremolo) = (note(0x00), note(0x80));
    assert_ne!(plain, 0, "the note sounds");
    // 126 units of attenuation, about 11.8 dB, at this sample's phase.
    let level = |output: i16| f64::from(output).abs();
    let db = 20.0 * (level(tremolo) / level(plain)).log10();
    assert!((-12.5..-11.0).contains(&db), "{db} dB");
}

// Channel 6 runs whether the DAC plays in its place or not: a note keyed
// under the DAC has moved on when the DAC stops, as on a chip that never
// played the DAC.
#[test]
fn channel_6_runs_on_while_the_dac_plays_in_its_place() {
    let note = |dac: bool| {
        let mut ym = Ym2612::new(7_670_454, 44_100);
        write(&mut ym, 1, 0xB2, 0x07); // channel 6, algorithm 7
        write(&mut ym, 1, 0x4E, 0x00); // slot 4: total level 0
        write(&mut ym, 1, 0x5E, 0x14); // attack rate 20
        write(&mut ym, 1, 0xA6, 0x22);
        write(&mut ym, 1, 0xA2, 0x69);
        if dac {
            write(&mut ym, 0, 0x2B, 0x80);
        }
        write(&mut ym, 0, 0x28, 0x86); // slot 4 of channel 6 on
        ym.clock(300 * CLOCKS_PER_SAMPLE);
        write(&mut ym, 0, 0x2B, 0x00);
        ym.clock(10 * CLOCKS_PER_SAMPLE);
        ym.catch_up();
        let op = ym.channel(5).unwrap().operator(3);
        (op.envelope().get_level(), op.get_output())
    };
    let under_the_dac = note(true);
    assert!(under_the_dac.0 < 1023, "the attack went on");
    assert_eq!(under_the_dac, note(false));
}

// The DAC's value has nine bits: `$2A` gives the top eight, `$2C` bit 3 the
// ninth, its lowest (Nuked-OPN2's reading of the die).
#[test]
fn the_dac_takes_its_ninth_bit_from_2c() {
    let mut ym = Ym2612::new(7_670_454, 44_100);
    ym.set_dac_model(FmDacModel::Integrated);
    write(&mut ym, 0, 0x2B, 0x80);
    write(&mut ym, 0, 0x2A, 0x80); // the middle: 0
    ym.clock(CLOCKS_PER_SAMPLE);
    ym.catch_up();
    assert_eq!(ym.channel_outputs[5], (0.0, 0.0));
    write(&mut ym, 0, 0x2C, 0x08);
    ym.clock(CLOCKS_PER_SAMPLE);
    ym.catch_up();
    let step = 32.0 / 8192.0; // one step of nine bits
    assert_eq!(ym.channel_outputs[5], (step, step));
    assert!(ym.register_image().contains(&(0x2C, 0x08)));
    write(&mut ym, 0, 0x2C, 0x00);
    ym.clock(CLOCKS_PER_SAMPLE);
    ym.catch_up();
    assert_eq!(ym.channel_outputs[5], (0.0, 0.0));
}

// The timers count every tick of the input clocks they are given, however
// many a call brings: a long call keeps them all, as calls of a sample each
// do, and in the CSM mode each overflow keys channel 3 on.
#[test]
fn a_long_clock_call_keeps_every_timer_tick() {
    let timed = || {
        let mut ym = Ym2612::new(7_670_454, 44_100);
        write(&mut ym, 0, 0x24, 0xFF); // timer A: 1024 - 1022 = 2 ticks
        write(&mut ym, 0, 0x25, 0x02);
        write(&mut ym, 0, 0x26, 0xF0); // timer B: 16 counts of 16 ticks
        write(&mut ym, 0, 0x27, 0x8F); // CSM, both run and flag
        ym
    };
    let (mut long, mut short) = (timed(), timed());
    long.clock(1000 * CLOCKS_PER_SAMPLE + 77);
    for _ in 0..1000 {
        short.clock(CLOCKS_PER_SAMPLE);
    }
    short.clock(77);
    let timers = |ym: &Ym2612| format!("{:?}", ym.timers().to_savestate());
    assert_eq!(timers(&long), timers(&short));
    assert_eq!(long.timer_accumulator, 77);
    // The start's key-on and one each two ticks.
    assert_eq!(long.csm_key_ons.len(), 501);
    assert_eq!(long.csm_key_ons, short.csm_key_ons);
}

#[test]
fn test_dac_registers() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Enable DAC
    ym.write_register(0, 0x2B, 0x80);
    assert!(ym.is_dac_enabled());

    // Write DAC data
    ym.write_register(0, 0x2A, 0xFF);
    assert_eq!(ym.get_dac_value(), 127); // 255 - 128 = 127

    ym.write_register(0, 0x2A, 0x00);
    assert_eq!(ym.get_dac_value(), -128); // 0 - 128 = -128

    // The debugger's reader gives the same sample
    ym.write_register(0, 0x2A, 0x90);
    assert_eq!(
        ym.dac_status(),
        DacStatus {
            enabled: true,
            value: 16
        }
    );
}

#[test]
fn test_dac_enable_disable() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Initially disabled
    assert!(!ym.is_dac_enabled());

    // Enable DAC (bit 7 = 1)
    ym.write_register(0, 0x2B, 0x80);
    assert!(ym.is_dac_enabled());

    // Disable DAC (bit 7 = 0)
    ym.write_register(0, 0x2B, 0x00);
    assert!(!ym.is_dac_enabled());

    // Other bits should not affect enable
    ym.write_register(0, 0x2B, 0xFF);
    assert!(ym.is_dac_enabled());

    ym.write_register(0, 0x2B, 0x7F);
    assert!(!ym.is_dac_enabled());
}

#[test]
fn test_dac_value_range() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Test full range of DAC values (0-255 -> -128 to +127)
    ym.write_register(0, 0x2A, 0x00);
    assert_eq!(ym.get_dac_value(), -128);

    ym.write_register(0, 0x2A, 0x80);
    assert_eq!(ym.get_dac_value(), 0);

    ym.write_register(0, 0x2A, 0xFF);
    assert_eq!(ym.get_dac_value(), 127);

    // Test specific values
    ym.write_register(0, 0x2A, 0x40);
    assert_eq!(ym.get_dac_value(), -64);

    ym.write_register(0, 0x2A, 0xC0);
    assert_eq!(ym.get_dac_value(), 64);
}

#[test]
fn test_dac_direct_method() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Test direct set_dac_value method
    ym.set_dac_value(100);
    assert_eq!(ym.get_dac_value(), 100);

    ym.set_dac_value(-50);
    assert_eq!(ym.get_dac_value(), -50);

    ym.set_dac_value(0);
    assert_eq!(ym.get_dac_value(), 0);
}

#[test]
fn test_dac_channel_type() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Initially channel 6 (index 5) is FM
    let info = ym.get_info();
    assert_eq!(info.channel_types[5], ChannelType::FM);

    // Enable DAC
    ym.write_register(0, 0x2B, 0x80);

    let info = ym.get_info();
    assert_eq!(info.channel_types[5], ChannelType::PCM);

    // Other channels remain FM
    for i in 0..5 {
        assert_eq!(info.channel_types[i], ChannelType::FM);
    }

    // Disable DAC
    ym.write_register(0, 0x2B, 0x00);

    let info = ym.get_info();
    assert_eq!(info.channel_types[5], ChannelType::FM);
}

#[test]
fn test_key_on_off() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Key on channel 0, all operators (0xF0): every operator reads keyed as
    // the registers key it; slots 2 to 4 hand their envelopes the key at
    // once, slot 1 (operator 0) after the chip's next sample.
    ym.write_register(0, 0x28, 0xF0);

    let channel = ym.channel(0).unwrap();
    for i in 0..4 {
        assert!(channel.operator(i).is_key_on());
        assert_eq!(channel.operator(i).envelope().is_key_on(), i != 0);
    }
    ym.clock(144);
    ym.catch_up();
    assert!(ym.channel(0).unwrap().operator(0).envelope().is_key_on());

    // Key off channel 0, slot 1 again a sample later
    ym.write_register(0, 0x28, 0x00);

    let channel = ym.channel(0).unwrap();
    for i in 0..4 {
        assert!(!channel.operator(i).is_key_on());
        assert_eq!(channel.operator(i).envelope().is_key_on(), i == 0);
    }
    ym.clock(144);
    ym.catch_up();
    assert!(!ym.channel(0).unwrap().operator(0).envelope().is_key_on());
}

/// Slot 1 takes a `$28` key a sample after the other three: the sample
/// after the write starts slots 2 to 4's attack (an instant one, the
/// default AR 31), the one after it slot 1's, as theirs ends; and slot 1
/// stays a sample behind (the default SL 0 ends the decay at once).
#[test]
fn slot_1_takes_a_key_a_sample_after_the_other_slots() {
    let mut ym = Ym2612::new(7_670_454, 44100);
    ym.write_register(0, 0x28, 0xF0);
    let states = |ym: &Ym2612| -> Vec<EnvelopeState> {
        (0..4)
            .map(|i| ym.channel(0).unwrap().operator(i).envelope().get_state())
            .collect()
    };
    use EnvelopeState::{Attack, Decay, Off, Sustain};
    ym.clock(144);
    ym.catch_up();
    assert_eq!(states(&ym), [Off, Attack, Attack, Attack]);
    ym.clock(144);
    ym.catch_up();
    assert_eq!(states(&ym), [Attack, Decay, Decay, Decay]);
    ym.clock(144);
    ym.catch_up();
    assert_eq!(states(&ym), [Decay, Sustain, Sustain, Sustain]);
}

/// A reset between a `$28` write and the next sample drops slot 1's key:
/// the reset ends the notes, and nothing keys slot 1 after it.
#[test]
fn a_reset_drops_slot_1_s_late_key() {
    let mut ym = Ym2612::new(7_670_454, 44100);
    ym.write_register(0, 0x28, 0xF0);
    ym.ic_reset();
    for _ in 0..4 {
        ym.clock(144);
        ym.catch_up();
    }
    for i in 0..4 {
        let operator = ym.channel(0).unwrap().operator(i);
        assert!(!operator.is_key_on(), "operator {i}");
        assert_eq!(operator.envelope().get_state(), EnvelopeState::Off);
    }
}

#[test]
fn test_frequency_registers() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Write F-Number high + Block (0xA4 = channel 0): to the latch
    ym.write_register(0, 0xA4, 0x22); // Block 4, F-Num high 2
    assert_eq!(ym.channel(0).unwrap().operator(0).freq_number, 0);

    // Write F-Number low (0xA0 = channel 0), which takes the latch
    ym.write_register(0, 0xA0, 0xCE);

    let channel = ym.channel(0).unwrap();
    assert_eq!(channel.operator(0).freq_number, 0x2CE);
    assert_eq!(channel.operator(0).block, 4);
}

// `$A4-$A6` write one latch for every channel, in both parts, which the
// next `$A0-$A2` write takes with its low byte, on whichever channel; a
// lone `$A4` changes no frequency. Channel 3's `$AC-$AE` have a latch of
// their own, which `$A8-$AA` take (Nuked-OPN2's reading of the die; ymfm
// keeps the same latches).
#[test]
fn one_frequency_latch_serves_every_channel_and_channel_3_has_its_own() {
    let mut ym = Ym2612::new(7_670_454, 44100);
    let frequency = |ym: &Ym2612, channel: usize, operator: usize| {
        let op = ym.channel(channel).unwrap().operator(operator);
        (op.freq_number, op.block)
    };
    ym.write_register(0, 0xA4, 0x22); // block 4, top bits 2
    ym.write_register(1, 0xA1, 0xCE); // channel 5 takes it
    assert_eq!(frequency(&ym, 4, 0), (0x2CE, 4));
    assert_eq!(frequency(&ym, 0, 0), (0, 0), "channel 1 untouched");
    ym.write_register(0, 0xA0, 0x11); // the latch still holds it
    assert_eq!(frequency(&ym, 0, 0), (0x211, 4));
    // Channel 3 in its own mode: slot 1 from its own latch, slot 4 from
    // the other.
    ym.write_register(0, 0x27, 0x40);
    ym.write_register(0, 0xAD, 0x1B); // slot 1: block 3, top bits 3
    ym.write_register(0, 0xA2, 0x01);
    ym.write_register(0, 0xA9, 0x44);
    assert_eq!(frequency(&ym, 2, 0), (0x344, 3), "slot 1");
    assert_eq!(frequency(&ym, 2, 3), (0x201, 4), "slot 4");
}

// The layout holds no latch: a state an older build saved loads with it
// unknown, and until the next `$A4` a low byte keeps the channel's own
// block and top bits, as that build did; the extension's internal state
// brings the latch back.
#[test]
fn an_unknown_latch_keeps_the_channel_s_own_block_until_the_next_a4() {
    let mut ym = Ym2612::new(7_670_454, 44100);
    ym.write_register(0, 0xA4, 0x2A); // block 5, top bits 2
    ym.write_register(0, 0xA0, 0x10);
    ym.write_register(0, 0xA5, 0x0B); // block 1, top bits 3: channel 2's
    let state = ym.to_savestate();
    let internals = ym.internals();
    let mut older = Ym2612::new(7_670_454, 44100);
    older.from_savestate(&state, 7_670_454);
    let mut loaded = Ym2612::new(7_670_454, 44100);
    loaded.from_savestate(&state, 7_670_454);
    loaded.restore_internals(&internals);
    for chip in [&mut ym, &mut older, &mut loaded] {
        chip.write_register(0, 0xA0, 0x20);
    }
    let frequency = |ym: &Ym2612| {
        let op = ym.channel(0).unwrap().operator(0);
        (op.freq_number, op.block)
    };
    assert_eq!(frequency(&ym), (0x320, 1));
    assert_eq!(frequency(&loaded), (0x320, 1));
    assert_eq!(frequency(&older), (0x220, 5), "the channel's own");
    older.write_register(1, 0xA6, 0x0B);
    older.write_register(0, 0xA0, 0x20);
    assert_eq!(frequency(&older), (0x320, 1), "known again");
}

// The key code is worked out before the phase increment: the detune a
// frequency write's increment adds is the one of the key code it sets
// (the chip works the increment out every sample from the registers).
#[test]
fn a_frequency_write_detunes_by_the_key_code_it_sets() {
    let written = |times: usize| {
        let mut ym = Ym2612::new(7_670_454, 44100);
        ym.write_register(0, 0x30, 0x71); // operator 1: detune 7, multiple 1
        for _ in 0..times {
            ym.write_register(0, 0xA4, 0x3C); // block 7, top bits 4
            ym.write_register(0, 0xA0, 0xFF);
        }
        ym.channel(0).unwrap().operator(0).phase_increment()
    };
    // Written twice, the second write's increment reads the key code the
    // first set: the same as one write's.
    assert_eq!(written(1), written(2));
}

#[test]
fn test_algorithm_feedback_registers() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Write algorithm and feedback (0xB0 = channel 0)
    ym.write_register(0, 0xB0, 0x3F); // FB=7, ALG=7

    let channel = ym.channel(0).unwrap();
    assert_eq!(channel.get_algorithm(), Algorithm::Algorithm7);
    assert_eq!(channel.get_feedback(), 7);
}

#[test]
fn test_stereo_register() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Write stereo (0xB4 = channel 0)
    ym.write_register(0, 0xB4, 0xC0); // Both L+R

    let channel = ym.channel(0).unwrap();
    let stereo = channel.get_stereo();
    assert!(stereo.left && stereo.right);

    // Left only (bit 7 = L)
    ym.write_register(0, 0xB4, 0x80);
    let channel = ym.channel(0).unwrap(); // Get fresh borrow
    let stereo = channel.get_stereo();
    assert!(stereo.left && !stereo.right);
}

#[test]
fn test_operator_registers() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Detune/Multiple (0x30 = OP1, channel 0)
    ym.write_register(0, 0x30, 0x34); // DT=3, MUL=4

    let op = ym.channel(0).unwrap().operator(0);
    assert_eq!(op.detune, 3);
    assert_eq!(op.multiple, 4);

    // Total Level (0x40 = OP1, channel 0)
    ym.write_register(0, 0x40, 0x20);
    assert_eq!(ym.channel(0).unwrap().operator(0).total_level, 0x20);

    // Attack Rate (0x50 = OP1, channel 0)
    ym.write_register(0, 0x50, 0x1F); // AR=31
    assert_eq!(
        ym.channel(0).unwrap().operator(0).envelope().attack_rate,
        31
    );

    // Sustain Level / Release Rate (0x80 = OP1, channel 0)
    ym.write_register(0, 0x80, 0x8F); // SL=8, RR=15
    assert_eq!(
        ym.channel(0).unwrap().operator(0).envelope().sustain_level,
        8
    );
    assert_eq!(
        ym.channel(0).unwrap().operator(0).envelope().release_rate,
        15
    );
}

#[test]
fn test_reset() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Setup some state
    ym.write_register(0, 0x22, 0x0F);
    ym.write_register(0, 0x2B, 0x80);
    ym.write_register(0, 0x28, 0xF0);

    // Reset
    ym.reset();

    assert!(!ym.lfo().is_enabled());
    assert!(!ym.is_dac_enabled());
    assert!(!ym.channel(0).unwrap().operator(0).envelope().is_key_on());
}

#[test]
fn test_timer_a_register() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Write Timer A period (10-bit)
    // 0x24 holds bits 9-2 of the period, 0x25 bits 1-0
    // To set TA = 0x0355 (853): high = 0x0355 >> 2 = 0xD5, low = 0x0355 & 3 = 1
    ym.write_register(0, 0x24, 0xD5);
    ym.write_register(0, 0x25, 0x01);

    assert_eq!(ym.timers().get_timer_a_period(), 0x0355); // 853
}

#[test]
fn test_timer_b_register() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Write Timer B period (8-bit)
    ym.write_register(0, 0x26, 0xAB);

    assert_eq!(ym.timers().get_timer_b_period(), 0xAB); // 171
}

#[test]
fn test_timer_control() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Enable both timers to run
    // Bit 0: Timer A run, Bit 1: Timer B run
    ym.write_register(0, 0x27, 0x03); // Run A and B

    assert!(ym.timers().is_timer_a_running());
    assert!(ym.timers().is_timer_b_running());

    // Disable timers
    ym.write_register(0, 0x27, 0x00);

    assert!(!ym.timers().is_timer_a_running());
    assert!(!ym.timers().is_timer_b_running());
}

#[test]
fn test_csm_mode() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Set CSM mode (bit 7)
    ym.write_register(0, 0x27, 0x80);

    assert!(ym.timers().is_csm_mode());

    // Clear CSM mode
    ym.write_register(0, 0x27, 0x00);

    assert!(!ym.timers().is_csm_mode());
}

// The discrete chip's DAC sits 4 of its 9-bit steps above zero for a
// silent channel on every side, panned to or not; the integrated chip's is
// 0. Six silent channels, one panned left alone: each side holds 6
// channels' steps.
#[test]
fn the_discrete_chip_s_silence_sits_4_steps_up_on_every_side() {
    let step = 32.0 / 8192.0 / 6.0;
    for (model, steps) in [(FmDacModel::Discrete, 4.0), (FmDacModel::Integrated, 0.0)] {
        let mut ym = Ym2612::new(7_670_454, 44100);
        ym.set_dac_model(model);
        ym.write_port(0, 0xB4);
        ym.write_port(1, 0x80); // channel 1: left only
        let mut out = vec![0.0f32; 2 * 64];
        ym.clock(clocks_for_samples(64));
        let made = ym.generate_samples(&mut out, 44100);
        assert!(made > 0);
        for pair in out[2..made].chunks(2) {
            assert_eq!(pair[0], (6.0 * steps * step) as f32, "{model:?}: left");
            assert_eq!(pair[1], (6.0 * steps * step) as f32, "{model:?}: right");
        }
    }
}

// A channel panned to one side leaves the level of its sign on the other
// through the discrete chip's DAC, 4 steps down while its output is below
// zero and 4 up while it is not, and nothing through the integrated
// chip's; each sample's stems still add up to the chip's output. A tone on
// channel 1, panned left alone; the five other channels silent.
#[test]
fn a_channel_panned_to_one_side_leaves_its_sign_on_the_other() {
    let sign_level = 4.0 * 32.0 / 8192.0;
    for model in [FmDacModel::Discrete, FmDacModel::Integrated] {
        let mut ym = Ym2612::new(7_670_454, 44100);
        ym.set_dac_model(model);
        ym.set_stem_tap(true);
        for (register, value) in [
            (0x40, 0x00),
            (0x50, 0x1F),
            (0xB0, 0x07),
            (0xB4, 0x80), // left alone
            (0xA4, 0x22),
            (0xA0, 0x69),
            (0x28, 0xF0),
        ] {
            ym.write_port(0, register);
            ym.write_port(1, value);
        }
        ym.clock(144 * 2000);
        let (mut record, mut stems) = (Vec::new(), Vec::new());
        ym.take_output(u64::MAX, &mut record, &mut stems);
        assert_eq!(stems.len(), record.len() * YM_STEM_VALUES);
        let (mut below, mut above) = (0, 0);
        for (entry, row) in record.iter().zip(stems.chunks(YM_STEM_VALUES)).skip(1) {
            let (own_side, other_side) = (row[0], row[1]);
            match model {
                FmDacModel::Discrete if own_side < 0.0 => {
                    assert_eq!(other_side, -sign_level);
                    below += 1;
                }
                FmDacModel::Discrete => {
                    assert_eq!(other_side, sign_level);
                    above += 1;
                }
                FmDacModel::Integrated => {
                    assert_eq!(other_side, 0.0);
                    below += usize::from(own_side < 0.0);
                    above += usize::from(own_side > 0.0);
                }
            }
            let side = |first: usize| row.iter().skip(first).step_by(2).sum::<f32>() / 6.0;
            assert_eq!([side(0), side(1)], entry.1, "{model:?}: the stems' sum");
        }
        assert!(below > 0 && above > 0, "{model:?}: the tone swings");
    }
}

// A channel the debugger mutes runs as an unmuted one: its operators'
// phases and envelopes move alike, so the chip holds the same state, and
// only the mix leaves the channel out.
#[test]
fn a_muted_channel_runs_as_an_unmuted_one() {
    let note = |ym: &mut Ym2612| {
        for (register, value) in [
            (0x40, 0x00),
            (0x50, 0x1F),
            (0xB0, 0x07),
            (0xB4, 0xC0),
            (0xA4, 0x22),
            (0xA0, 0x69),
            (0x28, 0xF0),
        ] {
            ym.write_port(0, register);
            ym.write_port(1, value);
        }
    };
    let mut heard = Ym2612::new(7_670_454, 44100);
    let mut muted = Ym2612::new(7_670_454, 44100);
    // Through the integrated chip's DAC, whose silence is 0: the discrete
    // chip's sits 4 steps above it.
    heard.set_dac_model(FmDacModel::Integrated);
    muted.set_dac_model(FmDacModel::Integrated);
    note(&mut heard);
    note(&mut muted);
    muted.mute_channel(0, true);
    let (mut out_heard, mut out_muted) = (vec![0.0; 1470], vec![0.0; 1470]);
    let mut peak = 0.0f32;
    for _ in 0..4 {
        heard.clock(clocks_for_samples(735));
        muted.clock(clocks_for_samples(735));
        heard.generate_samples(&mut out_heard, 44100);
        muted.generate_samples(&mut out_muted, 44100);
        peak = out_heard.iter().fold(peak, |p, s| p.max(s.abs()));
        assert!(out_muted.iter().all(|&s| s == 0.0), "the mix leaves it out");
    }
    assert!(peak > 0.01, "the channel sounds when it is not muted");
    assert_eq!(
        format!("{:?}", muted.to_savestate()),
        format!("{:?}", heard.to_savestate()),
        "the muted channel's phases and envelopes moved as the unmuted one's"
    );
    assert!(muted.get_channel_state(0).unwrap().muted);
}

// ===== Sub-frame timestamp catch-up rendering =====

/// Clocks corresponding to roughly `samples` output samples at the test rate.
fn clocks_for_samples(samples: u32) -> u32 {
    ((7_670_454f32 / 44100f32) * samples as f32) as u32
}

// The host's samples a run of input clocks comes to at 44.1 kHz on the
// chip's clock, counted from the chip's first input clock.
fn host_samples_for_clocks(clocks: u64) -> usize {
    (clocks * 44_100 / 7_670_454) as usize
}

// The sample-and-hold hands out every host sample the input clocks received
// came to, each the chip's sample in force at its time: a DAC held at a
// level fills them all, over calls of any size, with nothing to borrow and
// no silence at a call's end.
#[test]
fn generate_samples_holds_the_chip_s_level_through_every_sample_the_clocks_came_to() {
    let mut ym = Ym2612::new(7_670_454, 44100);
    ym.write_register(0, 0x2B, 0x80); // DAC enable
    ym.write_register(1, 0xB6, 0xC0); // channel 6 (DAC) stereo L+R
    ym.write_port(0, 0x2A);
    ym.write_port(1, 0xFF); // hold the DAC at a non-zero level
    let level = f32::from(ym.get_dac_value() << 6) / 8192.0 / 6.0;
    // Through the integrated chip's DAC, whose silence is 0: the discrete
    // chip's sits 4 steps above it.
    ym.set_dac_model(FmDacModel::Integrated);

    let mut clocks = 0u64;
    let mut handed = 0usize;
    for run in [clocks_for_samples(400), 1_000, 7, clocks_for_samples(3)] {
        ym.clock(run);
        clocks += u64::from(run);
        let mut buf = vec![0.0f32; 4096];
        let n = ym.generate_samples(&mut buf, 44100);
        handed += n / 2;
        assert_eq!(
            handed,
            host_samples_for_clocks(clocks),
            "the samples the clocks came to"
        );
        assert!(
            buf[..n].iter().all(|&s| s == level),
            "every sample at the DAC's level"
        );
    }
}

// An oversized scratch buffer must not make the chip hand out sound the
// machine has not reached.
#[test]
fn generate_samples_does_not_run_ahead_of_the_machine_for_a_large_buffer() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    let clocks = clocks_for_samples(100);
    ym.clock(clocks);

    let mut buf = vec![0.0f32; 4096];
    let n = ym.generate_samples(&mut buf, 44100);

    assert_eq!(
        n,
        2 * host_samples_for_clocks(u64::from(clocks)),
        "the pairs the clocks came to, and no more"
    );
}

// A register write must only affect samples produced after the write's cycle
// position within the frame, not retroactively rewrite the whole frame. The
// DAC is used as a deterministic probe (its value maps straight to output)
// because it travels the exact same `write_port` -> `catch_up` path that every
// FM register write (key-on, frequency, total level, ...) takes.
#[test]
fn test_catchup_dac_write_only_affects_samples_after_its_position() {
    let mut ym = Ym2612::new(7_670_454, 44100);
    // Through the integrated chip's DAC, whose silence is 0: the discrete
    // chip's sits 4 steps above it.
    ym.set_dac_model(FmDacModel::Integrated);
    // dac_value defaults to 0, so the first half of the frame renders silent.
    ym.write_register(0, 0x2B, 0x80); // DAC enable
    ym.write_register(1, 0xB6, 0xC0); // channel 6 (DAC) stereo L+R

    let half = clocks_for_samples(100);
    ym.clock(half);

    // Mid-frame: route the DAC update through the port path so `catch_up`
    // renders the silent samples accrued so far *before* the value changes.
    ym.write_port(0, 0x2A);
    ym.write_port(1, 0xFF); // dac_value -> +127 (loud)
    ym.clock(half);

    let mut buf = vec![0.0f32; 512];
    let n = ym.generate_samples(&mut buf, 44100);
    assert!(n >= 360, "expected ~200 stereo pairs, got {n}");

    // ~80 pairs before the ~100-sample boundary: silent (dac was 0).
    let early_max = buf[..160].iter().fold(0.0f32, |m, &s| m.max(s.abs()));
    // After the boundary: carries the loud DAC value.
    let late_max = buf[240..n].iter().fold(0.0f32, |m, &s| m.max(s.abs()));

    assert!(early_max < 0.01, "pre-write region not silent: {early_max}");
    assert!(late_max > 0.1, "post-write region not audible: {late_max}");
}

// Two writes in the same frame must each take effect at their own position,
// rather than collapsing to the last value, as rendering a whole frame at once would.
#[test]
fn test_catchup_two_dac_writes_in_one_frame_both_render() {
    let mut ym = Ym2612::new(7_670_454, 44100);
    // Through the integrated chip's DAC, whose silence is 0: the discrete
    // chip's sits 4 steps above it.
    ym.set_dac_model(FmDacModel::Integrated);
    ym.write_register(0, 0x2B, 0x80); // DAC enable
    ym.write_register(1, 0xB6, 0xC0); // channel 6 (DAC) stereo L+R

    let third = clocks_for_samples(100);

    // Region 1: dac = 0 (silent).
    ym.clock(third);
    // Region 2: dac = +127 (positive).
    ym.write_port(0, 0x2A);
    ym.write_port(1, 0xFF);
    ym.clock(third);
    // Region 3: dac = -128 (negative).
    ym.write_port(0, 0x2A);
    ym.write_port(1, 0x00);
    ym.clock(third);

    let mut buf = vec![0.0f32; 1024];
    let n = ym.generate_samples(&mut buf, 44100);
    assert!(n >= 560, "expected ~300 stereo pairs, got {n}");

    let r1 = &buf[..160]; // region 1 (~silent)
    let r2 = &buf[240..360]; // region 2 (positive)
    let r3 = &buf[440..n]; // region 3 (negative)

    let r1_max = r1.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
    let r2_min = r2.iter().fold(f32::INFINITY, |m, &s| m.min(s));
    let r3_max = r3.iter().fold(f32::NEG_INFINITY, |m, &s| m.max(s));

    assert!(r1_max < 0.01, "region 1 not silent: {r1_max}");
    assert!(r2_min > 0.05, "region 2 not positive: {r2_min}");
    assert!(r3_max < -0.05, "region 3 not negative: {r3_max}");
}

// The same guarantee for a real FM key-on: nothing sounds before the key-on,
// output appears only afterward.
#[test]
fn test_catchup_fm_key_on_sounds_only_after_write() {
    let mut ym = Ym2612::new(7_670_454, 44100);
    // Through the integrated chip's DAC, whose silence is 0: the discrete
    // chip's sits 4 steps above it.
    ym.set_dac_model(FmDacModel::Integrated);

    // Minimal audible patch on channel 0: algorithm 7 (all four operators are
    // carriers), max level, instant attack, no decay, both speakers.
    for op in [0x30u8, 0x34, 0x38, 0x3C] {
        ym.write_register(0, op, 0x01); // DT=0, MUL=1
    }
    for op in [0x40u8, 0x44, 0x48, 0x4C] {
        ym.write_register(0, op, 0x00); // TL=0 (loudest)
    }
    for op in [0x50u8, 0x54, 0x58, 0x5C] {
        ym.write_register(0, op, 0x1F); // AR=31 (instant attack)
    }
    for op in [0x60u8, 0x64, 0x68, 0x6C, 0x70, 0x74, 0x78, 0x7C] {
        ym.write_register(0, op, 0x00); // no decay / sustain ramp
    }
    for op in [0x80u8, 0x84, 0x88, 0x8C] {
        ym.write_register(0, op, 0x00); // SL=0, RR=0
    }
    ym.write_register(0, 0xB0, 0x07); // FB=0, ALG=7
    ym.write_register(0, 0xB4, 0xC0); // stereo L+R
    ym.write_register(0, 0xA4, 0x22); // block=4, F-num high
    ym.write_register(0, 0xA0, 0x00); // F-num low

    let half = clocks_for_samples(100);
    // Before key-on: envelopes are off -> silence.
    ym.clock(half);
    // Key-on channel 0, all operators, mid-frame (through the port path).
    ym.write_port(0, 0x28);
    ym.write_port(1, 0xF0);
    ym.clock(half);

    let mut buf = vec![0.0f32; 512];
    let n = ym.generate_samples(&mut buf, 44100);
    assert!(n >= 360, "expected ~200 stereo pairs, got {n}");

    let early_max = buf[..160].iter().fold(0.0f32, |m, &s| m.max(s.abs()));
    let late_max = buf[240..n].iter().fold(0.0f32, |m, &s| m.max(s.abs()));

    assert!(
        early_max < 0.01,
        "pre key-on region not silent: {early_max}"
    );
    assert!(
        late_max > early_max + 0.02,
        "key-on produced no audible output: early={early_max} late={late_max}"
    );
}

// The Z80 reset line ($A11200) drives the YM2612 /IC pin: `ic_reset` clears FM
// synthesis + the DAC so a game that resets the Z80 to re-init its sound driver
// gets a silenced chip.
#[test]
fn test_ic_reset_silences_fm_chip() {
    let mut ym = Ym2612::new(7_670_454, 44100);
    ym.write_register(0, 0x2B, 0x80); // DAC enable
    ym.set_dac_value(120);
    ym.write_register(0, 0x28, 0xF0); // key on channel 0
    assert!(ym.is_dac_enabled());
    assert!(ym.channel(0).unwrap().operator(0).is_key_on());

    ym.ic_reset();

    assert!(!ym.is_dac_enabled(), "DAC should be disabled after /IC");
    assert_eq!(ym.get_dac_value(), 0, "DAC value should be cleared");
    for i in 0..4 {
        let operator = ym.channel(0).unwrap().operator(i);
        assert!(
            !operator.is_key_on() && !operator.envelope().is_key_on(),
            "operator {i} should be keyed off after /IC"
        );
    }
}

// The optional sound-write log records each FM *data* write (latches are
// not synthesis events) tagged with the in-frame sample offset where it
// takes effect, the same sub-frame placement the catch-up model renders,
// which is what makes the log diffable against a reference core.
#[test]
fn test_write_log_captures_part_register_and_sample_position() {
    let mut ym = Ym2612::new(7_670_454, 44100);
    ym.enable_write_log();

    // Data write at frame start (nothing clocked yet) -> sample_pos 0.
    ym.write_port(0, 0x28); // latch reg 0x28 on part 0 (not logged)
    ym.write_port(1, 0xF0); // data -> logged

    // Render ~100 samples, then a part-1 data write -> sample_pos ~100.
    ym.clock(clocks_for_samples(100));
    ym.write_port(2, 0xB6); // latch reg 0xB6 on part 1 (not logged)
    ym.write_port(3, 0xC0); // data -> logged

    let log = ym.take_write_log();
    assert_eq!(log.len(), 2, "only the two data writes are logged");

    assert_eq!(log[0].part, 0);
    assert_eq!(log[0].register, 0x28);
    assert_eq!(log[0].value, 0xF0);
    assert_eq!(log[0].sample_pos, 0, "first write is at frame start");

    assert_eq!(log[1].part, 1);
    assert_eq!(log[1].register, 0xB6);
    assert_eq!(log[1].value, 0xC0);
    assert!(
        (90..=110).contains(&log[1].sample_pos),
        "second write should land near sample 100, got {}",
        log[1].sample_pos
    );

    // Draining leaves capture enabled but empties the buffer.
    assert!(ym.take_write_log().is_empty());
}

// With the log never enabled, writes allocate nothing and the drain is empty.
#[test]
fn test_write_log_disabled_by_default() {
    let mut ym = Ym2612::new(7_670_454, 44100);
    ym.write_port(0, 0x28);
    ym.write_port(1, 0xF0);
    assert!(ym.take_write_log().is_empty());
}

/// Status must be readable from every port: data ports mirror status even
/// though they are write-only for register values (E-Swat polls `$4001`).
#[test]
fn test_read_port_returns_status_on_all_ports() {
    let mut ym = Ym2612::new(7_670_454, 44100);
    ym.current_cpu_cycle = 1000;
    ym.write_port(0, 0x2A);
    ym.write_port(1, 0x80); // data write -> busy

    for port in 0u8..=3 {
        assert_eq!(
            ym.read_port(port) & 0x80,
            0x80,
            "port {port} must mirror busy status after a data write"
        );
    }
}

/// Busy clears when the chip is clocked, even if `current_cpu_cycle` is
/// frozen, the Z80-burst case where only `clock()` advances time.
#[test]
fn test_busy_clears_via_clock_without_advancing_cpu_cycle() {
    let mut ym = Ym2612::new(7_670_454, 44100);
    ym.current_cpu_cycle = 1000;
    ym.write_port(0, 0x2A);
    ym.write_port(1, 0x40);

    assert_eq!(ym.get_status() & 0x80, 0x80, "busy set after data write");

    // Mid-busy: clock some but not all of the 192-cycle window. Leave
    // current_cpu_cycle untouched so a timestamp-only check would still
    // report busy forever.
    ym.clock(100);
    assert_eq!(
        ym.get_status() & 0x80,
        0x80,
        "still busy before the full window elapses"
    );
    assert_eq!(ym.current_cpu_cycle, 1000);

    ym.clock(92);
    assert_eq!(
        ym.get_status() & 0x80,
        0x00,
        "busy must clear from clock() alone"
    );
    assert_eq!(ym.current_cpu_cycle, 1000);

    // Same contract through the data-port mirror E-Swat uses.
    assert_eq!(ym.read_port(1) & 0x80, 0x00);
}

/// A chip written with many registers: the LFO, both timers, channel 3's
/// own frequencies in its special mode, the DAC, every operator of two
/// channels, frequencies, algorithms, stereo, and keys.
fn written_chip() -> Ym2612 {
    let mut ym = Ym2612::new(7_670_453, 44_100);
    let mut write = |part: u8, register: u8, value: u8| {
        ym.write_port(part * 2, register);
        ym.write_port(part * 2 + 1, value);
    };
    for (register, value) in [
        (0x22, 0x0B),
        (0x24, 0x9A),
        (0x25, 0x02),
        (0x26, 0xC7),
        (0x27, 0x45),
    ] {
        write(0, register, value);
    }
    for (register, value) in [
        (0xAC, 0x1C),
        (0xA8, 0x35),
        (0xAD, 0x22),
        (0xA9, 0x40),
        (0xAE, 0x0B),
        (0xAA, 0x99),
    ] {
        write(0, register, value);
    }
    write(0, 0x2B, 0x80);
    write(0, 0x2A, 0x3C);
    for part in 0..2u8 {
        for slot in 0..4u8 {
            let register = 1 + slot * 4;
            let values: [(u8, u8); 7] = [
                (0x30, 0x71),
                (0x40, 0x1F),
                (0x50, 0x9F),
                (0x60, 0x85),
                (0x70, 0x07),
                (0x80, 0xA4),
                (0x90, 0x0D),
            ];
            for (base, value) in values {
                write(part, base + register, value.wrapping_add(slot + part));
            }
        }
        write(part, 0xA5, 0x24);
        write(part, 0xA1, 0x69);
        write(part, 0xB1, 0x3A);
        write(part, 0xB5, 0xB3);
    }
    write(0, 0xA6, 0x1A);
    write(0, 0xA2, 0x55);
    write(0, 0x28, 0xF1);
    write(0, 0x28, 0x55);
    ym
}

#[test]
fn the_register_image_written_into_a_fresh_chip_gives_it_back() {
    let ym = written_chip();
    let image = ym.register_image();
    let mut fresh = Ym2612::new(7_670_453, 44_100);
    for &(register, value) in &image {
        let port = ((register >> 8) as u8) * 2;
        fresh.write_port(port, register as u8);
        fresh.write_port(port + 1, value);
    }
    assert_eq!(fresh.register_image(), image);
    assert!(
        image.contains(&(0x141, 0x20)),
        "part 1's operator registers"
    );
    assert!(image.contains(&(0x28, 0x55)), "channel 5's keys as written");
    assert_eq!(
        image.last(),
        Some(&(0x28, 0x06)),
        "channel 6's keys last: none"
    );
}

#[test]
fn an_ic_reset_logs_a_reset_and_the_registers_it_leaves() {
    let mut ym = written_chip();
    ym.set_sound_log(WRITES);
    ym.clock(1000);
    ym.write_port(0, 0x22);
    ym.write_port(1, 0x00);
    ym.ic_reset();
    let log = ym.take_sound_log();
    assert_eq!(
        log[0],
        (
            1000,
            SoundEvent::Write {
                register: 0x22,
                value: 0x00
            }
        ),
        "a write at the input clocks received"
    );
    assert_eq!(log[1], (1000, SoundEvent::Reset));
    let left: Vec<(u16, u8)> = log[2..]
        .iter()
        .map(|&(clock, event)| match event {
            SoundEvent::Write { register, value } if clock == 1000 => (register, value),
            other => panic!("not the registers the reset left: {other:?} at {clock}"),
        })
        .collect();
    assert_eq!(left, ym.register_image());
    assert!(ym.take_sound_log().is_empty(), "taken");
    ym.set_sound_log(SoundLogContents::default());
    ym.write_port(0, 0x22);
    ym.write_port(1, 0x08);
    assert!(ym.take_sound_log().is_empty(), "off");
}

#[test]
fn the_write_log_stamps_the_input_clocks_received() {
    let mut ym = Ym2612::new(7_670_453, 44_100);
    ym.enable_write_log();
    ym.clock(321);
    ym.write_port(0, 0x22);
    ym.write_port(1, 0x08);
    assert_eq!(ym.take_write_log()[0].clock, 321);
    assert_eq!(ym.input_clocks(), 321);
}

/// Write `value` to register `register` of part `part`, as a program does.
fn write(ym: &mut Ym2612, part: u8, register: u8, value: u8) {
    ym.write_port(part * 2, register);
    ym.write_port(part * 2 + 1, value);
}

#[test]
fn a_patch_reads_back_every_register_written() {
    let mut ym = Ym2612::new(7_670_453, 44_100);
    // Channel 5 (part 1, low bits 1), every operator register a value of
    // its own: the register's offset within its group names the slot.
    for (offset, slot) in [(0u8, 0usize), (4, 1), (8, 2), (12, 3)] {
        let n = slot as u8;
        write(&mut ym, 1, 0x31 + offset, (n + 1) << 4 | (n + 2)); // DT, MUL
        write(&mut ym, 1, 0x41 + offset, 10 + n); // TL
        write(&mut ym, 1, 0x51 + offset, n << 6 | (20 + n)); // KS, AR
        write(&mut ym, 1, 0x61 + offset, (0x80 * (n & 1)) | (5 + n)); // AM, D1R
        write(&mut ym, 1, 0x71 + offset, 7 + n); // D2R
        write(&mut ym, 1, 0x81 + offset, (n + 3) << 4 | (n + 9)); // SL, RR
        write(&mut ym, 1, 0x91 + offset, 0x08 | n); // SSG-EG
    }
    write(&mut ym, 1, 0xB1, 0x3D); // feedback 7, algorithm 5
    write(&mut ym, 1, 0xB5, 0x80 | 0x20 | 0x06); // left only, AMS 2, PMS 6
    let patch = ym.patch(4).expect("channel 5");
    assert_eq!(
        (
            patch.algorithm,
            patch.feedback,
            patch.left,
            patch.right,
            patch.ams,
            patch.pms
        ),
        (5, 7, true, false, 2, 6)
    );
    for (slot, operator) in patch.operators.iter().enumerate() {
        let n = slot as u8;
        assert_eq!(
            *operator,
            FmOperator {
                detune: n + 1,
                multiple: n + 2,
                total_level: 10 + n,
                rate_scaling: n,
                attack_rate: 20 + n,
                am: n & 1 == 1,
                decay_rate: 5 + n,
                sustain_rate: 7 + n,
                sustain_level: n + 3,
                release_rate: n + 9,
                ssg_eg: 0x08 | n,
            },
            "the operator at register offset {}",
            slot * 4
        );
    }
    assert!(ym.patch(6).is_none());
}

#[test]
fn the_carriers_of_each_algorithm_are_the_ones_the_channel_sums() {
    // In this core's order: 0 the first modulator, 1 the second, 2 the
    // first carrier, 3 the second (the channel's routing names them so).
    let expected: [&[usize]; 8] = [
        &[3],
        &[3],
        &[3],
        &[3],
        &[2, 3],
        &[1, 2, 3],
        &[1, 2, 3],
        &[0, 1, 2, 3],
    ];
    for (algorithm, carriers) in expected.iter().enumerate() {
        let mut ym = Ym2612::new(7_670_453, 44_100);
        write(&mut ym, 0, 0xB0, algorithm as u8);
        // Each operator a total level of its own; the carriers' least is
        // the level.
        for (slot, level) in [40u8, 30, 20, 10].into_iter().enumerate() {
            write(&mut ym, 0, 0x40 + slot as u8 * 4, level);
        }
        let levels = [40u8, 30, 20, 10];
        let least = carriers.iter().map(|&i| levels[i]).min().unwrap();
        let state = ym.get_channel_state(0).unwrap();
        assert_eq!(state.attenuation, least, "algorithm {algorithm}");
        assert_eq!(state.volume, 1.0 - least as f32 / 127.0);
    }
}

#[test]
fn a_key_write_logs_the_keys_it_changes() {
    let mut ym = Ym2612::new(7_670_453, 44_100);
    write(&mut ym, 0, 0xB1, 0x04); // channel 2: algorithm 4
    write(&mut ym, 0, 0x49, 0x18); // its first carrier's total level
    write(&mut ym, 0, 0x4D, 0x20); // its second carrier's
    write(&mut ym, 0, 0xA5, 0x22);
    write(&mut ym, 0, 0xA1, 0x69);
    ym.set_sound_log(KEYS);
    ym.clock(500);
    write(&mut ym, 0, 0x28, 0xF1); // channel 2 on
    write(&mut ym, 0, 0x28, 0xF1); // on again: nothing changes
    write(&mut ym, 0, 0x28, 0x13); // channel value 3 names none
    ym.clock(100);
    write(&mut ym, 0, 0x28, 0x01); // off
    write(&mut ym, 0, 0x28, 0x01); // off again
    let log = ym.take_sound_log();
    assert_eq!(
        log,
        vec![
            (
                500,
                SoundEvent::KeyOn {
                    channel: 1,
                    instrument: ym.instrument(1),
                    pitch: 0x269 | 4 << 11,
                    level: 0x18,
                }
            ),
            (600, SoundEvent::KeyOff { channel: 1 }),
        ]
    );
    // A log of the writes takes the key register's writes, not the keys;
    // one of both takes the write, then the key it changes.
    ym.set_sound_log(SoundLogContents {
        writes: true,
        keys: true,
        mailbox: false,
    });
    write(&mut ym, 0, 0x28, 0x11);
    let log = ym.take_sound_log();
    assert_eq!(log.len(), 2);
    assert_eq!(
        log[0].1,
        SoundEvent::Write {
            register: 0x28,
            value: 0x11
        }
    );
    assert!(matches!(log[1].1, SoundEvent::KeyOn { channel: 1, .. }));
}

#[test]
fn the_instrument_is_the_patch_less_its_loudness_and_stereo() {
    let mut ym = Ym2612::new(7_670_453, 44_100);
    write(&mut ym, 0, 0xB0, 0x04);
    let plain = ym.instrument(0);
    write(&mut ym, 0, 0x48, 0x30); // a carrier's total level
    write(&mut ym, 0, 0xB4, 0x40); // right only
    assert_eq!(ym.instrument(0), plain, "loudness and stereo");
    write(&mut ym, 0, 0x40, 0x30); // a modulator's total level
    assert_ne!(ym.instrument(0), plain, "a modulator's level is timbre");
}

// In the CSM mode a start of timer A keys channel 3 on for the sample it
// falls in, as each overflow does, and the sample after keys it off again
// (Nuked-OPN2's reading of the die): the log takes the keys down at the
// samples that take them.
#[test]
fn csm_keys_channel_3_on_for_the_sample_timer_a_overflows_in() {
    let mut ym = Ym2612::new(7_670_453, 44_100);
    write(&mut ym, 0, 0x24, 0xFF); // timer A: 1024 - 1021 = 3 ticks
    write(&mut ym, 0, 0x25, 0x01);
    ym.set_sound_log(KEYS);
    write(&mut ym, 0, 0x27, 0x85); // CSM, load and enable timer A
    ym.clock(6 * CLOCKS_PER_SAMPLE);
    ym.catch_up();
    // The start keys the first sample, the overflows the third and sixth.
    let log = ym.take_sound_log();
    assert_eq!(log.len(), 5, "{log:?}");
    for (index, clock) in [(0, 144), (2, 432), (4, 864)] {
        assert!(
            matches!(log[index], (c, SoundEvent::KeyOn { channel: 2, .. }) if c == clock),
            "{log:?}"
        );
    }
    assert_eq!(log[1], (288, SoundEvent::KeyOff { channel: 2 }));
    assert_eq!(log[3], (576, SoundEvent::KeyOff { channel: 2 }));
}

/// Channel 3 playing slot 4 alone (algorithm 7, the other slots never
/// attack): an instant attack, total level 0x20, a high note.
fn channel_3_slot_4(ym: &mut Ym2612) {
    write(ym, 0, 0xB2, 0x07);
    for slot in [0x00, 0x04, 0x08] {
        write(ym, 0, 0x52 + slot, 0x00); // attack rate 0
    }
    write(ym, 0, 0x5E, 0x1F); // slot 4: attack rate 31
    write(ym, 0, 0x4E, 0x20); // its total level
    write(ym, 0, 0x8E, 0x0F); // its release rate 15
    write(ym, 0, 0xA6, 0x3C);
    write(ym, 0, 0xA2, 0x55);
}

// A CSM key-on starts the envelope at the total level instead of adding the
// total level to the output, so its first samples sound as a note keyed by
// `$28` does; and it keys the operators on for that sample alone, so the
// note releases from the next.
#[test]
fn a_csm_key_on_starts_the_note_at_its_total_level_and_releases_it() {
    let mut csm = Ym2612::new(7_670_453, 44_100);
    channel_3_slot_4(&mut csm);
    write(&mut csm, 0, 0x27, 0x81); // CSM, timer A started (TA 0)
    let mut keyed = Ym2612::new(7_670_453, 44_100);
    channel_3_slot_4(&mut keyed);
    write(&mut keyed, 0, 0x28, 0x82); // slot 4 of channel 3 on
    let mut outputs = Vec::new();
    for _ in 0..40 {
        for ym in [&mut csm, &mut keyed] {
            ym.clock(CLOCKS_PER_SAMPLE);
            ym.catch_up();
        }
        let output = |ym: &Ym2612| ym.channel(2).unwrap().operator(3).get_output();
        outputs.push((output(&csm), output(&keyed)));
    }
    // Both keyed at the first sample, heard from the second; the CSM note's
    // envelope steps from its release at the third.
    assert_eq!(outputs[..3].iter().filter(|(a, b)| a != b).count(), 0);
    assert!(outputs[1..3].iter().any(|&(a, _)| a != 0), "{outputs:?}");
    let envelope = |ym: &Ym2612| ym.channel(2).unwrap().operator(3).envelope().get_state();
    assert_eq!(envelope(&csm), EnvelopeState::Release);
    assert_ne!(envelope(&keyed), EnvelopeState::Release);
    let level = |ym: &Ym2612| ym.channel(2).unwrap().operator(3).envelope().get_level();
    assert!(level(&csm) > 0x100, "the CSM note released");
    assert_eq!(level(&keyed), 0, "the keyed note holds its level");
}

// The registers' keys outlast a CSM key-on: an operator `$28` keyed on
// stays on after the CSM sample, the others release.
#[test]
fn the_registers_keys_outlast_a_csm_key_on() {
    let mut ym = Ym2612::new(7_670_453, 44_100);
    channel_3_slot_4(&mut ym);
    for slot in [0x00, 0x04, 0x08] {
        write(&mut ym, 0, 0x52 + slot, 0x1F); // every slot attacks at once
    }
    write(&mut ym, 0, 0x28, 0x82); // slot 4 of channel 3 on
    write(&mut ym, 0, 0x27, 0x81); // CSM, timer A started (TA 0)
    for _ in 0..3 {
        ym.clock(CLOCKS_PER_SAMPLE);
        ym.catch_up();
    }
    let state = |operator: usize| {
        ym.channel(2)
            .unwrap()
            .operator(operator)
            .envelope()
            .get_state()
    };
    assert_ne!(state(3), EnvelopeState::Release, "slot 4, keyed by $28");
    for operator in 0..3 {
        // Released, and off once past 1008 (their total levels 127).
        assert!(
            matches!(state(operator), EnvelopeState::Release | EnvelopeState::Off),
            "{operator}"
        );
    }
}

// A CSM key-on still to be taken at a save comes back with the extension's
// internal state; without it (a state of an older build) none waits.
#[test]
fn a_csm_key_on_still_to_be_taken_comes_back_with_the_internal_state() {
    let mut ym = Ym2612::new(7_670_453, 44_100);
    channel_3_slot_4(&mut ym);
    write(&mut ym, 0, 0x27, 0x81); // CSM, timer A started: a key-on waits
    let state = ym.to_savestate();
    let internals = ym.internals();
    assert_eq!(internals.csm_key_ons, vec![0]);
    let mut loaded = Ym2612::new(7_670_453, 44_100);
    loaded.from_savestate(&state, 7_670_453);
    loaded.restore_internals(&internals);
    let mut older = Ym2612::new(7_670_453, 44_100);
    older.from_savestate(&state, 7_670_453);
    for _ in 0..8 {
        for chip in [&mut ym, &mut loaded, &mut older] {
            chip.clock(CLOCKS_PER_SAMPLE);
            chip.catch_up();
        }
        let output = |ym: &Ym2612| ym.channel(2).unwrap().operator(3).get_output();
        assert_eq!(output(&loaded), output(&ym));
        assert_eq!(output(&older), 0, "no key-on waits");
    }
}

// An older build keyed channel 3's operators on at a CSM key-on and off at
// the timer's next tick: a state it saved between the two (its
// `csm_key_state` holds the key-on) loads with them keyed off, as that tick
// would have.
#[test]
fn an_older_state_saved_before_its_csm_key_off_loads_keyed_off() {
    let mut ym = Ym2612::new(7_670_453, 44_100);
    write(&mut ym, 0, 0x28, 0xF2); // channel 3's four slots on
    ym.clock(2 * CLOCKS_PER_SAMPLE);
    ym.catch_up(); // slot 1 takes its key a sample after the others
    let mut state = ym.to_savestate();
    assert_eq!(state.csm_key_state, 0, "a key-on is now the sample's");
    let mut loaded = Ym2612::new(7_670_453, 44_100);
    loaded.from_savestate(&state, 7_670_453);
    assert!((0..4).all(|op| loaded.channel(2).unwrap().operator(op).is_key_on()));
    state.csm_key_state = 0x01;
    loaded.from_savestate(&state, 7_670_453);
    assert!((0..4).all(|op| !loaded.channel(2).unwrap().operator(op).is_key_on()));
}

#[test]
fn an_ic_reset_ends_the_notes_sounding() {
    let mut ym = Ym2612::new(7_670_453, 44_100);
    write(&mut ym, 0, 0x28, 0xF6); // channel 6 on: $28 is part 0's
    ym.set_sound_log(KEYS);
    ym.clock(10);
    ym.ic_reset();
    assert_eq!(
        ym.take_sound_log(),
        vec![(10, SoundEvent::KeyOff { channel: 5 })]
    );
    assert!(ym.key_image().is_empty(), "nothing sounds after it");
}
