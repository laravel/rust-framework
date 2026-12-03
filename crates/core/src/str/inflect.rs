pub(super) fn plural(value: &str) -> String {
    inflect(value, 2)
}

pub(super) fn singular(value: &str) -> String {
    inflect(value, 1)
}

fn inflect(value: &str, count: isize) -> String {
    let (stem, word) = value.split_at(last_word(value));
    if word.is_empty() || is_uncountable(word, count) {
        return value.to_owned();
    }

    format!("{stem}{}", pluralizer::pluralize(word, count, false))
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
    #[case("photos", "photos")]
    #[case("hero", "heroes")]
    #[case("quiz", "quizzes")]
    #[case("wolf", "wolves")]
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
    #[case("photo", "photo")]
    #[case("movies", "movie")]
    #[case("houses", "house")]
    #[case("wolves", "wolf")]
    #[case("user_categories", "user_category")]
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

    #[rstest]
    #[case("money")]
    #[case("Money")]
    #[case("feedback")]
    #[case("furniture")]
    #[case("knowledge")]
    #[case("evidence")]
    #[case("equipment")]
    #[case("cattle")]
    #[case("related")]
    #[case("recommended")]
    #[case("species")]
    #[case("series")]
    #[case("software")]
    #[case("multimedia")]
    #[case("user_feedback")]
    #[case("UserFeedback")]
    fn uncountable_words_keep_their_form(#[case] value: &str) {
        assert_eq!(plural(value), value);
        assert_eq!(singular(value), value);
    }

    #[rstest]
    #[case("people")]
    #[case("media")]
    fn plurals_that_are_already_plural_keep_their_form(#[case] value: &str) {
        assert_eq!(plural(value), value);
    }

    #[rstest]
    #[case("data")]
    #[case("radius")]
    #[case("glass")]
    #[case("trousers")]
    fn singulars_that_are_already_singular_keep_their_form(#[case] value: &str) {
        assert_eq!(singular(value), value);
    }

    #[test]
    fn the_uncountable_words_are_sorted_for_binary_search() {
        assert!(UNCOUNTABLE.is_sorted());
        assert!(UNCOUNTABLE_SINGULARS.is_sorted());
    }
}
