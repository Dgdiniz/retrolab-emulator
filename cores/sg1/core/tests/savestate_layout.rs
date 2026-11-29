//! Every savestate layout this core has written keeps loading.
//!
//! A savestate is bincode inside zstd, and bincode reads every field of a
//! struct in order: a field added, removed or moved anywhere in the layout
//! makes every savestate written before unreadable, and `#[serde(default)]`
//! does not help. Players keep their savestates for months, so a change of
//! layout needs a reader for the old one before it ships.
//!
//! `tests/fixtures/savestate-layout/` holds one savestate per layout version,
//! each of the same program, built below and never changed: it sets two data
//! registers, a long word of work RAM, two VDP registers and the first colour
//! of CRAM, then loops on itself. This test loads every file there into an
//! emulator holding that program and checks those values, so a layout that
//! cannot read an older savestate fails here instead of on a player's
//! computer.
//!
//! A new layout takes a new version (`SAVE_STATE_VERSION`) and a reader for
//! the old one; then `SG1_SAVESTATE_LAYOUT_RECORD=1` writes the new version's
//! file. It never writes over a version that already has one.
//!
//! The extension after the payload (`sg1_core::savestate::GenesisExtension`)
//! has a file of its own for each of its versions, `sg1-v3-ext1.state` and
//! on, of a second program: a fill in flight, the YM2612 busy and the
//! frame stopped part of the way through when the state was taken. The
//! second test loads each, and reads it the way a build before the
//! extension does, which must find the same payload and stop there.

use std::fs;
use std::path::{Path, PathBuf};

use retro_core::frame::run_frame_on;
use retro_core::savestate::{
    deserialize_compressed, state_hash_of, RomCheck, SavestateExtension, SavestatePayload,
};
use retro_core::ExecutionTier;
use retro_core::{Breakpoint, BreakpointType, DebuggerCore, EmulatorCore, ExecutionMode};
use sg1_core::savestate::{GenesisExtension, SystemSaveState, SAVE_STATE_VERSION};
use sg1_core::system::GenesisEmulator;

/// Where the program's loop is: the PC a savestate of it holds.
const LOOP_ADDRESS: u32 = 0x0000_0238;

/// The frames run before a savestate is written.
const FRAMES: u64 = 2;

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/savestate-layout")
}

/// The program every fixture holds. Its bytes are the savestate's ROM hash,
/// so they must never change.
fn program_rom() -> Vec<u8> {
    let mut rom = vec![0xFF_u8; 0x400];
    rom[0x000..0x004].copy_from_slice(&0x00FF_FE00_u32.to_be_bytes()); // SSP, in work RAM
    rom[0x004..0x008].copy_from_slice(&0x0000_0200_u32.to_be_bytes()); // PC

    let header = &mut rom[0x100..0x200];
    header[0x00..0x10].copy_from_slice(b"SEGA MEGA DRIVE ");
    header[0x10..0x20].copy_from_slice(b"(C)TEST 2026.NOV");
    let mut title = [b' '; 48];
    title[..16].copy_from_slice(b"SAVESTATE LAYOUT");
    header[0x20..0x50].copy_from_slice(&title);
    header[0x50..0x80].copy_from_slice(&title);
    header[0x80..0x8E].copy_from_slice(b"GM 00000000-00");
    header[0x8E..0x90].copy_from_slice(&[0x00, 0x00]);
    header[0x90..0xA0].copy_from_slice(b"J               ");
    header[0xA0..0xA4].copy_from_slice(&0x0000_0000_u32.to_be_bytes()); // ROM start
    header[0xA4..0xA8].copy_from_slice(&0x0000_03FF_u32.to_be_bytes()); // ROM end
    header[0xA8..0xAC].copy_from_slice(&0x00FF_0000_u32.to_be_bytes()); // RAM start
    header[0xAC..0xB0].copy_from_slice(&0x00FF_FFFF_u32.to_be_bytes()); // RAM end
    header[0xB0..0xF0].fill(b' ');
    header[0xF0..0x100].copy_from_slice(b"JUE             ");

    #[rustfmt::skip]
    let code: [u8; 58] = [
        0x20, 0x3C, 0x11, 0x22, 0x33, 0x44,             // MOVE.L #$11223344,D0
        0x22, 0x3C, 0x55, 0x66, 0x77, 0x88,             // MOVE.L #$55667788,D1
        0x23, 0xFC, 0xCA, 0xFE, 0xBA, 0xBE,             // MOVE.L #$CAFEBABE,
        0x00, 0xFF, 0x00, 0x10,                         //        ($00FF0010).L
        0x33, 0xFC, 0x8F, 0x02, 0x00, 0xC0, 0x00, 0x04, // MOVE.W #$8F02,($C00004).L: auto-increment 2
        0x33, 0xFC, 0x81, 0x44, 0x00, 0xC0, 0x00, 0x04, // MOVE.W #$8144,($C00004).L: display on, no VINT
        0x23, 0xFC, 0xC0, 0x00, 0x00, 0x00,             // MOVE.L #$C0000000,
        0x00, 0xC0, 0x00, 0x04,                         //        ($C00004).L: CRAM write at 0
        0x33, 0xFC, 0x0E, 0xEE, 0x00, 0xC0, 0x00, 0x00, // MOVE.W #$0EEE,($C00000).L
        0x60, 0xFE,                                     // BRA *, at LOOP_ADDRESS
    ];
    rom[0x200..0x200 + code.len()].copy_from_slice(&code);
    rom
}

