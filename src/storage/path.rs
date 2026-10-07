//! Paths on a disk, normalized before any driver sees them.

use super::Error;

/// A path on a disk, relative to its root, as Flysystem normalizes it: `\`
/// is `/`, empty and `.` segments are dropped and `..` steps back, so
/// `/photos//./old/../me.jpg` is `photos/me.jpg`, and the disk's root is `""`.
///
/// # Errors
///
/// Fails for a path with control characters, or one that steps out of the
/// disk's root, such as `../.env`.
pub(crate) fn normalize(path: &str) -> Result<String, Error> {
    if path.chars().any(char::is_control) {
        return Err(Error::InvalidPath(path.to_owned()));
    }

    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                if segments.pop().is_none() {
                    return Err(Error::OutsideRoot(path.to_owned()));
                }
            }
            // A segment the platform reads as more than a name, such as
            // `C:` on Windows, would replace the root it's joined to.
            segment if !is_name(segment) => return Err(Error::OutsideRoot(path.to_owned())),
            segment => segments.push(segment),
        }
    }

    Ok(segments.join("/"))
}

/// Whether the platform reads a path segment as a single name.
fn is_name(segment: &str) -> bool {
    let mut components = std::path::Path::new(segment).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

/// A path in a directory: `avatars` and `me.jpg` are `avatars/me.jpg`.
pub(crate) fn join(directory: &str, name: &str) -> String {
    match (directory, name) {
        ("", name) => name.to_owned(),
        (directory, "") => directory.to_owned(),
        (directory, name) => format!("{directory}/{name}"),
    }
}

/// A path for a URL, with each segment percent-encoded: `me 1.jpg` is
/// `me%201.jpg`.
pub(crate) fn encode_url(path: &str) -> String {
    let segments: Vec<String> = path
        .split('/')
        .map(|segment| percent_encoding::utf8_percent_encode(segment, SEGMENT).to_string())
        .collect();
    segments.join("/")
}

/// What a URL's path segment can't hold as it is.
const SEGMENT: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::plain("photos/me.jpg", "photos/me.jpg")]
    #[case::leading_slash("/photos/me.jpg", "photos/me.jpg")]
    #[case::trailing_slash("photos/", "photos")]
    #[case::doubled_slashes("photos//me.jpg", "photos/me.jpg")]
    #[case::dots("./photos/./me.jpg", "photos/me.jpg")]
    #[case::stepping_back("photos/old/../me.jpg", "photos/me.jpg")]
    #[case::backslashes("photos\\me.jpg", "photos/me.jpg")]
    #[case::root("/", "")]
    #[case::empty("", "")]
    fn paths_are_normalized(#[case] path: &str, #[case] normalized: &str) {
        assert_eq!(normalize(path).unwrap(), normalized);
    }

    #[rstest::rstest]
    #[case::parent("..")]
    #[case::parent_file("../.env")]
    #[case::absolute_parent("/../.env")]
    #[case::backslashes("..\\..\\.env")]
    #[case::through_a_directory("photos/../../.env")]
    fn paths_cant_leave_the_root(#[case] path: &str) {
        assert!(matches!(normalize(path), Err(Error::OutsideRoot(_))), "{path}");
    }

    #[test]
    #[cfg(windows)]
    fn drives_cant_replace_the_root() {
        for path in ["C:/Windows/win.ini", "photos/C:win.ini"] {
            assert!(matches!(normalize(path), Err(Error::OutsideRoot(_))), "{path}");
        }
    }

    #[rstest::rstest]
    #[case::null("me\0.jpg")]
    #[case::newline("me\n.jpg")]
    fn control_characters_are_invalid(#[case] path: &str) {
        assert!(matches!(normalize(path), Err(Error::InvalidPath(_))), "{path:?}");
    }

    #[test]
    fn names_are_joined_to_directories() {
        assert_eq!(join("avatars", "me.jpg"), "avatars/me.jpg");
        assert_eq!(join("", "me.jpg"), "me.jpg");
        assert_eq!(join("avatars", ""), "avatars");
    }

    #[test]
    fn url_paths_are_encoded_by_segment() {
        assert_eq!(encode_url("photos/me 1.jpg"), "photos/me%201.jpg");
        assert_eq!(encode_url("100%/a#b?.txt"), "100%25/a%23b%3F.txt");
        assert_eq!(encode_url("caf\u{e9}.jpg"), "caf%C3%A9.jpg");
    }
}
