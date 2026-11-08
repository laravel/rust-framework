//! The tags a head holds: their keys, their families, and the public value types that build them.

use sha2::{Digest, Sha256};

use super::render::{Tag, Urls};
use super::schema::SchemaEntry;

/// The identity of an element in the document, also its `data-inertia` key. Only [`Element::key`]
/// derives keys, so an element and its key always agree.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Key(String);

impl Key {
    pub(crate) fn title() -> Self {
        Self("title".to_owned())
    }

    pub(crate) const fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// `{prefix}:{h}`, where `h` is the first 16 hex digits of the value's SHA-256. The hash stays
    /// stable across processes, since the client compares keys between visits.
    fn hashed(prefix: &str, value: &str) -> Self {
        let digest = Sha256::digest(value.as_bytes());

        Self(format!("{prefix}:{}", hex::encode(&digest[..8])))
    }

    fn child(&self, property: &str) -> Self {
        Self(format!("{}:{property}", self.0))
    }
}

/// Whether a name can be a key as written, so keys never need escaping.
fn is_readable(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b":_-".contains(&byte))
}

/// Names whose readable keys belong to other elements, so a `<meta name="title">` can't take the
/// `<title>`'s key.
fn is_reserved(name: &str) -> bool {
    let first = name.split(':').next().unwrap_or(name);

    [
        "title",
        "canonical",
        "prev",
        "next",
        "manifest",
        "alternate",
        "feed",
        "link",
        "meta",
        "schema",
    ]
    .contains(&first)
}

/// Render order and merge policy. Declaration order is render order, after the `<title>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Family {
    Description,
    Canonical,
    Robots,
    OpenGraph,
    OgImages,
    OgVideos,
    OgAudios,
    Twitter,
    Pagination,
    Alternates,
    Feeds,
    Hints,
    Meta,
    Links,
    Schemas,
}

impl Family {
    /// Whether a page's elements of this family replace the defaults' elements of the family
    /// instead of joining them.
    pub(crate) const fn replaces_defaults(self) -> bool {
        matches!(self, Self::OgImages | Self::OgVideos | Self::OgAudios)
    }

    pub(crate) const fn is_open_graph(self) -> bool {
        matches!(self, Self::OpenGraph | Self::OgImages | Self::OgVideos | Self::OgAudios)
    }
}

/// One entry of a head, which renders as one or more tags.
#[derive(Debug, Clone)]
pub(crate) enum Element {
    Meta(Meta),
    Link(Link),
    OgMedia(OgMedia),
    TwitterImage(TwitterImage),
    Schema(SchemaEntry),
}

impl Element {
    /// Where a `<meta>` lands. Names with a typed element, such as `og:image`, become that element,
    /// so `meta("og:image", ..)` and `og_image(..)` write the same entry.
    pub(crate) fn from_meta(meta: Meta) -> Self {
        if meta.media.is_some() {
            return Self::Meta(meta);
        }

        match meta.name.as_str() {
            "og:image" => Self::OgMedia(OgMedia::new(MediaKind::Image, meta.content)),
            "og:video" => Self::OgMedia(OgMedia::new(MediaKind::Video, meta.content)),
            "og:audio" => Self::OgMedia(OgMedia::new(MediaKind::Audio, meta.content)),
            "twitter:image" => Self::TwitterImage(TwitterImage::new(meta.content)),
            _ => Self::Meta(meta),
        }
    }

    pub(crate) fn key(&self) -> Key {
        match self {
            Self::Meta(meta) => meta.key(),
            Self::Link(link) => link.key(),
            // The URL as written, so an image keys the same in every layer and under every root.
            Self::OgMedia(media) => Key::hashed(media.kind.property(), &media.url),
            Self::TwitterImage(_) => Key("twitter:image".to_owned()),
            Self::Schema(entry) => Key::hashed("schema", entry.identity()),
        }
    }

