//! Unit tests for the [`Spc700`] register file, helper accessors,
//! and the `retro_core::cpu` trait impls (`Clockable`, `Resettable`).
//!
//! These tests use a minimal in-memory bus so they can run without
//! the SNES address map. Bus-driven scenarios (full instruction
//! execution) live in `tests/singlestep_runner.rs`; the few here pin the
//! cycles of the stores and of an indexed read.

use retro_core::cpu::{Addressable, Clockable, Resettable};

use super::instructions::{FLAG_C, FLAG_H, FLAG_N, FLAG_P, FLAG_V, FLAG_Z};
use super::interrupts::RESET_VECTOR;
use super::Spc700;

/// Minimal 64 KiB linear bus used by the helper tests. Reads/writes
/// are unchecked because the address space is exactly `u16`.
struct TinyBus {
    ram: [u8; 0x10000],
}

impl TinyBus {
    fn new() -> Self {
        Self { ram: [0; 0x10000] }
    }
}

impl Addressable for TinyBus {
    fn read(&mut self, addr: u32) -> u8 {
        self.ram[(addr & 0xFFFF) as usize]
    }

    fn write(&mut self, addr: u32, value: u8) {
        self.ram[(addr & 0xFFFF) as usize] = value;
    }
}

// -- Register-pair helpers ------------------------------------------------

#[test]
fn ya_packs_y_high_a_low() {
    let mut cpu = Spc700::new();
    cpu.y = 0xAB;
    cpu.a = 0xCD;
    assert_eq!(cpu.ya(), 0xABCD);
}

#[test]
fn set_ya_splits_into_y_and_a() {
    let mut cpu = Spc700::new();
    cpu.set_ya(0x1234);
    assert_eq!(cpu.y, 0x12);
    assert_eq!(cpu.a, 0x34);
}

// -- Direct-page base / stack address -------------------------------------

#[test]
fn dp_base_follows_psw_p() {
    let mut cpu = Spc700::new();
    cpu.psw = 0;
    assert_eq!(cpu.dp_base(), 0x0000);

    cpu.set_flag(FLAG_P, true);
    assert_eq!(cpu.dp_base(), 0x0100);

    cpu.set_flag(FLAG_P, false);
    assert_eq!(cpu.dp_base(), 0x0000);
}

#[test]
fn stack_addr_lives_in_page_one() {
    let mut cpu = Spc700::new();
    cpu.sp = 0x42;
    assert_eq!(cpu.stack_addr(), 0x0142);

    cpu.sp = 0xFF;
    assert_eq!(cpu.stack_addr(), 0x01FF);

    cpu.sp = 0x00;
    assert_eq!(cpu.stack_addr(), 0x0100);
}

// -- Push / pull byte -----------------------------------------------------

#[test]
fn push_writes_then_decrements_sp() {
    let mut cpu = Spc700::new();
    cpu.sp = 0xFF;
    let mut bus = TinyBus::new();

    cpu.push_byte(&mut bus, 0xAB);
    assert_eq!(bus.read(0x01FF), 0xAB);
    assert_eq!(cpu.sp, 0xFE);

    cpu.push_byte(&mut bus, 0xCD);
    assert_eq!(bus.read(0x01FE), 0xCD);
    assert_eq!(cpu.sp, 0xFD);
}

#[test]
fn push_wraps_through_zero() {
    let mut cpu = Spc700::new();
    cpu.sp = 0x00;
    let mut bus = TinyBus::new();

    cpu.push_byte(&mut bus, 0x77);
    assert_eq!(bus.read(0x0100), 0x77);
    assert_eq!(cpu.sp, 0xFF, "SP must wrap from 0x00 to 0xFF on push");
}

#[test]
fn pull_increments_sp_then_reads() {
    let mut cpu = Spc700::new();
    cpu.sp = 0xFD;
    let mut bus = TinyBus::new();
    bus.write(0x01FE, 0x11);
    bus.write(0x01FF, 0x22);

    let first = cpu.pull_byte(&mut bus);
    assert_eq!(first, 0x11);
    assert_eq!(cpu.sp, 0xFE);

    let second = cpu.pull_byte(&mut bus);
    assert_eq!(second, 0x22);
    assert_eq!(cpu.sp, 0xFF);
}

#[test]
fn pull_wraps_at_top_of_page() {
    let mut cpu = Spc700::new();
    cpu.sp = 0xFF;
    let mut bus = TinyBus::new();
    bus.write(0x0100, 0x42);

    let v = cpu.pull_byte(&mut bus);
    assert_eq!(v, 0x42);
    assert_eq!(cpu.sp, 0x00, "SP must wrap from 0xFF to 0x00 on pull");
}

// -- Flag helpers ---------------------------------------------------------

