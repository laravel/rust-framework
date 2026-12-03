use super::request::path_resembles;
use crate::http::middleware::HandleCors;

impl HandleCors {
    /// Whether one of the CORS `paths` matches a request path, as [`Request::resembles`] matches
    /// it.
    ///
    /// [`Request::resembles`]: crate::http::Request::resembles
    pub(crate) fn covers(paths: &[String], path: &str) -> bool {
        paths.iter().any(|pattern| path_resembles(path, pattern))
    }
}
