//! Z80 Address Bus
//!
//! The Z80 in the Genesis has access to:
//! - 8KB of dedicated RAM (0x0000-0x1FFF, repeated at 0x2000-0x3FFF)
//! - YM2612 via memory-mapped addresses 0x4000-0x5FFF
//! - Bank register for the 68K window (0x6000-0x60FF)
//! - the VDP's ports at 0x7F00-0x7F1F, as the 68000's byte accesses reach
//!   them at $C00000-$C0001F: the data, control and HV counter ports at
//!   0x7F00-0x7F0F, the PSG at the odd addresses 0x7F11-0x7F17
//! - 68K address space via bank window (0x8000-0xFFFF)

use crate::bus::{memory_transfer_span, run_memory_transfer, OPEN_BUS};
use crate::cartridge::GenesisCartridge;
use crate::memory::GenesisMemory;
use crate::psg::Psg;
use crate::vdp::Vdp;
use crate::ym2612::Ym2612;
use retro_core::cartridge::Cartridge;
use retro_core::cpu::Addressable;

/// The Z80's cycles each of its reads or writes through the bank window
/// waits while the 68000's bus is taken from the 68000 and given back:
/// about 3.3 on average on the consoles measured (2 to 5), a little under
/// 3 on the last model; the Z80 waits whole cycles. An access at the VDP's
/// window, 0x7F00-0x7F1F, goes through the same bus arbiter onto the
/// 68000's bus and costs the same (no count of its own was published).
pub const BANK_WAIT_CYCLES: u32 = 3;

/// The 68000's cycles each read or write the Z80 makes through the bank
/// window, or at the VDP's window, holds the 68000 off its bus: about 11
/// on average (9 to 11 measured).
pub const BANK_HOLD_CYCLES: u32 = 11;

/// The bits of the bank register the bank window uses: bits 23 to 15 of
/// the 68000 address it starts at. The register is a shift register, each
/// write shifting its bit in at the top (Mask of Destiny's description;
/// Charles MacDonald's notes write the nine bits one at a time, bit 15
/// first), so the bank is its last nine writes, and the bits shifted below
/// bit 15 since the ninth write before are no part of it.
const BANK_ADDRESS_BITS: u32 = 0xFF8000;

/// A write to the bank register: the value's bit 0 shifted in as the top
/// bit of the bank, the bits shifted below bit 15 cleared at every ninth
/// write. The Z80 writes the register at 0x6000-0x60FF and the 68000 at
/// $A06000-$A060FF, the same register.
pub(crate) fn shift_bank_register(register: &mut u32, writes: &mut u8, value: u8) {
    *register = (*register >> 1) | (u32::from(value & 0x01) << 23);
    *writes += 1;
    if *writes >= 9 {
        *register &= BANK_ADDRESS_BITS;
        *writes = 0;
    }
}

/// Z80 Address Bus
///
/// Maps Z80 address space to appropriate components.
/// Bank switching allows the Z80 to access 68K address space (ROM, RAM)
/// through a 32KB window at 0x8000-0xFFFF.
pub struct Z80Bus<'a> {
    psg: &'a mut Psg,
    ym2612: &'a mut Ym2612,
    /// The VDP, whose ports the Z80 reaches at 0x7F00-0x7F0F.
    vdp: &'a mut Vdp,
    /// 9-bit bank register, shifted left by 15 to form the 68K base address
    bank_register: &'a mut u32,
    /// Bit counter for serial bank register writes (0-8)
    bank_bit_count: &'a mut u8,
    /// Cartridge ROM for bank reads
    cartridge: Option<&'a mut GenesisCartridge>,
    /// Genesis memory (includes Z80 RAM and 68K work RAM for bank reads)
    memory: &'a mut GenesisMemory,
    /// The reads and writes made on the 68000's bus since the last take,
    /// through the bank window or at the VDP's window: each costs the Z80 a
    /// wait and the 68000 its bus.
    bank_accesses: u32,
}