#[test]
fn flag_get_and_set_are_independent_bits() {
    let mut cpu = Spc700::new();
    cpu.psw = 0;
    cpu.set_flag(FLAG_C, true);
    cpu.set_flag(FLAG_N, true);

    assert!(cpu.get_flag(FLAG_C));
    assert!(cpu.get_flag(FLAG_N));
    assert!(!cpu.get_flag(FLAG_Z));
    assert!(!cpu.get_flag(FLAG_V));

    cpu.set_flag(FLAG_C, false);
    assert!(!cpu.get_flag(FLAG_C));
    assert!(cpu.get_flag(FLAG_N), "Clearing C must not clear N");
}

#[test]
fn update_nz_u8_handles_zero_negative_and_positive() {
    let mut cpu = Spc700::new();
    cpu.psw = FLAG_H | FLAG_P;

    cpu.update_nz_u8(0);
    assert!(cpu.get_flag(FLAG_Z));
    assert!(!cpu.get_flag(FLAG_N));
    assert!(cpu.get_flag(FLAG_H), "update_nz must not touch H");
    assert!(cpu.get_flag(FLAG_P), "update_nz must not touch P");

    cpu.update_nz_u8(0x80);
    assert!(!cpu.get_flag(FLAG_Z));
    assert!(cpu.get_flag(FLAG_N));

    cpu.update_nz_u8(0x7F);
    assert!(!cpu.get_flag(FLAG_Z));
    assert!(!cpu.get_flag(FLAG_N));
}

#[test]
fn update_nz_u16_uses_bit_15_for_negative() {
    let mut cpu = Spc700::new();

    cpu.update_nz_u16(0);
    assert!(cpu.get_flag(FLAG_Z));
    assert!(!cpu.get_flag(FLAG_N));

    cpu.update_nz_u16(0x8000);
    assert!(!cpu.get_flag(FLAG_Z));
    assert!(cpu.get_flag(FLAG_N));

    cpu.update_nz_u16(0x7FFF);
    assert!(!cpu.get_flag(FLAG_Z));
    assert!(!cpu.get_flag(FLAG_N));

    cpu.update_nz_u16(0x00FF);
    assert!(
        !cpu.get_flag(FLAG_N),
        "Low-byte bit 7 must not drive N for u16"
    );
}

// -- retro_core::cpu trait impls ------------------------------------------

#[test]
fn clockable_returns_zero_sentinel() {
    let mut cpu = Spc700::new();
    let before = cpu.cycles_executed;
    let consumed = cpu.clock(42);
    assert_eq!(
        consumed, 0,
        "Clockable on SPC700 is a sentinel (see lib.rs)"
    );
    assert_eq!(
        cpu.cycles_executed, before,
        "clock() must not mutate cycles_executed"
    );
}

#[test]
fn resettable_reinits_registers_without_bus() {
    let mut cpu = Spc700::new();
    cpu.a = 0xAA;
    cpu.x = 0xBB;
    cpu.y = 0xCC;
    cpu.sp = 0x00;
    cpu.pc = 0x1234;
    cpu.psw = 0xFF;
    cpu.cycles_executed = 999_999;

    cpu.reset();

    assert_eq!(cpu.a, 0);
    assert_eq!(cpu.x, 0);
    assert_eq!(cpu.y, 0);
    assert_eq!(cpu.sp, 0xEF);
    assert_eq!(cpu.psw, 0x02);
    assert_eq!(cpu.cycles_executed, 0);
    assert_eq!(
        cpu.pc, 0xFFC0,
        "Resettable::reset must leave PC at the IPL entry"
    );
}

#[test]
fn reset_with_bus_honours_vector() {
    let mut cpu = Spc700::new();
    let mut bus = TinyBus::new();
    bus.write(RESET_VECTOR as u32, 0x34);
    bus.write((RESET_VECTOR + 1) as u32, 0x12);

    cpu.reset_with_bus(&mut bus);

    assert_eq!(cpu.pc, 0x1234);
    assert_eq!(cpu.sp, 0xEF);
    assert_eq!(cpu.psw, 0x02);
}

#[test]
fn clrv_clears_v_and_h_but_not_other_flags() {
    let mut cpu = Spc700::new();
    cpu.psw = FLAG_V | FLAG_H | FLAG_C | FLAG_N;
    cpu.set_flag(FLAG_V, false);
    cpu.set_flag(FLAG_H, false);
    assert!(!cpu.get_flag(FLAG_V));
    assert!(!cpu.get_flag(FLAG_H));
    assert!(cpu.get_flag(FLAG_C));
    assert!(cpu.get_flag(FLAG_N));
}

// -- Bus cycles -------------------------------------------------------------

/// One cycle of an instruction, as [`CycleBus`] sees it.
#[derive(Debug, PartialEq, Eq)]
enum Cycle {
    Read(u16),
    Write(u16, u8),
    Idle,
}

