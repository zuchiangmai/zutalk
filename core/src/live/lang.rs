//! What differs between languages, as data: one language is one row of `ALL`. Nothing else
//! in the app knows a language by name; it asks the row.

use icu_normalizer::ComposingNormalizerBorrowed as Normalizer;
use icu_segmenter::{GraphemeClusterSegmenter as Graphemes, WordSegmenter as Words};
use std::ops::RangeInclusive;

/// Writing systems distinguished for script-evidence attribution and translation guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Script {
    Latin,
    Han,
    Kana,
    Hangul,
    Thai,
    Cyrillic,
    Arabic,
    Hebrew,
    Greek,
    Devanagari,
    Bengali,
    Gurmukhi,
    Gujarati,
    Tamil,
    Telugu,
    Kannada,
    Malayalam,
}

/// What captions reveal, wrap and count by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// Set apart by spaces.
    Word,
    /// One extended grapheme cluster at a time.
    Char,
    /// Dictionary-segmented words where a script runs words together.
    Icu,
}

/// One step of setting the service's text the way people write it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Norm {
    Nfc,
    /// Composes Thai NIKHAHIT + SARA AA into single-letter SARA AM in either tone order.
    SaraAm,
    /// Binds French double punctuation (`?`, `!`, `;`, `:`, `«`, `»`) with narrow no-break spaces.
    FrenchSpace,
    /// Drops the service's spaces beside punctuation that brings its own. The ranges are
    /// listed: a character class would take Thai vowel signs and tone marks along.
    Punct(&'static [RangeInclusive<u32>]),
}

/// Complete declarative mechanics for one language.
#[derive(Debug, Clone, Copy)]
pub struct Profile {
    pub lang: &'static str,
    pub scripts: &'static [Script],
    pub unit: Unit,
    pub spaced: bool,
    pub reveal_per_s: f32,
    pub cue_max: u16,
    pub stops: &'static str,
    pub norm: &'static [Norm],
    pub prompt: &'static str,
    pub forbid: &'static [&'static str],
}

const WIDE: &[RangeInclusive<u32>] =
    &[0x3000..=0x303F, 0xFF01..=0xFF20, 0xFF3B..=0xFF40, 0xFF5B..=0xFF65];

#[rustfmt::skip]
pub const LATIN: Profile = Profile { lang: "en", scripts: &[Script::Latin], unit: Unit::Word,
    spaced: true, reveal_per_s: 4.0, cue_max: 14, stops: ".?!", norm: &[Norm::Nfc], prompt: "",
    forbid: &[] };
#[rustfmt::skip]
pub const HAN: Profile = Profile { lang: "zh", scripts: &[Script::Han], unit: Unit::Char,
    spaced: false, reveal_per_s: 7.0, cue_max: 22, stops: "。？！",
    norm: &[Norm::Nfc, Norm::Punct(WIDE)], ..LATIN };
#[rustfmt::skip]
const CYRILLIC: Profile = Profile { lang: "ru", scripts: &[Script::Cyrillic], cue_max: 12, ..LATIN };
#[rustfmt::skip]
const ARABIC: Profile = Profile { lang: "ar", scripts: &[Script::Arabic], reveal_per_s: 3.6,
    cue_max: 12, stops: ".?!؟۔", ..LATIN };
#[rustfmt::skip]
const DEVANAGARI: Profile = Profile { lang: "hi", scripts: &[Script::Devanagari], reveal_per_s: 3.8,
    cue_max: 13, stops: ".?!।॥", ..LATIN };

