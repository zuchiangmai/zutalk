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
/// A single mention in a full set of representative lines is too little evidence.
const MIN_LONG_LINES: usize = 6;
const STOP: &[&str] = &[
    "about",
    "after",
    "again",
    "also",
    "before",
    "been",
    "being",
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
    "因为",
    "所以",
    "感觉",
    "如果",
    "觉得",
    "自己",
    "但是",
    "这里",
    "一下",
    "知道",
    "编号",
];

/// Sanitized input for a single inference. Empty text means keep the existing recording name.
#[derive(Default)]
pub struct TitleExcerpt {
    pub text: String,
    pub language: String,
    pub tags: Vec<ContentTag>,
}

impl TitleExcerpt {
    /// Require at least one concrete topic shared with the excerpt. Longer prompts
    /// require evidence in separate lines or an independently repeated source tag.
    pub fn validated_title(&self, raw: &str) -> Option<String> {
        let safe = clean_title(raw)?;
        let title = if self.language == "zh" {
            let text = safe.strip_prefix("讨论对象：").unwrap_or(&safe).trim();
            let headline = text
                .split_once('：')
                .filter(|(head, rest)| head.chars().count() >= 4 && rest.contains(['，', '；']));
            clean_title(headline.map_or(text, |(head, _)| head))?
        } else {
            safe.trim_end_matches('.').to_owned()
        };
        let source = self.text.to_lowercase();
        let folded = title.to_lowercase();
        let long = source.lines().count() >= MIN_LONG_LINES;
        if self.language == "zh" {
            let chars: Vec<_> = folded.chars().collect();
            let matches_phrase = chars.windows(3).any(|window| {
                if !window.iter().all(|&c| matches!(script([c].into_iter()), Some(Script::Han))) {
                    return false;
                }
                let phrase: String = window.iter().collect();
                source
                    .lines()
                    .filter(|line| line.contains(&phrase))
                    .nth(usize::from(long))
                    .is_some()
            });
            if matches_phrase {
                return Some(title);
            }
        }
        let segmenter = WordSegmenter::new_dictionary(Default::default());
        let mut start = 0;
        for end in segmenter.segment_str(&folded) {
            let word = &folded[start..end];
            start = end;
            let Some(kind) = topic_script(word) else { continue };
            let mut hits = source.lines().filter(|line| match kind {
                Script::Latin => line.split(|ch: char| !ch.is_alphanumeric()).any(|s| s == word),
                _ => line.contains(word),
            });
            if hits.next().is_some()
                && (!long
                    || hits.next().is_some()
                    || self.tags.iter().any(|tag| tag.label.to_lowercase() == word))
            {
                return Some(title);
            }
        }
        None
    }
}

fn topic_script(key: &str) -> Option<Script> {
    let size = key.chars().count();
    if !(2..=24).contains(&size) || !key.chars().all(char::is_alphabetic) || STOP.contains(&key) {
        return None;
    }
    match script(key.chars()) {
        Some(Script::Han) => Some(Script::Han),
        Some(Script::Latin) if size >= 4 => Some(Script::Latin),
        _ => None,
    }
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

struct Evidence {
    distinct_lines: usize,
    bands: u8,
    first: ContentTag,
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
    let mut counts = BTreeMap::<String, Evidence>::new();
    let sample_size = lines.len();
    for (i, (at_ms, language, raw)) in lines.into_iter().enumerate() {
        let lang = language.split(['-', '_']).next().unwrap_or_default().to_ascii_lowercase();
        if !matches!(lang.as_str(), "" | "und" | "zh" | "en") {
            continue;
        }
        let text = redact(&raw);
        if text.is_empty() {
            continue;
        }
        let distinct = seen.insert(text.to_lowercase());
        let mut terms = BTreeSet::new();
        let mut start = 0;
        for end in segmenter.segment_str(&text) {
            let word = &text[start..end];
            start = end;
            let key = word.to_lowercase();
            if topic_script(&key).is_none() || !terms.insert(key.clone()) {
                continue;
            }
            let entry = counts.entry(key).or_insert_with(|| Evidence {
                distinct_lines: 0,
                bands: 0,
                first: ContentTag { label: word.to_owned(), at_ms },
            });
            entry.distinct_lines += usize::from(distinct);
            entry.bands |= 1 << (i * BANDS / sample_size);
        }
        if distinct && !terms.is_empty() {
            candidates.push(Candidate { text, terms });
        }
    }
    if candidates.len() >= BANDS {
        let strongest = counts.values().map(|e| e.bands.count_ones()).max().unwrap_or_default();
        let threshold = (strongest / 2).max(2);
        candidates.retain(|line| {
            line.terms.iter().any(|term| counts[term].bands.count_ones() >= threshold)
        });
    }
    if candidates.is_empty() {
        return TitleExcerpt::default();
    }
    let chinese = candidates
        .iter()
        .filter(|line| {
            line.terms.iter().any(|word| matches!(script(word.chars()), Some(Script::Han)))
        })
        .count();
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
                    let evidence = &counts[key];
                    let weight = evidence.distinct_lines + evidence.bands.count_ones() as usize;
                    weight * if covered.contains(key) { 1 } else { 3 }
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
    let mut ranked: Vec<_> = counts.into_values().filter(|e| e.distinct_lines > 1).collect();
    ranked
        .sort_by_key(|e| (Reverse(e.bands.count_ones()), Reverse(e.distinct_lines), e.first.at_ms));
    let tags = ranked.into_iter().take(MAX_TAGS).map(|e| e.first).collect();
    TitleExcerpt { text, language: language.to_owned(), tags }
}
