//! The machine conformance suite (`retro_core::emulator::conformance`) on
//! the Mega Drive: a program that keys a PSG tone, then reads pad 1 forever
//! and adds what it reads into work RAM, its cartridge with battery RAM.

use retro_core::cpu::Addressable;
use retro_core::emulator::conformance::MachineUnderTest;
use retro_core::{Breakpoint, BreakpointType, EmulatorCore, ExecutionMode};
use sg1_core::GenesisEmulator;

mod helpers;
use helpers::MiniCartridgeBuilder;

/// Pad 1's buttons in `InputState::buttons` the program can see: the port
/// stays in its TH=1 phase, where B, C and the directions are.
const BTN_B: u32 = 1 << 4;
const BTN_C: u32 = 1 << 5;

/// ```text
/// 0x400: MOVE.B #$8F, $00C00011   ; tone 0, low four bits
///        MOVE.B #$03, $00C00011   ; tone 0, high bits
///        MOVE.B #$90, $00C00011   ; tone 0 at full volume
/// 0x418: MOVE.B $00A10003, D1     ; pad 1's data port
///        ADD.B  D1, $00FF0000     ; RAM[$FF0000] += D1
///        BRA.w  0x418
/// ```
fn program(title: &str) -> Vec<u8> {
    MiniCartridgeBuilder::new()
        .with_size(0x80000)
        .with_title(title)
        .with_sram(0x2000)
        .with_instructions(
            0x400,
            &[
                0x13FC, 0x008F, 0x00C0, 0x0011, // MOVE.B #$8F, $C00011
                0x13FC, 0x0003, 0x00C0, 0x0011, // MOVE.B #$03, $C00011
                0x13FC, 0x0090, 0x00C0, 0x0011, // MOVE.B #$90, $C00011
                0x1239, 0x00A1, 0x0003, // MOVE.B $A10003, D1
                0xD339, 0x00FF, 0x0000, // ADD.B D1, $FF0000
                0x6000, 0xFFF2, // BRA.w 0x418
            ],
        )
        .build()
}

fn rom() -> Vec<u8> {
    program("MACHINE CONFORMANCE")
}

fn other_rom() -> Vec<u8> {
    program("MACHINE CONFORMANCE B")
}

fn build() -> GenesisEmulator {
    let mut emu = GenesisEmulator::new();
    emu.load_rom(&rom()).expect("the program loads");
    emu.set_audio_enabled(true);
    emu.set_execution_mode(ExecutionMode::Running);
    emu
}

fn input(frame: u64) -> u32 {
    match frame {
        120..=239 => BTN_C,
        240..=359 => BTN_B,
        _ => 0,
    }
}

/// A 64 KiB VRAM fill started through the VDP's ports with the display
/// on, which streams for about four frames, a frame run, then a YM2612
/// register written: the frame ends with the fill in flight and the
/// YM2612 busy.
fn a_fill_in_flight_and_a_busy_ym2612(emu: &mut GenesisEmulator) {
    let bus = emu.bus_mut();
    for register in [0x8154, 0x8F01, 0x93FF, 0x94FF, 0x9780] {
        bus.write_word(0x00C0_0004, register);
    }
    bus.write_word(0x00C0_0004, 0x4000);
    bus.write_word(0x00C0_0004, 0x0080);
    bus.write_word(0x00C0_0000, 0x1234);
    emu.run_frame();
    assert!(
        emu.vdp().is_dma_active(),
        "the fill runs at the frame's end"
    );
    let ym = emu.ym2612_mut();
    ym.write_port(0, 0x30);
    ym.write_port(1, 0x71);
    assert!(ym.get_status() & 0x80 != 0, "the YM2612 is busy");
}

/// ```text
/// 0x400: MOVE.W #$8144, $00C00004   ; the display on, so the vertical
///                                   ; blanking flag comes and goes
/// 0x408: MOVE.W #$9F80, $00C00004   ; register 31: the timer started
///        MOVE.W #$9E41, $00C00004   ; register 30: a line, 'A'
///        MOVE.W #$9E00, $00C00004   ; its end
///        MOVE.W #$9F40, $00C00004   ; register 31: the timer stopped
///        MOVE.W #$9D00, $00C00004   ; register 29: a request to stop
/// 0x430: BTST   #3, $00C00005       ; wait for the vertical blanking
///        BEQ.s  0x430
/// 0x43A: BTST   #3, $00C00005       ; then for its end
///        BNE.s  0x43A
///        BRA.w  0x408
/// ```
///
/// A program that writes its output once at the start of every frame's
/// picture: the timer's start, the line `A`, the timer's stop and a request
/// to stop, as register writes to registers 31, 30 and 29, which the VDP
/// does not have.
fn output_writer() -> Vec<u8> {
    MiniCartridgeBuilder::new()
        .with_size(0x80000)
        .with_title("OUTPUT WRITER")
        .with_instructions(
            0x400,
            &[
                0x33FC, 0x8144, 0x00C0, 0x0004, // MOVE.W #$8144, $C00004
                0x33FC, 0x9F80, 0x00C0, 0x0004, // MOVE.W #$9F80, $C00004
                0x33FC, 0x9E41, 0x00C0, 0x0004, // MOVE.W #$9E41, $C00004
                0x33FC, 0x9E00, 0x00C0, 0x0004, // MOVE.W #$9E00, $C00004
                0x33FC, 0x9F40, 0x00C0, 0x0004, // MOVE.W #$9F40, $C00004
                0x33FC, 0x9D00, 0x00C0, 0x0004, // MOVE.W #$9D00, $C00004
                0x0839, 0x0003, 0x00C0, 0x0005, // BTST #3, $C00005
                0x67F6, // BEQ.s 0x430
                0x0839, 0x0003, 0x00C0, 0x0005, // BTST #3, $C00005
                0x66F6, // BNE.s 0x43A
                0x6000, 0xFFC2, // BRA.w 0x408
            ],
        )
        .build()
}

fn machine() -> MachineUnderTest<GenesisEmulator> {
    MachineUnderTest {
        build,
        rom,
        other_rom,
        input,
        work_ram: (0x00FF_0000, 16),
        drift_seconds: 30,
        extension_moment: Some(a_fill_in_flight_and_a_busy_ym2612),
        // The pad read at the top of the program's loop.
        mid_frame_stop: Breakpoint {
            address: 0x418,
            bp_type: BreakpointType::execute(),
            cpu_id: Some(0),
            condition: None,
        },
        game_output_rom: Some(output_writer),
    }
}

retro_core::emulator_conformance_tests!(machine());
