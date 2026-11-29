//! YM2612 Key Scaling Tests
//!
//! Tests Rate Scaling (KS) - how frequency affects envelope rates

use sg1_core::ym2612::Ym2612;

#[test]
fn test_rate_scaling_register_write() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Write Rate Scaling values to channel 0, operator 0 (register 0x50)
    // Register 0x50: bits 7-6 = KS, bits 4-0 = AR
    for ks in 0..=3 {
        let reg_value = (ks << 6) | 0x1F; // KS + AR=31
        ym.write_register(0, 0x50, reg_value);

        // Verify KS was set correctly
        assert_eq!(
            ym.channel(0).unwrap().operator(0).get_rate_scaling(),
            ks,
            "Rate Scaling should be {} for register value 0x{:02X}",
            ks,
            reg_value
        );
    }
}

#[test]
fn test_rate_scaling_all_operators() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Set different KS for each operator in channel 0
    for op_idx in 0..4 {
        let ks = (op_idx as u8) & 0x03;
        let reg = 0x50 | (op_idx * 4) as u8; // 0x50, 0x54, 0x58, 0x5C
        let reg_value = (ks << 6) | 0x1F;

        ym.write_register(0, reg, reg_value);

        assert_eq!(
            ym.channel(0).unwrap().operator(op_idx).get_rate_scaling(),
            ks,
            "Operator {} should have KS={}",
            op_idx,
            ks
        );
    }
}

#[test]
fn test_rate_scaling_mask() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Write value with all bits set
    ym.write_register(0, 0x50, 0xFF);

    // KS should be masked to 2 bits (0-3)
    assert!(
        ym.channel(0).unwrap().operator(0).get_rate_scaling() <= 3,
        "Rate Scaling should be masked to 0-3"
    );
}

#[test]
fn test_rate_scaling_default_value() {
    let ym = Ym2612::new(7_670_454, 44100);

    // All operators should start with KS=0
    for channel in 0..6 {
        for op in 0..4 {
            assert_eq!(
                ym.channel(channel).unwrap().operator(op).get_rate_scaling(),
                0,
                "Channel {} operator {} should have default KS=0",
                channel,
                op
            );
        }
    }
}

/// The key code has five bits: the block times four, plus two bits of the
/// note from the F-number's top four (bits 10 to 7): the top bit, then a
/// bit set when the top bit is set and any of the next three is, or when
/// the top bit is clear and all three are (the YM2608 manual's formula).
#[test]
fn test_key_code_calculation() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // (register $A4: the block and F-number bits 10-8, register $A0: bits
    // 7-0, the key code)
    let cases = [
        (0b00_000_000, 0x00, 0),  // block 0, bits 10-7 0000
        (0b00_000_011, 0x80, 1),  // block 0, bits 10-7 0111
        (0b00_000_100, 0x00, 2),  // block 0, bits 10-7 1000
        (0b00_000_100, 0x80, 3),  // block 0, bits 10-7 1001
        (0b00_000_011, 0x00, 0),  // block 0, bits 10-7 0110
        (0b00_001_000, 0x00, 4),  // block 1, bits 10-7 0000
        (0b00_001_100, 0x00, 6),  // block 1, bits 10-7 1000
        (0b00_001_110, 0x00, 7),  // block 1, bits 10-7 1100
        (0b00_111_100, 0x00, 30), // block 7, bits 10-7 1000
        (0b00_111_111, 0x80, 31), // block 7, bits 10-7 1111 (the most)
    ];
    for (high, low, key_code) in cases {
        ym.write_register(0, 0xA4, high);
        ym.write_register(0, 0xA0, low);
        assert_eq!(
            ym.channel(0).unwrap().operator(0).get_key_code(),
            key_code,
            "$A4 {high:08b}, $A0 {low:02X}"
        );
    }
}

#[test]
fn test_apply_key_scaling_ks0() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // KS=0: no scaling
    ym.write_register(0, 0x50, 0b00011111); // KS=0, AR=31

    // Set high frequency (Block=7, F-num bit 10 = 1)
    ym.write_register(0, 0xA4, 0b00111100);
    ym.write_register(0, 0xA0, 0x00);

    // Get the operator
    let op = ym.channel(0).unwrap().operator(0);

    // KS=0: base rate should not change regardless of key code
    assert_eq!(op.apply_key_scaling(10), 10);
    assert_eq!(op.apply_key_scaling(20), 20);
    assert_eq!(op.apply_key_scaling(30), 30);
}

#[test]
fn test_apply_key_scaling_ks3() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // KS=3: maximum scaling
    ym.write_register(0, 0x50, 0b11011111); // KS=3, AR=31

    // Set high frequency (Block=7, F-num bits 10-7 1000 -> Key Code = 30)
    ym.write_register(0, 0xA4, 0b00111100);
    ym.write_register(0, 0xA0, 0x00);

    let op = ym.channel(0).unwrap().operator(0);
    assert_eq!(op.get_key_code(), 30);

    // KS=3: shift = 3-3 = 0, so offset = Key Code >> 0 = 30
    // Effective rate = base_rate + 30
    assert_eq!(op.apply_key_scaling(10), 40); // 10 + 30
    assert_eq!(op.apply_key_scaling(20), 50); // 20 + 30
    assert_eq!(op.apply_key_scaling(30), 60); // 30 + 30
    assert_eq!(op.apply_key_scaling(50), 63); // 50 + 30, clamped to 63
}

