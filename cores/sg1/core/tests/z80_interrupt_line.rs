//! The Z80's interrupt from the VDP, measured on programs: its line is low
//! for the one line it is raised on, from the vertical blank's flag at the
//! blank's first line (Charles MacDonald's hardware notes: "asserted every
//! frame for exactly one scanline"), so a handler that returns within the
//! line is entered again, and a Z80 whose interrupts are off through the
//! line misses it, as the Zilog manual has the Z80 sample its interrupt at
//! an instruction's end.

use retro_core::{EmulatorCore, ExecutionMode};
use sg1_core::GenesisEmulator;

mod helpers;
use helpers::MiniCartridgeBuilder;

/// The 68000 turns the display on (register 1: $44, the display and mode
/// 5), so the VDP's status says where the vertical blank is, and loops.
fn rom() -> Vec<u8> {
    MiniCartridgeBuilder::new()
        .with_size(0x80000)
        .with_title("Z80 INTERRUPT")
        .with_instructions(0x400, &[0x33FC, 0x8144, 0x00C0, 0x0004, 0x60FE])
        .build()
}

/// Where the handlers count their entries, in the Z80's RAM.
const COUNT: u32 = 0x1F00;

/// The program, its main part put at the Z80's 0 and its handler at $38 by
/// the host (the Z80's bus held), run a frame first so the display is on.
fn machine(main: &[u8], handler: &[u8]) -> GenesisEmulator {
    let mut emu = GenesisEmulator::new();
    emu.load_rom(&rom()).expect("the program loads");
    emu.set_execution_mode(ExecutionMode::Running);
    emu.run_frame();
    emu.write_memory_debug(0xA1_1100, &[0x01]);
    emu.write_memory_debug(0xA0_0000, main);
    emu.write_memory_debug(0xA0_0038, handler);
    emu.write_memory_debug(0xA1_1200, &[0x01]);
    emu.write_memory_debug(0xA1_1100, &[0x00]);
    emu.run_frame();
    emu
}

/// The handler's entries in each of `frames` frames.
fn entries(emu: &mut GenesisEmulator, frames: usize) -> Vec<u8> {
    let mut counts = Vec::with_capacity(frames);
    for _ in 0..frames {
        let before = emu.read_memory_debug(0xA0_0000 | COUNT, 1)[0];
        emu.run_frame();
        let after = emu.read_memory_debug(0xA0_0000 | COUNT, 1)[0];
        counts.push(after.wrapping_sub(before));
    }
    counts
}

/// A handler of 52 cycles with its entry (INC of the count, EI, RETI) over
/// a Z80 that waits with its interrupts on: the line still low when it
/// returns, it is entered again, more than once a frame and no more often
/// than the line's 228 Z80 cycles allow.
#[test]
fn a_handler_that_returns_within_the_line_is_entered_again() {
    #[rustfmt::skip]
    let main = [
        0xF3,             // DI
        0xED, 0x56,       // IM 1
        0x31, 0xF0, 0x1F, // LD SP,$1FF0
        0xFB,             // EI
        0x18, 0xFE,       // JR $: wait
    ];
    #[rustfmt::skip]
    let handler = [
        0x21, 0x00, 0x1F, // LD HL,$1F00
        0x34,             // INC (HL)
        0xFB,             // EI
        0xED, 0x4D,       // RETI
    ];
    let mut emu = machine(&main, &handler);
    for (frame, count) in entries(&mut emu, 10).into_iter().enumerate() {
        assert!(
            (2..=5).contains(&count),
            "frame {frame}: {count} entries, where one line holds 2 to 5"
        );
    }
}

/// A Z80 that waits for the vertical blank on the VDP's status ($7F05, bit
/// 3) with its interrupts off and turns them on `delay` turns of a DJNZ
/// later, for about 14 lines, then off again until the next blank.
#[rustfmt::skip]
fn waits_with_interrupts_off(delay: u8) -> [u8; 29] {
    [
        0xF3,             // DI
        0xED, 0x56,       // IM 1
        0x31, 0xF0, 0x1F, // LD SP,$1FF0
        0x21, 0x05, 0x7F, // LD HL,$7F05: the VDP's status
        0xCB, 0x5E,       // out: BIT 3,(HL), in the vertical blank
        0x20, 0xFC,       // JR NZ,out: wait for its end
        0xCB, 0x5E,       // in: BIT 3,(HL)
        0x28, 0xFC,       // JR Z,in: wait for its start
        0x06, delay,      // LD B,delay
        0x10, 0xFE,       // DJNZ $: 13 cycles a turn
        0xFB,             // EI
        0x06, 0x00,       // LD B,0
        0x10, 0xFE,       // DJNZ $: 256 turns, about 14 lines
        0xF3,             // DI
        0x18, 0xEC,       // JR out
    ]
}

/// The handler: the count, the registers kept.
#[rustfmt::skip]
const COUNTING_HANDLER: [u8; 11] = [
    0xF5,             // PUSH AF
    0xE5,             // PUSH HL
    0x21, 0x00, 0x1F, // LD HL,$1F00
    0x34,             // INC (HL)
    0xE1,             // POP HL
    0xF1,             // POP AF
    0xFB,             // EI
    0xED, 0x4D,       // RETI
];

/// Interrupts turned on within the blank's first line take the interrupt
/// every frame; turned on 64 turns (about 3.6 lines) after the blank's
/// start, with the line dropped since, never.
#[test]
fn a_z80_whose_interrupts_are_off_through_the_line_misses_it() {
    let mut within = machine(&waits_with_interrupts_off(1), &COUNTING_HANDLER);
    for (frame, count) in entries(&mut within, 10).into_iter().enumerate() {
        assert!(count >= 1, "frame {frame}: on within the line, taken");
    }
    let mut after = machine(&waits_with_interrupts_off(64), &COUNTING_HANDLER);
    assert_eq!(
        entries(&mut after, 10),
        [0; 10],
        "on after the line, never taken"
    );
}
