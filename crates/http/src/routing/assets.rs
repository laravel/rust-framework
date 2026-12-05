use std::borrow::Cow;
use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use bytes::Bytes;
use futures_util::future::{Either, Ready, ready};
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use percent_encoding::percent_decode_str;
use tower::Service;

use crate::embed::{self, Embedded, EmbeddedInternals as _};

const PREFIX: &str = "/vendor/";

pub struct Assets {
    namespaces: Vec<(String, Embedded)>,
    debug: bool,
    hashes: OnceLock<HashMap<String, String>>,
}

struct Asset {
    contents: Cow<'static, [u8]>,
    hash: String,
}

impl Assets {
    pub const fn new(namespaces: Vec<(String, Embedded)>, debug: bool) -> Self {
        Self {
            namespaces,
            debug,
            hashes: OnceLock::new(),
        }
    }

    pub(crate) fn hash(&self, namespace: &str, path: &str) -> Option<String> {
        self.find(namespace, path).map(|asset| asset.hash)
    }

    fn find(&self, namespace: &str, path: &str) -> Option<Asset> {
        let files = self
            .namespaces
            .iter()
            .rev()
            .find_map(|(name, files)| (name == namespace).then_some(files))?;
        let contents = files.read(path, self.debug)?;

        let hash = match contents {
            Cow::Owned(_) => embed::hash(&contents),
            Cow::Borrowed(_) => self.embedded_hashes().get(&format!("{namespace}/{path}"))?.clone(),
        };
        Some(Asset { contents, hash })
    }

    fn embedded_hashes(&self) -> &HashMap<String, String> {
        self.hashes.get_or_init(|| {
            self.namespaces
                .iter()
                .flat_map(|(namespace, files)| {
                    files
                        .files()
                        .map(move |(path, contents)| (format!("{namespace}/{path}"), embed::hash(contents)))
                })
                .collect()
        })
    }

    fn respond(&self, request: &Request) -> Option<Response> {
        if !matches!(*request.method(), Method::GET | Method::HEAD) {
            return None;
        }

        let (namespace, path) = request.uri().path().strip_prefix(PREFIX)?.split_once('/')?;
        let path = percent_decode_str(path).decode_utf8().ok()?;
        let original = self.find(namespace, &path)?;
        let precompressed: Vec<(Encoding, Asset)> = Encoding::PRECOMPRESSED
            .into_iter()
            .filter_map(|encoding| {
                let asset = self.find(namespace, &format!("{path}{}", encoding.extension()))?;
                Some((encoding, asset))
            })
            .collect();

        let versioned = request
            .uri()
            .query()
            .is_some_and(|query| query.split('&').any(|pair| pair == format!("id={}", original.hash)));
        let cache_control = if versioned {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        let vary = !precompressed.is_empty();

        let encoding = Encoding::negotiate(request.headers(), precompressed.iter().map(|(encoding, _)| *encoding));
        let asset = precompressed
            .into_iter()
            .find_map(|(candidate, asset)| (candidate == encoding).then_some(asset))
            .unwrap_or(original);

        let etag = HeaderValue::from_str(&format!("\"{}\"", asset.hash)).expect("a hash is a valid header");
        let mut response = Response::builder()
            .header(header::ETAG, etag.clone())
            .header(header::CACHE_CONTROL, cache_control);
        if vary {
            response = response.header(header::VARY, "accept-encoding");
        }

        let fresh = request
            .headers()
            .get_all(header::IF_NONE_MATCH)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|tag| matches!(tag.trim(), "*") || tag.trim().trim_start_matches("W/") == etag);
        if fresh {
            return Some(
                response
                    .status(StatusCode::NOT_MODIFIED)
                    .body(Body::empty())
                    .expect("a valid response"),
            );
        }

        let content_type = mime_guess::from_path(path.as_ref()).first_or_octet_stream();
        response = response
            .header(header::CONTENT_TYPE, content_type.as_ref())
            .header(header::CONTENT_LENGTH, asset.contents.len());
        if encoding != Encoding::Identity {
            response = response.header(header::CONTENT_ENCODING, encoding.name());
        }

        let body = match (request.method() == Method::HEAD, asset.contents) {
            (true, _) => Body::empty(),
            (false, Cow::Borrowed(contents)) => Body::from(Bytes::from_static(contents)),
            (false, Cow::Owned(contents)) => Body::from(contents),
        };
        Some(response.body(body).expect("a valid response"))
    }
}

/// A content coding an asset can be sent in, from the least to the most preferred.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Encoding {
    Identity,
    Gzip,
    Brotli,
}

impl Encoding {
    /// The encodings an asset can have a precompressed sibling for, such as `app.js.br`.
    const PRECOMPRESSED: [Self; 2] = [Self::Brotli, Self::Gzip];