fn emulator_with_program() -> GenesisEmulator {
    let mut emu = GenesisEmulator::new();
    emu.load_rom(&program_rom()).expect("the program loads");
    emu
}

/// The values the program leaves, checked on a machine restored from a
/// savestate of it.
fn assert_holds_the_program_state(emu: &GenesisEmulator, file: &str) {
    let cpu = emu.cpu();
    assert_eq!(cpu.pc, LOOP_ADDRESS, "{file}: PC");
    assert_eq!(cpu.d[0], 0x1122_3344, "{file}: D0");
    assert_eq!(cpu.d[1], 0x5566_7788, "{file}: D1");
    assert_eq!(cpu.a[7], 0x00FF_FE00, "{file}: A7");
    let ram = emu.bus().memory().work_ram.as_slice();
    assert_eq!(
        &ram[0x10..0x14],
        &[0xCA, 0xFE, 0xBA, 0xBE],
        "{file}: work RAM"
    );
    let registers = emu.vdp().registers();
    assert_eq!(registers[1], 0x44, "{file}: VDP register 1");
    assert_eq!(registers[15], 0x02, "{file}: VDP register 15");
    assert_eq!(emu.vdp().get_cram()[0], 0x0EEE, "{file}: CRAM 0");
    assert_eq!(emu.frame_count(), FRAMES, "{file}: frame count");
}

#[test]
fn the_program_reaches_its_loop_with_its_values() {
    let mut emu = emulator_with_program();
    for _ in 0..FRAMES {
        run_frame_on(&mut emu, ExecutionTier::Play);
    }
    assert_holds_the_program_state(&emu, "a fresh run");
}

#[test]
fn every_savestate_layout_written_keeps_loading() {
    let dir = fixture_dir();
    if std::env::var_os("SG1_SAVESTATE_LAYOUT_RECORD").is_some() {
        let path = dir.join(format!("sg1-v{SAVE_STATE_VERSION}.state"));
        assert!(
            !path.exists(),
            "{} exists: a layout is written once, and a new layout takes a new version",
            path.display()
        );
        let mut emu = emulator_with_program();
        for _ in 0..FRAMES {
            run_frame_on(&mut emu, ExecutionTier::Play);
        }
        fs::create_dir_all(&dir).expect("the fixture folder");
        fs::write(&path, emu.save_state()).expect("the fixture is written");
        return;
    }

    let files: Vec<PathBuf> = fixtures(&dir)
        .into_iter()
        .filter(|path| !is_extension_fixture(path))
        .collect();
    assert!(
        files
            .iter()
            .any(|path| path.ends_with(format!("sg1-v{SAVE_STATE_VERSION}.state"))),
        "no savestate of the current layout (version {SAVE_STATE_VERSION}) in {}: \
         write one with SG1_SAVESTATE_LAYOUT_RECORD=1",
        dir.display()
    );

    for path in files {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let bytes = fs::read(&path).expect("the fixture reads");
        let mut emu = emulator_with_program();
        emu.load_state(&bytes, RomCheck::SameRom)
            .unwrap_or_else(|e| panic!("{name} no longer loads: {e}"));
        assert_holds_the_program_state(&emu, &name);
    }
}

/// Every savestate in the fixture folder, sorted.
fn fixtures(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| entry.expect("a fixture entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "state"))
        .collect();
    files.sort();
    files
}

/// Whether a fixture is of the extension's program.
fn is_extension_fixture(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().contains("-ext"))
}

