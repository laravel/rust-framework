//! String helpers, as methods on every string once [`Str`] is in scope:
//!
//! ```
//! use laravel::str::Str;
//!
//! assert_eq!("userName".snake(), "user_name");
//! assert_eq!("user_name".studly(), "UserName");
//! assert_eq!("Hello World!".slug(), "hello-world");
//! assert_eq!(Str::kebab("userName"), "user-name");
//! ```
//!
//! [`Str`] is in the [prelude](crate::prelude) too, and works on `String`s
//! through `&str`.

/// String helpers for every `str`: case conversions and slugs.
///
/// ```
/// use laravel::str::Str;
///
/// let name = String::from("Laravel Php Framework");
///
/// assert_eq!(name.snake(), "laravel_php_framework");
/// assert_eq!(name.camel(), "laravelPhpFramework");
/// ```
pub trait Str: sealed::Sealed {
    /// In snake case, with words split before each capital letter and at
    /// whitespace: `LaravelPhpFramework` and `Laravel Php Framework` are
    /// both `laravel_php_framework`. A string of lowercase letters stays as
    /// it is.
    fn snake(&self) -> String;

    /// In kebab case: `LaravelPhpFramework` is `laravel-php-framework`.
    fn kebab(&self) -> String;

    /// In studly (Pascal) case, with words split at whitespace, `-` and `_`:
    /// `laravel_php_framework` is `LaravelPhpFramework`.
    fn studly(&self) -> String;

    /// In camel case: `laravel_php_framework` is `laravelPhpFramework`.
    fn camel(&self) -> String;

    /// A URL-friendly slug, with words joined by `-`: `Hello World!` is
    /// `hello-world`, and `user@host` is `user-at-host`. Letters and digits
    /// are kept as they are, accents included, and other characters dropped.
    fn slug(&self) -> String;

    /// A slug with words joined by the given separator:
    /// `"Hello World".slug_with("_")` is `hello_world`.
    fn slug_with(&self, separator: &str) -> String;
}

impl Str for str {
    fn snake(&self) -> String {
        delimited(self, '_')
    }

    fn kebab(&self) -> String {
        delimited(self, '-')
    }

    fn studly(&self) -> String {
        self.split(|c: char| c == '-' || c == '_' || c.is_whitespace())
            .map(upper_first)
            .collect()
    }

    fn camel(&self) -> String {
        lower_first(&self.studly())
    }

    fn slug(&self) -> String {
        self.slug_with("-")
    }

    fn slug_with(&self, separator: &str) -> String {
        slug(self, separator)
    }
}

mod sealed {
    pub trait Sealed {}

    impl Sealed for str {}
}

/// Words joined by a delimiter, split before each capital letter and at
/// whitespace, in lowercase.
fn delimited(value: &str, delimiter: char) -> String {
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

        // A word's first letter is a capital, as is any capital letter, so each starts a new word...
        let c = if word_starts { c.to_ascii_uppercase() } else { c };
        if c.is_ascii_uppercase() && !words.is_empty() {
            words.push(delimiter);
        }
        words.push(c);
        word_starts = false;
    }

    words.to_lowercase()
}

