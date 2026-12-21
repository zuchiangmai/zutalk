//! A short local title prompt and navigable tags derived from the same indexed source lines.
//! No audio, translation, speaker identity, prompt markers or recording metadata are needed.

use crate::live::lang::{Script, script};
use crate::record::shelf::ContentTag;
use icu_segmenter::WordSegmenter;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

/// Maximum source characters for one invocation of the on-device model.
const PROMPT_CHARS: usize = 512;
/// Leave room for the focus terms while limiting the prompt prefill on long recordings.
const LONG_EXCERPT_CHARS: usize = 384;
/// The model only sees the strongest cross-section terms, never recording metadata.
const FOCUS_TERMS: usize = 3;
/// Short prompts should cover different parts of the recording.
const BANDS: usize = u8::BITS as usize;
/// Three separated windows distinguish repeated competition from a single transition.
const MIN_COMPETING_BANDS: usize = 3;
/// The recording supports four independently navigable tags.
const MAX_TAGS: usize = 4;
/// A single mention in a full set of representative lines is too little evidence.
const MIN_LONG_LINES: usize = 6;
const EN_FOCUS: &str = "Recurring words";
const ZH_FOCUS: &str = "原文反复出现的词";
const STOP: &[&str] = &[
    "able",
    "about",
    "actually",
    "after",
    "again",
    "also",
    "because",
    "been",
    "before",
    "being",
    "case",
    "could",
    "different",
    "does",
    "everyone",
    "first",
    "from",
    "going",
    "have",
    "hear",
    "hello",
    "here",
    "into",
    "just",
    "kind",
    "know",
    "like",
    "make",
    "many",
    "maybe",
    "more",
    "much",
    "need",
    "okay",
    "only",
    "other",
    "people",
    "please",
    "really",
    "reference",
    "regarding",
    "right",
    "some",
    "somebody",
    "someone",
    "something",
    "than",
    "thank",
    "thanks",
    "that",
    "their",
    "them",
    "then",
    "there",
    "these",
    "they",
    "thing",
    "things",
    "think",
    "this",
    "through",
    "ticket",
    "time",
    "today",
    "very",
    "want",
    "well",
    "were",
    "what",
    "when",
    "where",
    "which",
    "will",
    "with",
    "would",
    "yeah",
    "your",
    "一下",
    "一个",
    "一些",
    "一样",
    "一点",
    "不是",
    "东西",
    "为什么",
    "之前",
    "事情",
    "什么",
    "今天",
    "他们",
    "但是",
    "你们",
    "你好",
    "其实",
    "其实是",
    "再说",
    "别人",
    "到底",
    "可以",
    "可能",
    "后面",
    "听到",
    "因为",
    "大家",
    "大家好",
    "好的",
    "如果",
    "就是",
    "已经",
    "应该",
    "很多",
    "怎么",
    "感觉",
    "我们",
    "所以",
    "时候",
    "比如",
    "比较",
    "没事",
    "没有",
    "然后",
    "然后呢",
    "现在",
    "现在是",
    "的话",
    "真的",
    "知道",
    "等下",
    "编号",
    "自己",
    "觉得",
    "谢谢",
    "起来",
    "还是",
    "还有",
    "这个",
    "这样",
    "这样子",
    "这样的话",
    "这种",
    "这种情况",
    "这里",
    "那个",
    "那么",
    "那种",
    "里面",
    "问题",
    "需要",
];

/// Sanitized input for a single inference. Empty text means keep the existing recording name.
#[derive(Default)]
pub struct TitleExcerpt {
    pub text: String,
    pub language: String,
    pub tags: Vec<ContentTag>,
}

