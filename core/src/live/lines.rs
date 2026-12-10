//! Speech-recognition tokens become lines. The same rules run on the live stream and, after
//! the session, on the whole-session transcription. Values in, values out: no IO, no clock.

use crate::live::lang::{self, Script, profile};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use ts_rs::TS;

/// Maximum consecutive-word period scanned when collapsing ASR repetition loops.
const MAX_LOOP_PERIOD: usize = 6;
/// Maximum normalized character length of one repeated loop unit (guards long speech clauses).
const MAX_LOOP_UNIT_CHARS: usize = 48;
/// Minimum consecutive repeats of a single word before collapsing an ASR loop.
const MIN_SINGLE_LOOP_REPS: usize = 5;
/// Minimum consecutive repeats of a multi-word phrase before collapsing an ASR loop.
const MIN_PHRASE_LOOP_REPS: usize = 4;
/// Repeats at or above this threshold indicate severe decoder lockup and drop all loop copies.
const DROP_ALL_LOOP_REPS: usize = 8;

fn is_clause_punct(c: char) -> bool {
    matches!(
        c,
        '.' | ','
            | '!'
            | '?'
            | ';'
            | ':'
            | '、'
            | '。'
            | '！'
            | '？'
            | '，'
            | '…'
            | '"'
            | '\''
            | '”'
            | '’'
            | '「'
            | '』'
            | '('
            | ')'
            | '（'
            | '）'
            | '['
            | ']'
            | '【'
            | '】'
            | '-'
    )
}

fn normalize_unit(raw: &str) -> String {
    let trimmed = raw.trim_matches(|c: char| c.is_whitespace() || is_clause_punct(c));
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_space = false;
    for ch in trimmed.chars().flat_map(char::to_lowercase) {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

fn collapse_runs(norms: &[String]) -> Vec<bool> {
    let mut keep = vec![true; norms.len()];
    let mut i = 0usize;
    while i < norms.len() {
        let mut matched = None;
        for p in 1..=MAX_LOOP_PERIOD {
            if i + p > norms.len() {
                break;
            }
            if norms[i..i + p].iter().any(String::is_empty) {
                continue;
            }
            let unit_chars: usize = norms[i..i + p].iter().map(|s| s.chars().count()).sum();
            if unit_chars == 0 || unit_chars > MAX_LOOP_UNIT_CHARS {
                continue;
            }
            let mut reps = 1usize;
            while i + (reps + 1) * p <= norms.len() {
                let same = (0..p).all(|k| norms[i + k] == norms[i + reps * p + k]);
                if same {
                    reps += 1;
                } else {
                    break;
                }
            }
            let min_reps = if p == 1 { MIN_SINGLE_LOOP_REPS } else { MIN_PHRASE_LOOP_REPS };
            if reps >= min_reps {
                matched = Some((p, reps));
                break;
            }
        }
        if let Some((p, reps)) = matched {
            let retain = if reps >= DROP_ALL_LOOP_REPS { 0 } else { p };
            for slot in &mut keep[i + retain..i + reps * p] {
                *slot = false;
            }
            i += reps * p;
        } else {
            i += 1;
        }
    }
    keep
}

fn split_lexical_spans(text: &str) -> Vec<&str> {
    let mut spans = Vec::new();
    let mut start = 0usize;
    let mut saw_word = false;
    let mut ended_punct = false;
    for (idx, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if saw_word && start < idx {
                let slice = &text[start..idx];
                if !normalize_unit(slice).is_empty() {
                    spans.push(slice);
                    start = idx;
                    saw_word = false;
                    ended_punct = false;
                }
            }
            continue;
        }
        if ended_punct && !is_clause_punct(ch) && !ch.is_ascii_digit() && start < idx {
            let slice = &text[start..idx];
            if !normalize_unit(slice).is_empty() {
                spans.push(slice);
                start = idx;
                saw_word = false;
                ended_punct = false;
            }
        }
        if is_clause_punct(ch) {
            if saw_word {
                ended_punct = true;
            }
        } else {
            saw_word = true;
            ended_punct = false;
        }
    }
    if start < text.len() {
        spans.push(&text[start..]);
    }
    spans
}

/// Removes consecutive ASR repetition hallucination loops from finalized line text while preserving
/// natural short emphasis (`<= 4` single-word or `<= 3` multi-word repeats).
pub fn clean_repeated_text(text: &str) -> String {
    let spans = split_lexical_spans(text);
    if spans.len() < MIN_PHRASE_LOOP_REPS {
        return text.to_owned();
    }
    let norms: Vec<String> = spans.iter().map(|s| normalize_unit(s)).collect();
    let keep = collapse_runs(&norms);
    if keep.iter().all(|&k| k) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    for (span, keep_span) in spans.into_iter().zip(keep) {
        if keep_span {
            if out.is_empty() {
                out.push_str(span.trim_start());
            } else {
                out.push_str(span);
            }
        }
    }
    out
}

/// Removes consecutive ASR repetition hallucination loops across a token sequence before line
/// assembly, merging BPE subword pieces into whole words first.
pub fn clean_tokens(tokens: &[Token]) -> Vec<Token> {
    if tokens.len() < MIN_PHRASE_LOOP_REPS {
        return tokens.to_vec();
    }
    let mut out = Vec::with_capacity(tokens.len());
    let mut idx = 0usize;
    while idx < tokens.len() {
        if tokens[idx].into.is_some() {
            out.push(tokens[idx].clone());
            idx += 1;
            continue;
        }
        let run_start = idx;
        while idx < tokens.len() && tokens[idx].into.is_none() {
            idx += 1;
        }
        let run = &tokens[run_start..idx];
        let mut groups: Vec<(usize, usize, String)> = Vec::new();
        for (ti, tok) in run.iter().enumerate() {
            let trimmed = tok.text.trim();
            if trimmed.is_empty() {
                if let Some(last) = groups.last_mut() {
                    last.1 = ti + 1;
                    last.2.push_str(&tok.text);
                }
                continue;
            }
            let starts_ws = tok.text.starts_with(char::is_whitespace);
            let only_punct = normalize_unit(&tok.text).is_empty();
            let prev_ended_punct = groups
                .last()
                .and_then(|(_, _, raw)| raw.trim_end().chars().next_back())
                .is_some_and(is_clause_punct);
            let first_ch = trimmed.chars().next();
            let should_merge = !groups.is_empty()
                && (only_punct
                    || (!starts_ws
                        && (!prev_ended_punct || first_ch.is_some_and(|c| c.is_ascii_digit()))));
            if should_merge {
                let last = groups.last_mut().expect("non-empty groups");
                last.1 = ti + 1;
                last.2.push_str(&tok.text);
            } else {
                groups.push((ti, ti + 1, tok.text.clone()));
            }
        }
        let norms: Vec<String> = groups.iter().map(|(_, _, raw)| normalize_unit(raw)).collect();
        let keep = collapse_runs(&norms);
        for ((start_t, end_t, _), keep_group) in groups.into_iter().zip(keep) {
            if keep_group {
                out.extend(run[start_t..end_t].iter().cloned());
            }
        }
    }
    out
}

/// A new speaker label on the same language is another person only after this much
/// silence: the service's labels flip inside a word now and then.
const TURN_PAUSE_MS: u32 = 200;
/// A word that follows a longer silence than this starts something new.
const EMBED_PAUSE_MS: u32 = 700;
/// A sentence in another script takes in this many Latin words in a row, and no more.
const EMBED_MAX: usize = 2;

/// One piece of text from the service. A word is one or more tokens and opens with a space.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token {
    pub text: String,
    pub start_ms: u32, // on the capture clock; a translation carries no times
    pub end_ms: u32,
    pub is_final: bool,   // settled; otherwise a guess the next response replaces
    pub speaker: String,  // the service's label for the voice; empty when it gave none
    pub language: String, // the language spoken, as the service labelled it; empty when not
    pub into: Option<String>, // on a translation: the language it is in
}

