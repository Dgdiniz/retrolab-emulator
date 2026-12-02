//! `run`: boot a ROM and run it for a bounded window (frames, instructions
//! of the main CPU, the first frame up to its vertical blanking, or until
//! the main CPU reaches an address), then print what ran; with
//! `--game-output`, what the game wrote for its developer as it ran.

use std::fmt::Write as _;
use std::time::Instant;

use anyhow::Result;
use retro_core::debug::{GameOutputEntry, GameOutputKind, MAIN_CPU};
use retro_core::EmulatorCore;

use crate::console::{address_mask, held_program_counter, program_counter, Console};
use crate::input::InputArgs;
use crate::parse::parse_hex_u32;
use crate::progress;
use crate::rom::{load, write_banner, RomArgs};
use crate::trace::STEP_CAP;

#[derive(clap::Args, Debug)]
pub struct RunArgs<B: clap::Args> {
    #[command(flatten)]
    pub rom: RomArgs<B>,
    /// Run for exactly N frames.
    #[arg(long, short)]
    pub frames: Option<u64>,
    /// Run exactly N instructions of the main CPU.
    #[arg(long, short)]
    pub instructions: Option<u64>,
    /// Run the first frame to the start of its vertical blanking and stop
    /// there.
    #[arg(long)]
    pub until_vblank: bool,
    /// Step until the main CPU reaches this PC (hex).
    #[arg(long, value_parser = parse_hex_u32)]
    pub until_pc: Option<u32>,
    /// Print what the game writes for its developer through a channel of
    /// the console.
    #[arg(long)]
    pub game_output: bool,
    /// Show a progress bar.
    #[arg(long)]
    pub progress: bool,
    #[command(flatten)]
    pub input: InputArgs,
}

pub fn run<C: Console>(args: RunArgs<C::BootArgs>) -> Result<()> {
    let modes = [
        args.frames.is_some(),
        args.instructions.is_some(),
        args.until_vblank,
        args.until_pc.is_some(),
    ]
    .iter()
    .filter(|on| **on)
    .count();
    if modes == 0 {
        anyhow::bail!("specify one of --frames, --instructions, --until-vblank, --until-pc");
    }
    if modes > 1 {
        anyhow::bail!(
            "--frames / --instructions / --until-vblank / --until-pc are mutually exclusive"
        );
    }
    let input = args.input.plan::<C::Emulator>()?;

    let (_, mut emu) = load::<C>(&args.rom)?;
    write_banner(&mut emu, &mut std::io::stdout())?;
    // A host step records its instruction in the history, which nothing
    // here reads: the steps below keep none.
    emu.debugger().set_history_enabled(MAIN_CPU, false);

    let start = Instant::now();
    let mut instructions = 0u64;
    let mut stopped_at = None;
    let mut output = GameOutputPrinter::new(args.game_output);

    if let Some(n) = args.frames {
        let bar = progress::bar(args.progress, n, "frames");
        for frame in 0..n {
            input.before_frame(&mut emu, frame);
            emu.run_frame();
            if let Some(bar) = &bar {
                bar.inc(1);
            }
            output.print(&mut emu);
            if output.halt_reached(&emu) {
                break;
            }
        }
        progress::finish(bar);
    } else if let Some(n) = args.instructions {
        let bar = progress::bar(args.progress, n, "instructions");
        let mut steps = 0u64;
        while instructions < n {
            // A step that only waits, or only takes an interrupt, runs no
            // instruction.
            let stepped = emu.step_cpu(MAIN_CPU);
            steps += 1;
            if stepped.instruction_executed {
                instructions += 1;
                if let Some(bar) = &bar {
                    bar.inc(1);
                }
            }
            output.print(&mut emu);
            if output.halt_reached(&emu) {
                break;
            }
            if steps >= STEP_CAP && instructions < n {
                anyhow::bail!(
                    "reached {STEP_CAP} steps with {instructions} of {n} instructions run (last PC \
                     ${:06X})",
                    held_program_counter(&emu, MAIN_CPU)
                );
            }
        }
        progress::finish(bar);
    } else if args.until_vblank {
        input.before_frame(&mut emu, 0);
        emu.run_until_vblank();
        output.print(&mut emu);
        println!("Stopped at the start of vertical blanking.");
    } else if let Some(target) = args.until_pc {
        let bits = emu
            .system_info()
            .cpus
            .get(MAIN_CPU)
            .map_or(32, |cpu| cpu.address_width);
        let target = target & address_mask(bits);
        // A host step refreshes the debugger's CPU states after it, so the
        // program counter is read afresh only before the first.
        let mut pc = program_counter(&mut emu, MAIN_CPU);
        let mut steps = 0u64;
        while pc != target {
            if steps >= STEP_CAP {
                anyhow::bail!(
                    "reached {STEP_CAP} steps without hitting PC ${target:06X} (last PC ${pc:06X})"
                );
            }
            // A step that only waits, or only takes an interrupt, runs no
            // instruction.
            if emu.step_cpu(MAIN_CPU).instruction_executed {
                instructions += 1;
            }
            steps += 1;
            pc = held_program_counter(&emu, MAIN_CPU);
            output.print(&mut emu);
            if output.halt_reached(&emu) {
                break;
            }
        }
        if pc == target {
            stopped_at = Some(target);
        }
    }

    let elapsed = start.elapsed().as_secs_f64();
    println!();
    println!("Frames:        {}", emu.frame_count());
    if instructions > 0 {
        println!("Instructions:  {instructions}");
    }
    println!("Master cycles: {}", emu.master_cycles());
    println!("Wall time:     {elapsed:.3} s");
    if elapsed > 0.0 && emu.frame_count() > 0 {
        println!(
            "Speed:         {:.1} fps",
            emu.frame_count() as f64 / elapsed
        );
    }
    if let Some(target) = stopped_at {
        println!("Stopped at PC: ${target:06X}");
    }
    if let Some(frame) = output.halted_in {
        println!("Halted by the game in frame {frame}.");
    }
    Ok(())
}