/// A word with its first letter in uppercase.
fn upper_first(word: &str) -> String {
    let mut chars = word.chars();

    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// A word with its first letter in lowercase.
fn lower_first(word: &str) -> String {
    let mut chars = word.chars();

    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// A slug: letters and digits, in lowercase, in words joined by the separator.
fn slug(value: &str, separator: &str) -> String {
    // The other of `-` and `_` separates words too, as does `@`, which reads as `at`...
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

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case("LaravelPHPFramework", "laravel_p_h_p_framework")]
    #[case("LaravelPhpFramework", "laravel_php_framework")]
    #[case("Laravel Php Framework", "laravel_php_framework")]
    #[case("Laravel    Php      Framework   ", "laravel_php_framework")]
    #[case("LaravelPhpFramework_", "laravel_php_framework_")]
    #[case("laravel php Framework", "laravel_php_framework")]
    #[case("laravel php FrameWork", "laravel_php_frame_work")]
    #[case("foo-bar", "foo-bar")]
    #[case("Foo-Bar", "foo-_bar")]
    #[case("Foo_Bar", "foo__bar")]
    #[case("ŻółtaŁódka", "żółtałódka")]
    #[case("userName", "user_name")]
    #[case("lowercase", "lowercase")]
    #[case("", "")]
    fn snake_case_splits_words_before_capitals(#[case] value: &str, #[case] expected: &str) {
        assert_eq!(value.snake(), expected);
    }

    #[rstest]
    #[case("LaravelPhpFramework", "laravel-php-framework")]
    #[case("Laravel Php Framework", "laravel-php-framework")]
    #[case("Laravel ❤ Php Framework", "laravel❤-php-framework")]
    #[case("", "")]
    fn kebab_case_joins_words_with_dashes(#[case] value: &str, #[case] expected: &str) {
        assert_eq!(value.kebab(), expected);
    }

    #[rstest]
    #[case("laravel_p_h_p_framework", "LaravelPHPFramework")]
    #[case("laravel_php_framework", "LaravelPhpFramework")]
    #[case("laravel-phP-framework", "LaravelPhPFramework")]
    #[case("laravel  -_-  php   -_-   framework   ", "LaravelPhpFramework")]
    #[case("fooBar", "FooBar")]
    #[case("foo-barBaz", "FooBarBaz")]
    #[case("foo-bar_baz", "FooBarBaz")]
    #[case("öffentliche-überraschungen", "ÖffentlicheÜberraschungen")]
    #[case("❤ multi-byte☆", "❤MultiByte☆")]
    #[case("laravel rocks!", "LaravelRocks!")]
    fn studly_case_capitalizes_each_word(#[case] value: &str, #[case] expected: &str) {
        assert_eq!(value.studly(), expected);
    }

    #[rstest]
    #[case("Laravel_p_h_p_framework", "laravelPHPFramework")]
    #[case("Laravel-phP-framework", "laravelPhPFramework")]
    #[case("Laravel  -_-  php   -_-   framework   ", "laravelPhpFramework")]
    #[case("FooBar", "fooBar")]
    #[case("Foo-barBaz", "fooBarBaz")]
    #[case("", "")]
    #[case("LARAVEL_PHP_FRAMEWORK", "lARAVELPHPFRAMEWORK")]
    #[case("   laravel   php   framework   ", "laravelPhpFramework")]
    #[case("foo1_bar", "foo1Bar")]
    #[case("1 foo bar", "1FooBar")]
    #[case("Über uns", "überUns")]
    #[case("Élan-vital", "élanVital")]
    fn camel_case_lowers_the_first_letter(#[case] value: &str, #[case] expected: &str) {
        assert_eq!(value.camel(), expected);
    }

    #[rstest]
    #[case("hello world", "-", "hello-world")]
    #[case("hello-world", "-", "hello-world")]
    #[case("hello_world", "-", "hello-world")]
    #[case("hello_world", "_", "hello_world")]
    #[case("hello-world", "_", "hello_world")]
    #[case("user@host", "-", "user-at-host")]
    #[case("سلام دنیا", "-", "سلام-دنیا")]
    #[case("some text", "", "sometext")]
    #[case("", "-", "")]
    #[case("  Hello,   World!  ", "-", "hello-world")]
    #[case("My App!", "_", "my_app")]
    #[case("Laravel's App", "_", "laravels_app")]
    fn slugs_keep_letters_and_digits_in_separated_words(
        #[case] value: &str,
        #[case] separator: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(value.slug_with(separator), expected);
    }

    #[test]
    fn helpers_work_on_strings_and_as_associated_functions() {
        let name = String::from("Hello World");

        assert_eq!(name.slug(), "hello-world");
        assert_eq!(Str::snake("Hello World"), "hello_world");
    }
}