/// What a response ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Boundary {
    None,
    Provider, // the service's own `<end>` or `<fin>`: the connection carries on past it
    Seam,     // a reconnect or the stop: nothing more will come
}

/// What one voice said in one language, from `t0` to `t1` on the capture clock.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(default)]
pub struct Line {
    pub t0: u32,
    pub t1: u32,
    pub speaker: String,
    pub language: String, // `und` until a letter or a label says which
    pub text: String,
    pub translations: BTreeMap<String, String>,
    pub incomplete: bool, // holds words the service never settled
}

#[derive(Debug, Clone, Default)]
struct OpenLine {
    line: Line,
    raw_language: String,
}

#[derive(Debug, Clone, Default)]
pub struct Assembler {
    spoken: Vec<String>,
    lines: Vec<OpenLine>,
    guesses: Vec<Token>,
    cursor: usize,
    /// The Latin words the last line took in since its own script last spoke: the byte
    /// they start at, when they started, and when the line ended before them.
    run: Option<(usize, u32, u32)>,
}

/// An unknown label fits any.
fn same(a: &str, b: &str) -> bool {
    a.is_empty() || b.is_empty() || a == b
}

fn latin(text: impl IntoIterator<Item = char>) -> bool {
    lang::script(text) == Some(Script::Latin)
}

impl Assembler {
    /// `spoken` are the session's languages: evidence for words that come with no usable label.
    pub fn new(spoken: &[&str]) -> Self {
        Self { spoken: spoken.iter().map(|l| l.to_string()).collect(), ..Self::default() }
    }

    /// One response and what it ended. Lines finish at a boundary, all at once: until then
    /// a translation may still be on its way to any of them.
    pub fn push(&mut self, tokens: &[Token], boundary: Boundary) -> Vec<Line> {
        // Guesses are a whole revision, not a delta: the previous ones go.
        self.guesses = tokens.iter().filter(|t| !t.is_final).cloned().collect();
        tokens.iter().filter(|t| t.is_final).for_each(|t| self.take(t));
        if boundary == Boundary::None { Vec::new() } else { self.close(boundary) }
    }