impl<'a> Z80Bus<'a> {
    pub fn new(
        psg: &'a mut Psg,
        ym2612: &'a mut Ym2612,
        vdp: &'a mut Vdp,
        bank_register: &'a mut u32,
        bank_bit_count: &'a mut u8,
        cartridge: Option<&'a mut GenesisCartridge>,
        memory: &'a mut GenesisMemory,
    ) -> Self {
        Self {
            psg,
            ym2612,
            vdp,
            bank_register,
            bank_bit_count,
            cartridge,
            memory,
            bank_accesses: 0,
        }
    }

    /// The reads and writes made on the 68000's bus, through the bank
    /// window or at the VDP's window, since the last take, the count
    /// starting again.
    pub fn take_bank_accesses(&mut self) -> u32 {
        std::mem::take(&mut self.bank_accesses)
    }

    /// The master clocks a transfer from 68000 memory still holds the
    /// 68000's bus for ([`Vdp::pending_dma_stall_mclks`]): an access the
    /// Z80 makes to that bus meanwhile waits for the transfer's end.
    pub fn pending_dma_stall_mclks(&self) -> u64 {
        self.vdp.pending_dma_stall_mclks()
    }

    /// Clock the YM2612 for the given number of 68K cycles.
    /// Used for interleaving Z80 and YM2612 execution to ensure
    /// DAC writes are reflected in sample generation promptly.
    pub fn clock_ym2612(&mut self, cycles: u32) {
        use retro_core::cpu::Clockable;
        self.ym2612.clock(cycles);
    }

    /// Clock the PSG for the given number of Z80 cycles.
    pub fn clock_psg(&mut self, cycles: u32) {
        use retro_core::cpu::Clockable;
        self.psg.clock(cycles);
    }

    /// The 68000 address a Z80 address of the bank window (0x8000-0xFFFF)
    /// reaches: the bank, the register's bits 23 to 15, and the address's
    /// low 15 bits.
    fn window_address(&self, addr: u32) -> u32 {
        (*self.bank_register & BANK_ADDRESS_BITS) | (addr & 0x7FFF)
    }

    /// Read from 68K address space via bank window
    fn read_banked(&mut self, addr: u32) -> u8 {
        self.bank_accesses += 1;
        let addr_68k = self.window_address(addr);

        match addr_68k {
            // Cartridge ROM (0x000000-0x3FFFFF)
            0x000000..=0x3FFFFF => {
                if let Some(cart) = &mut self.cartridge {
                    // The Z80 bank window reads ROM/mapped-ROM only; chips do
                    // not use the master-cycle here, so pass 0.
                    cart.read_bus(addr_68k, 0, OPEN_BUS)
                } else {
                    OPEN_BUS
                }
            }
            // Work RAM (0xE00000-0xFFFFFF, mirrored)
            0xE00000..=0xFFFFFF => self.memory.read_work_ram((addr_68k & 0xFFFF) as usize),
            _ => 0xFF,
        }
    }

    /// Write to 68K address space via bank window
    fn write_banked(&mut self, addr: u32, value: u8) {
        self.bank_accesses += 1;
        let addr_68k = self.window_address(addr);

        match addr_68k {
            // Cartridge ROM is read-only, ignore writes
            0x000000..=0x3FFFFF => {}
            // Work RAM (0xE00000-0xFFFFFF, mirrored)
            0xE00000..=0xFFFFFF => {
                self.memory
                    .write_work_ram((addr_68k & 0xFFFF) as usize, value);
            }
            _ => {}
        }
    }

    /// A write to the VDP's data or control port, made as the 68000's byte
    /// write makes it ([`Vdp::write`]). A control write that completes a
    /// command for a transfer from 68000 memory starts the transfer: the
    /// VDP reads its words from the cartridge or work RAM (the cartridge at
    /// cycle 0, as for the bank window: the Z80's side counts no 68000
    /// cycle).
    fn write_vdp(&mut self, addr: u32, value: u8) {
        self.vdp.write(addr, value);
        if self.vdp.is_dma_pending() {
            let (source, length) = memory_transfer_span(self.vdp);
            run_memory_transfer(
                self.vdp,
                self.cartridge.as_deref_mut(),
                self.memory.work_ram.as_slice(),
                0,
                source,
                length,
            );
        }
    }

