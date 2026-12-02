//! What a game writes for its developer through a channel of its console
//! that holds nothing the console reads: lines of text, a request to stop,
//! and a timer it starts and stops. On the Mega Drive a game writes it as
//! register writes to the VDP's control port for registers 29, 30 and 31,
//! which the chip does not have; a console whose games have no such
//! channel records nothing.
//!
//! [`GameOutput`] records it for the host: the line the game is writing,
//! the entries it finished and the timer it started. A host takes the
//! entries after a frame (`EmulatorCore::take_game_output`), each naming
//! the frame it was written in. It is the host's view, not the machine's
//! state: no savestate and no state hash holds any of it, and the reset
//! button, a power cycle, a ROM's load and a state's load each forget all
//! of it. A headless frame, whose picture and sound no one is shown,
//! records no entry ([`GameOutput::set_presenting`]).

use std::collections::VecDeque;

/// A reading of the machine's clocks: its master clock and its main CPU's
/// cycles, each counted from any point that stays fixed between two
/// readings. A timer is the difference of two readings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClockReading {
    /// The master clocks.
    pub master_clocks: u64,
    /// The main CPU's cycles.
    pub cpu_cycles: u64,
}

/// What an entry of the game's output is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameOutputKind {
    /// A line of text: the bytes the game wrote, without the 0 that ended
    /// it, at most [`GameOutput::LINE_LIMIT`] of them.
    Text(Vec<u8>),
    /// The game asked its debugger to stop: a host pauses where the frame
    /// it was written in ends.
    Halt,
    /// The game started its timer, or started it again.
    TimerStart,
    /// The game stopped its timer: the time since it started it.
    TimerStop {
        /// The main CPU's cycles.
        cpu_cycles: u64,
        /// The master clocks.
        master_clocks: u64,
    },
}

impl GameOutputKind {
    /// The kind's name, as a host reads it: `text`, `halt`, `timer-start`
    /// or `timer-stop`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Text(_) => "text",
            Self::Halt => "halt",
            Self::TimerStart => "timer-start",
            Self::TimerStop { .. } => "timer-stop",
        }
    }
}

/// One entry of the game's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameOutputEntry {
    /// The frame the game wrote it in: the frame being run, which the
    /// machine's frame count reaches when that frame ends (the first frame
    /// after a reset is 1).
    pub frame: u64,
    /// What it is.
    pub kind: GameOutputKind,
}

impl GameOutputEntry {
    /// A text entry's bytes read as Latin-1, byte `n` the character
    /// U+00`n`, so that no byte is lost; `None` for another kind.
    pub fn text(&self) -> Option<String> {
        match &self.kind {
            GameOutputKind::Text(bytes) => {
                Some(bytes.iter().map(|&byte| char::from(byte)).collect())
            }
            _ => None,
        }
    }
}

/// What [`GameOutput::take`] hands the host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameOutputTake {
    /// The entries recorded since the last take, oldest first.
    pub entries: Vec<GameOutputEntry>,
    /// The entries dropped since the last take: the oldest, when more than
    /// [`GameOutput::ENTRY_LIMIT`] waited.
    pub dropped: u64,
}

/// The recorder of a game's output: the line being written, the entries
/// waiting for the host, the timer running. The console's chip that the
/// channel's writes reach calls it as the game writes; the host takes from
/// it.
#[derive(Debug, Clone)]
pub struct GameOutput {
    line: Vec<u8>,
    entries: VecDeque<GameOutputEntry>,
    dropped: u64,
    timer: Option<ClockReading>,
    presenting: bool,
}

impl GameOutput {
    /// The most entries kept for the host: past it the oldest is dropped,
    /// and counted.
    pub const ENTRY_LIMIT: usize = 1024;

    /// The most bytes a line keeps: it bounds the memory a line holds,
    /// whatever a game writes before the 0 that ends it, and a longer line
    /// is no message a person reads. The rest of such a line is dropped.
    pub const LINE_LIMIT: usize = 256;

    /// A recorder holding nothing.
    pub fn new() -> Self {
        Self {
            line: Vec::new(),
            entries: VecDeque::new(),
            dropped: 0,
            timer: None,
            presenting: true,
        }
    }

    /// A character of the line the game is writing. Past
    /// [`Self::LINE_LIMIT`] the line keeps what it holds.
    pub fn write_char(&mut self, byte: u8) {
        if self.line.len() < Self::LINE_LIMIT {
            self.line.push(byte);
        }
    }

