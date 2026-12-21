//! A short local title prompt and navigable tags derived from the same indexed source lines.
//! No audio, translation, speaker identity, prompt markers or recording metadata are needed.

use crate::live::lang::{Script, script};
use crate::record::shelf::ContentTag;
use icu_segmenter::WordSegmenter;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

/// Maximum source characters for one invocation of the on-device model.
const PROMPT_CHARS: usize = 512;
/// Short prompts should cover different parts of the recording.
const BANDS: usize = 8;
/// The recording supports four independently navigable tags.
const MAX_TAGS: usize = 4;
const STOP: &[&str] = &[
    "about",
    "after",
    "again",
    "also",
    "before",
    "could",
    "does",
    "everyone",
    "from",
    "have",
    "hear",
    "hello",
    "here",
    "just",
    "like",
    "need",
    "okay",
    "please",
    "some",
    "thank",
    "thanks",
    "that",
    "their",
    "them",
    "then",
    "there",
    "these",
    "they",
    "this",
    "today",
    "very",
    "well",
    "what",
    "when",
    "where",
    "will",
    "with",
    "would",
    "yeah",
    "your",
    "case",
    "ticket",
    "reference",
    "一个",
    "今天",
    "什么",
    "你们",
    "可以",
    "听到",
    "大家",
    "大家好",
    "你好",
    "好的",
    "我们",
    "这个",
    "那个",
    "就是",
    "没事",
    "然后",
    "现在",
    "等下",
    "再说",
    "谢谢",
    "还有",
    "需要",
    "编号",
];

/// Sanitized input for a single inference. Empty text means keep the existing recording name.
#[derive(Default)]
pub struct TitleExcerpt {
    pub text: String,
    pub language: String,
    pub tags: Vec<ContentTag>,
}

fn sensitive(token: &str) -> bool {
    token.contains(['@', '＠', '<', '>', '＜', '＞'])
        || token.contains("://")
        || token.contains("www.")
        || token.chars().filter(|c| c.is_numeric()).nth(2).is_some()
        || token.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
}

/// Reject malformed, identifying and instruction-like output rather than repairing it into a title.
pub fn clean_title(raw: &str) -> Option<String> {
    if raw.chars().count() > 80 || sensitive(raw) {
        return None;
    }
    let bare = raw
        .trim()
        .trim_matches(['"', '\'', '“', '”', '‘', '’', '「', '」', '『', '』', '《', '》']);
    let title = bare.split_whitespace().collect::<Vec<_>>().join(" ");
    let folded = title.to_lowercase();
    let prefix = folded.split_once([':', '：']).map(|(head, _)| head.trim());
    if title.chars().filter(|c| c.is_alphabetic()).count() < 2
        || title.contains(['{', '}', '`', '#', '。'])
        || title.contains(". ")
        || matches!(prefix, Some("title" | "标题" | "录音标题" | "assistant" | "system" | "user"))
        || STOP.contains(&folded.as_str())
        || folded == "ok"
    {
        return None;
    }
    Some(title)
}

fn redact(line: &str) -> String {
    let text: String = line
        .split_inclusive(|c: char| c.is_whitespace() || "，。？！；、,;".contains(c))
        .map(|part| if sensitive(part.trim()) { " " } else { part })
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct Candidate {
    text: String,
    terms: BTreeSet<String>,
}

/// Derives tags and ranks distinct lines by how often their terms occur across the sample.
pub(crate) fn extract(lines: Vec<(u32, String, String)>) -> TitleExcerpt {
    let segmenter = WordSegmenter::new_dictionary(Default::default());
    let mut seen = BTreeSet::new();
    let mut candidates = Vec::new();
    let mut counts = BTreeMap::<String, (usize, ContentTag)>::new();
    let mut chinese = 0;
    for (at_ms, language, raw) in lines {
        let lang = language.split(['-', '_']).next().unwrap_or_default().to_ascii_lowercase();
        if !matches!(lang.as_str(), "" | "und" | "zh" | "en") {
            continue;
        }
        let text = redact(&raw);
        if text.is_empty() || !seen.insert(text.to_lowercase()) {
            continue;
        }
        let mut terms = BTreeSet::new();
        let mut has_han = false;
        let mut start = 0;
        for end in segmenter.segment_str(&text) {
            let word = &text[start..end];
            start = end;
            let size = word.chars().count();
            if !(2..=24).contains(&size) || !word.chars().all(char::is_alphabetic) {
                continue;
            }
            let key = word.to_lowercase();
            if STOP.contains(&key.as_str()) || terms.contains(&key) {
                continue;
            }
            match script(word.chars()) {
                Some(Script::Han) => has_han = true,
                Some(Script::Latin) if size >= 4 => {}
                _ => continue,
            }
            let entry = counts
                .entry(key.clone())
                .or_insert_with(|| (0, ContentTag { label: word.to_owned(), at_ms }));
            entry.0 += 1;
            terms.insert(key);
        }
        if !terms.is_empty() {
            chinese += usize::from(has_han);
            candidates.push(Candidate { text, terms });
        }
    }
    if candidates.is_empty() {
        return TitleExcerpt::default();
    }
    let language = if chinese * 2 >= candidates.len() { "zh" } else { "en" };
    let total = candidates.iter().map(|line| line.text.chars().count() + 1).sum::<usize>();
    let mut selection = Vec::new();
    let mut covered = BTreeSet::<&String>::new();
    let bands =
        if total <= PROMPT_CHARS + 1 { candidates.len() } else { BANDS.min(candidates.len()) };
    for band in 0..bands {
        let start = band * candidates.len() / bands;
        let end = (band + 1) * candidates.len() / bands;
        let best = candidates[start..end].iter().max_by_key(|line| {
            let score: usize = line
                .terms
                .iter()
                .map(|key| {
                    let frequency = counts.get(key).map_or(0, |entry| entry.0);
                    frequency * if covered.contains(key) { 1 } else { 3 }
                })
                .sum();
            score * score / line.terms.len()
        });
        if let Some(line) = best {
            covered.extend(line.terms.iter());
            selection.push(line.text.as_str());
        }
    }
    let mut text = String::new();
    let mut remaining = PROMPT_CHARS + 1;
    for (i, line) in selection.iter().enumerate() {
        let share = remaining / (selection.len() - i) - 1;
        let limit = if total <= PROMPT_CHARS + 1 { PROMPT_CHARS } else { share };
        if i != 0 {
            text.push('\n');
        }
        let part = &line[..line.char_indices().nth(limit).map_or(line.len(), |(at, _)| at)];
        text.push_str(part);
        remaining -= part.chars().count() + 1;
    }
    let mut ranked: Vec<_> = counts.into_values().filter(|(count, _)| *count > 1).collect();
    ranked.sort_by_key(|(count, tag)| (Reverse(*count), tag.at_ms));
    let tags = ranked.into_iter().take(MAX_TAGS).map(|(_, tag)| tag).collect();
    TitleExcerpt { text, language: language.to_owned(), tags }
}
