use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use futures_util::future::{Either, Ready, ready};
use http::{HeaderValue, Method, StatusCode, header};
use percent_encoding::percent_decode_str;
use tower::Service;

use super::Routing;
use crate::config::Config;
use crate::embed::{self, Embedded, EmbeddedInternals as _};

/// The application's public files, which the server sends when no route matches a request: the
/// `public` directory, or the files embedded with
/// [`Routing::public`](crate::routing::Routing::public).
pub struct Public {
    directory: PathBuf,
    embedded: Option<Embedded>,
    hashes: OnceLock<HashMap<&'static str, String>>,
}

impl Public {
    /// The public files that `routing` registered, embedded unless it registered none or, in debug
    /// mode, while the directory they were embedded from exists.
    pub fn new(config: &Config, routing: &mut Routing) -> Self {
        let (directory, embedded) = match routing.public.take() {
            Some(files) if files.on_disk(config.app.debug) => (files.path(""), None),
            embedded => (config.app.public_path(""), embedded),
        };

        Self {
            directory,
            embedded,
            hashes: OnceLock::new(),
        }
    }

    /// The directory of the public files, where the Vite dev server writes its hot file.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The embedded files, unless the files are read from the directory.
    pub const fn embedded(&self) -> Option<&Embedded> {
        self.embedded.as_ref()
    }

    /// Whether `path`, such as `docs/`, is a directory of public files.
    pub async fn is_directory(&self, path: &str) -> bool {
        match &self.embedded {
            Some(files) => files.is_directory(path.trim_end_matches('/')),
            None => tokio::fs::metadata(self.directory.join(path))
                .await
                .is_ok_and(|metadata| metadata.is_dir()),
        }
    }

    fn hash(&self, path: &str) -> Option<&str> {
        let hashes = self.hashes.get_or_init(|| {
            self.embedded
                .iter()
                .flat_map(Embedded::files)
                .map(|(path, contents)| (path, embed::hash(contents)))
                .collect()
        });
        hashes.get(path).map(String::as_str)
    }

    /// Answers a request for an embedded file as the file server answers one for a file in the
    /// `public` directory, or gives `None` for the next service to answer.
    fn respond(&self, request: &Request) -> Option<Response> {
        let files = self.embedded.as_ref()?;
        if !matches!(*request.method(), Method::GET | Method::HEAD) {
            return None;
        }

        let path = percent_decode_str(request.uri().path()).decode_utf8().ok()?;
        let path = path.trim_start_matches('/');

        // As from the `public` directory, `/docs/` serves `docs/index.html`, and `/docs` redirects there...
        let file = if path.is_empty() || path.ends_with('/') {
            format!("{path}index.html")
        } else if files.is_directory(path) {
            return redirect_with_slash(request);
        } else {
            path.to_owned()
        };

        let contents = files.read(&file, false)?;
        let hash = self.hash(&file)?;
        Some(super::assets::respond_with(request, &file, contents, hash, None))
    }
}

/// A `307 Temporary Redirect` to the request's path with a trailing slash.
fn redirect_with_slash(request: &Request) -> Option<Response> {
    let uri = request.uri();
    let location = match uri.query() {
        Some(query) => format!("{}/?{query}", uri.path()),
        None => format!("{}/", uri.path()),
    };

    Some(
        Response::builder()
            .status(StatusCode::TEMPORARY_REDIRECT)
            .header(header::LOCATION, HeaderValue::from_str(&location).ok()?)
            .body(Body::empty())
            .expect("a valid response"),
    )
}

impl fmt::Debug for Public {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Public")
            .field("directory", &self.directory)
            .field("embedded", &self.embedded)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub(super) struct ServePublic<S> {
    pub(super) public: Arc<Public>,
    pub(super) fallback: S,
}

impl<S> Service<Request> for ServePublic<S>
where
    S: Service<Request, Response = Response, Error = Infallible>,
{
    type Response = Response;
    type Error = Infallible;
    type Future = Either<Ready<Result<Response, Infallible>>, S::Future>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.fallback.poll_ready(cx)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        match self.public.respond(&request) {
            Some(response) => Either::Left(ready(Ok(response))),
            None => Either::Right(self.fallback.call(request)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static FILES: &[(&str, &[u8])] = &[("build/manifest.json", b"{}")];

    fn config(debug: bool) -> Config {
        let mut config = Config::default();
        config.app.debug = debug;
        config.app.base_path = PathBuf::from("/srv/app");
        config
    }

    fn public(debug: bool, files: Option<Embedded>) -> Public {
        let mut routing = Routing::default();
        if let Some(files) = files {
            routing.public(files);
        }
        Public::new(&config(debug), &mut routing)
    }

    #[test]
    fn embedded_files_are_read_from_their_directory_in_debug_mode_while_it_exists() {
        let directory = std::env::temp_dir().join(format!("laravel-public-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let files = Embedded::__new(
            Box::leak(directory.to_str().unwrap().to_owned().into_boxed_str()),
            FILES,
        );

        let debug = public(true, Some(files));
        assert!(debug.embedded().is_none());
        assert_eq!(debug.directory(), directory);

        let production = public(false, Some(files));
        assert!(production.embedded().is_some());
        assert_eq!(production.directory(), Path::new("/srv/app/public"));

        std::fs::remove_dir_all(&directory).unwrap();
        assert!(public(true, Some(files)).embedded().is_some());
    }

    #[test]
    fn without_embedded_files_the_public_directory_is_served() {
        let public = public(false, None);

        assert!(public.embedded().is_none());
        assert_eq!(public.directory(), Path::new("/srv/app/public"));
    }
}