/// Every language supported by the realtime and async speech services, ordered with primary
/// multilingual meeting languages first.
#[rustfmt::skip]
pub static ALL: &[Profile] = &[
    LATIN,
    Profile { lang: "fr", norm: &[Norm::Nfc, Norm::FrenchSpace],
        prompt: "Use vous unless speakers plainly use tu.", ..LATIN },
    Profile { lang: "es", ..LATIN },
    Profile { lang: "de", cue_max: 12, ..LATIN },
    HAN,
    Profile { lang: "ja", scripts: &[Script::Kana, Script::Han], unit: Unit::Icu,
        reveal_per_s: 4.5, cue_max: 14, prompt: "Use です/ます form.", ..HAN },
    Profile { lang: "ko", scripts: &[Script::Hangul], reveal_per_s: 3.5, cue_max: 10,
        prompt: "Use 합쇼체.", ..LATIN },
    Profile { lang: "th", scripts: &[Script::Thai], unit: Unit::Icu, spaced: false,
        reveal_per_s: 5.0, cue_max: 10, stops: "", norm: &[Norm::Nfc, Norm::SaraAm],
        prompt: "Polite neutral register. The speaker's gender is unknown: \
                 never use ผม, ฉัน, ดิฉัน, ครับ, ค่ะ, คะ.",
        forbid: &["ครับ", "ค่ะ", "ผม", "ดิฉัน"] },
    Profile { lang: "vi", prompt: "Use polite neutral tôi/bạn unless kinship is explicit.", ..LATIN },
    Profile { lang: "id", prompt: "Use polite neutral saya/Anda unless informal register is clear.", ..LATIN },
    Profile { lang: "ms", ..LATIN },
    Profile { lang: "tl", ..LATIN },
    Profile { lang: "pt", ..LATIN },
    Profile { lang: "it", ..LATIN },
    Profile { lang: "nl", cue_max: 12, ..LATIN },
    CYRILLIC,
    Profile { lang: "uk", ..CYRILLIC },
    Profile { lang: "pl", cue_max: 12, ..LATIN },
    Profile { lang: "tr", cue_max: 11, ..LATIN },
    ARABIC,
    Profile { lang: "fa", ..ARABIC },
    Profile { lang: "ur", ..ARABIC },
    Profile { lang: "he", scripts: &[Script::Hebrew], reveal_per_s: 3.6, cue_max: 12, ..LATIN },
    DEVANAGARI,
    Profile { lang: "mr", ..DEVANAGARI },
    Profile { lang: "bn", scripts: &[Script::Bengali], ..DEVANAGARI },
    Profile { lang: "pa", scripts: &[Script::Gurmukhi], ..DEVANAGARI },
    Profile { lang: "gu", scripts: &[Script::Gujarati], ..DEVANAGARI },
    Profile { lang: "ta", scripts: &[Script::Tamil], cue_max: 10, ..LATIN },
    Profile { lang: "te", scripts: &[Script::Telugu], cue_max: 11, ..LATIN },
    Profile { lang: "kn", scripts: &[Script::Kannada], cue_max: 11, ..LATIN },
    Profile { lang: "ml", scripts: &[Script::Malayalam], cue_max: 10, ..LATIN },
    Profile { lang: "el", scripts: &[Script::Greek], cue_max: 12, stops: ".?!;;", ..LATIN },
    Profile { lang: "sv", cue_max: 12, ..LATIN },
    Profile { lang: "no", cue_max: 12, ..LATIN },
    Profile { lang: "da", cue_max: 12, ..LATIN },
    Profile { lang: "fi", cue_max: 10, ..LATIN },
    Profile { lang: "cs", cue_max: 12, ..LATIN },
    Profile { lang: "sk", cue_max: 12, ..LATIN },
    Profile { lang: "hu", cue_max: 11, ..LATIN },
    Profile { lang: "ro", ..LATIN },
    Profile { lang: "bg", ..CYRILLIC },
    Profile { lang: "be", ..CYRILLIC },
    Profile { lang: "sr", scripts: &[Script::Cyrillic, Script::Latin], cue_max: 12, ..LATIN },
    Profile { lang: "hr", cue_max: 12, ..LATIN },
    Profile { lang: "bs", cue_max: 12, ..LATIN },
    Profile { lang: "sl", cue_max: 12, ..LATIN },
    Profile { lang: "mk", ..CYRILLIC },
    Profile { lang: "kk", ..CYRILLIC },
    Profile { lang: "az", cue_max: 11, ..LATIN },
    Profile { lang: "uz", cue_max: 11, ..LATIN },
    Profile { lang: "ca", ..LATIN },
    Profile { lang: "gl", ..LATIN },
    Profile { lang: "eu", cue_max: 11, ..LATIN },
    Profile { lang: "sq", ..LATIN },
    Profile { lang: "et", cue_max: 11, ..LATIN },
    Profile { lang: "lv", cue_max: 12, ..LATIN },
    Profile { lang: "lt", cue_max: 12, ..LATIN },
    Profile { lang: "is", cue_max: 12, ..LATIN },
    Profile { lang: "cy", ..LATIN },
    Profile { lang: "af", cue_max: 12, ..LATIN },
    Profile { lang: "sw", ..LATIN },
    Profile { lang: "su", ..LATIN },
];

/// The row for a language tag. A language without one is set like English.
pub fn profile(lang: &str) -> &'static Profile {
    let primary = lang.split(['-', '_']).next().unwrap_or(lang);
    ALL.iter().find(|p| p.lang.eq_ignore_ascii_case(primary)).unwrap_or(&LATIN)
}

fn script_of(c: char) -> Option<Script> {
    Some(match c as u32 {
        0x41..=0x5A | 0x61..=0x7A | 0xC0..=0x24F | 0x1E00..=0x1EFF => Script::Latin,
        0x0370..=0x03FF | 0x1F00..=0x1FFF => Script::Greek,
        0x0400..=0x052F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F => Script::Cyrillic,
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => Script::Hebrew,
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => {
            Script::Arabic
        }
        0x0900..=0x097F | 0xA8E0..=0xA8FF => Script::Devanagari,
        0x0980..=0x09FF => Script::Bengali,
        0x0A00..=0x0A7F => Script::Gurmukhi,
        0x0A80..=0x0AFF => Script::Gujarati,
        0x0B80..=0x0BFF => Script::Tamil,
        0x0C00..=0x0C7F => Script::Telugu,
        0x0C80..=0x0CFF => Script::Kannada,
        0x0D00..=0x0D7F => Script::Malayalam,
        0x0E00..=0x0E7F => Script::Thai,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => Script::Hangul,
        0x3040..=0x30FF | 0x31F0..=0x31FF => Script::Kana,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF => Script::Han,
        _ => return None,
    })
}