#[test]
fn test_apply_key_scaling_ks1() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // KS=1
    ym.write_register(0, 0x50, 0b01011111); // KS=1, AR=31

    // Key Code = 16 (Block=4, F-num bits 10-7 0000)
    ym.write_register(0, 0xA4, 0b00100000); // Block=4, F-num[10]=0
    ym.write_register(0, 0xA0, 0x00);

    let op = ym.channel(0).unwrap().operator(0);
    assert_eq!(op.get_key_code(), 16);

    // KS=1: shift = 3-1 = 2, so offset = Key Code >> 2 = 16 >> 2 = 4
    // Effective rate = base_rate + 4
    assert_eq!(op.apply_key_scaling(10), 14); // 10 + 4
    assert_eq!(op.apply_key_scaling(20), 24); // 20 + 4
}

#[test]
fn test_apply_key_scaling_ks2() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // KS=2
    ym.write_register(0, 0x50, 0b10011111); // KS=2, AR=31

    // Key Code = 16 (Block=4, F-num bits 10-7 0000)
    ym.write_register(0, 0xA4, 0b00100000); // Block=4
    ym.write_register(0, 0xA0, 0x00);

    let op = ym.channel(0).unwrap().operator(0);
    assert_eq!(op.get_key_code(), 16);

    // KS=2: shift = 3-2 = 1, so offset = Key Code >> 1 = 16 >> 1 = 8
    // Effective rate = base_rate + 8
    assert_eq!(op.apply_key_scaling(10), 18); // 10 + 8
    assert_eq!(op.apply_key_scaling(20), 28); // 20 + 8
}

#[test]
fn test_apply_key_scaling_clamping() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // KS=3, high frequency
    ym.write_register(0, 0x50, 0b11011111); // KS=3
    ym.write_register(0, 0xA4, 0b00111100); // Block=7, F-num[10]=1: Key Code 30
    ym.write_register(0, 0xA0, 0x00); // the low byte, which takes them

    let op = ym.channel(0).unwrap().operator(0);

    // Should clamp to 63 (6-bit max)
    assert_eq!(op.apply_key_scaling(63), 63); // Already at max
    assert_eq!(op.apply_key_scaling(60), 63); // 60 + 30 = 90, clamped to 63
    assert_eq!(op.apply_key_scaling(50), 63); // 50 + 30 = 80, clamped to 63
}

#[test]
fn test_apply_key_scaling_zero_rate() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // KS=3, high frequency
    ym.write_register(0, 0x50, 0b11011111); // KS=3
    ym.write_register(0, 0xA4, 0b00111100); // Block=7
    ym.write_register(0, 0xA0, 0x00);

    let op = ym.channel(0).unwrap().operator(0);

    // Rate 0 should stay 0 (special case)
    assert_eq!(op.apply_key_scaling(0), 0);
}

#[test]
fn test_key_code_updates_with_frequency() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Initial: Block=0, F-num=0 -> Key Code = 0
    assert_eq!(ym.channel(0).unwrap().operator(0).get_key_code(), 0);

    // Update Block: it waits in the latch for the low byte's write, which
    // takes it
    ym.write_register(0, 0xA4, 0b00001000); // Block=1
    assert_eq!(ym.channel(0).unwrap().operator(0).get_key_code(), 0);
    ym.write_register(0, 0xA0, 0x00);
    assert_eq!(
        ym.channel(0).unwrap().operator(0).get_key_code(),
        4,
        "Key Code should update when Block changes"
    );

    // Update F-num bit 10
    ym.write_register(0, 0xA4, 0b00001100); // Block=1, F-num[10]=1
    ym.write_register(0, 0xA0, 0x00);
    assert_eq!(
        ym.channel(0).unwrap().operator(0).get_key_code(),
        6,
        "Key Code should update when F-num bit 10 changes"
    );

    // The low byte's top bit is the F-number's bit 7, one of the three
    // the note's low bit reads; its other bits are not.
    ym.write_register(0, 0xA0, 0xFF); // F-num[7:0]=0xFF
    assert_eq!(
        ym.channel(0).unwrap().operator(0).get_key_code(),
        7,
        "Key Code should update when F-num bit 7 changes"
    );
    ym.write_register(0, 0xA0, 0x7F); // F-num[7]=0
    assert_eq!(
        ym.channel(0).unwrap().operator(0).get_key_code(),
        6,
        "Key Code should not change with F-num bits 6-0"
    );
}

#[test]
fn test_rate_scaling_independent_per_operator() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Set KS=3 on operator 0
    ym.write_register(0, 0x50, 0b11011111); // KS=3

    // Set KS=1 on operator 1
    ym.write_register(0, 0x54, 0b01011111); // KS=1

    // Verify independence
    assert_eq!(ym.channel(0).unwrap().operator(0).get_rate_scaling(), 3);
    assert_eq!(ym.channel(0).unwrap().operator(1).get_rate_scaling(), 1);
    assert_eq!(ym.channel(0).unwrap().operator(2).get_rate_scaling(), 0); // Unchanged
}

#[test]
fn test_register_0x50_ks_ar_combined() {
    let mut ym = Ym2612::new(7_670_454, 44100);

    // Register 0x50: bits 7-6 = KS, bits 4-0 = AR
    // Set KS=2, AR=20
    ym.write_register(0, 0x50, 0b10010100); // KS=2, AR=20

    assert_eq!(
        ym.channel(0).unwrap().operator(0).get_rate_scaling(),
        2,
        "KS should be 2"
    );
    // AR is not checked (`envelope().attack_rate` would show it): the test
    // checks only the KS bits
}
