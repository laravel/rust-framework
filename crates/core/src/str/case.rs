use std::sync::LazyLock;

use regex::Regex;

pub(super) fn delimited(value: &str, delimiter: char) -> String {
    if !value.is_empty() && value.chars().all(|c| c.is_ascii_lowercase()) {
        return value.to_owned();
    }

    let mut words = String::with_capacity(value.len() + 8);
    let mut word_starts = true;
    for c in value.chars() {
        if c.is_whitespace() {
            word_starts = true;
            continue;
        }

        let c = if word_starts { c.to_ascii_uppercase() } else { c };
        if c.is_ascii_uppercase() && !words.is_empty() {
            words.push(delimiter);
        }
        words.push(c);
        word_starts = false;
    }

    words.to_lowercase()
}

pub(super) fn upper_first(word: &str) -> String {
    let mut chars = word.chars();

    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub(super) fn lower_first(word: &str) -> String {
    let mut chars = word.chars();

    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub(super) fn slug(value: &str, separator: &str) -> String {
    let flip = if separator == "-" { '_' } else { '-' };
    let value = value.replace('@', &format!("{separator}at{separator}")).to_lowercase();

    let mut slug = String::with_capacity(value.len());
    let mut separates = false;
    for c in value.chars() {
        if c.is_alphanumeric() {
            if separates && !slug.is_empty() {
                slug.push_str(separator);
            }
            slug.push(c);
            separates = false;
        } else if c == flip || c.is_whitespace() || separator.contains(c) {
            separates = true;
        }
    }

    slug
}

/// A word: letters, digits, and apostrophes, so `o'neil` stays one word, with the combining marks that
/// follow them. A mark isn't alphanumeric, but it belongs to the letter before it.
static WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\p{Alphabetic}\p{N}'’][\p{Alphabetic}\p{N}\p{M}'’]*").expect("the word pattern is valid")
});

pub(super) fn title(value: &str) -> String {
    let mut title = String::with_capacity(value.len());
    let mut copied = 0;
    for word in WORD.find_iter(value) {
        title.push_str(&value[copied..word.start()]);
        if let Some(first) = word.as_str().chars().next() {
            title.extend(first.to_uppercase());
            // Lowercase the whole word, so a last `Σ` sees the letter before it and becomes `ς`, even in `ΩΣ`.
            let lower = word.as_str().to_lowercase();
            title.push_str(&lower[first.to_lowercase().map(char::len_utf8).sum::<usize>()..]);
        }
        copied = word.end();
    }
    title.push_str(&value[copied..]);

    title
}

pub(super) fn split_upper(value: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut start = 0;
    for (index, c) in value.char_indices() {
        if c.is_uppercase() && index > start {
            pieces.push(&value[start..index]);
            start = index;
        }
    }
    if start < value.len() {
        pieces.push(&value[start..]);
    }

    pieces
}

pub(super) fn headline(value: &str) -> String {
    let parts: Vec<&str> = value.split_whitespace().collect();
    let parts = if parts.len() > 1 {
        parts
    } else {
        parts.iter().flat_map(|part| split_upper(part)).collect()
    };

    parts
        .iter()
        .map(|part| title(part))
        .flat_map(|part| {
            part.split(['-', '_'])
                .filter(|word| !word.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case("jefferson costella", "Jefferson Costella")]
    #[case("jefFErson coSTella", "Jefferson Costella")]
    #[case("it's a 1st-class o'neil", "It's A 1st-Class O'neil")]
    #[case("don’t stop", "Don’t Stop")]
    #[case("öffentliche überraschungen", "Öffentliche Überraschungen")]
    #[case("e\u{301}clair au cafe\u{301}", "E\u{301}clair Au Cafe\u{301}")]
    #[case("ΟΔΥΣΣΕΥΣ ΚΑΙ ΣΙΣΥΦΟΣ", "Οδυσσευς Και Σισυφος")]
    #[case("ΩΣ ΤΟ ΤΕΛΟΣ", "Ως Το Τελος")]
    #[case("", "")]
    fn titles_capitalize_each_word(#[case] value: &str, #[case] expected: &str) {
        assert_eq!(title(value), expected);
    }

    #[rstest]
    #[case("jefferson costella", "Jefferson Costella")]
    #[case("jefFErson coSTella", "Jefferson Costella")]
    #[case("emailNotificationSent", "Email Notification Sent")]
    #[case("EmailNotificationSent", "Email Notification Sent")]
    #[case("steve_jobs", "Steve Jobs")]
    #[case("laravel-rust_framework", "Laravel Rust Framework")]
    #[case("  spaced   out  ", "Spaced Out")]
    #[case("don’t_stop", "Don’t Stop")]
    #[case("cafe\u{301}_cre\u{300}me", "Cafe\u{301} Cre\u{300}me")]
    #[case("", "")]
    fn headlines_split_words_and_capitalize_them(#[case] value: &str, #[case] expected: &str) {
        assert_eq!(headline(value), expected);
    }

    #[rstest]
    #[case("Laravel_p_h_p_framework", &["Laravel_p_h_p_framework"])]
    #[case("LaravelPHPFramework", &["Laravel", "P", "H", "P", "Framework"])]
    #[case("laravelFramework", &["laravel", "Framework"])]
    #[case("ÖffentlicheÜberraschungen", &["Öffentliche", "Überraschungen"])]
    #[case("", &[])]
    fn split_upper_splits_before_capitals(#[case] value: &str, #[case] expected: &[&str]) {
        assert_eq!(split_upper(value), expected);
    }
}