impl TitleExcerpt {
    /// Guide a single decode with repeated source terms. Keep hints out of validation evidence.
    pub fn model_text(&self) -> String {
        let lines = self.text.lines().count();
        if self.tags.is_empty() || lines < MIN_LONG_LINES {
            return self.text.clone();
        }
        let source = self.text.to_lowercase();
        if self.tags.iter().any(|tag| {
            let word = tag.label.to_lowercase();
            source.lines().filter(|line| line.contains(&word)).count() * 2 > lines
        }) {
            return self.text.clone();
        }
        let (prefix, colon, separator) =
            if self.language == "zh" { (ZH_FOCUS, "：", "、") } else { (EN_FOCUS, ": ", ", ") };
        let focus =
            self.tags.iter().take(FOCUS_TERMS).map(|t| t.label.as_str()).collect::<Vec<_>>();
        let prompt = format!("{}\n{prefix}{colon}{}", self.text, focus.join(separator));
        if prompt.chars().count() <= PROMPT_CHARS { prompt } else { self.text.clone() }
    }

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
        let lines: BTreeSet<_> = source.lines().map(str::trim).collect();
        if self.language == "zh" {
            let chars: Vec<_> = folded.chars().collect();
            let matches_phrase = chars.windows(3).any(|window| {
                if !window.iter().all(|&c| matches!(script([c].into_iter()), Some(Script::Han))) {
                    return false;
                }
                let phrase: String = window.iter().collect();
                lines.iter().filter(|line| line.contains(&phrase)).nth(usize::from(long)).is_some()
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
            let mut hits = lines.iter().filter(|line| match kind {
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
    if !(2..=24).contains(&size)
        || !key.chars().all(char::is_alphabetic)
        || STOP.binary_search(&key).is_ok()
    {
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
        || folded.starts_with(ZH_FOCUS)
        || folded.get(..EN_FOCUS.len()).is_some_and(|s| s.eq_ignore_ascii_case(EN_FOCUS))
        || STOP.binary_search(&folded.as_str()).is_ok()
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

impl Evidence {
    fn span(&self) -> usize {
        BANDS - (self.bands.leading_zeros() + self.bands.trailing_zeros()) as usize
    }

    fn at_edge(&self) -> bool {
        self.bands.leading_zeros().max(self.bands.trailing_zeros()) as usize >= BANDS - BANDS / 4
    }

    /// Cap the contribution of local repeats when several subjects compete.
    fn weight(&self, balanced: bool, covered: bool) -> usize {
        let support = self.support();
        if balanced {
            let value = support * support + self.distinct_lines.min(2 * support);
            value * if covered { 2 } else { 3 }
        } else {
            (self.distinct_lines + support) * if covered { 1 } else { 3 }
        }
    }

    fn support(&self) -> usize {
        self.distinct_lines.min(self.bands.count_ones() as usize)
    }
}

struct Candidate {
    band: usize,
    text: String,
    terms: BTreeSet<String>,
}

/// Preserve the original sample windows when filtering would give a short digression
/// extra slots. A single byte covers all windows, independent of recording length.
#[derive(Default)]
struct WindowPlan {
    allowed: u8,
    minimum: u32,
    balanced: bool,
    focused: bool,
    prefer_span: bool,
}

impl WindowPlan {
    /// A tie across several windows calls for balanced sampling. When the most
    /// frequent term is confined to a short stretch, prefer terms reaching at
    /// least half the sample and within one window of the broadest subject.
    fn from_terms(counts: &BTreeMap<String, Evidence>) -> Self {
        let mut lead = 0;
        let mut peak_lines = 0;
        let mut widest = 0;
        for term in counts.values() {
            lead = lead.max(term.support());
            peak_lines = peak_lines.max(term.distinct_lines);
            widest = widest.max(term.bands.count_ones());
        }
        let mut leader_bands = 0u8;
        let mut shared_window = false;
        let mut paired_windows = [0u8; BANDS];
        let mut competing = false;
        let mut leader_lines = 0;
        for term in counts.values().filter(|t| t.support() == lead) {
            leader_lines = leader_lines.max(term.distinct_lines);
            shared_window |= leader_bands & term.bands != 0;
            leader_bands |= term.bands;
            for (i, partners) in paired_windows.iter_mut().enumerate() {
                if term.bands & (1 << i) != 0 {
                    competing |= (*partners & term.bands).count_ones() >= 2;
                    *partners |= term.bands;
                }
            }
        }
        let mut burst = false;
        let mut focused = false;
        let mut edge = false;
        for term in counts.values().filter(|t| t.span() < BANDS / 2 && t.support() < lead) {
            burst |= term.distinct_lines >= leader_lines * 2;
            focused |= lead >= BANDS / 2 && term.distinct_lines == peak_lines;
            edge |= term.distinct_lines > leader_lines && term.at_edge();
        }
        let balanced = burst || (competing && (MIN_COMPETING_BANDS..=BANDS / 2).contains(&lead));
        let minimum = if focused { (lead - 1).max(BANDS / 2) as u32 } else { (widest / 2).max(2) };
        let allowed = if focused && !shared_window { leader_bands } else { u8::MAX };
        Self { allowed, minimum, balanced, focused, prefer_span: balanced && edge }
    }
}

fn excerpt_line<'a>(line: &'a str, limit: usize, tags: &[ContentTag]) -> &'a str {
    let Some((end, _)) = line.char_indices().nth(limit) else { return line };
    let head = &line[..end];
    let contains_topic = |text: &str| tags.iter().any(|tag| text.contains(&tag.label));
    if !contains_topic(head) && contains_topic(line) {
        let start = line.char_indices().rev().nth(limit - 1).map_or(0, |(i, _)| i);
        let tail = &line[start..];
        let tail = if line[..start].ends_with(|c: char| c.is_ascii_alphabetic())
            && tail.starts_with(|c: char| c.is_ascii_alphabetic())
        {
            tail.split_once(' ').map_or(tail, |(_, words)| words)
        } else {
            tail
        };
        if contains_topic(tail) {
            return tail;
        }
    }
    if head.ends_with(|c: char| c.is_ascii_alphabetic())
        && line[end..].starts_with(|c: char| c.is_ascii_alphabetic())
    {
        return head.rsplit_once(' ').map_or(head, |(words, _)| words);
    }
    head
}

/// Derives tags and ranks distinct lines by how often their terms occur across the sample.
pub(crate) fn extract(lines: Vec<(u32, String, String)>) -> TitleExcerpt {
    let segmenter = WordSegmenter::new_dictionary(Default::default());
    let mut seen = BTreeSet::new();
    let mut candidates = Vec::new();
    let mut counts = BTreeMap::<String, Evidence>::new();
    let sample_size = lines.len();
    let (mut zh_rows, mut en_rows) = (0, 0);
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
        let band = i * BANDS / sample_size;
        if distinct {
            zh_rows += usize::from(lang == "zh");
            en_rows += usize::from(lang == "en");
        }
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
            entry.bands |= 1 << band;
        }
        if distinct && !terms.is_empty() {
            candidates.push(Candidate { text, terms, band });
        }
    }
    let plan = if candidates.len() >= BANDS {
        let plan = WindowPlan::from_terms(&counts);
        candidates.retain(|line| {
            plan.allowed & (1 << line.band) != 0
                && line.terms.iter().any(|term| counts[term].bands.count_ones() >= plan.minimum)
        });
        plan
    } else {
        WindowPlan::default()
    };
    if candidates.is_empty() {
        return TitleExcerpt::default();
    }
    let chinese = candidates
        .iter()
        .filter(|line| {
            line.terms.iter().any(|word| matches!(script(word.chars()), Some(Script::Han)))
        })
        .count();
    let language = if en_rows >= BANDS && en_rows > zh_rows * 2 {
        "en"
    } else if chinese * 2 >= candidates.len() {
        "zh"
    } else {
        "en"
    };
    let total = candidates.iter().map(|line| line.text.chars().count() + 1).sum::<usize>();
    let budget = if candidates.len() >= BANDS && total > PROMPT_CHARS + 1 {
        LONG_EXCERPT_CHARS
    } else {
        PROMPT_CHARS
    };
    let mut selection = Vec::new();
    let mut covered = BTreeSet::<&String>::new();
    let keep_all = total <= budget + 1 && (!plan.focused || candidates.len() <= BANDS);
    let by_window = !keep_all && (plan.balanced || plan.focused);
    let bands = if by_window {
        BANDS
    } else if keep_all {
        candidates.len()
    } else {
        BANDS.min(candidates.len())
    };
    for band in 0..bands {
        let (start, end) = if by_window {
            (
                candidates.partition_point(|line| line.band < band),
                candidates.partition_point(|line| line.band <= band),
            )
        } else {
            (band * candidates.len() / bands, (band + 1) * candidates.len() / bands)
        };
        let best = candidates[start..end].iter().max_by_key(|line| {
            let score: usize = line
                .terms
                .iter()
                .map(|key| counts[key].weight(plan.balanced, covered.contains(key)))
                .sum();
            score * score / line.terms.len()
        });
        if let Some(line) = best {
            covered.extend(line.terms.iter());
            selection.push(line.text.as_str());
        }
    }
    let tag_minimum = if plan.focused { plan.minimum } else { 2 };
    let mut ranked: Vec<_> = counts
        .into_values()
        .filter(|e| e.distinct_lines > 1 && e.bands.count_ones() >= tag_minimum)
        .collect();
    ranked.sort_by_key(|e| {
        let span = if plan.prefer_span { e.span() } else { 0 };
        (Reverse(e.support()), Reverse(span), Reverse(e.distinct_lines), e.first.at_ms)
    });
    let tags: Vec<_> = ranked.into_iter().take(MAX_TAGS).map(|e| e.first).collect();
    let mut text = String::new();
    let mut remaining = budget + 1;
    for (i, line) in selection.iter().enumerate() {
        let share = remaining / (selection.len() - i) - 1;
        let limit = if total <= budget + 1 { budget } else { share };
        if i != 0 {
            text.push('\n');
        }
        let part = excerpt_line(line, limit, &tags);
        text.push_str(part);
        remaining -= part.chars().count() + 1;
    }
    TitleExcerpt { text, language: language.to_owned(), tags }
}
