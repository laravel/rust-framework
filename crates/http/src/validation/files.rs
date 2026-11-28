use super::Field;
use super::messages::Message;
use crate::http::UploadedFile;

/// The formats that the `image` rule accepts, detected by content. SVG isn't one, because an SVG
/// file can carry scripts.
const IMAGES: [&str; 5] = ["jpg", "png", "gif", "bmp", "webp"];

pub(super) fn file(field: &Field<'_>) -> crate::Result<Option<Message>> {
    every(field, "file", Message::rule("file"), |_| true)
}

pub(super) fn image(field: &Field<'_>) -> crate::Result<Option<Message>> {
    every(field, "image", Message::rule("image"), |file| {
        file.extension().is_some_and(|extension| IMAGES.contains(&extension))
    })
}

/// Checks that the file's content is one of `types`. Each type is an extension such as `pdf`, a
/// MIME type such as `application/pdf`, or a family of MIME types such as `video/*`.
pub(super) fn mimes(field: &Field<'_>, types: &[String]) -> crate::Result<Option<Message>> {
    let failure = Message::rule("mimes").with("values", types.join(", "));
    every(field, "mimes", failure, |file| {
        types.iter().any(|kind| {
            if !kind.contains('/') {
                return file
                    .extension()
                    .is_some_and(|detected| normalize(kind) == normalize(detected));
            }
            file.content_type()
                .is_some_and(|detected| match kind.strip_suffix("/*") {
                    Some(family) => detected
                        .split('/')
                        .next()
                        .is_some_and(|detected| detected.eq_ignore_ascii_case(family)),
                    None => kind.eq_ignore_ascii_case(detected),
                })
        })
    })
}

pub(super) fn extensions(field: &Field<'_>, extensions: &[String]) -> crate::Result<Option<Message>> {
    let failure = Message::rule("extensions").with("values", extensions.join(", "));
    every(field, "extensions", failure, |file| {
        file.client_extension().is_some_and(|client| {
            extensions
                .iter()
                .any(|extension| extension.eq_ignore_ascii_case(client))
        })
    })
}

pub(super) fn min_kilobytes(field: &Field<'_>, min: usize) -> crate::Result<Option<Message>> {
    let failure = Message::rule("min_kilobytes").with("min", min.to_string());
    every(field, "min_kilobytes", failure, |file| file.size() >= kilobytes(min))
}

pub(super) fn max_kilobytes(field: &Field<'_>, max: usize) -> crate::Result<Option<Message>> {
    let failure = Message::rule("max_kilobytes").with("max", max.to_string());
    every(field, "max_kilobytes", failure, |file| file.size() <= kilobytes(max))
}

/// Whether the field has a file and every file under its name passes. For a list such as
/// `photos[]`, each file must pass.
fn every(
    field: &Field<'_>,
    rule: &str,
    failure: Message,
    valid: impl Fn(&UploadedFile) -> bool,
) -> crate::Result<Option<Message>> {
    let files = field.request(rule)?.uploads().list(field.name);
    let passes = !files.is_empty() && files.into_iter().all(valid);

    Ok((!passes).then_some(failure))
}

fn kilobytes(count: usize) -> u64 {
    u64::try_from(count).unwrap_or(u64::MAX).saturating_mul(1024)
}

fn normalize(extension: &str) -> String {
    let extension = extension.to_ascii_lowercase();
    if extension == "jpeg" {
        "jpg".to_owned()
    } else {
        extension
    }
}