/// The one script every letter of `text` is in. Digits and punctuation are in none.
pub fn script(text: impl IntoIterator<Item = char>) -> Option<Script> {
    let mut found = text.into_iter().filter(|c| c.is_alphabetic()).filter_map(script_of);
    found.next().filter(|first| found.all(|s| s == *first))
}

/// The one language among `spoken` that writes in the script of `text`. Latin letters name
/// none: they are an English word inside Thai or Chinese speech as often as they are English.
pub fn written_in(text: &str, spoken: &[String]) -> Option<&'static str> {
    let script = script(text.chars()).filter(|s| *s != Script::Latin)?;
    let mut writers = spoken.iter().map(|l| profile(l)).filter(|p| p.scripts.contains(&script));
    writers.next().filter(|_| writers.next().is_none()).map(|p| p.lang)
}

/// NIKHAHIT then SARA AA, a tone mark sometimes between them, written as SARA AM.
fn sara_am(mut s: String) -> String {
    for tone in ["", "\u{e48}", "\u{e49}", "\u{e4a}", "\u{e4b}"] {
        s = s.replace(&format!("\u{e4d}{tone}\u{e32}"), &format!("{tone}\u{e33}"));
    }
    s
}

/// Replaces breakable ASCII spaces beside French double punctuation with `U+202F`.
fn french_space(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut spaces = 0usize;
    let mut after_guillemet = false;
    for c in s.chars() {
        if c == ' ' {
            spaces += 1;
            continue;
        }
        if spaces > 0 {
            let bind_before = !out.is_empty() && matches!(c, '?' | '!' | ';' | ':' | '»');
            if after_guillemet || bind_before {
                out.push('\u{202f}');
            } else {
                for _ in 0..spaces {
                    out.push(' ');
                }
            }
            spaces = 0;
        }
        after_guillemet = c == '«';
        out.push(c);
    }
    for _ in 0..spaces {
        out.push(' ');
    }
    out
}

impl Profile {
    /// The service's text set the way people write it.
    pub fn normalize(&self, s: &str) -> String {
        self.set(s, false)
    }

    /// A translation set for its reader. Translated from a language that spaces its words,
    /// a space between two characters is a seam between the service's chunks, not a pause.
    pub fn polish(&self, s: &str, from: &Profile) -> String {
        self.set(s, from.spaced)
    }

    fn set(&self, s: &str, seams: bool) -> String {
        self.norm.iter().fold(s.to_string(), |s, step| match step {
            Norm::Nfc => Normalizer::new_nfc().normalize(&s).into_owned(),
            Norm::SaraAm => sara_am(s),
            Norm::FrenchSpace => french_space(&s),
            Norm::Punct(wide) => {
                let wide = |c: char| wide.iter().any(|r| r.contains(&(c as u32)));
                let cjk = |c: char| matches!(script_of(c), Some(Script::Han | Script::Kana));
                let (mut out, mut gap) = (String::new(), String::new());
                for c in s.chars() {
                    if matches!(c, ' ' | '\t' | '\u{a0}' | '\u{202f}') {
                        gap.push(c);
                        continue;
                    }
                    let noise = match out.chars().next_back() {
                        None => wide(c) || cjk(c),
                        Some(p) => wide(p) || wide(c) || seams && cjk(p) && cjk(c),
                    };
                    if !noise {
                        out.push_str(&gap);
                    }
                    gap.clear();
                    out.push(c);
                }
                out + &gap
            }
        })
    }

    /// What a search compares: case folded, full and half width alike, and SARA AM spelled
    /// one way however it was typed or stored.
    pub fn key(&self, s: &str) -> String {
        Normalizer::new_nfkc().normalize(&sara_am(self.normalize(s))).to_lowercase()
    }

    /// Where each display unit ends, in UTF-16 code units: what a web view slices by. The
    /// white space before a unit travels with it.
    pub fn units(&self, s: &str) -> Vec<u16> {
        let u: Vec<u16> = s.encode_utf16().collect();
        let space = |i: usize| char::from_u32(u[i] as u32).is_some_and(char::is_whitespace);
        let ends: Vec<usize> = match self.unit {
            Unit::Word => (1..=u.len()).filter(|&i| i == u.len() || space(i)).collect(),
            Unit::Char => Graphemes::new().segment_utf16(&u).collect(),
            Unit::Icu => Words::new_dictionary(Default::default()).segment_utf16(&u).collect(),
        };
        let shown = ends.into_iter().filter(|&i| i > 0 && !space(i - 1));
        shown.map_while(|i| u16::try_from(i).ok()).collect()
    }
}
