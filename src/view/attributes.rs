//! The attributes of an element, for components: Blade's `$attributes`.

use std::fmt;

use super::Html;
use crate::error::{Error, Result};
use crate::html::escape_into;

/// The attributes of an element, such as those a component is given, like
/// Blade's `$attributes`. They display as HTML, each value escaped unless
/// it's [`Html`]. In templates, it's `attributes(..)`.
///
/// A component [merges](Self::merge) its defaults with the attributes it's
/// given: classes and styles are added to its own, and other attributes
/// take the place of its defaults.
///
/// ```
/// use laravel::view::Attributes;
///
/// let mut given = Attributes::new();
/// given.insert("class", "mr-2")?;
/// given.insert("type", "submit")?;
/// given.insert("disabled", true)?;
///
/// let mut defaults = Attributes::new();
/// defaults.insert("type", "button")?;
/// defaults.insert("class", "btn")?;
///
/// assert_eq!(
///     given.merge(defaults).to_string(),
///     r#"type="submit" class="btn mr-2" disabled"#,
/// );
/// # Ok::<(), laravel::Error>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attributes(Vec<(String, AttributeValue)>);

/// The value of one of an element's [`Attributes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttributeValue {
    /// Text, escaped when it's displayed.
    Text(String),
    /// Markup, displayed as it is, except for `"`, which can't be in a
    /// quoted attribute.
    Html(Html),
    /// `true` displays the attribute's bare name, as `disabled`, and
    /// `false` leaves the attribute out.
    Flag(bool),
}

impl Attributes {
    /// No attributes.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set an attribute, in the place it already has, or else last.
    ///
    /// # Errors
    ///
    /// Fails with a server error when the name isn't a valid attribute
    /// name, such as one with a space or a quote: names can't be escaped,
    /// and one could add attributes of its own.
    pub fn insert(&mut self, name: &str, value: impl Into<AttributeValue>) -> Result<()> {
        if !is_valid_name(name) {
            return Err(Error::msg(500, format!("`{name}` isn't a valid attribute name")));
        }
        let value = value.into();
        match self.position(name) {
            Some(index) => self.0[index].1 = value,
            None => self.0.push((name.to_owned(), value)),
        }
        Ok(())
    }

    /// An attribute's value.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&AttributeValue> {
        self.position(name).map(|index| &self.0[index].1)
    }

    /// Whether there's an attribute with the name.
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.position(name).is_some()
    }

    /// Whether there are no attributes.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The attributes, in order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &AttributeValue)> {
        self.0.iter().map(|(name, value)| (name.as_str(), value))
    }

    /// Only the attributes with the given names.
    #[must_use]
    pub fn only(&self, names: &[&str]) -> Self {
        self.filter(|name| names.contains(&name))
    }

    /// The attributes, except those with the given names.
    #[must_use]
    pub fn except(&self, names: &[&str]) -> Self {
        self.filter(|name| !names.contains(&name))
    }

    /// The attributes, with a component's defaults for any it wasn't given.
    ///
    /// `class` and `style` are added to the defaults: classes after the
    /// default ones, leaving out any that are already there, and styles
    /// after the default ones, each ended with `;`. Other attributes take
    /// the place of their defaults. The defaults come first, in their
    /// order, then the other attributes.
    #[must_use]
    pub fn merge(&self, defaults: Self) -> Self {
        let mut merged = defaults;
        for (name, value) in &self.0 {
            match merged.position(name) {
                Some(index) => {
                    let default = &merged.0[index].1;
                    merged.0[index].1 = match name.as_str() {
                        "class" | "style" => append(name, default, value),
                        _ => value.clone(),
                    };
                }
                None => merged.0.push((name.clone(), value.clone())),
            }
        }
        merged
    }

    fn position(&self, name: &str) -> Option<usize> {
        self.0.iter().position(|(existing, _)| existing == name)
    }

    fn filter(&self, keep: impl Fn(&str) -> bool) -> Self {
        Self(self.0.iter().filter(|(name, _)| keep(name)).cloned().collect())
    }
}