    pub(crate) fn family(&self) -> Family {
        match self {
            Self::Meta(meta) => meta.family(),
            Self::Link(link) => link.family(),
            Self::OgMedia(media) => match media.kind {
                MediaKind::Image => Family::OgImages,
                MediaKind::Video => Family::OgVideos,
                MediaKind::Audio => Family::OgAudios,
            },
            Self::TwitterImage(_) => Family::Twitter,
            Self::Schema(_) => Family::Schemas,
        }
    }

    /// The content of a `<meta>` with no media query, for the fallbacks.
    pub(crate) fn meta_content(&self, name: &str) -> Option<&str> {
        match self {
            Self::Meta(meta) if meta.name == name && meta.media.is_none() => Some(&meta.content),
            _ => None,
        }
    }

    /// The URL and alt text of an Open Graph image, for the `twitter:image` fallback.
    pub(crate) fn og_image(&self) -> Option<TwitterImage> {
        match self {
            Self::OgMedia(media) if media.kind == MediaKind::Image => Some(TwitterImage {
                url: media.url.clone(),
                alt: media.alt.clone(),
            }),
            _ => None,
        }
    }

    /// The element's tags. A schema renders nothing here: the renderer handles its problems.
    pub(crate) fn tags(&self, urls: &Urls<'_>, out: &mut Vec<Tag>) {
        let key = self.key();

        match self {
            Self::Meta(meta) => out.push(Tag::meta(
                key,
                meta.attribute.as_str(),
                &meta.name,
                &meta.content,
                meta.media.as_ref().map(Media::query),
            )),
            Self::Link(link) => {
                let href = match &link.href {
                    Href::CurrentPage(kept) => match urls.page {
                        Some(page) => page.url_keeping(kept),
                        None => return,
                    },
                    Href::Url(href) if link.rel == "canonical" => urls.resolve(href),
                    Href::Url(href) => href.clone(),
                };
                out.push(Tag::link(key, &link.rel, &href, &link.attributes));
            }
            Self::OgMedia(media) => media.tags(&key, urls, out),
            Self::TwitterImage(image) => {
                let url = urls.resolve(&image.url);
                out.push(Tag::meta(key.clone(), "name", "twitter:image", &url, None));
                if let Some(alt) = &image.alt {
                    out.push(Tag::meta(key.child("alt"), "name", "twitter:image:alt", alt, None));
                }
            }
            Self::Schema(SchemaEntry::Valid(json)) => out.push(Tag::json_ld(key, json)),
            Self::Schema(SchemaEntry::Invalid(_)) => {}
        }
    }
}

/// A `<meta>` tag, for tags without a method of their own.
///
/// [`Head::meta`](super::Head::meta) picks the attribute from the name. Build a `Meta` to pick it
/// yourself or to add a media query:
///
/// ```
/// use laravel::head::{Head, Media, Meta};
///
/// let head = Head::new().meta_tag(Meta::name("theme-color", "#111827").media(Media::Dark));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct Meta {
    attribute: MetaAttribute,
    name: String,
    content: String,
    media: Option<Media>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetaAttribute {
    Name,
    Property,
}

impl MetaAttribute {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Property => "property",
        }
    }
}

impl Meta {
    /// A `<meta name=".." content="..">`.
    pub fn name(name: impl Into<String>, content: impl Into<String>) -> Self {
        Self::with(MetaAttribute::Name, name.into(), content.into())
    }

    /// A `<meta property=".." content="..">`, as Open Graph uses.
    pub fn property(name: impl Into<String>, content: impl Into<String>) -> Self {
        Self::with(MetaAttribute::Property, name.into(), content.into())
    }

    /// Apply the tag only to a media query, such as [`Media::Dark`]. Tags with different media
    /// queries are different tags.
    pub fn media(mut self, media: impl Into<Media>) -> Self {
        self.media = Some(media.into());
        self
    }

    /// `property` for Open Graph names, such as `og:type` and `article:author`, and `name` otherwise.
    pub(crate) fn auto(name: impl Into<String>, content: impl Into<String>) -> Self {
        let name = name.into();
        let attribute = if is_open_graph_name(&name) {
            MetaAttribute::Property
        } else {
            MetaAttribute::Name
        };

        Self::with(attribute, name, content.into())
    }

