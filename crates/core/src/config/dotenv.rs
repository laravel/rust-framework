use std::io;
use std::path::Path;

/// Parses a `.env` file's contents into its assignments, in order.
///
/// # Errors
///
/// Returns an error for a syntax mistake. The error names the line number and the variable, but
/// never includes the line's text, which may hold secrets.
pub fn parse(contents: &str) -> Result<Vec<(String, String)>, String> {
    // dotenvy skips the byte order mark only when loading, not when iterating...
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);

    dotenvy::from_read_iter(contents.as_bytes())
        .collect::<Result<_, _>>()
        .map_err(|error| match error {
            dotenvy::Error::LineParse(text, _) => invalid_line(contents, &text),
            error => error.to_string(),
        })
}

fn invalid_line(contents: &str, text: &str) -> String {
    let Some(at) = contents.find(text) else {
        return "a line is invalid".to_owned();
    };
    let start = contents[..at].rfind('\n').map_or(0, |newline| newline + 1);
    let number = contents[..start].matches('\n').count() + 1;
    let line = contents[start..].lines().next().unwrap_or_default().trim_start();
    let name = line.find('=').and_then(|equals| {
        let assignment = &line[..=equals];
        dotenvy::from_read_iter(assignment.as_bytes()).next()?.ok()
    });

    match name {
        Some((name, _)) => format!("line {number} (`{name}`) is invalid"),
        None => format!("line {number} is invalid"),
    }
}

/// Splits a `.env` file's contents into its raw entries, in order, each with the number of its
/// first line, without parsing their values.
///
/// An entry is one line, or several while a quoted value stays open. `entries` reads lines,
/// quotes, comments, and blank lines as dotenvy does, so each entry is one assignment that the
/// application loads. Each entry is the exact text of the file, with its quotes, `#`, `${...}`,
/// and line breaks, so `env:encrypt` stores each entry as written.
pub fn entries(contents: &str) -> Vec<(usize, &str)> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut entries = Vec::new();
    let mut open = None;
    let mut quote = Quote::None;

    for (index, (start, end)) in line_spans(contents).enumerate() {
        let line = &contents[start..end];
        let (number, entry_start) = match open {
            Some(open) => open,
            None => {
                let trimmed = line.trim_start();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                (index + 1, start)
            }
        };

        quote = open_quote(line, quote);
        if quote == Quote::None {
            entries.push((number, &contents[entry_start..end]));
            open = None;
        } else {
            open = Some((number, entry_start));
        }
    }

    if let Some((number, entry_start)) = open {
        entries.push((number, &contents[entry_start..]));
    }

    entries
}

/// The start and end of each line, without its `\n` or `\r\n`. dotenvy reads a lone `\r` as part
/// of the line, so a lone `\r` doesn't end one here either.
fn line_spans(contents: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut next = Some(0);

    std::iter::from_fn(move || {
        let start = next?;
        let Some(at) = contents[start..].find('\n') else {
            next = None;
            return Some((start, contents.len()));
        };
        let newline = start + at;
        next = Some(newline + 1);
        let end = if contents[..newline].ends_with('\r') {
            newline - 1
        } else {
            newline
        };

        Some((start, end))
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Quote {
    None,
    Double,
    Single,
}

/// The quote still open at the end of `line`. It follows dotenvy's `eval_end_state`, so an entry
/// spans exactly the lines that dotenvy reads as one assignment.
fn open_quote(line: &str, mut quote: Quote) -> Quote {
    let mut escaped = false;
    let mut after_space = false;

    for character in line.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Quote::Double => match character {
                '\\' => escaped = true,
                '"' => quote = Quote::None,
                _ => {}
            },
            Quote::Single => match character {
                '\\' => escaped = true,
                '\'' => quote = Quote::None,
                _ => {}
            },
            Quote::None => {
                let was_space = std::mem::take(&mut after_space);
                match character {
                    '#' if was_space => return Quote::None,
                    '\\' => escaped = true,
                    '"' => quote = Quote::Double,
                    '\'' => quote = Quote::Single,
                    // dotenvy reads a second space as part of the value, so only the first one
                    // can start a comment.
                    character if !was_space && character.is_whitespace() && character != '\r' => {
                        after_space = true;
                    }
                    _ => {}
                }
            }
        }
    }

    quote
}

pub fn value<'a>(vars: &'a [(String, String)], key: &str) -> Option<&'a str> {
    vars.iter()
        .find_map(|(name, value)| (name == key).then_some(value.as_str()))
}

pub fn assigns(line: &str, key: &str) -> bool {
    matches!(parse(line).as_deref(), Ok([(name, _)]) if name == key)
}

pub fn read(path: &Path) -> Result<Option<Vec<(String, String)>>, String> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("`{}` can't be read: {error}", path.display())),
    };

    parse(&contents)
        .map(Some)
        .map_err(|error| format!("`{}`: {error}", path.display()))
}