impl fmt::Display for Attributes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut markup = String::new();
        for (name, value) in &self.0 {
            let start = markup.len();
            if start > 0 {
                markup.push(' ');
            }
            match value {
                AttributeValue::Flag(false) => markup.truncate(start),
                AttributeValue::Flag(true) => markup.push_str(name),
                AttributeValue::Text(text) => {
                    markup.push_str(name);
                    markup.push_str("=\"");
                    escape_into(text, &mut markup);
                    markup.push('"');
                }
                AttributeValue::Html(html) => {
                    markup.push_str(name);
                    markup.push_str("=\"");
                    markup.push_str(&html.as_str().replace('"', "&quot;"));
                    markup.push('"');
                }
            }
        }
        f.write_str(&markup)
    }
}

impl From<Attributes> for Html {
    fn from(attributes: Attributes) -> Self {
        Self::raw(attributes.to_string())
    }
}

impl From<&str> for AttributeValue {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl From<String> for AttributeValue {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<Html> for AttributeValue {
    fn from(html: Html) -> Self {
        Self::Html(html)
    }
}

impl From<bool> for AttributeValue {
    fn from(flag: bool) -> Self {
        Self::Flag(flag)
    }
}

/// `None` leaves the attribute out, as `false` does.
impl<T: Into<Self>> From<Option<T>> for AttributeValue {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Flag(false), Into::into)
    }
}

/// A given `class` or `style` added to its default.
fn append(name: &str, default: &AttributeValue, given: &AttributeValue) -> AttributeValue {
    use AttributeValue::{Flag, Html as Markup, Text};

    let markup = |value: &AttributeValue| match value {
        Text(text) => {
            let mut escaped = String::with_capacity(text.len());
            escape_into(text, &mut escaped);
            escaped
        }
        Markup(html) => html.as_str().to_owned(),
        Flag(_) => String::new(),
    };

    match (default, given) {
        // An omitted class or style keeps its default; other flags replace it...
        (_, Flag(false)) => default.clone(),
        (Flag(_), _) | (_, Flag(_)) => given.clone(),
        (Text(default), Text(given)) => Text(join(name, default, given)),
        _ => Markup(Html::raw(join(name, &markup(default), &markup(given)))),
    }
}

/// Two classes or styles, the default's first.
fn join(name: &str, default: &str, given: &str) -> String {
    if name == "class" {
        // Deduplicate individual classes while preserving their first occurrence...
        let mut classes: Vec<&str> = Vec::new();
        for class in default.split_whitespace().chain(given.split_whitespace()) {
            if !classes.contains(&class) {
                classes.push(class);
            }
        }
        return classes.join(" ");
    }

    let styles: Vec<String> = [default, given]
        .into_iter()
        .map(str::trim)
        .filter(|style| !style.is_empty())
        .map(|style| {
            if style.ends_with(';') {
                style.to_owned()
            } else {
                format!("{style};")
            }
        })
        .collect();
    styles.join(" ")
}