fn put_words(rom: &mut [u8], at: usize, words: &[u16]) {
    for (i, word) in words.iter().enumerate() {
        rom[at + 2 * i..at + 2 * i + 2].copy_from_slice(&word.to_be_bytes());
    }
}

/// The extension's program's stop: its loop's `ADDQ.B`, right after the
/// write that makes the YM2612 busy.
const STOP: u32 = 0x0000_0254;

/// The extension's program: a 64 KiB VRAM fill started with the display
/// on (it streams for about four frames), then the YM2612 written again
/// and again. Its bytes are the savestate's ROM hash, so they must never
/// change.
fn extension_program_rom() -> Vec<u8> {
    let mut rom = vec![0u8; 0x20000];
    put_words(&mut rom, 0, &[0x00FF, 0xFE00, 0x0000, 0x0200]);
    rom[0x100..0x110].copy_from_slice(b"SEGA MEGA DRIVE ");
    rom[0x120..0x138].copy_from_slice(b"SAVESTATE EXTENSION     ");
    rom[0x1A0..0x1A8].copy_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0xFF, 0xFF]);
    #[rustfmt::skip]
    let code: &[u16] = &[
        0x46FC, 0x2700,                 // $200 MOVE.W #$2700,SR
        0x41F9, 0x00C0, 0x0004,         // $204 LEA $C00004,A0
        0x30BC, 0x8154,                 // $20A register 1: display on, DMA on, mode 5
        0x30BC, 0x8F01,                 // $20E register 15: auto-increment 1
        0x30BC, 0x93FF,                 // $212 register 19
        0x30BC, 0x94FF,                 // $216 register 20: length $FFFF
        0x30BC, 0x9780,                 // $21A register 23: fill
        0x20BC, 0x4000, 0x0080,         // $21E MOVE.L #$40000080,(A0): VRAM at 0, DMA
        0x33FC, 0x1234, 0x00C0, 0x0000, // $224 MOVE.W #$1234,$C00000: the fill starts
        0x33FC, 0x0100, 0x00A1, 0x1100, // $22C MOVE.W #$0100,$A11100: the Z80's bus
        0x33FC, 0x0100, 0x00A1, 0x1200, // $234 MOVE.W #$0100,$A11200: Z80 out of reset
        0x0839, 0x0000, 0x00A1, 0x1100, // $23C wait: BTST #0,$A11100
        0x66F6,                         // $244 BNE.S wait
        0x4BF9, 0x00A0, 0x4000,         // $246 LEA $A04000,A5
        0x1ABC, 0x0030,                 // $24C loop: MOVE.B #$30,(A5)
        0x1B40, 0x0001,                 // $250 MOVE.B D0,1(A5): the YM2612 busy
        0x5200,                         // $254 ADDQ.B #1,D0
        0x60F4,                         // $256 BRA.S loop
    ];
    put_words(&mut rom, 0x200, code);
    rom
}

/// The extension's program after a frame, stopped at its loop's
/// `ADDQ.B` part of the way through the next one, just after a write to
/// the YM2612.
fn stopped_holding_the_extension() -> GenesisEmulator {
    let mut emu = GenesisEmulator::new();
    emu.load_rom(&extension_program_rom())
        .expect("the program loads");
    emu.set_execution_mode(ExecutionMode::Running);
    run_frame_on(&mut emu, ExecutionTier::Play);
    emu.debugger().add_breakpoint(Breakpoint {
        address: STOP,
        bp_type: BreakpointType::execute(),
        cpu_id: Some(0),
        condition: None,
    });
    for _ in 0..200 {
        emu.set_execution_mode(ExecutionMode::Running);
        emu.run_frame();
    }
    assert_eq!(
        emu.execution_mode(),
        ExecutionMode::Paused,
        "stopped at the loop"
    );
    emu
}

/// What a load holds of `extension`, less what it does not read back as
/// written: in the frame stopped part of the way through, the credits of
/// the sound clock, which a load derives from the master clock, and the
/// Z80's target, which this build writes as the cycles the Z80 ran (a
/// build that counted them within the line wrote its own); and the
/// chips' samples made at the host's rate, which a build that made them
/// wrote and this one, which keeps the chips' records of the frame
/// instead, does not read.
fn less_what_a_load_derives(mut extension: GenesisExtension) -> GenesisExtension {
    if let Some(frame) = extension.frame.as_mut() {
        frame.psg_credit = 0;
        frame.z80_credit = 0;
        frame.z80_target = 0;
    }
    extension.ym2612.samples.clear();
    extension.psg.samples.clear();
    extension
}

