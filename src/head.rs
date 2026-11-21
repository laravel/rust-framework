//! Search engines and link previews read a page's `<head>`, so each page needs its own title,
//! description, and share image, on top of defaults for the whole site.
//!
//! This module provides [`Head`] for the title, description, canonical URL, robots rules, Open
//! Graph and Twitter tags, icons, resource hints, alternates, feeds, custom tags, and JSON-LD,
//! with [`merge`] and [`render`] for the current request. See the
//! [head guide](https://github.com/laravel/rust-framework/blob/1.x/docs/head.md).
//!
//! One type, [`Head`], describes every layer. The application sets defaults and error metadata
//! with [`with_head`](crate::foundation::ApplicationBuilder::with_head), routes add their own with
//! [`with_head`](crate::routing::Route::with_head), and handlers and middleware add the page's
//! with [`merge`]:
//!
//! ```no_run
//! use laravel::head::{self, Head, OgImage, OgType};
//! use laravel::view::{View, view};
//!
//! pub async fn show() -> View {
//!     head::merge(
//!         Head::new()
//!             .title("Hello World")
//!             .description("The first post.")
//!             .og_type(OgType::Article)
//!             .og_image(OgImage::new("https://example.com/hero.jpg").alt("A sunrise").size(1200, 630)),
//!     );
//!
//!     view("posts.show", ())
//! }
//! ```
//!
//! Layouts render the result with `{{ head() }}`. For a single value, such as the title, the
//! highest layer wins. A repeatable value, such as an Open Graph image, is keyed by what
//! identifies it, so adding the same key again replaces the earlier entry in place.
//!
//! Lowest first, the layers are the application's name as the title, the defaults, the route, the
//! handler and middleware, then on an error page the status reason as the title and the error
//! metadata.

#[doc(inline)]
pub use laravel_http::head::{
    AssertableHead, Feed, Head, HeadConfig, Icon, ImagePreview, ImageType, Link, Media, Meta, OgAudio, OgImage, OgType,
    OgVideo, Preload, Robots, TwitterCard, TwitterImage, merge, render, schema,
};