/// What `--game-output` prints as the run goes, and the frame a halt the
/// game wrote ends the run in.
struct GameOutputPrinter {
    on: bool,
    /// The frame of the first halt printed.
    halted_in: Option<u64>,
}

impl GameOutputPrinter {
    fn new(on: bool) -> Self {
        Self {
            on,
            halted_in: None,
        }
    }

    /// Print the entries the game wrote since the last call, one line each.
    fn print<E: EmulatorCore>(&mut self, emu: &mut E) {
        if !self.on || !emu.game_output_pending() {
            return;
        }
        let take = emu.take_game_output();
        if take.dropped > 0 {
            println!("({} earlier entries dropped)", take.dropped);
        }
        for entry in &take.entries {
            println!("{}", game_output_line(entry));
            if entry.kind == GameOutputKind::Halt && self.halted_in.is_none() {
                self.halted_in = Some(entry.frame);
            }
        }
    }

    /// Whether the frame a halt was written in has ended: the run stops
    /// there, as a host pauses there.
    fn halt_reached<E: EmulatorCore>(&self, emu: &E) -> bool {
        self.halted_in
            .is_some_and(|frame| emu.frame_count() >= frame)
    }
}

/// An entry of the game's output as `run --game-output` prints it, with the
/// frame it was written in: `frame N: TEXT` (each byte read as Latin-1, a
/// control character written as `\n`, `\r`, `\t` or `\xNN` and a
/// backslash as `\\`, so that an entry is one line), `frame N: halt`,
/// `frame N: timer started`, `frame N: timer C cycles` (the main CPU's
/// cycles since the timer started).
pub fn game_output_line(entry: &GameOutputEntry) -> String {
    let what = match &entry.kind {
        GameOutputKind::Text(_) => escaped(&entry.text().unwrap_or_default()),
        GameOutputKind::Halt => "halt".to_string(),
        GameOutputKind::TimerStart => "timer started".to_string(),
        GameOutputKind::TimerStop { cpu_cycles, .. } => format!("timer {cpu_cycles} cycles"),
    };
    format!("frame {}: {what}", entry.frame)
}

/// `text` on one line: a control character written as `\n`, `\r`, `\t`
/// or `\xNN`, a backslash as `\\`.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\x{:02X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(frame: u64, kind: GameOutputKind) -> GameOutputEntry {
        GameOutputEntry { frame, kind }
    }

    #[test]
    fn each_entry_is_one_line_with_its_frame() {
        let lines: Vec<String> = [
            entry(123, GameOutputKind::Text(b"x = 5".to_vec())),
            entry(123, GameOutputKind::Halt),
            entry(124, GameOutputKind::TimerStart),
            entry(
                124,
                GameOutputKind::TimerStop {
                    cpu_cycles: 4567,
                    master_clocks: 31969,
                },
            ),
        ]
        .iter()
        .map(game_output_line)
        .collect();
        assert_eq!(
            lines,
            [
                "frame 123: x = 5",
                "frame 123: halt",
                "frame 124: timer started",
                "frame 124: timer 4567 cycles",
            ]
        );
    }

    #[test]
    fn a_text_s_control_characters_are_escaped_and_its_latin_1_kept() {
        let text = entry(
            1,
            GameOutputKind::Text(b"a\\b\n\t\r\x01\x7F\x85\xE9".to_vec()),
        );
        assert_eq!(
            game_output_line(&text),
            "frame 1: a\\\\b\\n\\t\\r\\x01\\x7F\\x85\u{e9}"
        );
    }
}
