//! The plural and singular of one English word, as Laravel's `Pluralizer` forms them, shared by
//! `laravel::str` and the model macros, so a model's table and the foreign keys that point to it agree.
//!
//! This crate is internal, and its API changes without notice.

/// Returns the plural of `word`, keeping its case. A word that's already plural, or that's the same
/// in the singular and the plural, such as `sheep` or `money`, stays as it is.
#[must_use]
pub fn plural(word: &str) -> String {
    inflect(word, 2)
}

/// Returns the singular of `word`, following the same rules as [`plural`].
#[must_use]
pub fn singular(word: &str) -> String {
    inflect(word, 1)
}

fn inflect(word: &str, count: isize) -> String {
    if word.is_empty() || is_uncountable(word, count) {
        return word.to_owned();
    }
    if let Some(form) = irregular(word, count) {
        return form;
    }

    pluralizer::pluralize(word, count, false)
}

/// Singulars and plurals that `pluralizer` gets wrong, as Laravel forms them: it takes `lens` for a
/// plural, so its plural stays `lens` and the singular of `lenses` is `lense`.
const IRREGULAR: &[(&str, &str)] = &[("lens", "lenses")];

/// The form of an irregular `word` for `count`, in `word`'s case.
fn irregular(word: &str, count: isize) -> Option<String> {
    let lower = word.to_lowercase();
    let (singular, plural) = IRREGULAR
        .iter()
        .find(|(singular, plural)| lower == *singular || lower == *plural)?;
    let form = if count == 1 { singular } else { plural };

    Some(if !word.chars().any(char::is_lowercase) {
        form.to_uppercase()
    } else if word.starts_with(char::is_uppercase) {
        let mut chars = form.chars();
        chars
            .next()
            .map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
    } else {
        (*form).to_owned()
    })
}

/// Whether `word` keeps its form, as Laravel's `Pluralizer` and Doctrine's English inflector leave it.
fn is_uncountable(word: &str, count: isize) -> bool {
    let word = word.to_lowercase();
    let only_plural = || matches!(word.as_str(), "media" | "people" | "trivia") || is_compound(&word, "ware");
    let only_singular = || UNCOUNTABLE_SINGULARS.binary_search(&word.as_str()).is_ok() || word.ends_with("ss");

    UNCOUNTABLE.binary_search(&word.as_str()).is_ok()
        || is_compound(&word, "media")
        || if count == 1 { only_singular() } else { only_plural() }
}

/// Whether `word` is `suffix` after at least one more letter, such as "software" for "ware".
fn is_compound(word: &str, suffix: &str) -> bool {
    word.len() > suffix.len() && word.ends_with(suffix)
}

/// The words that are the same in the singular and the plural, sorted for a binary search.
const UNCOUNTABLE: &[&str] = &[
    "advice",
    "aircraft",
    "amoyese",
    "art",
    "audio",
    "baggage",
    "bison",
    "borghese",
    "bream",
    "breeches",
    "britches",
    "buffalo",
    "butter",
    "cantus",
    "carp",
    "cattle",
    "chassis",
    "clippers",
    "clothing",
    "coal",
    "cod",
    "coitus",
    "compensation",
    "congoese",
    "contretemps",
    "coreopsis",
    "corps",
    "cotton",
    "data",
    "debris",
    "deer",
    "diabetes",
    "djinn",
    "education",
    "eland",
    "elk",
    "emoji",
    "equipment",
    "evidence",
    "faroese",
    "feedback",
    "fish",
    "flounder",
    "flour",
    "foochowese",
    "food",
    "furniture",
    "gallows",
    "genevese",
    "genoese",
    "gilbertese",
    "gold",
    "headquarters",
    "herpes",
    "hijinks",
    "homework",
    "hottentotese",
    "impatience",
    "information",
    "innings",
    "jackanapes",
    "jeans",
    "jedi",
    "kin",
    "kiplingese",
    "knowledge",
    "kongoese",
    "leather",
    "love",
    "lucchese",
    "luggage",
    "mackerel",
    "maltese",
    "management",
    "metadata",
    "mews",
    "money",
    "moose",
    "mumps",
    "music",
    "nankingese",
    "news",
    "nexus",
    "niasese",
    "nutrition",
    "offspring",
    "oil",
    "patience",
    "pekingese",
    "piedmontese",
    "pincers",
    "pistoiese",
    "plankton",
    "pliers",
    "pokemon",
    "police",
    "polish",
    "portuguese",
    "proceedings",
    "progress",
    "rabies",
    "rain",
    "recommended",
    "related",
    "research",
    "rhinoceros",
    "rice",
    "salmon",
    "sand",
    "sarawakese",
    "scissors",
    "series",
    "shavese",
    "shears",
    "sheep",
    "siemens",
    "silk",
    "sms",
    "soap",
    "spam",
    "species",
    "staff",
    "sugar",
    "swine",
    "talent",
    "toothpaste",
    "traffic",
    "travel",
    "trousers",
    "trout",
    "tuna",
    "us",
    "vermontese",
    "vinegar",
    "weather",
    "wenchowese",
    "wheat",
    "whiting",
    "wildebeest",
    "wood",
    "wool",
    "yengeese",
];

/// The plurals that are also their own singular.
const UNCOUNTABLE_SINGULARS: &[&str] = &[
    "clothes", "data", "fascia", "fuchsia", "galleria", "mafia", "militia", "pants", "petunia", "radius", "sepia",
    "trivia", "utopia",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncountable_words_keep_their_form() {
        for word in [
            "money",
            "Money",
            "feedback",
            "species",
            "software",
            "multimedia",
            "related",
        ] {
            assert_eq!(plural(word), word);
            assert_eq!(singular(word), word);
        }
    }

    #[test]
    fn other_words_change() {
        assert_eq!(plural("post"), "posts");
        assert_eq!(plural("person"), "people");
        assert_eq!(singular("categories"), "category");
        assert_eq!(plural(""), "");
    }

    #[test]
    fn irregular_words_take_laravels_forms_in_their_case() {
        assert_eq!(plural("lens"), "lenses");
        assert_eq!(plural("lenses"), "lenses");
        assert_eq!(singular("lenses"), "lens");
        assert_eq!(singular("lens"), "lens");
        assert_eq!(plural("Lens"), "Lenses");
        assert_eq!(plural("LENS"), "LENSES");
        assert_eq!(singular("Lenses"), "Lens");
    }

    #[test]
    fn the_uncountable_words_are_sorted_for_binary_search() {
        assert!(UNCOUNTABLE.is_sorted());
        assert!(UNCOUNTABLE_SINGULARS.is_sorted());
    }
}
