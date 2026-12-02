//! Registers 29 to 31, which the VDP does not have: the exact control-port
//! words a game writes its output with, and the entries the VDP records of
//! them.

use retro_core::debug::{GameOutputEntry, GameOutputKind};

use super::*;

const CONTROL: u32 = 0xC0_0004;

/// A VDP drawing frame `frame`.
fn vdp_in_frame(frame: u64) -> Vdp {
    let mut vdp = Vdp::new();
    vdp.set_frame_being_drawn(frame);
    vdp
}

fn write(vdp: &mut Vdp, words: &[u16]) {
    for &word in words {
        vdp.write_word_port(CONTROL, word);
    }
}

fn entries(vdp: &mut Vdp) -> Vec<GameOutputEntry> {
    let take = vdp.game_output_mut().take();
    assert_eq!(take.dropped, 0);
    take.entries
}

fn entry(frame: u64, kind: GameOutputKind) -> GameOutputEntry {
    GameOutputEntry { frame, kind }
}

fn text(frame: u64, bytes: &[u8]) -> GameOutputEntry {
    entry(frame, GameOutputKind::Text(bytes.to_vec()))
}

/// The words of a line `text`: `$9E00 | c` for each byte, then `$9E00`; no
/// word for an empty text.
fn line_words(text: &[u8]) -> Vec<u16> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut words: Vec<u16> = text.iter().map(|&c| 0x9E00 | u16::from(c)).collect();
    words.push(0x9E00);
    words
}

#[test]
fn a_new_vdp_holds_no_output() {
    assert!(!Vdp::new().game_output().pending());
}

#[test]
fn each_write_to_register_30_is_a_character_and_a_zero_ends_the_line() {
    let mut vdp = vdp_in_frame(7);
    write(&mut vdp, &line_words(b"Hello"));
    assert_eq!(entries(&mut vdp), vec![text(7, b"Hello")]);
}

#[test]
fn a_zero_with_no_character_before_it_writes_nothing() {
    let mut vdp = vdp_in_frame(1);
    write(&mut vdp, &line_words(b""));
    write(&mut vdp, &[0x9E00, 0x9E00]);
    assert!(!vdp.game_output().pending());
}

#[test]
fn eight_hex_digits_and_a_zero_are_a_line_of_eight_characters() {
    let mut vdp = vdp_in_frame(3);
    // The digits of 0x1234ABCD, most significant first, then the line's
    // end.
    write(
        &mut vdp,
        &[
            0x9E31, 0x9E32, 0x9E33, 0x9E34, 0x9E41, 0x9E42, 0x9E43, 0x9E44, 0x9E00,
        ],
    );
    assert_eq!(entries(&mut vdp), vec![text(3, b"1234ABCD")]);
}

#[test]
fn a_line_keeps_every_byte_and_its_first_256() {
    let mut vdp = vdp_in_frame(2);
    let long: Vec<u8> = (0..300).map(|i| b'0' + (i % 10) as u8).collect();
    write(&mut vdp, &line_words(&long));
    write(&mut vdp, &line_words(&[0x09, 0x0A, 0x7F, 0xE9, 0xFF]));
    assert_eq!(
        entries(&mut vdp),
        vec![
            text(2, &long[..256]),
            text(2, &[0x09, 0x0A, 0x7F, 0xE9, 0xFF])
        ]
    );
}

#[test]
fn any_write_to_register_29_asks_to_stop() {
    let mut vdp = vdp_in_frame(9);
    write(&mut vdp, &[0x9D00, 0x9D55]);
    assert_eq!(
        entries(&mut vdp),
        vec![
            entry(9, GameOutputKind::Halt),
            entry(9, GameOutputKind::Halt)
        ]
    );
}

#[test]
fn the_timer_counts_the_68000_s_cycles_between_its_start_and_its_stop() {
    let mut vdp = vdp_in_frame(4);
    vdp.note_port_cycle(1_000);
    write(&mut vdp, &[0x9F80]);
    vdp.set_frame_being_drawn(5);
    vdp.note_port_cycle(1_036);
    write(&mut vdp, &[0x9F40]);
    assert_eq!(
        entries(&mut vdp),
        vec![
            entry(4, GameOutputKind::TimerStart),
            entry(
                5,
                GameOutputKind::TimerStop {
                    cpu_cycles: 36,
                    master_clocks: 252
                }
            ),
        ]
    );
}

#[test]
fn a_stop_with_no_timer_running_and_other_values_write_nothing() {
    let mut vdp = vdp_in_frame(1);
    write(&mut vdp, &[0x9F40, 0x9F00, 0x9FC0, 0x9F01]);
    assert!(!vdp.game_output().pending());
}

#[test]
fn the_second_word_of_a_command_is_no_register_write() {
    let mut vdp = vdp_in_frame(1);
    // `$4000` begins a VRAM write: the word after it completes the
    // command, whatever its bits.
    write(&mut vdp, &[0x4000, 0x9E41, 0x9E00]);
    assert!(!vdp.game_output().pending());
    write(&mut vdp, &line_words(b"A"));
    assert_eq!(entries(&mut vdp), vec![text(1, b"A")]);
}

#[test]
fn registers_29_to_31_are_written_in_mode_4_too() {
    let mut vdp = vdp_in_frame(1);
    write(&mut vdp, &[0x8100]);
    assert_eq!(vdp.registers[1] & 0x04, 0, "mode 4");
    write(&mut vdp, &line_words(b"M4"));
    write(&mut vdp, &[0x9D00]);
    assert_eq!(
        entries(&mut vdp),
        vec![text(1, b"M4"), entry(1, GameOutputKind::Halt)]
    );
}

#[test]
fn registers_29_to_31_set_no_register_of_the_vdp() {
    let mut vdp = vdp_in_frame(1);
    let registers = vdp.registers;
    write(&mut vdp, &line_words(b"R"));
    write(&mut vdp, &[0x9D00, 0x9F80, 0x9F40]);
    assert_eq!(vdp.registers, registers);
}

#[test]
fn a_reset_and_a_load_forget_the_line_the_timer_and_the_entries() {
    let state = Vdp::new().to_savestate();
    for what in ["a reset", "a load"] {
        let mut vdp = vdp_in_frame(1);
        write(&mut vdp, &line_words(b"waiting"));
        vdp.note_port_cycle(10);
        write(&mut vdp, &[0x9F80, 0x9E41]);
        if what == "a reset" {
            vdp.reset();
        } else {
            vdp.from_savestate(&state);
        }
        assert!(!vdp.game_output().pending(), "{what}: the entries");
        vdp.note_port_cycle(20);
        write(&mut vdp, &[0x9F40, 0x9E00]);
        assert!(
            !vdp.game_output().pending(),
            "{what}: the line and the timer"
        );
    }
}

#[test]
fn the_game_s_output_is_in_no_savestate() {
    let mut written = vdp_in_frame(1);
    write(&mut written, &line_words(b"saved?"));
    write(&mut written, &[0x9E41]);
    // A VDP whose last control word was the same register write, with
    // nothing recorded.
    let mut quiet = vdp_in_frame(1);
    write(&mut quiet, &[0x9E41]);
    let state = |vdp: &Vdp| format!("{:?}", vdp.to_savestate());
    assert_eq!(state(&written), state(&quiet));
}