    /// The byte a Z80 read of `addr` would give, read without a side effect,
    /// for the debugger: Z80 RAM, the YM2612's status, and the 68000's space
    /// through the bank window as the cartridge's peek gives it
    /// ([`Cartridge::peek_bus`]: a coprocessor is neither caught up nor
    /// counted). The write-only ports read `0xFF`, as they do for the
    /// Z80, and so do the VDP's, whose reads would change them.
    pub fn peek(&self, addr: u32) -> u8 {
        match addr & 0xFFFF {
            0x0000..=0x3FFF => self.memory.z80_ram.as_slice()[(addr & 0x1FFF) as usize],
            0x4000..=0x5FFF => self.ym2612.read_port((addr & 0x03) as u8),
            0x8000..=0xFFFF => {
                let addr_68k = self.window_address(addr);
                match addr_68k {
                    0x000000..=0x3FFFFF => self
                        .cartridge
                        .as_deref()
                        .map_or(OPEN_BUS, |cart| cart.peek_bus(addr_68k, OPEN_BUS)),
                    0xE00000..=0xFFFFFF => {
                        self.memory.work_ram.as_slice()[(addr_68k & 0xFFFF) as usize]
                    }
                    _ => 0xFF,
                }
            }
            _ => 0xFF,
        }
    }

    /// The four bytes at `pc`, the longest Z80 instruction, read without a
    /// side effect ([`Self::peek`]).
    pub fn instruction_bytes(&self, pc: u16) -> [u8; 4] {
        std::array::from_fn(|index| self.peek(u32::from(pc.wrapping_add(index as u16))))
    }

    /// The Z80's address space as the debugger reads it ([`Self::peek`]),
    /// for the disassembly.
    pub fn peek_view(&self) -> Z80PeekView<'_, 'a> {
        Z80PeekView(self)
    }
}

/// The Z80's address space as the debugger reads it: every read is a
/// [`Z80Bus::peek`] and every write is dropped.
pub struct Z80PeekView<'b, 'a>(&'b Z80Bus<'a>);

impl Addressable for Z80PeekView<'_, '_> {
    fn read(&mut self, addr: u32) -> u8 {
        self.0.peek(addr)
    }

    fn write(&mut self, _addr: u32, _value: u8) {}
}

impl<'a> Addressable for Z80Bus<'a> {
    fn read(&mut self, addr: u32) -> u8 {
        match addr & 0xFFFF {
            // Z80 RAM (8KB, mirrored)
            0x0000..=0x1FFF => self.memory.z80_ram.read(addr & 0x1FFF),
            0x2000..=0x3FFF => self.memory.z80_ram.read(addr & 0x1FFF), // Mirror

            // YM2612 (memory-mapped at 0x4000-0x5FFF)
            0x4000..=0x5FFF => {
                let port = (addr & 0x03) as u8;
                self.ym2612.read_port(port)
            }

            // Bank register (write-only, reads return 0xFF)
            0x6000..=0x60FF => 0xFF,

            // The VDP's window: an access goes through the bus arbiter onto
            // the 68000's bus, as one through the bank window does (the bus
            // arbitration documented with the Exodus emulator maps the
            // window there, and Mask of Destiny describes the arbiter
            // taking the 68000's bus for it). The data, control and HV
            // counter ports read as the 68000's byte reads read them
            // (Charles MacDonald's hardware notes: the Z80's access to the
            // VDP has the same results); the PSG is write-only, and
            // nothing else up to 0x7FFF answers.
            0x7F00..=0x7F1F => {
                self.bank_accesses += 1;
                if addr & 0x1F < 0x10 {
                    self.vdp.read(addr)
                } else {
                    0xFF
                }
            }

            // 68K address space via bank window
            0x8000..=0xFFFF => self.read_banked(addr),

            _ => 0xFF,
        }
    }