    const fn with(attribute: MetaAttribute, name: String, content: String) -> Self {
        Self {
            attribute,
            name,
            content,
            media: None,
        }
    }

    fn key(&self) -> Key {
        let name = if is_readable(&self.name) && !is_reserved(&self.name) {
            Key(self.name.clone())
        } else {
            Key::hashed("meta", &self.name)
        };

        match &self.media {
            Some(media) => Key::hashed(name.as_str(), &media.query()),
            None => name,
        }
    }

    fn family(&self) -> Family {
        match self.name.as_str() {
            "description" => Family::Description,
            "robots" => Family::Robots,
            name if is_open_graph_name(name) => Family::OpenGraph,
            name if name.starts_with("twitter:") => Family::Twitter,
            _ => Family::Meta,
        }
    }
}

fn is_open_graph_name(name: &str) -> bool {
    [
        "og:", "article:", "book:", "profile:", "music:", "video:", "fb:", "product:",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

/// A `<link>` tag, for links without a method of their own.
///
/// ```
/// use laravel::head::{Head, Link};
///
/// let head = Head::new().link(
///     Link::new("search", "/opensearch.xml").attr("type", "application/opensearchdescription+xml"),
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct Link {
    rel: String,
    href: Href,
    attributes: Vec<(String, Option<String>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Href {
    Url(String),
    /// The current page's URL with the named query parameters, known when the head renders.
    CurrentPage(Vec<String>),
}

impl Link {
    /// A `<link rel=".." href="..">`. A `canonical` link's relative URL, such as `/about`,
    /// resolves against the request's root, as [`url::to`](crate::url::to) does.
    pub fn new(rel: impl Into<String>, href: impl Into<String>) -> Self {
        Self {
            rel: rel.into(),
            href: Href::Url(href.into()),
            attributes: Vec::new(),
        }
    }

    pub(crate) fn current_page(rel: &str, kept: Vec<String>) -> Self {
        Self {
            rel: rel.to_owned(),
            href: Href::CurrentPage(kept),
            attributes: Vec::new(),
        }
    }

    /// Add an attribute, such as `type` or `sizes`.
    ///
    /// # Panics
    ///
    /// Panics when the name can't be an HTML attribute name, such as one with a space, a quote,
    /// `=`, `/` or `>`.
    #[track_caller]
    pub fn attr(mut self, name: &str, value: impl Into<String>) -> Self {
        self.attributes.push((attribute_name(name), Some(value.into())));
        self
    }

    /// Add an attribute without a value, such as `crossorigin`.
    ///
    /// # Panics
    ///
    /// Panics when the name can't be an HTML attribute name, as with [`attr`](Self::attr).
    #[track_caller]
    pub fn flag(mut self, name: &str) -> Self {
        self.attributes.push((attribute_name(name), None));
        self
    }

    fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(attribute, _)| attribute == name)
            .and_then(|(_, value)| value.as_deref())
    }

    fn href_text(&self) -> &str {
        match &self.href {
            Href::Url(href) => href,
            Href::CurrentPage(_) => "",
        }
    }

    fn key(&self) -> Key {
        let rel = self.rel.as_str();

        match (rel, self.attribute("hreflang")) {
            ("canonical" | "manifest" | "prev" | "next", _) => Key(rel.to_owned()),
            ("alternate", Some(locale)) => {
                let locale = locale.to_ascii_lowercase();
                if is_readable(&locale) {
                    Key(format!("alternate:{locale}"))
                } else {
                    Key::hashed("alternate", &locale)
                }
            }
            ("alternate", None) => Key::hashed("feed", self.href_text()),
            _ if is_readable(rel) && !is_reserved(rel) => Key::hashed(rel, self.href_text()),
            _ => Key::hashed("link", &format!("{rel} {}", self.href_text())),
        }
    }

    fn family(&self) -> Family {
        match (self.rel.as_str(), self.attribute("hreflang")) {
            ("canonical", _) => Family::Canonical,
            ("prev" | "next", _) => Family::Pagination,
            ("alternate", Some(_)) => Family::Alternates,
            ("alternate", None) => Family::Feeds,
            ("preload" | "modulepreload" | "prefetch" | "preconnect" | "dns-prefetch", _) => Family::Hints,
            _ => Family::Links,
        }
    }
}

#[track_caller]
fn attribute_name(name: &str) -> String {
    assert!(
        crate::view::attributes::is_valid_name(name),
        "`{name}` can't be an HTML attribute name"
    );

    name.to_owned()
}

/// A media query, for tags such as [`Head::theme_color_for`](super::Head::theme_color_for).
/// String literals, owned strings, and borrowed strings convert into a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Media {
    /// `(prefers-color-scheme: light)`.
    Light,
    /// `(prefers-color-scheme: dark)`.
    Dark,
    /// `(orientation: portrait)`.
    Portrait,
    /// `(orientation: landscape)`.
    Landscape,
    /// Any media query, as written.
    Query(String),
}

impl Media {
    fn query(&self) -> String {
        match self {
            Self::Light => "(prefers-color-scheme: light)".to_owned(),
            Self::Dark => "(prefers-color-scheme: dark)".to_owned(),
            Self::Portrait => "(orientation: portrait)".to_owned(),
            Self::Landscape => "(orientation: landscape)".to_owned(),
            Self::Query(query) => query.clone(),
        }
    }
}

impl From<&str> for Media {
    fn from(query: &str) -> Self {
        Self::Query(query.to_owned())
    }
}

impl From<String> for Media {
    fn from(query: String) -> Self {
        Self::Query(query)
    }
}

impl From<&String> for Media {
    fn from(query: &String) -> Self {
        Self::from(query.as_str())
    }
}

/// An image's MIME type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageType {
    /// `image/avif`.
    Avif,
    /// `image/gif`.
    Gif,
    /// `image/x-icon`.
    Ico,
    /// `image/jpeg`.
    Jpeg,
    /// `image/png`.
    Png,
    /// `image/svg+xml`.
    Svg,
    /// `image/webp`.
    Webp,
}