/// Loads a `.env` file's variables into the process's environment, without replacing variables
/// that are already set. When the file assigns a variable more than once, the first assignment
/// wins, as it does when [`Env`](super::Env) reads `.env`.
///
/// # Safety
///
/// `set_var` is `unsafe` in Rust 2024 because C code on another thread may read the environment
/// without a lock. Call `export` only while no other thread can read or write the environment,
/// such as before the async runtime and the logging thread start.
pub unsafe fn export(vars: &[(String, String)]) {
    for (key, value) in vars {
        if std::env::var_os(key).is_none() {
            // SAFETY: the caller guarantees no other thread reads or writes the environment.
            unsafe { std::env::set_var(key, value) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_dotenvy_accepts() {
        let vars = parse("\u{feff}APP_NAME=Laravel\nexport APP_KEY=one\n  APP_KEY = two\n# APP_KEY=three\n").unwrap();

        assert_eq!(value(&vars, "APP_NAME"), Some("Laravel"));
        assert_eq!(value(&vars, "APP_KEY"), Some("one"));
    }

    #[test]
    fn lines_assign_variables_however_theyre_written() {
        for line in [
            "APP_KEY=",
            "export APP_KEY=base64:x",
            "APP_KEY = \"x\"",
            "\u{feff}APP_KEY=x",
        ] {
            assert!(assigns(line, "APP_KEY"), "{line}");
        }
        for line in ["# APP_KEY=x", "APP_KEYS=x", "APP_NAME=APP_KEY", ""] {
            assert!(!assigns(line, "APP_KEY"), "{line}");
        }
    }

    #[test]
    fn mistakes_name_the_line_and_variable_without_the_values() {
        for (contents, expected) in [
            (
                "APP_NAME=Laravel\nMAIL_PASSWORD=hunter2 secret\nAPP_KEY=base64:secret\n",
                "line 2 (`MAIL_PASSWORD`) is invalid",
            ),
            (
                "APP_NAME=Laravel\n\nexport APP_KEY=\"base64:secret\nDB_PASSWORD=secret\n",
                "line 3 (`APP_KEY`) is invalid",
            ),
        ] {
            let message = parse(contents).unwrap_err();

            assert!(message.contains(expected), "{message}");
            assert!(!message.contains("secret"), "{message}");
        }
    }

    #[test]
    fn malformed_assignments_do_not_print_the_line_as_a_variable_name() {
        for line in ["MAIL_PASSWORD sesame", "MAIL_PASSWORD sesame=tail"] {
            assert_eq!(parse(line).unwrap_err(), "line 1 is invalid");
        }
    }

    fn texts(contents: &str) -> Vec<&str> {
        entries(contents).into_iter().map(|(_, text)| text).collect()
    }

    #[test]
    fn entries_keep_each_assignment_as_written() {
        let contents = "ASSERTVAR1=val1\n\nASSERTVAR2=\"\"\nASSERTVAR3=\"val3   \"\nASSERTVAR4=\"0\" # empty looking value\n\
            ASSERTVAR5=\"#foo\"\nASSERTVAR6=\"val1\nval2\"\nASSERTVAR7=\"\nval3\" #\nASSERTVAR8=\"val3\n\"\nASSERTVAR9=\"\n\n\"\n";

        assert_eq!(
            texts(contents),
            [
                "ASSERTVAR1=val1",
                "ASSERTVAR2=\"\"",
                "ASSERTVAR3=\"val3   \"",
                "ASSERTVAR4=\"0\" # empty looking value",
                "ASSERTVAR5=\"#foo\"",
                "ASSERTVAR6=\"val1\nval2\"",
                "ASSERTVAR7=\"\nval3\" #",
                "ASSERTVAR8=\"val3\n\"",
                "ASSERTVAR9=\"\n\n\"",
            ]
        );
    }

    #[test]
    fn entries_end_a_multiline_value_at_its_first_unescaped_quote() {
        let contents = "TEST=\"test\n     test\\\"test\\\"\n     test\"\n\nTEST_ND=\"test\\ntest\"\nTEST_NS='test\\ntest'\n\n\
            TEST_EQD=\"https://vision.googleapis.com/v1/images:annotate?key=\"\n\
            TEST_EQS='https://vision.googleapis.com/v1/images:annotate?key='\n\n\
            BASE64_ENCODED_MULTILINE=\"qS1zCzMVVUJWQShokv6YVYi+ruKSC/bHV7GmEiyVkLaBWJHNVHCHsgTksEBsy8wJ\n\
            uwycAvR07ZyOJJed4XTRMKnKp1/v+6UATpWzkIjZXytK+pD+XlZimUHTx3uiDcmU\n\
            jhQX1wWSxHDqrSWxeIJiTD+BuUyId8FzmXQ3TcBydJ474tmOU2F492ubk3LAiZ18\n\
            mhiRGoshXAOSbS/P3+RZi4bDeNE/No4=\"\n";

        assert_eq!(
            texts(contents),
            [
                "TEST=\"test\n     test\\\"test\\\"\n     test\"",
                "TEST_ND=\"test\\ntest\"",
                "TEST_NS='test\\ntest'",
                "TEST_EQD=\"https://vision.googleapis.com/v1/images:annotate?key=\"",
                "TEST_EQS='https://vision.googleapis.com/v1/images:annotate?key='",
                "BASE64_ENCODED_MULTILINE=\"qS1zCzMVVUJWQShokv6YVYi+ruKSC/bHV7GmEiyVkLaBWJHNVHCHsgTksEBsy8wJ\n\
                 uwycAvR07ZyOJJed4XTRMKnKp1/v+6UATpWzkIjZXytK+pD+XlZimUHTx3uiDcmU\n\
                 jhQX1wWSxHDqrSWxeIJiTD+BuUyId8FzmXQ3TcBydJ474tmOU2F492ubk3LAiZ18\n\
                 mhiRGoshXAOSbS/P3+RZi4bDeNE/No4=\"",
            ]
        );
    }

    #[test]
    fn entries_keep_special_characters_and_inline_comments_raw() {
        let contents = "#!/usr/bin/env bash\r\n\
            HASH=value # trailing comment\r\n\
            QUOTED_HASH=\"a # b\"\r\n\
            # COMMENTED=\"not a multiline start\n\
            PERCENT=100%%PATH%\n\
            DOLLAR=$HOME${APP_NAME}$(whoami)`id`\n\
            SHELL=';|&<>*?!~^'\n\
            BACKSLASH=C:\\path\\\\\n\
            UNICODE=\"é ü 中文 🦀\"\n\
            \t# indented comment\n\
            \u{a0}# NBSP=kept\n\
            \0\n";

        assert_eq!(
            texts(contents),
            [
                "HASH=value # trailing comment",
                "QUOTED_HASH=\"a # b\"",
                "PERCENT=100%%PATH%",
                "DOLLAR=$HOME${APP_NAME}$(whoami)`id`",
                "SHELL=';|&<>*?!~^'",
                "BACKSLASH=C:\\path\\\\",
                "UNICODE=\"é ü 中文 🦀\"",
                "\0",
            ]
        );
    }

    #[test]
    fn entries_read_blank_lines_and_line_breaks_as_dotenvy_does() {
        assert_eq!(
            texts("\u{feff}A=1\n\u{a0}# a comment after a non-breaking space\n\u{3000}\nB=2\rC=3\r\nD=4"),
            ["A=1", "B=2\rC=3", "D=4"]
        );
    }

    #[test]
    fn entries_end_a_comment_only_after_a_single_space() {
        assert_eq!(texts("A=x  #\"\ny\"\nB=2"), ["A=x  #\"\ny\"", "B=2"]);
    }

    #[test]
    fn entries_keep_an_unterminated_multiline_value() {
        assert_eq!(texts("A=\"oops\nB=keep"), ["A=\"oops\nB=keep"]);
    }

    #[rstest::rstest]
    #[case::single_quotes(
        "KEY='-----BEGIN-----\nabc\n-----END-----'\nNEXT=1",
        "KEY='-----BEGIN-----\nabc\n-----END-----'"
    )]
    #[case::spaces_around_the_equals_sign("KEY = \"a\n# kept\n\nb\"\nNEXT=1", "KEY = \"a\n# kept\n\nb\"")]
    #[case::a_quote_inside_the_value("URL=x#y=\"z\n# kept\nw\"\nNEXT=1", "URL=x#y=\"z\n# kept\nw\"")]
    #[case::an_escaped_double_quote("KEY=\"x\\\"\ny\"\nNEXT=1", "KEY=\"x\\\"\ny\"")]
    #[case::an_escaped_single_quote("KEY='x\\'\ny'\nNEXT=1", "KEY='x\\'\ny'")]
    #[case::a_crlf_inside_the_value("KEY=\"x\r\ny\"\r\nNEXT=1", "KEY=\"x\r\ny\"")]
    #[case::a_lone_cr_inside_the_value("KEY=\"x\ry\"\nNEXT=1", "KEY=\"x\ry\"")]
    fn entries_continue_a_value_while_a_quote_stays_open(#[case] contents: &str, #[case] first: &str) {
        assert_eq!(texts(contents), [first, "NEXT=1"]);
    }

    #[rstest::rstest]
    #[case::closed_quotes("KEY='it''s'\nNEXT=1", "KEY='it''s'")]
    #[case::a_quote_in_a_comment("KEY=x #\"\nNEXT=1", "KEY=x #\"")]
    #[case::a_trailing_backslash("KEY=x\\\nNEXT=1", "KEY=x\\")]
    #[case::an_escaped_quote_outside_quotes("KEY=a\\\"b\nNEXT=1", "KEY=a\\\"b")]
    fn entries_end_a_value_without_an_open_quote(#[case] contents: &str, #[case] first: &str) {
        assert_eq!(texts(contents), [first, "NEXT=1"]);
    }

    #[test]
    fn entries_start_at_their_first_line() {
        assert_eq!(
            entries("# comment\nA=1\n\nB=\"x\ny\"\r\nC=3\r\n\u{feff}D=4"),
            [(2, "A=1"), (4, "B=\"x\ny\""), (6, "C=3"), (7, "\u{feff}D=4")]
        );
    }

    #[test]
    fn missing_files_are_fine() {
        assert!(matches!(read(Path::new("/nonexistent/.env")), Ok(None)));
    }
}
