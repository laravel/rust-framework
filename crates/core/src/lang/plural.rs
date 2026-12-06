//! Choosing the form of a text for a count, as `lang::choice!` does.
//!
//! A text holds its forms separated by `|`, such as `"apple|apples"`. A form can start with a
//! condition that picks it for exact counts, `{0}`, or for a range, `[1,19]` or `[20,*]`. When no
//! condition matches, the language's plural rule picks the form by its position.

/// A number of things that `lang::choice!` picks a form for: an integer, a float, or a
/// collection's length.
pub trait Count {
    /// The count as a number.
    fn count(&self) -> f64;
}

macro_rules! count_as_number {
    ($($type:ty),*) => {
        $(
            impl Count for $type {
                #[allow(clippy::cast_precision_loss, clippy::cast_lossless, reason = "counts are far below 2^53")]
                fn count(&self) -> f64 {
                    *self as f64
                }
            }
        )*
    };
}

count_as_number!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f64);

impl Count for f32 {
    /// The count as written, so `2.1_f32` counts as `2.1` rather than `2.0999999046325684`.
    fn count(&self) -> f64 {
        self.to_string().parse().unwrap_or_else(|_| f64::from(*self))
    }
}

macro_rules! count_as_length {
    ($(<$($generic:ident $(: $bound:path)?),*> $type:ty),* $(,)?) => {
        $(
            impl<$($generic $(: $bound)?),*> Count for $type {
                #[allow(clippy::cast_precision_loss, reason = "lengths are far below 2^53")]
                fn count(&self) -> f64 {
                    self.len() as f64
                }
            }
        )*
    };
}

count_as_length!(
    <T> [T],
    <T> Vec<T>,
    <T> std::collections::VecDeque<T>,
    <K, V, S> std::collections::HashMap<K, V, S>,
    <T, S> std::collections::HashSet<T, S>,
    <K, V> std::collections::BTreeMap<K, V>,
    <T> std::collections::BTreeSet<T>,
);

impl<T, const N: usize> Count for [T; N] {
    #[allow(clippy::cast_precision_loss, reason = "lengths are far below 2^53")]
    fn count(&self) -> f64 {
        N as f64
    }
}

impl<T: Count + ?Sized> Count for &T {
    fn count(&self) -> f64 {
        (**self).count()
    }
}

/// Picks the form of `line` for `count` in `locale`, without its condition.
#[must_use]
pub fn choose<'a>(line: &'a str, count: f64, locale: &str) -> &'a str {
    if let Some(form) = line.split('|').find_map(|segment| explicit(segment, count)) {
        return form;
    }

    let forms = line.split('|').count();
    let index = index(locale, count);
    let segment = if forms == 1 || index >= forms {
        line.split('|').next()
    } else {
        line.split('|').nth(index)
    };

    strip_condition(segment.unwrap_or(line))
}

/// The form a segment gives when its condition matches `count`.
fn explicit(segment: &str, count: f64) -> Option<&str> {
    let (condition, form) = condition(segment)?;
    condition.matches(count).then_some(form.trim())
}

enum Condition {
    Exact(f64),
    Range(Option<f64>, Option<f64>),
}

impl Condition {
    fn matches(self, count: f64) -> bool {
        match self {
            Self::Exact(exact) => exact == count,
            Self::Range(from, to) => from.is_none_or(|from| count >= from) && to.is_none_or(|to| count <= to),
        }
    }
}

fn condition(segment: &str) -> Option<(Condition, &str)> {
    let segment = segment.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let (rest, close) = match segment.as_bytes().first()? {
        b'{' => (&segment[1..], '}'),
        b'[' => (&segment[1..], ']'),
        _ => return None,
    };
    let (selector, form) = rest.split_once(close)?;
    let selector = selector.trim_matches(|c: char| c.is_ascii_whitespace());
    let condition = match selector.split_once(',') {
        Some((from, to)) => Condition::Range(bound(from)?, bound(to)?),
        None => Condition::Exact(number(selector)?),
    };
    Some((condition, form))
}