impl ImageType {
    const fn mime(self) -> &'static str {
        match self {
            Self::Avif => "image/avif",
            Self::Gif => "image/gif",
            Self::Ico => "image/x-icon",
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Svg => "image/svg+xml",
            Self::Webp => "image/webp",
        }
    }
}

/// What a [preload](super::Head::preload) fetches: its `as` attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preload {
    /// `audio`.
    Audio,
    /// `document`.
    Document,
    /// `fetch`.
    Fetch,
    /// `font`, which also adds `crossorigin`, since browsers fetch fonts in CORS mode.
    Font,
    /// `image`.
    Image,
    /// `script`.
    Script,
    /// `style`.
    Style,
    /// `track`.
    Track,
    /// `video`.
    Video,
    /// `worker`.
    Worker,
}

impl Preload {
    pub(crate) fn link(self, href: String) -> Link {
        let destination = match self {
            Self::Audio => "audio",
            Self::Document => "document",
            Self::Fetch => "fetch",
            Self::Font => "font",
            Self::Image => "image",
            Self::Script => "script",
            Self::Style => "style",
            Self::Track => "track",
            Self::Video => "video",
            Self::Worker => "worker",
        };
        let link = Link::new("preload", href).attr("as", destination);

        if self == Self::Font {
            link.flag("crossorigin")
        } else {
            link
        }
    }
}

/// An Open Graph object type: `og:type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OgType {
    /// `website`.
    Website,
    /// `article`.
    Article,
    /// `profile`.
    Profile,
    /// `book`.
    Book,
    /// Any other type, as written, such as `video.movie`.
    Other(String),
}

impl OgType {
    pub(crate) fn into_content(self) -> String {
        match self {
            Self::Website => "website".to_owned(),
            Self::Article => "article".to_owned(),
            Self::Profile => "profile".to_owned(),
            Self::Book => "book".to_owned(),
            Self::Other(kind) => kind,
        }
    }
}

/// A Twitter card type: `twitter:card`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TwitterCard {
    /// `summary`.
    Summary,
    /// `summary_large_image`.
    SummaryLargeImage,
    /// `app`.
    App,
    /// `player`.
    Player,
}