    /// The lines still open, guesses included, as a stop right now would leave them.
    pub fn tail(&self) -> Vec<Line> {
        self.clone().close(Boundary::Seam)
    }

    /// At a seam the guesses are the only record of that speech, and are kept. At the
    /// service's own boundary they open the next sentence and will come again; only a
    /// translation still trailing belongs to what was said before it.
    fn close(&mut self, at: Boundary) -> Vec<Line> {
        let kept = |t: &&Token| at == Boundary::Seam || t.into.is_some();
        std::mem::take(&mut self.guesses).iter().filter(kept).for_each(|t| self.take(t));
        (self.cursor, self.run) = (0, None);
        let lines = std::mem::take(&mut self.lines).into_iter().map(|open| {
            let mut line = open.line;
            if line.language.is_empty() {
                line.language = "und".into();
            }
            let said = profile(&line.language);
            let normalized = said.normalize(&line.text);
            line.text = clean_repeated_text(&normalized).trim().to_string();
            line.translations.retain(|into, text| {
                *text = profile(into).polish(text, said).trim().to_string();
                *into != line.language && !text.is_empty()
            });
            line
        });
        lines.filter(|line| !line.text.is_empty()).collect()
    }

    fn take(&mut self, t: &Token) {
        let Some(into) = &t.into else { return self.speak(t) };
        let fits = |open: &OpenLine| {
            let l = &open.line;
            l.language != *into
                && same(&l.speaker, &t.speaker)
                && (same(&l.language, &t.language)
                    || (!open.raw_language.is_empty() && same(&open.raw_language, &t.language)))
        };
        let n = self.lines.len();
        if let Some(i) = (self.cursor..n).chain(0..self.cursor).find(|&i| fits(&self.lines[i])) {
            self.cursor = i;
            *self.lines[i].line.translations.entry(into.clone()).or_default() += &t.text;
        }
    }

    /// A word joins the last line, or opens the next when the voice or the language changed.
    fn speak(&mut self, t: &Token) {
        let unique = lang::written_in(&t.text, &self.spoken);
        let lettered = t.text.chars().any(char::is_alphabetic);
        let tagged = lettered && !t.language.is_empty() && t.language != "und";
        let script_fits = tagged
            && lang::script(t.text.chars())
                .is_none_or(|script| profile(&t.language).scripts.contains(&script));
        let mut language = if script_fits {
            t.language.as_str()
        } else {
            unique.unwrap_or(if lettered { &t.language } else { "" })
        };
        let mut raw_candidate = lettered && !t.language.is_empty();
        let mut replace_raw = false;
        let mut next = Line { t0: t.start_ms, t1: t.start_ms, ..Line::default() };
        let mut turn = true;
        if let Some(open) = self.lines.last_mut() {
            let line = &mut open.line;
            let pause = t.start_ms.saturating_sub(line.t1);
            let (voice, paused) = (!same(&line.speaker, &t.speaker), pause >= TURN_PAUSE_MS);
            let word = latin(t.text.chars().next()) && latin(line.text.chars().next_back());
            let word = word && !(voice && paused);
            if word {
                language = "";
                raw_candidate = false;
            }
            let tongue = !same(&line.language, language);
            let soon = tongue && !voice && pause < EMBED_PAUSE_MS;
            let words = |text: &str| text.split_whitespace().count();
            let embedded = soon
                && latin(t.text.chars())
                && !profile(&line.language).scripts.contains(&Script::Latin)
                && self.run.is_none_or(|(at, ..)| words(&line.text[at..]) < EMBED_MAX);
            let head = line.text.trim_end();
            let opens = soon
                && unique.is_some()
                && latin(head.chars())
                && words(head) <= EMBED_MAX
                && !(paused && head.ends_with(['.', '?', '!']));
            replace_raw = opens;
            turn = if tongue { !embedded && !opens } else { voice && paused };
            if turn
                && soon
                && latin(t.text.chars())
                && let Some((at, start, end)) = self.run
            {
                (next.text, next.t0, line.t1) = (line.text.split_off(at), start, end);
            } else if embedded {
                self.run.get_or_insert((line.text.len(), t.start_ms, line.t1));
                language = "";
                raw_candidate = false;
            } else if !tongue && !word {
                self.run = None;
            }
        }
        if turn {
            self.lines.push(OpenLine { line: next, raw_language: String::new() });
            self.run = None;
        }
        let Some(open) = self.lines.last_mut() else { return };
        let line = &mut open.line;
        line.text += &t.text;
        (line.t0, line.t1) = (line.t0.min(t.start_ms), line.t1.max(t.end_ms));
        line.incomplete |= !t.is_final;
        if !t.speaker.is_empty() {
            line.speaker.clone_from(&t.speaker);
        }
        if !language.is_empty() {
            line.language = language.to_string();
        }
        if raw_candidate && (open.raw_language.is_empty() || replace_raw) {
            open.raw_language.clone_from(&t.language);
        }
    }
}