    fn write(&mut self, addr: u32, value: u8) {
        match addr & 0xFFFF {
            // Z80 RAM (8KB, mirrored)
            0x0000..=0x1FFF => self.memory.z80_ram.write(addr & 0x1FFF, value),
            0x2000..=0x3FFF => self.memory.z80_ram.write(addr & 0x1FFF, value), // Mirror

            // YM2612 (memory-mapped at 0x4000-0x5FFF)
            0x4000..=0x5FFF => {
                let port = (addr & 0x03) as u8;
                self.ym2612.write_port(port, value);
            }

            // Bank register - serial write, 1 bit at a time
            0x6000..=0x60FF => {
                shift_bank_register(self.bank_register, self.bank_bit_count, value);
            }

            // The VDP's window, on the 68000's bus as for a read. The data
            // and control ports are written as the 68000's byte writes
            // write them (Charles MacDonald's hardware notes); a write to
            // the HV counter, 0x7F08-0x7F0F, locks the console up, and does
            // nothing here. The PSG answers at the odd addresses
            // 0x7F11-0x7F17 only: a write to an even one has no effect, and
            // 0x7F18-0x7F1F hold nothing. A write to 0x7F20-0x7FFF, which
            // locks the console up, does nothing here.
            0x7F00..=0x7F1F => {
                self.bank_accesses += 1;
                match addr & 0x1F {
                    0x00..=0x07 => self.write_vdp(addr, value),
                    0x11 | 0x13 | 0x15 | 0x17 => self.psg.write(value),
                    _ => {}
                }
            }

            // 68K address space via bank window
            0x8000..=0xFFFF => self.write_banked(addr, value),

            _ => {}
        }
    }

    fn read_word(&mut self, addr: u32) -> u16 {
        let low = self.read(addr) as u16;
        let high = self.read(addr + 1) as u16;
        (high << 8) | low // Little-endian: the byte at `addr` is the low half
    }