impl TwitterCard {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::SummaryLargeImage => "summary_large_image",
            Self::App => "app",
            Self::Player => "player",
        }
    }
}

/// A robots directive, for [`Head::robots`](super::Head::robots).
///
/// One directive or several read the same way: `robots(Robots::None)` and
/// `robots([Robots::NoIndex, Robots::Follow])`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Robots {
    /// `all`.
    All,
    /// `none`.
    None,
    /// `index`.
    Index,
    /// `noindex`.
    NoIndex,
    /// `follow`.
    Follow,
    /// `nofollow`.
    NoFollow,
    /// `noarchive`.
    NoArchive,
    /// `nosnippet`.
    NoSnippet,
    /// `noimageindex`.
    NoImageIndex,
    /// `notranslate`.
    NoTranslate,
    /// `max-snippet:{n}`, with `-1` for no limit.
    MaxSnippet(i32),
    /// `max-image-preview:{size}`.
    MaxImagePreview(ImagePreview),
    /// `max-video-preview:{seconds}`, with `-1` for no limit.
    MaxVideoPreview(i32),
}

impl Robots {
    pub(crate) fn directive(self) -> String {
        match self {
            Self::All => "all".to_owned(),
            Self::None => "none".to_owned(),
            Self::Index => "index".to_owned(),
            Self::NoIndex => "noindex".to_owned(),
            Self::Follow => "follow".to_owned(),
            Self::NoFollow => "nofollow".to_owned(),
            Self::NoArchive => "noarchive".to_owned(),
            Self::NoSnippet => "nosnippet".to_owned(),
            Self::NoImageIndex => "noimageindex".to_owned(),
            Self::NoTranslate => "notranslate".to_owned(),
            Self::MaxSnippet(length) => format!("max-snippet:{length}"),
            Self::MaxImagePreview(size) => format!("max-image-preview:{}", size.as_str()),
            Self::MaxVideoPreview(seconds) => format!("max-video-preview:{seconds}"),
        }
    }
}

impl IntoIterator for Robots {
    type Item = Self;
    type IntoIter = std::iter::Once<Self>;

    fn into_iter(self) -> Self::IntoIter {
        std::iter::once(self)
    }
}

/// The largest image preview a search engine may show, for [`Robots::MaxImagePreview`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImagePreview {
    /// `none`.
    None,
    /// `standard`.
    Standard,
    /// `large`.
    Large,
}

impl ImagePreview {
    const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Standard => "standard",
            Self::Large => "large",
        }
    }
}

/// An icon, for [`Head::icon`](super::Head::icon) and [`Head::apple_touch_icon`](super::Head::apple_touch_icon).
/// A URL as a string literal, an owned string, or a borrowed string converts into one.
///
/// ```
/// use laravel::head::{Head, Icon, ImageType};
///
/// let head = Head::new()
///     .icon(Icon::new("/favicon.svg").mime(ImageType::Svg))
///     .apple_touch_icon(Icon::new("/apple-touch-icon.png").sizes("180x180"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct Icon {
    href: String,
    mime: Option<ImageType>,
    sizes: Option<String>,
    media: Option<Media>,
}

impl Icon {
    /// The icon at a URL.
    pub fn new(href: impl Into<String>) -> Self {
        Self {
            href: href.into(),
            mime: None,
            sizes: None,
            media: None,
        }
    }

    /// The image's type.
    pub const fn mime(mut self, mime: ImageType) -> Self {
        self.mime = Some(mime);
        self
    }

    /// The image's sizes, such as `32x32` or `any`.
    pub fn sizes(mut self, sizes: impl Into<String>) -> Self {
        self.sizes = Some(sizes.into());
        self
    }

    /// Use the icon only for a media query, such as [`Media::Dark`].
    pub fn media(mut self, media: impl Into<Media>) -> Self {
        self.media = Some(media.into());
        self
    }

    pub(crate) fn link(self, rel: &str) -> Link {
        let mut link = Link::new(rel, self.href);
        if let Some(mime) = self.mime {
            link = link.attr("type", mime.mime());
        }
        if let Some(sizes) = self.sizes {
            link = link.attr("sizes", sizes);
        }
        if let Some(media) = self.media {
            link = link.attr("media", media.query());
        }

        link
    }
}