fn strip_condition(segment: &str) -> &str {
    condition(segment).map_or(segment, |(_, form)| form)
}

fn bound(text: &str) -> Option<Option<f64>> {
    if text == "*" {
        Some(None)
    } else {
        number(text).map(Some)
    }
}

fn number(text: &str) -> Option<f64> {
    text.bytes()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'-' | b'.'))
        .then(|| text.parse().ok())
        .flatten()
}

/// The position of the form a language uses for `count`, by its plural rule.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    reason = "rules read the integer part, as gettext's do"
)]
pub fn index(locale: &str, count: f64) -> usize {
    let n = count.abs();
    // Integer part for the modulo tests, as gettext's C expressions read it.
    let i = n.trunc() as u64;
    let is = |value: u64| n == value as f64;

    match rule(locale) {
        Rule::One => 0,
        Rule::OneOther => usize::from(!is(1)),
        Rule::ZeroOneOther => usize::from(!(is(0) || is(1))),
        Rule::Slavic => {
            if i % 10 == 1 && i % 100 != 11 {
                0
            } else if (2..=4).contains(&(i % 10)) && !(12..=14).contains(&(i % 100)) {
                1
            } else {
                2
            }
        }
        Rule::Czech => {
            if is(1) {
                0
            } else if (2.0..=4.0).contains(&n) {
                1
            } else {
                2
            }
        }
        Rule::Irish => match () {
            () if is(1) => 0,
            () if is(2) => 1,
            () => 2,
        },
        Rule::Lithuanian => {
            if i % 10 == 1 && i % 100 != 11 {
                0
            } else if i % 10 >= 2 && !(10..20).contains(&(i % 100)) {
                1
            } else {
                2
            }
        }
        Rule::Slovenian => match i % 100 {
            1 => 0,
            2 => 1,
            3 | 4 => 2,
            _ => 3,
        },
        Rule::Macedonian => usize::from(i % 10 != 1),
        Rule::Maltese => {
            if is(1) {
                0
            } else if is(0) || (2..=10).contains(&(i % 100)) {
                1
            } else if (11..=19).contains(&(i % 100)) {
                2
            } else {
                3
            }
        }
        Rule::Latvian => {
            if is(0) {
                0
            } else if i % 10 == 1 && i % 100 != 11 {
                1
            } else {
                2
            }
        }
        Rule::Polish => {
            if is(1) {
                0
            } else if (2..=4).contains(&(i % 10)) && !(12..=14).contains(&(i % 100)) {
                1
            } else {
                2
            }
        }
        Rule::Welsh => match () {
            () if is(1) => 0,
            () if is(2) => 1,
            () if is(8) || is(11) => 2,
            () => 3,
        },
        Rule::Romanian => {
            if is(1) {
                0
            } else if is(0) || (1..=19).contains(&(i % 100)) {
                1
            } else {
                2
            }
        }
        Rule::Arabic => {
            if is(0) {
                0
            } else if is(1) {
                1
            } else if is(2) {
                2
            } else if (3..=10).contains(&(i % 100)) {
                3
            } else if (11..=99).contains(&(i % 100)) {
                4
            } else {
                5
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    One,
    OneOther,
    ZeroOneOther,
    Slavic,
    Czech,
    Irish,
    Lithuanian,
    Slovenian,
    Macedonian,
    Maltese,
    Latvian,
    Polish,
    Welsh,
    Romanian,
    Arabic,
}

/// The plural rule of `locale`'s language, whatever its region. A language without a known rule
/// uses its first form for every count.
fn rule(locale: &str) -> Rule {
    let language = locale.split(['_', '-']).next().unwrap_or_default();

    let mut lowered = [0u8; 3];
    if language.len() > lowered.len() {
        return Rule::One;
    }
    for (slot, byte) in lowered.iter_mut().zip(language.bytes()) {
        *slot = byte.to_ascii_lowercase();
    }

    match &lowered[..language.len()] {
        b"af" | b"bg" | b"bn" | b"ca" | b"da" | b"de" | b"el" | b"en" | b"eo" | b"es" | b"et" | b"eu" | b"fa"
        | b"fi" | b"fo" | b"fur" | b"fy" | b"gl" | b"gu" | b"ha" | b"he" | b"hu" | b"is" | b"it" | b"ku" | b"lb"
        | b"ml" | b"mn" | b"mr" | b"nah" | b"nb" | b"ne" | b"nl" | b"nn" | b"no" | b"om" | b"or" | b"pa" | b"pap"
        | b"ps" | b"pt" | b"so" | b"sq" | b"sv" | b"sw" | b"ta" | b"te" | b"tk" | b"ur" | b"zu" => Rule::OneOther,
        b"am" | b"bh" | b"fil" | b"fr" | b"gun" | b"hi" | b"hy" | b"ln" | b"mg" | b"nso" | b"ti" | b"wa" | b"xbr" => {
            Rule::ZeroOneOther
        }
        b"be" | b"bs" | b"hr" | b"ru" | b"sr" | b"uk" => Rule::Slavic,
        b"cs" | b"sk" => Rule::Czech,
        b"ga" => Rule::Irish,
        b"lt" => Rule::Lithuanian,
        b"sl" => Rule::Slovenian,
        b"mk" => Rule::Macedonian,
        b"mt" => Rule::Maltese,
        b"lv" => Rule::Latvian,
        b"pl" => Rule::Polish,
        b"cy" => Rule::Welsh,
        b"ro" => Rule::Romanian,
        b"ar" => Rule::Arabic,
        _ => Rule::One,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_conditions_pick_exact_counts_and_ranges_before_the_rule() {
        let line = "{0} There are none|[1,19] There are some|[20,*] There are many";
        assert_eq!(choose(line, 0.0, "en"), "There are none");
        assert_eq!(choose(line, 1.0, "en"), "There are some");
        assert_eq!(choose(line, 19.0, "en"), "There are some");
        assert_eq!(choose(line, 20.0, "en"), "There are many");
        assert_eq!(choose(line, 1_000_000.0, "en"), "There are many");
        assert_eq!(choose("[*,0] Below|[1,*] Above", -3.0, "en"), "Below");
        assert_eq!(choose("[1,3] Ranged|Other", 2.0, "en"), "Ranged");
        assert_eq!(choose("  { 0 }  Spaced around|Other", 0.0, "en"), "Spaced around");
        assert_eq!(
            choose("{1.5} Exactly one and a half|Other", 1.5, "en"),
            "Exactly one and a half"
        );
        assert_eq!(choose("{0}  Padded  |Other", 0.0, "en"), "Padded");
    }

    #[test]
    fn without_a_matching_condition_the_rule_picks_the_form_by_position() {
        assert_eq!(choose("apple|apples", 1.0, "en"), "apple");
        assert_eq!(choose("apple|apples", 0.0, "en"), "apples");
        assert_eq!(choose("apple|apples", 2.0, "en"), "apples");
        assert_eq!(choose("{0} none|apple|apples", 0.0, "en"), "none");
        assert_eq!(
            choose("{0} none|apples", 7.0, "en"),
            "apples",
            "positions count conditioned forms too"
        );
        assert_eq!(choose("only one form", 9.0, "en"), "only one form");
        assert_eq!(
            choose("one|two", 5.0, "ru"),
            "one",
            "a missing form falls back to the first"
        );
        assert_eq!(choose("", 3.0, "en"), "");
        assert_eq!(choose("|", 3.0, "en"), "");
        assert_eq!(choose("{0}x|y", 0.0, "en"), "x");
        assert_eq!(choose("{0}x|y", f64::NAN, "en"), "y");
    }

    #[test]
    fn bracketed_text_that_is_not_a_condition_is_kept() {
        assert_eq!(choose("[1, 3] Spaced|Other", 2.0, "en"), "Other");
        assert_eq!(choose("[1, 3] Spaced|Other", 1.0, "en"), "[1, 3] Spaced");
        assert_eq!(choose("{name} item|{name} items", 1.0, "en"), "{name} item");
        assert_eq!(choose("[...] Loading|Loaded", 1.0, "en"), "[...] Loading");
        assert_eq!(choose("[] Loading|Loaded", 1.0, "en"), "[] Loading");
        assert_eq!(choose("[1,2,3] Loading|Loaded", 1.0, "en"), "[1,2,3] Loading");
        assert_eq!(choose("[2} Loading|Loaded", 2.0, "en"), "Loaded");
        assert_eq!(choose("{{0}} Nested|Other", 0.0, "en"), "Other");
    }

    #[test]
    fn french_treats_zero_and_one_as_singular_in_every_region() {
        for locale in ["fr", "fr_CA", "fr-CA", "FR-ca"] {
            assert_eq!(choose("pomme|pommes", 0.0, locale), "pomme", "{locale}");
            assert_eq!(choose("pomme|pommes", 1.0, locale), "pomme", "{locale}");
            assert_eq!(choose("pomme|pommes", 1.5, locale), "pommes", "{locale}");
            assert_eq!(choose("pomme|pommes", 2.0, locale), "pommes", "{locale}");
        }
        assert_eq!(choose("one|other", 0.0, "en_CA"), "other");
        assert_eq!(choose("one|other", 0.0, "pt_BR"), "other");
        assert_eq!(choose("one|other", 0.0, "xbr"), "one");
        assert_eq!(choose("one|other", 0.0, "es_419"), "other");
    }

    #[test]
    fn rules_cover_languages_with_more_than_two_forms() {
        let ru = |n: f64| index("ru", n);
        assert_eq!([1.0, 21.0, 101.0].map(ru), [0, 0, 0]);
        assert_eq!([2.0, 3.0, 4.0, 22.0].map(ru), [1, 1, 1, 1]);
        assert_eq!([0.0, 5.0, 11.0, 12.0, 14.0, 111.0].map(ru), [2, 2, 2, 2, 2, 2]);
        assert_eq!([1.0, 2.0, 4.0, 5.0].map(|n| index("cs", n)), [0, 1, 1, 2]);
        assert_eq!([1.0, 2.0, 12.0, 22.0, 5.0].map(|n| index("pl", n)), [0, 1, 2, 1, 2]);
        assert_eq!([0.0, 1.0, 11.0, 21.0, 2.0].map(|n| index("lv", n)), [0, 1, 2, 1, 2]);
        assert_eq!(
            [0.0, 1.0, 2.0, 3.0, 11.0, 100.0, 102.0].map(|n| index("ar", n)),
            [0, 1, 2, 3, 4, 5, 5]
        );
        assert_eq!([1.0, 2.0, 3.0, 5.0, 101.0].map(|n| index("sl", n)), [0, 1, 2, 3, 0]);
        assert_eq!([1.0, 2.0, 8.0, 3.0].map(|n| index("cy", n)), [0, 1, 2, 3]);
        assert_eq!([0.0, 1.0, 50.0].map(|n| index("ja", n)), [0, 0, 0]);
        assert_eq!(index("xx_unknown", 5.0), 0);
        assert_eq!(index("en", -1.0), 0, "a negative count uses its size");
    }

    #[test]
    fn counts_come_from_numbers_and_collections() {
        assert!((3_u8.count() - 3.0).abs() < f64::EPSILON);
        assert!((vec!['a', 'b'].count() - 2.0).abs() < f64::EPSILON);
        assert!((["a"][..].count() - 1.0).abs() < f64::EPSILON);
        assert!((2.5_f32.count() - 2.5).abs() < f64::EPSILON);
        assert!((2.1_f32.count() - 2.1).abs() < f64::EPSILON);
        assert!((["a", "b", "c"].count() - 3.0).abs() < f64::EPSILON);
        assert!((std::collections::HashMap::from([(1, 2)]).count() - 1.0).abs() < f64::EPSILON);
    }
}