    fn write_word(&mut self, addr: u32, value: u16) {
        // Little-endian, as `read_word`: the low half goes to `addr`
        self.write(addr, value as u8);
        self.write(addr + 1, (value >> 8) as u8);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use retro_core::audio::AudioDebugger;

    /// Helper to create a Z80Bus for tests without cartridge
    fn create_test_bus<'a>(
        psg: &'a mut Psg,
        ym2612: &'a mut Ym2612,
        vdp: &'a mut Vdp,
        bank_reg: &'a mut u32,
        bank_cnt: &'a mut u8,
        memory: &'a mut GenesisMemory,
    ) -> Z80Bus<'a> {
        Z80Bus::new(psg, ym2612, vdp, bank_reg, bank_cnt, None, memory)
    }

    #[test]
    fn test_z80_ram_access() {
        let psg_clock = 3_579_545;
        let ym_clock = 7_670_454;
        let mut psg = Psg::new(psg_clock, 44100);
        let mut ym2612 = Ym2612::new(ym_clock, 44100);
        let mut bank_reg = 0u32;
        let mut bank_cnt = 0u8;
        let mut memory = GenesisMemory::new();
        let mut vdp = Vdp::new();
        let mut bus = create_test_bus(
            &mut psg,
            &mut ym2612,
            &mut vdp,
            &mut bank_reg,
            &mut bank_cnt,
            &mut memory,
        );

        // Write to RAM (z80_ram is inside memory)
        bus.write(0x0000, 0x42);
        assert_eq!(bus.read(0x0000), 0x42);

        // Test mirroring
        bus.write(0x2000, 0x55);
        assert_eq!(bus.read(0x0000), 0x55);
    }

    #[test]
    fn test_z80_psg_write() {
        let psg_clock = 3_579_545;
        let ym_clock = 7_670_454;
        let mut psg = Psg::new(psg_clock, 44100);
        let mut ym2612 = Ym2612::new(ym_clock, 44100);
        let mut bank_reg = 0u32;
        let mut bank_cnt = 0u8;
        let mut memory = GenesisMemory::new();
        let mut vdp = Vdp::new();

        {
            let mut bus = create_test_bus(
                &mut psg,
                &mut ym2612,
                &mut vdp,
                &mut bank_reg,
                &mut bank_cnt,
                &mut memory,
            );

            bus.write(0x7F11, 0x8E); // Tone 0 frequency low
            bus.write(0x7F11, 0x0F); // Tone 0 frequency high
            bus.write(0x7F11, 0x90); // Tone 0 volume max
        }

        let state = psg.get_channel_state(0).unwrap();
        assert_eq!(state.frequency_raw, 0x0FE);
        assert_eq!(state.attenuation, 0);
    }

    /// The PSG answers at the odd addresses 0x7F11-0x7F17 and nowhere else
    /// in the VDP's window (Charles MacDonald's hardware notes): an even
    /// address of 0x7F10-0x7F16, the data port at 0x7F01, 0x7F18-0x7F1F
    /// and 0x7F20-0x7FFF (where a write locks the console up) leave it as
    /// it was.
    #[test]
    fn the_psg_answers_only_at_the_odd_addresses_7f11_to_7f17() {
        let psg_clock = 3_579_545;
        let ym_clock = 7_670_454;
        let mut psg = Psg::new(psg_clock, 44100);
        let mut ym2612 = Ym2612::new(ym_clock, 44100);
        let mut bank_reg = 0u32;
        let mut bank_cnt = 0u8;
        let mut memory = GenesisMemory::new();
        let mut vdp = Vdp::new();
        let attenuation = |psg: &Psg| psg.get_channel_state(0).unwrap().attenuation;

        for (address, answers) in [
            (0x7F11, true),
            (0x7F13, true),
            (0x7F15, true),
            (0x7F17, true),
            (0x7F10, false),
            (0x7F16, false),
            (0x7F01, false),
            (0x7F19, false),
            (0x7F1F, false),
            (0x7F21, false),
            (0x7FFF, false),
        ] {
            {
                let mut bus = create_test_bus(
                    &mut psg,
                    &mut ym2612,
                    &mut vdp,
                    &mut bank_reg,
                    &mut bank_cnt,
                    &mut memory,
                );
                bus.write(0x7F11, 0x9F); // tone 0 silent
                bus.write(address, 0x90); // tone 0 at full volume
            }
            let expected = if answers { 0 } else { 15 };
            assert_eq!(attenuation(&psg), expected, "a write at {address:#06X}");
        }
    }

    /// The VDP's control port answers at 0x7F04-0x7F07 as the 68000's byte
    /// writes reach it at $C00004-$C00007: an even address's byte is the
    /// word's high half, so 0x8F written at 0x7F04 sets register 15 to 0.
    /// A write to the HV counter or to 0x7F18-0x7F1F changes nothing, and
    /// a read of the status at 0x7F04 gives its high byte, as the 68000's
    /// does.
    #[test]
    fn the_vdp_s_ports_answer_at_7f00_to_7f0f() {
        let mut psg = Psg::new(3_579_545, 44100);
        let mut ym2612 = Ym2612::new(7_670_454, 44100);
        let mut bank_reg = 0u32;
        let mut bank_cnt = 0u8;
        let mut memory = GenesisMemory::new();
        let mut vdp = Vdp::new();
        vdp.write_word_port(0xC00004, 0x8104); // register 1: mode 5
        vdp.write_word_port(0xC00004, 0x8F02); // register 15: 2
        let status = vdp.read(0xC00004);
        assert_ne!(status, 0xFF);
        {
            let mut bus = create_test_bus(
                &mut psg,
                &mut ym2612,
                &mut vdp,
                &mut bank_reg,
                &mut bank_cnt,
                &mut memory,
            );
            assert_eq!(bus.read(0x7F04), status, "the status's high byte");
            assert_eq!(bus.read(0x7F10), 0xFF, "the PSG is write-only");
            assert_eq!(bus.read(0x7F20), 0xFF);
            bus.write(0x7F08, 0x8F);
            bus.write(0x7F18, 0x8F);
        }
        assert_eq!(vdp.registers()[15], 2, "neither reaches the control port");
        {
            let mut bus = create_test_bus(
                &mut psg,
                &mut ym2612,
                &mut vdp,
                &mut bank_reg,
                &mut bank_cnt,
                &mut memory,
            );
            bus.write(0x7F04, 0x8F);
        }
        assert_eq!(vdp.registers()[15], 0, "the control port took it");
    }

    /// A command the Z80 completes at the control port starts the transfer
    /// from 68000 memory it names, as the 68000's would: two byte writes,
    /// 0x40 at 0x7F04 (the first word, 0x4000: VRAM at 0) and 0x80 at
    /// 0x7F05 (the second, 0x0080: the transfer), move a word of work RAM
    /// into VRAM.
    #[test]
    fn a_command_the_z80_completes_starts_its_transfer_from_68000_memory() {
        let mut psg = Psg::new(3_579_545, 44100);
        let mut ym2612 = Ym2612::new(7_670_454, 44100);
        let mut bank_reg = 0u32;
        let mut bank_cnt = 0u8;
        let mut memory = GenesisMemory::new();
        memory.write_work_ram(0, 0x12);
        memory.write_work_ram(1, 0x34);
        let mut vdp = Vdp::new();
        for word in [
            0x8114, // register 1: transfers on
            0x8F02, // register 15: auto-increment 2
            0x9301, // registers 19 and 20: one word
            0x9400, //
            0x9500, // registers 21 to 23: from work RAM at $FF0000
            0x9680, //
            0x977F, //
        ] {
            vdp.write_word_port(0xC00004, word);
        }
        {
            let mut bus = create_test_bus(
                &mut psg,
                &mut ym2612,
                &mut vdp,
                &mut bank_reg,
                &mut bank_cnt,
                &mut memory,
            );
            bus.write(0x7F04, 0x40);
            bus.write(0x7F05, 0x80);
        }
        assert!(!vdp.is_dma_pending(), "the transfer ran");
        assert_eq!(&vdp.get_vram()[..2], &[0x12, 0x34]);
    }

    /// Every read and write at the VDP's window, 0x7F00-0x7F1F, goes on the
    /// 68000's bus as one through the bank window does, and waits and holds
    /// as one; 0x7F20-0x7FFF, where the console locks up, is no access.
    #[test]
    fn the_vdp_s_window_goes_on_the_68000_s_bus() {
        let mut psg = Psg::new(3_579_545, 44100);
        let mut ym2612 = Ym2612::new(7_670_454, 44100);
        let mut bank_reg = 0u32;
        let mut bank_cnt = 0u8;
        let mut memory = GenesisMemory::new();
        let mut vdp = Vdp::new();
        let mut bus = create_test_bus(
            &mut psg,
            &mut ym2612,
            &mut vdp,
            &mut bank_reg,
            &mut bank_cnt,
            &mut memory,
        );
        bus.write(0x7F11, 0x9F);
        bus.write(0x7F18, 0x00);
        bus.read(0x7F08);
        bus.read(0x7F1F);
        assert_eq!(bus.take_bank_accesses(), 4, "each access in the window");
        bus.write(0x7F20, 0x00);
        bus.read(0x7FFF);
        bus.write(0x4000, 0x22);
        assert_eq!(bus.take_bank_accesses(), 0, "none outside it");
    }

    /// The bank window uses the bank register's last nine writes: one write
    /// after a whole sequence of nine shifts the bank by one bit, and the
    /// bit it shifts below bit 15 is no part of the address the window
    /// reaches.
    #[test]
    fn the_window_uses_the_bank_register_s_last_nine_writes() {
        let mut psg = Psg::new(3_579_545, 44100);
        let mut ym2612 = Ym2612::new(7_670_454, 44100);
        let mut bank_reg = 0u32;
        let mut bank_cnt = 0u8;
        let mut memory = GenesisMemory::new();
        memory.write_work_ram(0x8000, 0x5A);
        memory.write_work_ram(0xC000, 0xA5);
        let mut vdp = Vdp::new();
        let mut bus = create_test_bus(
            &mut psg,
            &mut ym2612,
            &mut vdp,
            &mut bank_reg,
            &mut bank_cnt,
            &mut memory,
        );
        for _ in 0..9 {
            bus.write(0x6000, 0x01); // the bank at $FF8000
        }
        assert_eq!(bus.read(0x8000), 0x5A);
        // A tenth write of 1: the register holds $FFC000, whose bit 14 is
        // the old bank's bit 15; the window's bank stays $FF8000.
        bus.write(0x6000, 0x01);
        assert_eq!(bus.read(0x8000), 0x5A, "the bank is bits 23 to 15");
        assert_eq!(bus.peek(0x8000), 0x5A, "and the debugger's view of it");
    }

    #[test]
    fn test_z80_ym2612_write() {
        let psg_clock = 3_579_545;
        let ym_clock = 7_670_454;
        let mut psg = Psg::new(psg_clock, 44100);
        let mut ym2612 = Ym2612::new(ym_clock, 44100);
        let mut bank_reg = 0u32;
        let mut bank_cnt = 0u8;
        let mut memory = GenesisMemory::new();
        let mut vdp = Vdp::new();

        {
            let mut bus = create_test_bus(
                &mut psg,
                &mut ym2612,
                &mut vdp,
                &mut bank_reg,
                &mut bank_cnt,
                &mut memory,
            );

            bus.write(0x4000, 0x22); // Address: LFO control
            bus.write(0x4001, 0x08); // Data: Enable LFO
        }

        assert!(ym2612.lfo().is_enabled());
    }

    #[test]
    fn test_z80_ym2612_port_mapping() {
        let psg_clock = 3_579_545;
        let ym_clock = 7_670_454;
        let mut psg = Psg::new(psg_clock, 44100);
        let mut ym2612 = Ym2612::new(ym_clock, 44100);
        let mut bank_reg = 0u32;
        let mut bank_cnt = 0u8;
        let mut memory = GenesisMemory::new();
        let mut vdp = Vdp::new();

        {
            let mut bus = create_test_bus(
                &mut psg,
                &mut ym2612,
                &mut vdp,
                &mut bank_reg,
                &mut bank_cnt,
                &mut memory,
            );

            bus.write(0x5000, 0x22); // Should map to port 0
            bus.write(0x5001, 0x00); // Should map to port 1 (disable LFO)
        }

        assert!(!ym2612.lfo().is_enabled());
    }

    #[test]
    fn test_z80_bank_register() {
        let psg_clock = 3_579_545;
        let ym_clock = 7_670_454;
        let mut psg = Psg::new(psg_clock, 44100);
        let mut ym2612 = Ym2612::new(ym_clock, 44100);
        let mut bank_reg = 0u32;
        let mut bank_cnt = 0u8;
        let mut memory = GenesisMemory::new();
        let mut vdp = Vdp::new();

        {
            let mut bus = create_test_bus(
                &mut psg,
                &mut ym2612,
                &mut vdp,
                &mut bank_reg,
                &mut bank_cnt,
                &mut memory,
            );

            // Write 9 bits to bank register to set bank to 0x010000 (bit 1 = 1)
            // Bits are shifted in LSB first
            // To get address 0x010000, we need bit 1 set (bank bit 1 = address bit 16)
            // Write: 0,1,0,0,0,0,0,0,0 (9 bits, LSB first)
            bus.write(0x6000, 0x00); // bit 0 = 0
            bus.write(0x6000, 0x01); // bit 1 = 1
            bus.write(0x6000, 0x00); // bit 2 = 0
            bus.write(0x6000, 0x00); // bit 3 = 0
            bus.write(0x6000, 0x00); // bit 4 = 0
            bus.write(0x6000, 0x00); // bit 5 = 0
            bus.write(0x6000, 0x00); // bit 6 = 0
            bus.write(0x6000, 0x00); // bit 7 = 0
            bus.write(0x6000, 0x00); // bit 8 = 0
        }

        // Bank register should now point to 68K address space
        // The 9-bit value 0b000000010 shifted left by 15 = 0x010000
        assert_eq!(bank_reg & 0xFF8000, 0x010000);
    }
}