impl From<&str> for Icon {
    fn from(href: &str) -> Self {
        Self::new(href)
    }
}

impl From<String> for Icon {
    fn from(href: String) -> Self {
        Self::new(href)
    }
}

impl From<&String> for Icon {
    fn from(href: &String) -> Self {
        Self::from(href.as_str())
    }
}

/// An RSS or Atom feed, for [`Head::feed`](super::Head::feed).
///
/// ```
/// use laravel::head::{Feed, Head};
///
/// let head = Head::new().feed(Feed::atom("/feed.atom").title("Laravel Atom"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct Feed {
    href: String,
    mime: &'static str,
    title: Option<String>,
}

impl Feed {
    /// An RSS feed.
    pub fn rss(href: impl Into<String>) -> Self {
        Self {
            href: href.into(),
            mime: "application/rss+xml",
            title: None,
        }
    }

    /// An Atom feed.
    pub fn atom(href: impl Into<String>) -> Self {
        Self {
            href: href.into(),
            mime: "application/atom+xml",
            title: None,
        }
    }

    /// The feed's title.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub(crate) fn link(self) -> Link {
        let link = Link::new("alternate", self.href).attr("type", self.mime);

        match self.title {
            Some(title) => link.attr("title", title),
            None => link,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MediaKind {
    Image,
    Video,
    Audio,
}

impl MediaKind {
    const fn property(self) -> &'static str {
        match self {
            Self::Image => "og:image",
            Self::Video => "og:video",
            Self::Audio => "og:audio",
        }
    }
}

/// An Open Graph image, video or audio file and its structured properties.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OgMedia {
    kind: MediaKind,
    url: String,
    secure_url: Option<String>,
    mime: Option<String>,
    size: Option<(u32, u32)>,
    alt: Option<String>,
}

impl OgMedia {
    const fn new(kind: MediaKind, url: String) -> Self {
        Self {
            kind,
            url,
            secure_url: None,
            mime: None,
            size: None,
            alt: None,
        }
    }

    fn tags(&self, key: &Key, urls: &Urls<'_>, out: &mut Vec<Tag>) {
        let property = self.kind.property();
        out.push(Tag::meta(
            key.clone(),
            "property",
            property,
            &urls.resolve(&self.url),
            None,
        ));

        let mut push = |child: &str, content: &str| {
            let name = format!("{property}:{child}");
            out.push(Tag::meta(key.child(child), "property", &name, content, None));
        };
        if let Some(secure_url) = &self.secure_url {
            push("secure_url", &urls.resolve(secure_url));
        }
        if let Some(mime) = &self.mime {
            push("type", mime);
        }
        if let Some((width, height)) = self.size {
            push("width", &width.to_string());
            push("height", &height.to_string());
        }
        if let Some(alt) = &self.alt {
            push("alt", alt);
        }
    }
}

/// An Open Graph image: `og:image` and its properties.
/// A URL as a string literal, an owned string, or a borrowed string converts into one.
///
/// ```
/// use laravel::head::{Head, ImageType, OgImage};
///
/// let gallery = String::from("https://example.com/gallery.jpg");
///
/// let head = Head::new()
///     .og_image(OgImage::new("https://example.com/hero.jpg").alt("The hero").size(1200, 630).mime(ImageType::Jpeg))
///     .og_image(&gallery);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct OgImage(pub(crate) OgMedia);

impl OgImage {
    /// The image at a URL.
    pub fn new(url: impl Into<String>) -> Self {
        Self(OgMedia::new(MediaKind::Image, url.into()))
    }

    /// The image's `https` URL: `og:image:secure_url`.
    pub fn secure_url(mut self, url: impl Into<String>) -> Self {
        self.0.secure_url = Some(url.into());
        self
    }

    /// The image's type: `og:image:type`.
    pub fn mime(mut self, mime: ImageType) -> Self {
        self.0.mime = Some(mime.mime().to_owned());
        self
    }

