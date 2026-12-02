pub(super) fn plural(value: &str) -> String {
    inflect(value, 2)
}

pub(super) fn singular(value: &str) -> String {
    inflect(value, 1)
}

pub(super) fn pluralize(value: &str, count: usize) -> String {
    // every count above one picks the plural, so capping a huge count keeps its meaning
    inflect(value, isize::try_from(count).unwrap_or(isize::MAX))
}

fn inflect(value: &str, count: isize) -> String {
    let (stem, word) = value.split_at(last_word(value));
    if word.is_empty() {
        return value.to_owned();
    }

    format!("{stem}{}", pluralizer::pluralize(word, count, false))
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
    #[case::one_is_singular("photo", 1, "photo")]
    #[case::many_is_plural("photo", 2, "photos")]
    #[case::zero_is_plural("photo", 0, "photos")]
    #[case::plural_input_one("photos", 1, "photo")]
    #[case::plural_input_many("photos", 5, "photos")]
    #[case::keeps_case_one("BlogPost", 1, "BlogPost")]
    #[case::keeps_case_many("BlogPost", 2, "BlogPosts")]
    #[case::irregular_one("child", 1, "child")]
    #[case::irregular_many("child", 3, "children")]
    #[case::uncountable_one("sheep", 1, "sheep")]
    #[case::uncountable_many("sheep", 2, "sheep")]
    #[case::snake_case("user_category", 2, "user_categories")]
    #[case::count_beyond_isize("photo", usize::MAX, "photos")]
    #[case::empty("", 2, "")]
    fn pluralize_picks_the_form_for_the_count(#[case] value: &str, #[case] count: usize, #[case] expected: &str) {
        assert_eq!(pluralize(value, count), expected);
    }

    #[rstest]
    fn pluralize_agrees_with_plural_and_singular(
        #[values(
            "photo",
            "photos",
            "child",
            "children",
            "BlogPost",
            "BlogPosts",
            "sheep",
            "user_category",
            "people"
        )]
        value: &str,
    ) {
        assert_eq!(pluralize(value, 2), plural(value));
        assert_eq!(pluralize(value, 1), singular(value));
    }
}