    /// The line's end: what it holds becomes a text entry of frame `frame`,
    /// and the next character starts another. A line that holds nothing
    /// writes nothing.
    pub fn end_line(&mut self, frame: u64) {
        if self.line.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.line);
        self.push(frame, GameOutputKind::Text(text));
    }

    /// The game asked its debugger to stop, in frame `frame`.
    pub fn halt(&mut self, frame: u64) {
        self.push(frame, GameOutputKind::Halt);
    }

    /// The game started its timer at `now`, in frame `frame`: a timer
    /// running already starts again from `now`.
    pub fn start_timer(&mut self, frame: u64, now: ClockReading) {
        self.timer = Some(now);
        self.push(frame, GameOutputKind::TimerStart);
    }

    /// The game stopped its timer at `now`, in frame `frame`: an entry of
    /// the time since the timer started. With no timer running (stopped
    /// already, or not started since the recorder last forgot it) it
    /// writes nothing.
    pub fn stop_timer(&mut self, frame: u64, now: ClockReading) {
        let Some(start) = self.timer.take() else {
            return;
        };
        self.push(
            frame,
            GameOutputKind::TimerStop {
                cpu_cycles: now.cpu_cycles.saturating_sub(start.cpu_cycles),
                master_clocks: now.master_clocks.saturating_sub(start.master_clocks),
            },
        );
    }

    /// The entries recorded since the last take, oldest first, and the
    /// count dropped before them; the recorder keeps none of them.
    pub fn take(&mut self) -> GameOutputTake {
        GameOutputTake {
            entries: self.entries.drain(..).collect(),
            dropped: std::mem::take(&mut self.dropped),
        }
    }

    /// Whether entries wait to be taken.
    pub fn pending(&self) -> bool {
        !self.entries.is_empty()
    }

    /// Forget everything the game wrote: the line being written, the timer
    /// running, the entries waiting and the count dropped. The reset
    /// button, a power cycle, a ROM's load and a state's load call it: what
    /// it held belonged to the machine before. Whether it presents is the
    /// host's, and stays.
    pub fn clear(&mut self) {
        self.line.clear();
        self.entries.clear();
        self.dropped = 0;
        self.timer = None;
    }

    /// Whether the entries the game writes reach the host. A headless
    /// frame, whose picture and sound no one is shown, turns it off for its
    /// length (`frame::run_frame_headless`), so the frames a rollback runs
    /// again show their output once; the line and the timer follow the game
    /// either way.
    pub fn set_presenting(&mut self, on: bool) {
        self.presenting = on;
    }

    /// Whether the entries the game writes reach the host
    /// ([`Self::set_presenting`]).
    pub fn presenting(&self) -> bool {
        self.presenting
    }

    /// Keep `kind` of frame `frame` for the host, unless it is not shown;
    /// past [`Self::ENTRY_LIMIT`] the oldest goes.
    fn push(&mut self, frame: u64, kind: GameOutputKind) {
        if !self.presenting {
            return;
        }
        if self.entries.len() == Self::ENTRY_LIMIT {
            self.entries.pop_front();
            self.dropped += 1;
        }
        self.entries.push_back(GameOutputEntry { frame, kind });
    }
}

impl Default for GameOutput {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(frame: u64, bytes: &[u8]) -> GameOutputEntry {
        GameOutputEntry {
            frame,
            kind: GameOutputKind::Text(bytes.to_vec()),
        }
    }

    fn reading(cpu_cycles: u64) -> ClockReading {
        ClockReading {
            master_clocks: cpu_cycles * 7,
            cpu_cycles,
        }
    }

    #[test]
    fn a_line_becomes_a_text_entry_of_the_frame_its_end_is_written_in() {
        let mut output = GameOutput::new();
        for &byte in b"HELLO" {
            output.write_char(byte);
        }
        assert!(!output.pending(), "a line waits for its end");
        output.end_line(12);
        assert!(output.pending());
        let take = output.take();
        assert_eq!(take.entries, vec![text(12, b"HELLO")]);
        assert_eq!(take.dropped, 0);
        assert!(!output.pending(), "a take leaves nothing");
        assert_eq!(output.take(), GameOutputTake::default());
    }

    #[test]
    fn an_end_with_nothing_written_writes_nothing() {
        let mut output = GameOutput::new();
        output.end_line(1);
        output.write_char(b'A');
        output.end_line(2);
        output.end_line(2);
        assert_eq!(output.take().entries, vec![text(2, b"A")]);
    }

    #[test]
    fn a_line_keeps_its_first_256_bytes() {
        let mut output = GameOutput::new();
        for i in 0..300u32 {
            output.write_char(b'a' + (i % 26) as u8);
        }
        output.end_line(1);
        output.write_char(b'z');
        output.end_line(1);
        let entries = output.take().entries;
        let expected: Vec<u8> = (0..256u32).map(|i| b'a' + (i % 26) as u8).collect();
        assert_eq!(entries, vec![text(1, &expected), text(1, b"z")]);
    }