#[test]
fn every_extension_written_keeps_loading_and_older_builds_read_past_it() {
    let dir = fixture_dir();
    let version = <GenesisExtension as SavestateExtension>::VERSION;
    let current = format!("sg1-v{SAVE_STATE_VERSION}-ext{version}.state");
    if std::env::var_os("SG1_SAVESTATE_LAYOUT_RECORD").is_some() {
        let path = dir.join(&current);
        if !path.exists() {
            let mut emu = stopped_holding_the_extension();
            fs::write(&path, emu.save_state()).expect("the fixture is written");
        }
        return;
    }

    let files: Vec<PathBuf> = fixtures(&dir)
        .into_iter()
        .filter(|path| is_extension_fixture(path))
        .collect();
    assert!(
        files.iter().any(|path| path.ends_with(&current)),
        "no savestate of the current extension in {}: write one with \
         SG1_SAVESTATE_LAYOUT_RECORD=1",
        dir.display()
    );
    for path in files {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let bytes = fs::read(&path).expect("the fixture reads");
        let (payload, extension) = SystemSaveState::open(&bytes, None, RomCheck::AnyRom)
            .unwrap_or_else(|e| panic!("{name} no longer opens: {e}"));
        assert!(extension.vdp.fill.is_some(), "{name}: the fill in flight");
        assert!(extension.ym2612.busy > 0, "{name}: the YM2612 busy");
        assert!(extension.frame.is_some(), "{name}: the frame in progress");
        // A build before the extension reads the envelope alone: the same
        // payload, the bytes after it left unread.
        let older = deserialize_compressed::<SystemSaveState>(&bytes)
            .unwrap_or_else(|e| panic!("{name}: a build before the extension cannot read it: {e}"));
        let none = GenesisExtension::default();
        assert_eq!(
            state_hash_of(&older.payload, &none),
            state_hash_of(&payload, &none),
            "{name}: the payload a build before the extension reads"
        );

        let mut emu = GenesisEmulator::new();
        emu.load_rom(&extension_program_rom())
            .expect("the program loads");
        emu.load_state(&bytes, RomCheck::SameRom)
            .unwrap_or_else(|e| panic!("{name} no longer loads: {e}"));
        let held = emu.savestate_extension();
        let master_cycles = payload.timing.master_cycles;
        let credit = Some((master_cycles * 7 % 15) as u32);
        assert_eq!(
            held.frame.as_ref().map(|frame| frame.psg_credit),
            credit,
            "{name}: the PSG's credit, derived from the master clock"
        );
        assert_eq!(
            held.frame.as_ref().map(|frame| frame.z80_credit),
            credit,
            "{name}: the Z80's credit, the same clock's"
        );
        assert_eq!(
            held.frame.as_ref().map(|frame| frame.z80_target),
            held.frame.as_ref().map(|frame| frame.z80_executed),
            "{name}: the Z80's target, the cycles it ran"
        );
        assert_eq!(
            less_what_a_load_derives(held),
            less_what_a_load_derives(extension.clone()),
            "{name}: what the load holds"
        );
        assert_eq!(emu.cpu().pc, STOP, "{name}: the stop");
        // The frame goes on to its end, and the fill with it.
        let frames = emu.frame_count();
        let filled = |emu: &GenesisEmulator| {
            emu.vdp()
                .get_vram()
                .iter()
                .filter(|&&byte| byte == 0x12)
                .count()
        };
        let before = filled(&emu);
        emu.set_execution_mode(ExecutionMode::Running);
        emu.run_frame();
        assert_eq!(emu.frame_count(), frames + 1, "{name}: the frame ended");
        assert!(filled(&emu) > before, "{name}: the fill went on");
    }
}

