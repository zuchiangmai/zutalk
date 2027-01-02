//! Pure recording lifecycle state machine (`P1.md` §3.6, §3.13.11).

use crate::live::lane::Mode;

/// Order of closing steps for one recording (`P1-16`).
///
/// 1. `Capture`: drop capture so the pump delivers its last blocks and `sink` drops.
/// 2. `Tape`: wait for the tape writer to flush and sync remaining blocks.
/// 3. `Lanes`: wait for caption lanes to drain last words (bounded by `TAIL_MS + PATIENCE_MS`).
/// 4. `Frame`: wait for the frame task to process remaining events and close the draft queue.
/// 5. `Draft`: wait for the draft writer to flush and sync remaining lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Capture,
    Tape,
    Lanes,
    Frame,
    Draft,
}

impl Step {
    /// All closing steps in deterministic shutdown order.
    pub const ALL: [Step; 5] = [Step::Capture, Step::Tape, Step::Lanes, Step::Frame, Step::Draft];

    /// The next closing step, or `None` after `Draft` (moving to `Sealing`).
    pub const fn next(self) -> Option<Step> {
        match self {
            Step::Capture => Some(Step::Tape),
            Step::Tape => Some(Step::Lanes),
            Step::Lanes => Some(Step::Frame),
            Step::Frame => Some(Step::Draft),
            Step::Draft => None,
        }
    }
}

/// Where a recording is (`P1.md` §3.6, §3.13.11). Each closing step waits for one thing, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Opening,
    Recording,
    Paused,
    Closing(Step),
    Sealing,
    Ended(&'static str),
}

impl Phase {
    /// Stable plain code for `recording.phase` log events.
    pub const fn code(&self) -> &'static str {
        match self {
            Phase::Opening => "Opening",
            Phase::Recording => "Recording",
            Phase::Paused => "Paused",
            Phase::Closing(Step::Capture) => "Closing.Capture",
            Phase::Closing(Step::Tape) => "Closing.Tape",
            Phase::Closing(Step::Lanes) => "Closing.Lanes",
            Phase::Closing(Step::Frame) => "Closing.Frame",
            Phase::Closing(Step::Draft) => "Closing.Draft",
            Phase::Sealing => "Sealing",
            Phase::Ended(_) => "Ended",
        }
    }
}

/// What the recording task observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Happened {
    Opened,
    Mode(Mode),
    Reconnect,
    Failed(&'static str),
    StepDone,
}

/// Side effect returned by [`step`] for the recording task to perform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Pause,
    Resume,
    Reconnect,
    Say(&'static str),
    Close(Step),
    Seal,
}

/// Pure transition table of a recording (`P1.md` §3.13.11): given the current `phase`, the closing
/// code carried toward `Ended` (initially `"done"`), and what `happened`, returns the next phase,
/// updated closing code, and effects to run.
pub fn step(
    phase: Phase,
    ending: &'static str,
    happened: Happened,
) -> (Phase, &'static str, Vec<Effect>) {
    match (phase, happened) {
        (Phase::Opening, Happened::Opened) => (Phase::Recording, ending, Vec::new()),
        (Phase::Opening, Happened::Mode(Mode::Stopped)) => {
            (Phase::Closing(Step::Capture), "done", vec![Effect::Close(Step::Capture)])
        }
        (Phase::Opening, Happened::Failed(code)) => {
            let mut effects = Vec::new();
            if code != "done" {
                effects.push(Effect::Say(code));
            }
            effects.push(Effect::Close(Step::Capture));
            (Phase::Closing(Step::Capture), code, effects)
        }
        (Phase::Recording, Happened::Mode(Mode::Paused)) => {
            (Phase::Paused, ending, vec![Effect::Pause])
        }
        (Phase::Recording, Happened::Reconnect) => {
            (Phase::Recording, ending, vec![Effect::Reconnect])
        }
        (Phase::Recording, Happened::Mode(Mode::Stopped)) => {
            (Phase::Closing(Step::Capture), ending, vec![Effect::Close(Step::Capture)])
        }
        (Phase::Recording, Happened::Failed(code)) => {
            let mut effects = Vec::new();
            if code != "done" {
                effects.push(Effect::Say(code));
            }
            effects.push(Effect::Close(Step::Capture));
            (Phase::Closing(Step::Capture), code, effects)
        }
        (Phase::Paused, Happened::Mode(Mode::Recording)) => {
            (Phase::Recording, ending, vec![Effect::Resume])
        }
        (Phase::Paused, Happened::Reconnect) => (Phase::Paused, ending, vec![Effect::Reconnect]),
        (Phase::Paused, Happened::Mode(Mode::Stopped)) => {
            (Phase::Closing(Step::Capture), ending, vec![Effect::Close(Step::Capture)])
        }
        (Phase::Paused, Happened::Failed(code)) => {
            let mut effects = Vec::new();
            if code != "done" {
                effects.push(Effect::Say(code));
            }
            effects.push(Effect::Close(Step::Capture));
            (Phase::Closing(Step::Capture), code, effects)
        }
        (Phase::Closing(current), Happened::StepDone) => match current.next() {
            Some(next) => (Phase::Closing(next), ending, vec![Effect::Close(next)]),
            None => (Phase::Sealing, ending, vec![Effect::Seal]),
        },
        (Phase::Closing(current), Happened::Failed(code)) => {
            if ending == "done" && code != "done" {
                (Phase::Closing(current), code, vec![Effect::Say(code)])
            } else {
                (Phase::Closing(current), ending, Vec::new())
            }
        }
        (Phase::Sealing, Happened::StepDone) => (Phase::Ended(ending), ending, Vec::new()),
        (Phase::Sealing, Happened::Failed(code)) => {
            if ending == "done" && code != "done" {
                (Phase::Ended(code), code, vec![Effect::Say(code)])
            } else {
                (Phase::Ended(ending), ending, Vec::new())
            }
        }
        (Phase::Ended(c), _) => (Phase::Ended(c), c, Vec::new()),
        (
            Phase::Opening,
            Happened::Mode(Mode::Recording | Mode::Paused)
            | Happened::Reconnect
            | Happened::StepDone,
        )
        | (
            Phase::Recording,
            Happened::Opened | Happened::Mode(Mode::Recording) | Happened::StepDone,
        )
        | (Phase::Paused, Happened::Opened | Happened::Mode(Mode::Paused) | Happened::StepDone)
        | (Phase::Closing(_), Happened::Opened | Happened::Mode(_) | Happened::Reconnect)
        | (Phase::Sealing, Happened::Opened | Happened::Mode(_) | Happened::Reconnect) => {
            (phase, ending, Vec::new())
        }
    }
}