    #[test]
    fn past_the_limit_the_oldest_entries_are_dropped_and_counted() {
        let mut output = GameOutput::new();
        for frame in 0..GameOutput::ENTRY_LIMIT as u64 + 3 {
            output.halt(frame);
        }
        let take = output.take();
        assert_eq!(take.dropped, 3);
        assert_eq!(take.entries.len(), GameOutput::ENTRY_LIMIT);
        assert_eq!(take.entries[0].frame, 3, "the oldest went");
        output.halt(9);
        assert_eq!(output.take().dropped, 0, "a take resets the count");
    }

    #[test]
    fn the_timer_gives_the_time_between_its_start_and_its_stop() {
        let mut output = GameOutput::new();
        output.start_timer(4, reading(1_000));
        output.stop_timer(5, reading(1_036));
        let entries = output.take().entries;
        assert_eq!(
            entries,
            vec![
                GameOutputEntry {
                    frame: 4,
                    kind: GameOutputKind::TimerStart
                },
                GameOutputEntry {
                    frame: 5,
                    kind: GameOutputKind::TimerStop {
                        cpu_cycles: 36,
                        master_clocks: 252
                    }
                },
            ]
        );
    }

    #[test]
    fn a_stop_with_no_timer_running_writes_nothing() {
        let mut output = GameOutput::new();
        output.stop_timer(1, reading(10));
        assert!(!output.pending(), "never started");
        output.start_timer(1, reading(10));
        output.stop_timer(1, reading(20));
        output.stop_timer(1, reading(30));
        let kinds: Vec<_> = output.take().entries.into_iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            vec![
                GameOutputKind::TimerStart,
                GameOutputKind::TimerStop {
                    cpu_cycles: 10,
                    master_clocks: 70
                }
            ],
            "stopped once"
        );
    }

    #[test]
    fn a_start_while_the_timer_runs_starts_it_again() {
        let mut output = GameOutput::new();
        output.start_timer(1, reading(100));
        output.start_timer(1, reading(150));
        output.stop_timer(1, reading(160));
        let last = output.take().entries.pop().expect("an entry").kind;
        assert_eq!(
            last,
            GameOutputKind::TimerStop {
                cpu_cycles: 10,
                master_clocks: 70
            }
        );
    }

    #[test]
    fn clearing_forgets_the_line_the_timer_and_the_entries() {
        let mut output = GameOutput::new();
        for frame in 0..GameOutput::ENTRY_LIMIT as u64 + 1 {
            output.halt(frame);
        }
        output.write_char(b'X');
        output.start_timer(1, reading(5));
        output.clear();
        assert!(!output.pending());
        output.end_line(2);
        output.stop_timer(2, reading(9));
        assert_eq!(output.take(), GameOutputTake::default());
    }

    #[test]
    fn not_presenting_leaves_the_entries_out_while_the_line_and_the_timer_go_on() {
        let mut output = GameOutput::new();
        output.write_char(b'A');
        output.set_presenting(false);
        assert!(!output.presenting());
        output.write_char(b'B');
        output.start_timer(3, reading(100));
        output.halt(3);
        output.end_line(3);
        assert!(!output.pending(), "nothing reached the host");
        output.write_char(b'C');
        output.set_presenting(true);
        output.write_char(b'D');
        output.end_line(4);
        output.stop_timer(4, reading(130));
        assert_eq!(
            output.take().entries,
            vec![
                text(4, b"CD"),
                GameOutputEntry {
                    frame: 4,
                    kind: GameOutputKind::TimerStop {
                        cpu_cycles: 30,
                        master_clocks: 210
                    }
                }
            ]
        );
    }

    #[test]
    fn the_text_reads_each_byte_as_its_latin_1_character() {
        let entry = text(1, &[b'a', 0x0A, 0x7F, 0xE9, 0xFF]);
        assert_eq!(entry.text().as_deref(), Some("a\n\u{7f}\u{e9}\u{ff}"));
        let halt = GameOutputEntry {
            frame: 1,
            kind: GameOutputKind::Halt,
        };
        assert_eq!(halt.text(), None);
    }

    #[test]
    fn each_kind_has_its_name() {
        let names: Vec<_> = [
            GameOutputKind::Text(Vec::new()),
            GameOutputKind::Halt,
            GameOutputKind::TimerStart,
            GameOutputKind::TimerStop {
                cpu_cycles: 0,
                master_clocks: 0,
            },
        ]
        .iter()
        .map(GameOutputKind::name)
        .collect();
        assert_eq!(names, ["text", "halt", "timer-start", "timer-stop"]);
    }

    #[test]
    fn a_new_recorder_holds_nothing_and_presents() {
        let mut output = GameOutput::default();
        assert!(!output.pending());
        assert!(output.presenting());
        assert_eq!(output.take(), GameOutputTake::default());
    }
}