/// The extension's fifth set, the YM2612's internal state, in the fixture
/// of its version: the program keys nothing, starts no CSM and writes no
/// frequency or DAC bit, so the set holds the frequency latches the
/// power-on leaves (known, 0) and the rest at its none. A build before the
/// set reads the extension as its fourth: the same fields, in the same
/// order, and leaves the fifth set's bytes after them unread.
#[test]
fn the_fifth_set_holds_the_ym2612_s_state_and_a_fourth_set_build_reads_past_it() {
    use sg1_core::psg::PsgLevels;
    use sg1_core::savestate::{
        GenesisFrameState, PsgExtension, VdpExtension, Ym2612Extension, Ym2612Internals,
    };
    use sg1_core::ym2612::YmLevels;

    let bytes = fs::read(fixture_dir().join("sg1-v3-ext5.state")).expect("the fixture reads");
    let (_, extension) =
        SystemSaveState::open(&bytes, None, RomCheck::AnyRom).expect("the fixture opens");
    assert_eq!(
        extension.ym2612_internals,
        Ym2612Internals {
            frequency_latch: Some(0),
            ch3_frequency_latch: Some(0),
            ..Ym2612Internals::default()
        }
    );

    // The extension's bytes follow the envelope's: its version, then its
    // fields.
    let envelope = deserialize_compressed::<SystemSaveState>(&bytes).expect("the envelope reads");
    let decompressed = zstd::decode_all(&bytes[4..]).expect("the state decompresses");
    let end = bincode::serialized_size(&envelope).expect("the envelope's size") as usize;
    let rest = &decompressed[end..];
    let version: u32 = bincode::deserialize(rest).expect("the extension's version");
    assert_eq!(version, 5);
    type FourthSet = (
        VdpExtension,
        Ym2612Extension,
        PsgExtension,
        u64,
        Option<GenesisFrameState>,
        i64,
        Vec<(u64, PsgLevels)>,
        Vec<(u64, YmLevels)>,
    );
    let fourth: FourthSet = retro_core::savestate::read_extension_part(&rest[4..])
        .expect("a build before the fifth set reads the extension");
    assert_eq!(fourth.0, extension.vdp);
    assert_eq!(fourth.1, extension.ym2612);
    assert_eq!(fourth.2, extension.psg);
    assert_eq!(fourth.3, extension.z80_bus_grant);
    assert_eq!(fourth.4, extension.frame);
    assert_eq!(fourth.5, extension.z80_lead);
    assert_eq!(fourth.6, extension.psg_output);
    assert_eq!(fourth.7, extension.ym2612_output);
}

/// The samples the host gets from the frame after `bytes` are loaded into a
/// machine holding the program, its sound on.
fn one_frame_after_loading(bytes: &[u8]) -> usize {
    let mut emu = emulator_with_program();
    emu.load_state(bytes, RomCheck::AnyRom)
        .expect("the state loads");
    emu.set_audio_enabled(true);
    let _ = emu.get_audio_samples();
    run_frame_on(&mut emu, ExecutionTier::Play);
    emu.get_audio_samples().len()
}

/// A state an older build saved after its sound had been off a while. Such
/// a build held its chips and its sample converter still while the sound
/// was off: the state holds the converter where the sound went off, and
/// each chip counting every input clock it received since its last write.
/// Loaded, the chips keep only their place in a tick or a sample, and the
/// frame after queues one frame of sound, as from the state this build
/// saves.
#[test]
fn a_state_an_older_build_saved_with_the_sound_off_queues_one_frame() {
    let mut saver = emulator_with_program();
    for _ in 0..20 {
        run_frame_on(&mut saver, ExecutionTier::Play);
    }
    let bytes = saver.save_state();
    let (mut payload, extension) =
        SystemSaveState::open(&bytes, None, RomCheck::AnyRom).expect("the state opens");
    let master = payload.timing.master_cycles;
    payload.timing.audio_enabled = false;
    payload.timing.audio_rate_converter.reference_cycles = master - 2_000_000;
    payload.ym2612.clock_accumulator = 2_000_000.0;
    payload.psg.clock_accumulator = 1_500_000.0;
    payload.psg.internal_clock_accumulator = 3.0;
    let older = payload.seal(&extension, "", 0).expect("the state seals");

    let mut loaded = emulator_with_program();
    loaded
        .load_state(&older, RomCheck::AnyRom)
        .expect("the state loads");
    let (held, _) = SystemSaveState::open(&loaded.save_state(), None, RomCheck::AnyRom)
        .expect("the state opens");
    assert!(
        held.ym2612.clock_accumulator < 144.0,
        "the YM2612's clocks not made into samples: {}",
        held.ym2612.clock_accumulator
    );
    assert!(
        held.psg.internal_clock_accumulator < 16.0,
        "the PSG's clocks not ticked: {}",
        held.psg.internal_clock_accumulator
    );
    assert_eq!(
        held.timing.audio_rate_converter.reference_cycles, master,
        "the converter goes on from the state's present"
    );

    let one_frame = one_frame_after_loading(&bytes);
    let after_older = one_frame_after_loading(&older);
    assert!(one_frame > 0);
    assert!(
        after_older.abs_diff(one_frame) <= 2,
        "{after_older} samples after the older state, {one_frame} after this build's"
    );
}
