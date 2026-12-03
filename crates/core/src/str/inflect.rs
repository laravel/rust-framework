pub(super) fn plural(value: &str) -> String {
    inflect(value, laravel_rust_inflect::plural)
}

pub(super) fn singular(value: &str) -> String {
    inflect(value, laravel_rust_inflect::singular)
}

fn inflect(value: &str, inflect_word: fn(&str) -> String) -> String {
    let (stem, word) = value.split_at(last_word(value));
    if word.is_empty() {
        return value.to_owned();
    }

    format!("{stem}{}", inflect_word(word))
}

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
    #[case("lens", "lenses")]
    #[case("ContactLens", "ContactLenses")]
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
    #[case("lenses", "lens")]
    #[case("contact_lenses", "contact_lens")]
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
}