    /// The image's width and height in pixels: `og:image:width` and `og:image:height`.
    pub const fn size(mut self, width: u32, height: u32) -> Self {
        self.0.size = Some((width, height));
        self
    }

    /// A description of the image: `og:image:alt`. Twitter's `twitter:image:alt` falls back to it.
    pub fn alt(mut self, alt: impl Into<String>) -> Self {
        self.0.alt = Some(alt.into());
        self
    }
}

impl From<&str> for OgImage {
    fn from(url: &str) -> Self {
        Self::new(url)
    }
}

impl From<String> for OgImage {
    fn from(url: String) -> Self {
        Self::new(url)
    }
}

impl From<&String> for OgImage {
    fn from(url: &String) -> Self {
        Self::from(url.as_str())
    }
}

/// An Open Graph video: `og:video` and its properties.
/// A URL as a string literal, an owned string, or a borrowed string converts into one.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct OgVideo(pub(crate) OgMedia);

impl OgVideo {
    /// The video at a URL.
    pub fn new(url: impl Into<String>) -> Self {
        Self(OgMedia::new(MediaKind::Video, url.into()))
    }

    /// The video's `https` URL: `og:video:secure_url`.
    pub fn secure_url(mut self, url: impl Into<String>) -> Self {
        self.0.secure_url = Some(url.into());
        self
    }

    /// The video's MIME type, such as `video/mp4`: `og:video:type`.
    pub fn mime(mut self, mime: impl Into<String>) -> Self {
        self.0.mime = Some(mime.into());
        self
    }

    /// The video's width and height in pixels: `og:video:width` and `og:video:height`.
    pub const fn size(mut self, width: u32, height: u32) -> Self {
        self.0.size = Some((width, height));
        self
    }
}

impl From<&str> for OgVideo {
    fn from(url: &str) -> Self {
        Self::new(url)
    }
}

impl From<String> for OgVideo {
    fn from(url: String) -> Self {
        Self::new(url)
    }
}

impl From<&String> for OgVideo {
    fn from(url: &String) -> Self {
        Self::from(url.as_str())
    }
}

/// An Open Graph audio file: `og:audio` and its properties.
/// A URL as a string literal, an owned string, or a borrowed string converts into one.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct OgAudio(pub(crate) OgMedia);

impl OgAudio {
    /// The audio file at a URL.
    pub fn new(url: impl Into<String>) -> Self {
        Self(OgMedia::new(MediaKind::Audio, url.into()))
    }

    /// The file's `https` URL: `og:audio:secure_url`.
    pub fn secure_url(mut self, url: impl Into<String>) -> Self {
        self.0.secure_url = Some(url.into());
        self
    }

    /// The file's MIME type, such as `audio/mpeg`: `og:audio:type`.
    pub fn mime(mut self, mime: impl Into<String>) -> Self {
        self.0.mime = Some(mime.into());
        self
    }
}

impl From<&str> for OgAudio {
    fn from(url: &str) -> Self {
        Self::new(url)
    }
}

impl From<String> for OgAudio {
    fn from(url: String) -> Self {
        Self::new(url)
    }
}

impl From<&String> for OgAudio {
    fn from(url: &String) -> Self {
        Self::from(url.as_str())
    }
}

/// A Twitter card image: `twitter:image` and `twitter:image:alt`.
/// A URL as a string literal, an owned string, or a borrowed string converts into one.
///
/// Without one, a card uses the first Open Graph image.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct TwitterImage {
    url: String,
    alt: Option<String>,
}

impl TwitterImage {
    /// The image at a URL.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            alt: None,
        }
    }

    /// A description of the image.
    pub fn alt(mut self, alt: impl Into<String>) -> Self {
        self.alt = Some(alt.into());
        self
    }
}

impl From<&str> for TwitterImage {
    fn from(url: &str) -> Self {
        Self::new(url)
    }
}

impl From<String> for TwitterImage {
    fn from(url: String) -> Self {
        Self::new(url)
    }
}

impl From<&String> for TwitterImage {
    fn from(url: &String) -> Self {
        Self::from(url.as_str())
    }
}