/// A 64 KiB bus that keeps the cycles an instruction makes.
struct CycleBus {
    ram: TinyBus,
    cycles: Vec<Cycle>,
}

impl CycleBus {
    /// The bus with `program` at `$0200`, where [`run_at_0200`] starts.
    fn with_program(program: &[u8]) -> Self {
        let mut ram = TinyBus::new();
        ram.ram[0x200..0x200 + program.len()].copy_from_slice(program);
        Self {
            ram,
            cycles: Vec::new(),
        }
    }
}

impl Addressable for CycleBus {
    fn read(&mut self, addr: u32) -> u8 {
        self.cycles.push(Cycle::Read(addr as u16));
        self.ram.read(addr)
    }

    fn write(&mut self, addr: u32, value: u8) {
        self.cycles.push(Cycle::Write(addr as u16, value));
        self.ram.write(addr, value);
    }

    fn idle_cycle(&mut self) {
        self.cycles.push(Cycle::Idle);
    }
}

/// Run the instruction at `$0200` with direct page 0: its cycles, which
/// must be as many as it says it took.
fn run_at_0200(cpu: &mut Spc700, bus: &mut CycleBus) -> Vec<Cycle> {
    cpu.pc = 0x0200;
    cpu.psw = 0;
    let taken = cpu.step(bus);
    let cycles = std::mem::take(&mut bus.cycles);
    assert_eq!(cycles.len() as u32, taken, "{cycles:?}");
    cycles
}

#[test]
fn a_store_reads_its_destination_before_writing_it() {
    use Cycle::{Read, Write};
    let mut cpu = Spc700::new();
    cpu.a = 0x5A;

    // MOV $FD, A: the read at $FD is what clears timer 0's output.
    let mut bus = CycleBus::with_program(&[0xC4, 0xFD]);
    assert_eq!(
        run_at_0200(&mut cpu, &mut bus),
        [
            Read(0x0200),
            Read(0x0201),
            Read(0x00FD),
            Write(0x00FD, 0x5A)
        ]
    );

    // MOV $FD, #$12, the immediate first.
    let mut bus = CycleBus::with_program(&[0x8F, 0x12, 0xFD]);
    assert_eq!(
        run_at_0200(&mut cpu, &mut bus),
        [
            Read(0x0200),
            Read(0x0201),
            Read(0x0202),
            Read(0x00FD),
            Write(0x00FD, 0x12)
        ]
    );

    // MOVW $FD, YA reads its low byte only.
    cpu.y = 0xC3;
    let mut bus = CycleBus::with_program(&[0xDA, 0xFD]);
    assert_eq!(
        run_at_0200(&mut cpu, &mut bus),
        [
            Read(0x0200),
            Read(0x0201),
            Read(0x00FD),
            Write(0x00FD, 0x5A),
            Write(0x00FE, 0xC3)
        ]
    );
}

#[test]
fn two_stores_write_without_reading_their_destination() {
    use Cycle::{Idle, Read, Write};
    let mut cpu = Spc700::new();
    cpu.a = 0x77;
    cpu.x = 0xFE;

    // MOV (X)+, A: two cycles that access nothing, then the write.
    let mut bus = CycleBus::with_program(&[0xAF]);
    assert_eq!(
        run_at_0200(&mut cpu, &mut bus),
        [Read(0x0200), Idle, Idle, Write(0x00FE, 0x77)]
    );
    assert_eq!(cpu.x, 0xFF);

    // MOV $FF, $10: the source's offset and byte, then the destination's
    // offset, then the write.
    let mut bus = CycleBus::with_program(&[0xFA, 0x10, 0xFF]);
    bus.ram.ram[0x10] = 0x99;
    assert_eq!(
        run_at_0200(&mut cpu, &mut bus),
        [
            Read(0x0200),
            Read(0x0201),
            Read(0x0010),
            Read(0x0202),
            Write(0x00FF, 0x99)
        ]
    );
}

#[test]
fn an_access_comes_after_the_cycles_the_chip_takes_before_it() {
    use Cycle::{Idle, Read};
    let mut cpu = Spc700::new();
    cpu.x = 0x02;

    // MOV A, $FB+X: the cycle that adds X comes before the read of $FD,
    // its fourth cycle.
    let mut bus = CycleBus::with_program(&[0xF4, 0xFB]);
    assert_eq!(
        run_at_0200(&mut cpu, &mut bus),
        [Read(0x0200), Read(0x0201), Idle, Read(0x00FD)]
    );

    // MOVW YA, $FD: a cycle between the two bytes.
    let mut bus = CycleBus::with_program(&[0xBA, 0xFD]);
    assert_eq!(
        run_at_0200(&mut cpu, &mut bus),
        [Read(0x0200), Read(0x0201), Read(0x00FD), Idle, Read(0x00FE)]
    );
}
