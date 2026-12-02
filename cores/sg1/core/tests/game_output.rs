//! The game's output on the Mega Drive: the register-write words the 68000
//! writes to the VDP's control port for registers 29, 30 and 31, which the
//! chip does not have, and what the machine records of them; what a reset
//! or a load forgets; what a savestate holds of it (nothing).

use retro_core::cpu::Addressable;
use retro_core::debug::{GameOutputEntry, GameOutputKind};
use retro_core::{EmulatorCore, RomCheck};
use sg1_core::GenesisEmulator;

mod helpers;
use helpers::MiniCartridgeBuilder;

const CONTROL: u32 = 0x00C0_0004;

/// `MOVE.W #word, $00C00004`.
fn move_to_control(word: u16) -> [u16; 4] {
    [0x33FC, word, 0x00C0, 0x0004]
}

/// A program of `words` at `$400`, then `BRA.s *`.
fn program(words: &[u16]) -> Vec<u8> {
    let mut code = words.to_vec();
    code.push(0x60FE);
    MiniCartridgeBuilder::new()
        .with_size(0x80000)
        .with_title("GAME OUTPUT")
        .with_instructions(0x400, &code)
        .build()
}

/// A program that writes the line `HI` (`$9E48`, `$9E49`, `$9E00`), a 0
/// with no character before it, a timer's stop with no timer running
/// (`$9F40`), the timer's start (`$9F80`), four NOPs, the timer's stop and
/// a request to stop (`$9D00`).
fn output_program() -> Vec<u8> {
    let mut words = Vec::new();
    for word in [0x9E48, 0x9E49, 0x9E00, 0x9E00, 0x9F40, 0x9F80] {
        words.extend(move_to_control(word));
    }
    words.extend([0x4E71; 4]);
    for word in [0x9F40, 0x9D00] {
        words.extend(move_to_control(word));
    }
    program(&words)
}

fn machine(rom: &[u8]) -> GenesisEmulator {
    let mut emu = GenesisEmulator::new();
    emu.load_rom(rom).expect("the program loads");
    emu
}

fn write_control(emu: &mut GenesisEmulator, words: &[u16]) {
    for &word in words {
        emu.bus_mut().write_word(CONTROL, word);
    }
}

#[test]
fn the_machine_records_the_words_the_68000_writes_to_registers_29_to_31() {
    let mut emu = machine(&output_program());
    assert!(emu.has_game_output());
    emu.run_frame();
    let take = emu.take_game_output();
    let kinds: Vec<GameOutputKind> = take.entries.iter().map(|e| e.kind.clone()).collect();
    let cycles = match kinds.get(2) {
        Some(GameOutputKind::TimerStop { cpu_cycles, .. }) => *cpu_cycles,
        other => panic!("the timer's stop: {other:?}"),
    };
    assert_eq!(
        kinds,
        vec![
            GameOutputKind::Text(b"HI".to_vec()),
            GameOutputKind::TimerStart,
            GameOutputKind::TimerStop {
                cpu_cycles: cycles,
                master_clocks: cycles * 7
            },
            GameOutputKind::Halt,
        ]
    );
    assert!(
        take.entries.iter().all(|e| e.frame == 1),
        "the first frame: {:?}",
        take.entries
    );
    // MOVE.W #imm, abs.l takes 20 cycles and a NOP 4: 36 from the start's
    // write to the stop's, and the DRAM refresh's 2 when a period ends in
    // them.
    assert!(cycles == 36 || cycles == 38, "{cycles} cycles");
    emu.run_frame();
    assert!(!emu.game_output_pending(), "the program writes once");
}

/// The timer's count is the machine's own clock between the two
/// instructions, read before each host step.
#[test]
fn the_timer_counts_the_master_clock_between_its_two_writes() {
    let mut emu = machine(&output_program());
    let (mut started, mut stopped) = (None, None);
    let mut entries: Vec<GameOutputEntry> = Vec::new();
    while !entries.iter().any(|e| e.kind == GameOutputKind::Halt) {
        let before = emu.master_cycles();
        emu.step_cpu(0);
        for entry in emu.take_game_output().entries {
            match entry.kind {
                GameOutputKind::TimerStart => started = Some(before),
                GameOutputKind::TimerStop { .. } => stopped = Some(before),
                _ => {}
            }
            entries.push(entry);
        }
        assert_eq!(
            emu.frame_count(),
            0,
            "the program writes in its first frame"
        );
    }
    let elapsed = stopped.expect("stopped") - started.expect("started");
    assert!(entries.contains(&GameOutputEntry {
        frame: 1,
        kind: GameOutputKind::TimerStop {
            cpu_cycles: elapsed / 7,
            master_clocks: elapsed
        }
    }));
}

#[test]
fn a_reset_a_power_cycle_and_a_load_forget_the_line_and_the_timer() {
    let idle = program(&[]);
    let other = MiniCartridgeBuilder::new()
        .with_size(0x80000)
        .with_title("ANOTHER PROGRAM")
        .with_instructions(0x400, &[0x60FE])
        .build();
    for what in [
        "the reset button",
        "a power cycle",
        "the ROM's load again",
        "another ROM's load",
        "a state's load",
    ] {
        let mut emu = machine(&idle);
        emu.run_frame();
        let state = emu.save_state();
        // A line begun and the timer started, then the machine replaced.
        write_control(&mut emu, &[0x9E41, 0x9F80]);
        emu.take_game_output();
        match what {
            "the reset button" => emu.reset(),
            "a power cycle" => emu.power_cycle(),
            "the ROM's load again" => emu.load_rom(&idle).expect("loads"),
            "another ROM's load" => emu.load_rom(&other).expect("loads"),
            _ => emu.load_state(&state, RomCheck::SameRom).expect("loads"),
        }
        write_control(&mut emu, &[0x9E00, 0x9F40]);
        assert!(
            !emu.game_output_pending(),
            "{what}: the line or the timer survived: {:?}",
            emu.take_game_output()
        );
    }
}

/// A state saved part of the way through a line holds none of it: the
/// machine that loads it is the saver, state for state, and records only
/// the rest of the line.
#[test]
fn a_savestate_holds_none_of_the_game_s_output() {
    let idle = program(&[]);
    let mut saver = machine(&idle);
    saver.run_frame();
    write_control(&mut saver, &[0x9E41, 0x9E42]);
    let state = saver.save_state();
    let mut loader = machine(&idle);
    loader
        .load_state(&state, RomCheck::SameRom)
        .expect("the save loads");
    assert_eq!(loader.state_hash(), saver.state_hash());
    for emu in [&mut saver, &mut loader] {
        write_control(emu, &[0x9E43, 0x9E00]);
    }
    assert_eq!(loader.state_hash(), saver.state_hash());
    assert!(loader.save_state() == saver.save_state());
    let text = |emu: &mut GenesisEmulator| {
        emu.take_game_output()
            .entries
            .iter()
            .filter_map(GameOutputEntry::text)
            .collect::<Vec<_>>()
    };
    assert_eq!(text(&mut saver), ["ABC"]);
    assert_eq!(text(&mut loader), ["C"]);
}