/// Whether a name is an attribute name, as HTML defines it: anything but
/// controls, spaces, quotes, `>`, `/`, `=` and noncharacters.
fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|character| {
            let code = character as u32;
            !character.is_control()
                && !matches!(character, ' ' | '"' | '\'' | '>' | '/' | '=')
                && !(0xFDD0..=0xFDEF).contains(&code)
                && code & 0xFFFE != 0xFFFE
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attributes(entries: &[(&str, AttributeValue)]) -> Attributes {
        let mut attributes = Attributes::new();
        for (name, value) in entries {
            attributes.insert(name, value.clone()).unwrap();
        }
        attributes
    }

    fn text(value: &str) -> AttributeValue {
        AttributeValue::from(value)
    }

    #[test]
    fn values_are_escaped_and_markup_is_not() {
        let attributes = attributes(&[
            ("title", text(r#"O'Brien & "Sons" <b>"#)),
            ("data-html", AttributeValue::from(Html::raw("<b>a&amp;b</b>"))),
        ]);

        assert_eq!(
            attributes.to_string(),
            r#"title="O&#039;Brien &amp; &quot;Sons&quot; &lt;b&gt;" data-html="<b>a&amp;b</b>""#
        );
    }

    #[test]
    fn markup_cant_end_its_attribute() {
        let attributes = attributes(&[("title", AttributeValue::from(Html::raw(r#"x" onclick="alert(1)"#)))]);

        assert_eq!(attributes.to_string(), r#"title="x&quot; onclick=&quot;alert(1)""#);
    }

    #[test]
    fn flags_display_their_name_or_nothing() {
        let attributes = attributes(&[
            ("disabled", true.into()),
            ("hidden", false.into()),
            ("title", None::<&str>.into()),
            ("x-data", true.into()),
        ]);

        assert_eq!(attributes.to_string(), "disabled x-data");
    }

    #[test]
    fn names_that_could_add_attributes_are_errors() {
        let mut attributes = Attributes::new();

        for name in ["", "a b", "a\"", "a'", "a>", "a/", "a=b", "a\n"] {
            assert!(attributes.insert(name, "x").is_err(), "{name:?}");
        }
        for name in [
            "data-id",
            "@click",
            ":class",
            "x-on:click.prevent",
            "aria-label",
            "hx-post",
        ] {
            assert!(attributes.insert(name, "x").is_ok(), "{name:?}");
        }
    }

    #[test]
    fn inserting_again_keeps_the_place() {
        let attributes = attributes(&[("id", text("a")), ("class", text("b")), ("id", text("c"))]);

        assert_eq!(attributes.to_string(), r#"id="c" class="b""#);
    }

    #[test]
    fn merging_adds_classes_and_styles_and_replaces_the_rest() {
        let given = attributes(&[
            ("style", text("color: red")),
            ("data-id", text("5")),
            ("class", text("mr-2 btn")),
            ("type", text("submit")),
        ]);
        let defaults = attributes(&[
            ("type", text("button")),
            ("class", text("btn px-4")),
            ("style", text("font-weight: bold;")),
        ]);

        assert_eq!(
            given.merge(defaults).to_string(),
            r#"type="submit" class="btn px-4 mr-2" style="font-weight: bold; color: red;" data-id="5""#
        );
    }

    #[test]
    fn merged_text_is_escaped_once() {
        let given = attributes(&[("class", text("a&b"))]);
        let defaults = attributes(&[("class", text("<c>"))]);

        let merged = given.merge(defaults);

        assert_eq!(merged.get("class"), Some(&text("<c> a&b")));
        assert_eq!(merged.to_string(), r#"class="&lt;c&gt; a&amp;b""#);
    }

    #[test]
    fn merged_markup_stays_markup() {
        let given = attributes(&[("class", AttributeValue::from(Html::raw("a&amp;b")))]);
        let defaults = attributes(&[("class", text("<c>"))]);

        assert_eq!(given.merge(defaults).to_string(), r#"class="&lt;c&gt; a&amp;b""#);
    }

    #[test]
    fn a_class_left_out_keeps_the_default() {
        let given = attributes(&[("class", false.into()), ("hidden", false.into())]);
        let defaults = attributes(&[("class", text("btn")), ("hidden", true.into())]);

        assert_eq!(given.merge(defaults).to_string(), r#"class="btn""#);
    }

    #[test]
    fn only_and_except_pick_attributes() {
        let attributes = attributes(&[("id", text("a")), ("class", text("b")), ("title", text("c"))]);

        assert_eq!(attributes.only(&["title", "id"]).to_string(), r#"id="a" title="c""#);
        assert_eq!(attributes.except(&["class"]).to_string(), r#"id="a" title="c""#);
        assert!(attributes.has("class"));
        assert!(!attributes.has("style"));
    }
}