    const fn name(self) -> &'static str {
        match self {
            Self::Identity => "identity",
            Self::Gzip => "gzip",
            Self::Brotli => "br",
        }
    }

    const fn extension(self) -> &'static str {
        match self {
            Self::Identity => "",
            Self::Gzip => ".gz",
            Self::Brotli => ".br",
        }
    }

    fn parse(coding: &str) -> Option<Self> {
        [Self::Identity, Self::Gzip, Self::Brotli]
            .into_iter()
            .find(|encoding| coding.eq_ignore_ascii_case(encoding.name()))
            .or_else(|| coding.eq_ignore_ascii_case("x-gzip").then_some(Self::Gzip))
    }

    /// Picks identity or one of the `available` encodings for the request's `Accept-Encoding`,
    /// as tower-http's `ServeDir` does: the encoding with the highest weight wins, Brotli then
    /// gzip then identity on a tie, and `q=0` refuses an encoding. `*` gives its weight to every
    /// encoding the header doesn't name (RFC 9110, section 12.5.3).
    ///
    /// Without an acceptable encoding, the asset is sent unencoded, as `ServeDir` sends it,
    /// instead of a `406` that would break the page.
    fn negotiate(headers: &HeaderMap, available: impl Iterator<Item = Self>) -> Self {
        let mut weights = [None; 3];
        let mut wildcard = None;
        for (coding, weight) in headers
            .get_all(header::ACCEPT_ENCODING)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .filter_map(|item| {
                let (coding, parameters) = item.split_once(';').unwrap_or((item, ""));
                Some((coding.trim(), qvalue(parameters.trim())?))
            })
        {
            if coding == "*" {
                wildcard.get_or_insert(weight);
            } else if let Some(encoding) = Self::parse(coding) {
                weights[encoding as usize].get_or_insert(weight);
            }
        }

        let weight = |encoding: Self| weights[encoding as usize].or(wildcard).unwrap_or(0);
        std::iter::once(Self::Identity)
            .chain(available)
            .filter(|encoding| weight(*encoding) > 0)
            .max_by_key(|encoding| (weight(*encoding), *encoding))
            .unwrap_or(Self::Identity)
    }
}

/// An `Accept-Encoding` item's weight, `q=0` to `q=1` with up to three decimals, in thousandths.
/// An item without one weighs 1, and one with an invalid weight is ignored.
fn qvalue(parameters: &str) -> Option<u16> {
    if parameters.is_empty() {
        return Some(1000);
    }

    let value = parameters
        .strip_prefix("q=")
        .or_else(|| parameters.strip_prefix("Q="))?;
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if fraction.len() > 3 || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let thousandths = fraction
        .bytes()
        .zip([100, 10, 1])
        .map(|(digit, scale)| u16::from(digit - b'0') * scale)
        .sum::<u16>();

    match whole {
        "0" => Some(thousandths),
        "1" if thousandths == 0 => Some(1000),
        _ => None,
    }
}

impl fmt::Debug for Assets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Assets")
            .field("namespaces", &self.namespaces)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub(super) struct ServeAssets<S> {
    pub(crate) assets: Arc<Assets>,
    pub(crate) fallback: S,
}

impl<S> Service<Request> for ServeAssets<S>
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
        match self.assets.respond(&request) {
            Some(response) => Either::Left(ready(Ok(response))),
            None => Either::Right(self.fallback.call(request)),
        }
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn negotiate(accept_encoding: &[&str], available: &[Encoding]) -> Encoding {
        let mut headers = HeaderMap::new();
        for value in accept_encoding {
            headers.append(header::ACCEPT_ENCODING, HeaderValue::from_str(value).unwrap());
        }
        Encoding::negotiate(&headers, available.iter().copied())
    }

    #[rstest]
    #[case::no_header(&[], Encoding::Identity)]
    #[case::browser(&["gzip, deflate, br, zstd"], Encoding::Brotli)]
    #[case::separate_headers(&["gzip", "br"], Encoding::Brotli)]
    #[case::higher_weight(&["br;q=0.5, gzip"], Encoding::Gzip)]
    #[case::refused(&["br;q=0, gzip;q=0"], Encoding::Identity)]
    #[case::identity_preferred(&["identity, br;q=0.9"], Encoding::Identity)]
    #[case::identity_refused(&["identity;q=0, gzip"], Encoding::Gzip)]
    #[case::wildcard(&["*"], Encoding::Brotli)]
    #[case::wildcard_below_identity(&["*;q=0.5, identity"], Encoding::Identity)]
    #[case::wildcard_refused(&["*;q=0"], Encoding::Identity)]
    #[case::named_over_wildcard(&["br;q=0, *"], Encoding::Gzip)]
    #[case::alias(&["x-gzip"], Encoding::Gzip)]
    #[case::case_insensitive(&["BR;Q=1.000"], Encoding::Brotli)]
    #[case::smallest_weight(&["br;q=0.001"], Encoding::Brotli)]
    #[case::invalid_weight(&["br;q=2, gzip;q=0.0001"], Encoding::Identity)]
    #[case::unknown(&["zstd"], Encoding::Identity)]
    #[case::empty(&[""], Encoding::Identity)]
    fn requests_negotiate_the_encoding(#[case] accept_encoding: &[&str], #[case] expected: Encoding) {
        assert_eq!(negotiate(accept_encoding, &Encoding::PRECOMPRESSED), expected);
    }

    #[test]
    fn only_available_encodings_are_negotiated() {
        assert_eq!(negotiate(&["br, gzip"], &[Encoding::Gzip]), Encoding::Gzip);
        assert_eq!(negotiate(&["br"], &[Encoding::Gzip]), Encoding::Identity);
        assert_eq!(negotiate(&["br, gzip"], &[]), Encoding::Identity);
    }

    #[rstest]
    #[case("", Some(1000))]
    #[case("q=1", Some(1000))]
    #[case("q=1.", Some(1000))]
    #[case("q=1.000", Some(1000))]
    #[case("q=0", Some(0))]
    #[case("q=0.5", Some(500))]
    #[case("q=0.25", Some(250))]
    #[case("Q=0.125", Some(125))]
    #[case("q=1.5", None)]
    #[case("q=2", None)]
    #[case("q=0.1234", None)]
    #[case("q=.5", None)]
    #[case("q=0.5x", None)]
    #[case("level=1", None)]
    fn qvalues_are_parsed_in_thousandths(#[case] parameters: &str, #[case] expected: Option<u16>) {
        assert_eq!(qvalue(parameters), expected);
    }
}
