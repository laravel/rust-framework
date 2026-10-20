use std::path::{Path, PathBuf};

use bytes::Bytes;
use http::HeaderValue;
use http::header::{self, HeaderMap};
use reqwest::multipart::{self, Form};

use super::attachment::{Attachment, Source};
use super::request::SentFile;
use super::{Error, Request};

/// What a pending request will send as its body, besides any attachments.
#[derive(Clone, Default)]
pub(super) enum Payload {
    #[default]
    Empty,
    /// JSON or a raw body, whose content type is already a header.
    Bytes(Bytes),
    /// Form fields: urlencoded, or multipart fields alongside attachments.
    Form(Vec<(String, String)>),
    /// A file streamed from disk, whose content type is already a header.
    File(PathBuf),
}

/// An attachment and the form field it's sent under.
#[derive(Clone)]
pub(super) struct FilePart {
    pub(super) name: String,
    pub(super) attachment: Attachment,
}

/// A body ready to send: files on disk are only read as each attempt sends them.
#[derive(Clone)]
pub(super) enum Outgoing {
    Bytes(Bytes),
    File(PathBuf),
    Multipart {
        fields: Vec<(String, String)>,
        parts: Vec<FilePart>,
    },
}

impl Outgoing {
    /// The body to send for a payload and attachments, setting or removing the content type to
    /// match. Relative paths resolve against `base_path`.
    pub(super) fn prepare(
        payload: &Payload,
        attachments: &[FilePart],
        headers: &mut HeaderMap,
        base_path: &Path,
    ) -> Result<Self, Error> {
        if attachments.is_empty() {
            return Ok(match payload {
                Payload::Empty => Self::Bytes(Bytes::new()),
                Payload::Bytes(body) => Self::Bytes(body.clone()),
                Payload::Form(fields) => {
                    headers.insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("application/x-www-form-urlencoded"),
                    );
                    Self::Bytes(encode(fields).into())
                }
                Payload::File(path) => Self::File(base_path.join(path)),
            });
        }

        let fields = match payload {
            Payload::Empty => Vec::new(),
            Payload::Form(fields) => fields.clone(),
            Payload::Bytes(_) | Payload::File(_) => {
                return Err(Error::Invalid(
                    "Files can't be attached to a JSON or raw body: give the other fields to `form` instead".to_owned(),
                ));
            }
        };
        let parts = attachments
            .iter()
            .map(|part| {
                let mut part = part.clone();
                if let Source::Path(path) = &part.attachment.source {
                    part.attachment.source = Source::Path(base_path.join(path));
                }
                part
            })
            .collect();
        // The multipart content type carries its boundary, so it's set as the body is built...
        headers.remove(header::CONTENT_TYPE);

        Ok(Self::Multipart { fields, parts })
    }

    /// Give this body to a network request, opening any files.
    pub(super) async fn apply(&self, builder: reqwest::RequestBuilder) -> Result<reqwest::RequestBuilder, Error> {
        Ok(match self {
            Self::Bytes(body) if body.is_empty() => builder,
            Self::Bytes(body) => builder.body(body.clone()),
            Self::File(path) => {
                let (file, length) = open(path).await?;
                builder
                    .header(header::CONTENT_LENGTH, length)
                    .body(reqwest::Body::from(file))
            }
            Self::Multipart { fields, parts } => {
                let mut form = Form::new();
                for (name, value) in fields {
                    form = form.text(name.clone(), value.clone());
                }
                for part in parts {
                    let attachment = &part.attachment;
                    let body = match &attachment.source {
                        Source::Data(bytes) => {
                            multipart::Part::stream_with_length(reqwest::Body::from(bytes.clone()), bytes.len() as u64)
                        }
                        Source::Path(path) => {
                            let (file, length) = open(path).await?;
                            multipart::Part::stream_with_length(reqwest::Body::from(file), length)
                        }
                    };
                    let body = body
                        .file_name(attachment.file_name.clone())
                        .mime_str(&attachment.content_type())
                        .map_err(|error| {
                            Error::Invalid(format!(
                                "The content type of `{}` isn't valid: {error}",
                                attachment.file_name
                            ))
                        })?;
                    form = form.part(part.name.clone(), body);
                }
                builder.multipart(form)
            }
        })
    }

    pub(super) fn observation(&self, mut request: Request) -> Request {
        match self {
            Self::Bytes(body) => request.body = body.clone(),
            Self::Multipart { fields, .. } => {
                request
                    .headers
                    .insert(header::CONTENT_TYPE, HeaderValue::from_static("multipart/form-data"));
                request.fields.clone_from(fields);
            }
            Self::File(_) => {}
        }

        request
    }

    /// The request as fakes see it, with any files read.
    pub(super) async fn snapshot(&self, mut request: Request) -> Result<Request, Error> {
        match self {
            Self::Bytes(body) => request.body = body.clone(),
            Self::File(path) => request.body = read(path).await?,
            Self::Multipart { fields, parts } => {
                request
                    .headers
                    .insert(header::CONTENT_TYPE, HeaderValue::from_static("multipart/form-data"));
                request.fields.clone_from(fields);
                for part in parts {
                    let attachment = &part.attachment;
                    let contents = match &attachment.source {
                        Source::Data(bytes) => bytes.clone(),
                        Source::Path(path) => read(path).await?,
                    };
                    request.files.push(SentFile {
                        name: part.name.clone(),
                        file_name: attachment.file_name.clone(),
                        content_type: attachment.content_type(),
                        contents,
                    });
                }
            }
        }

        Ok(request)
    }
}

/// Form fields as `application/x-www-form-urlencoded`.
pub(super) fn encode(fields: &[(String, String)]) -> String {
    let mut encoded = url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in fields {
        encoded.append_pair(name, value);
    }

    encoded.finish()
}

async fn open(path: &Path) -> Result<(tokio::fs::File, u64), Error> {
    let unreadable =
        |error: std::io::Error| Error::Invalid(format!("The file `{}` can't be read: {error}", path.display()));
    let file = tokio::fs::File::open(path).await.map_err(unreadable)?;
    let length = file.metadata().await.map_err(unreadable)?.len();

    Ok((file, length))
}

async fn read(path: &Path) -> Result<Bytes, Error> {
    tokio::fs::read(path)
        .await
        .map(Bytes::from)
        .map_err(|error| Error::Invalid(format!("The file `{}` can't be read: {error}", path.display())))
}

impl std::fmt::Debug for Payload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("Empty"),
            Self::Bytes(body) => write!(f, "{} bytes", body.len()),
            Self::Form(fields) => write!(f, "a form of {} fields", fields.len()),
            Self::File(path) => write!(f, "the file {}", path.display()),
        }
    }
}
