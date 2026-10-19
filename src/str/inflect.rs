//! English plurals and singulars.

use super::case::upper_first;

/// Words that are the same in the singular and the plural.
const UNCOUNTABLE: [&str; 18] = [
    "advice",
    "data",
    "deer",
    "equipment",
    "feedback",
    "fish",
    "furniture",
    "hardware",
    "information",
    "metadata",
    "money",
    "music",
    "news",
    "rice",
    "series",
    "sheep",
    "software",
    "species",
];

/// Singulars and their plurals that don't follow the rules.
const IRREGULAR: [(&str, &str); 17] = [
    ("child", "children"),
    ("criterion", "criteria"),
    ("foot", "feet"),
    ("goose", "geese"),
    ("half", "halves"),
    ("knife", "knives"),
    ("leaf", "leaves"),
    ("life", "lives"),
    ("man", "men"),
    ("mouse", "mice"),
    ("ox", "oxen"),
    ("person", "people"),
    ("shelf", "shelves"),
    ("thief", "thieves"),
    ("tooth", "teeth"),
    ("wife", "wives"),
    ("woman", "women"),
];

/// Irregular words that keep their form at the end of a compound, as in
/// `salesperson` and `grandchildren`.
const COMPOUNDABLE: [&str; 3] = ["child", "person", "woman"];

/// The plural of an English word, or of the last word in a name such as
/// `blog_post` or `BlogPost`.
pub(super) fn plural(value: &str) -> String {
    inflect(value, |word| {
        irregular(word, true).unwrap_or_else(|| {
            if let Some(stem) = word.strip_suffix("is") {
                return format!("{stem}es");
            }
            if let Some(stem) = word.strip_suffix('y')
                && stem.chars().last().is_some_and(|c| !"aeiou".contains(c))
            {
                return format!("{stem}ies");
            }
            if ["s", "x", "z", "ch", "sh"].iter().any(|suffix| word.ends_with(suffix)) {
                return format!("{word}es");
            }

            format!("{word}s")
        })
    })
}

/// The singular of an English word, or of the last word in a name such as
/// `blog_posts` or `BlogPosts`.
pub(super) fn singular(value: &str) -> String {
    inflect(value, |word| {
        irregular(word, false).unwrap_or_else(|| {
            if let Some(stem) = word.strip_suffix("ies").filter(|stem| !stem.is_empty()) {
                return format!("{stem}y");
            }
            if let Some(stem) = word.strip_suffix("yses") {
                return format!("{stem}ysis");
            }
            for suffix in ["sses", "shes", "ches", "xes", "zzes", "uses"] {
                if word.ends_with(suffix) {
                    return word[..word.len() - 2].to_owned();
                }
            }
            if word.ends_with("ss") || word.ends_with("us") || word.ends_with("is") {
                return word.to_owned();
            }

            word.strip_suffix('s').unwrap_or(word).to_owned()
        })
    })
}

/// The irregular form of a word: its plural, or with `to_plural` false, its
/// singular.
fn irregular(word: &str, to_plural: bool) -> Option<String> {
    if UNCOUNTABLE.contains(&word) {
        return Some(word.to_owned());
    }

    IRREGULAR.iter().find_map(|&(singular, plural)| {
        let (from, to) = if to_plural {
            (singular, plural)
        } else {
            (plural, singular)
        };
        if word == from {
            Some(to.to_owned())
        } else if COMPOUNDABLE.contains(&singular) {
            word.strip_suffix(from).map(|stem| format!("{stem}{to}"))
        } else {
            None
        }
    })
}

/// The value with its last word inflected in lowercase, then given that
/// word's case back.
fn inflect(value: &str, inflect: impl Fn(&str) -> String) -> String {
    let start = last_word(value);
    let (stem, word) = value.split_at(start);
    if word.is_empty() {
        return value.to_owned();
    }

    let inflected = inflect(&word.to_lowercase());
    let inflected = if word.chars().all(|c| !c.is_lowercase()) && word.chars().count() > 1 {
        inflected.to_uppercase()
    } else if word.chars().next().is_some_and(char::is_uppercase) {
        upper_first(&inflected)
    } else {
        inflected
    };

    format!("{stem}{inflected}")
}

/// Where the last word starts: after the last character that isn't a
/// letter, or at the last capital in a word that has lowercase letters.
fn last_word(value: &str) -> usize {
    let start = value
        .char_indices()
        .rev()
        .find(|(_, c)| !c.is_alphabetic())
        .map_or(0, |(index, c)| index + c.len_utf8());
    let word = &value[start..];
    if !word.chars().any(char::is_lowercase) {
        return start;
    }

    word.char_indices()
        .rev()
        .find(|(_, c)| c.is_uppercase())
        .map_or(start, |(index, _)| start + index)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case("photo", "photos")]
    #[case("category", "categories")]
    #[case("day", "days")]
    #[case("address", "addresses")]
    #[case("box", "boxes")]
    #[case("watch", "watches")]
    #[case("dish", "dishes")]
    #[case("status", "statuses")]
    #[case("analysis", "analyses")]
    #[case("person", "people")]
    #[case("salesperson", "salespeople")]
    #[case("child", "children")]
    #[case("human", "humans")]
    #[case("leaf", "leaves")]
    #[case("sheep", "sheep")]
    #[case("blog-post", "blog-posts")]
    #[case("user_profile", "user_profiles")]
    #[case("BlogPost", "BlogPosts")]
    #[case("Child", "Children")]
    #[case("CHILD", "CHILDREN")]
    #[case("VIDEO", "VIDEOS")]
    #[case("iPhone", "iPhones")]
    #[case("", "")]
    fn plurals_follow_english_rules(#[case] value: &str, #[case] expected: &str) {
        assert_eq!(plural(value), expected);
    }

    #[rstest]
    #[case("photos", "photo")]
    #[case("categories", "category")]
    #[case("addresses", "address")]
    #[case("boxes", "box")]
    #[case("watches", "watch")]
    #[case("statuses", "status")]
    #[case("status", "status")]
    #[case("analyses", "analysis")]
    #[case("people", "person")]
    #[case("salespeople", "salesperson")]
    #[case("blog-posts", "blog-post")]
    #[case("sheep", "sheep")]
    #[case("leaves", "leaf")]
    #[case("BlogPosts", "BlogPost")]
    #[case("Children", "Child")]
    #[case("USERS", "USER")]
    fn singulars_follow_english_rules(#[case] value: &str, #[case] expected: &str) {
        assert_eq!(singular(value), expected);
    }
}
