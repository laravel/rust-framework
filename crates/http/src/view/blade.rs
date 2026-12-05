use std::borrow::Cow;
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock, Weak};

use pakem_blade::cache::{CacheMode, TemplateCache};
use pakem_blade::renderer::{RenderOptions, TemplateResolver, render_cached_with_options};
use pakem_blade::{BladeContext, BladeEngine};
use serde_json::Value;

use super::{Engine, Html, Template, TemplateError, ViewFinder};
use crate::context::Internals as _;
use crate::error::Result;

/// Renders views in Laravel Blade syntax using `pakem-blade`, for `.blade.html` and `.blade.txt`
/// files.
///
/// Enable the `blade` feature to register this engine automatically for `.blade.html` and
/// `.blade.txt` views.
pub struct Blade {
    caches: RwLock<Vec<(Weak<ViewFinder>, Arc<TemplateCache>)>>,
}

impl Blade {
    /// Creates a Blade view engine with per-application template caching.
    #[must_use]
    pub fn new() -> Self {
        Self {
            caches: RwLock::default(),
        }
    }

    fn cache_for(&self, template: &Template<'_>) -> Arc<TemplateCache> {
        let mode = if template.debug() {
            CacheMode::Development
        } else {
            CacheMode::Production
        };

        let finder = template.finder();
        {
            let caches = self.caches.read().unwrap_or_else(PoisonError::into_inner);
            if let Some((_, cache)) = caches
                .iter()
                .find(|(app, _)| std::ptr::eq(app.as_ptr(), Arc::as_ptr(finder)))
            {
                return Arc::clone(cache);
            }
        }

        let cache = Arc::new(TemplateCache::new(mode));
        let mut caches = self.caches.write().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, existing)) = caches
            .iter()
            .find(|(app, _)| std::ptr::eq(app.as_ptr(), Arc::as_ptr(finder)))
        {
            return Arc::clone(existing);
        }
        caches.retain(|(app, _)| app.strong_count() > 0);
        caches.push((Arc::downgrade(finder), Arc::clone(&cache)));
        cache
    }
}

impl Default for Blade {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Blade {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Blade").finish_non_exhaustive()
    }
}

struct FinderResolver<'a> {
    finder: &'a ViewFinder,
    extension: &'a str,
}

impl TemplateResolver for FinderResolver<'_> {
    fn resolve(&self, name: &str) -> Option<Cow<'_, str>> {
        let normalized = normalize_blade_name(name);
        let exts = [self.extension, "blade.html", "blade.txt", "html"];
        let content = match self.finder.find_with(&normalized, &exts) {
            Ok(file) => file.contents().ok()?,
            Err(_) => self.finder.find(&normalized).ok()?.contents().ok()?,
        };
        Some(Cow::Owned(content.into_owned()))
    }
}

fn normalize_blade_name(name: &str) -> String {
    let trimmed = name
        .trim()
        .strip_suffix(".blade.rs")
        .or_else(|| name.trim().strip_suffix(".blade.html"))
        .or_else(|| name.trim().strip_suffix(".blade.txt"))
        .or_else(|| name.trim().strip_suffix(".html"))
        .unwrap_or_else(|| name.trim());
    trimmed.replace(['/', '\\'], ".")
}

fn build_context(template: &Template<'_>) -> BladeContext {
    let mut ctx = BladeContext::new();
    let layers = template.data_layers();

    ctx.insert("app_name", &template.config().app.name);
    ctx.insert("app_url", &template.config().app.url);

    for layer in [layers.shared, layers.request, layers.view] {
        for (key, value) in layer {
            ctx.insert_val(key, value.clone());
        }
    }
    for (name, markup) in layers.markup {
        ctx.insert(name, markup.as_str());
    }

    if let Some(session) = template.session() {
        ctx.insert("csrf_token", session.token());
    }
    if let Some(old_input) = template.old_input() {
        ctx.insert_val("old", Value::Object(old_input.clone()));
    }

    ctx
}

fn build_engine(template: &Template<'_>) -> BladeEngine {
    let mut engine = BladeEngine::empty();

    engine.register_function("url", |args| {
        let path = args.first().and_then(Value::as_str).unwrap_or("");
        Ok(crate::url::to(path))
    });

    engine.register_function("vendor_asset", |args| {
        let ns = args.first().and_then(Value::as_str).unwrap_or("");
        let path = args.get(1).and_then(Value::as_str).unwrap_or("");
        Ok(crate::url::vendor_asset(ns, path))
    });

    engine.register_function("vite", |args| {
        let entries: Vec<String> = args
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        Ok(super::vite(entries).into_string())
    });

    engine.register_function("vite_react_refresh", |_| {
        Ok(super::vite_react_refresh().into_string())
    });

    engine.register_function("csp_nonce", |_| {
        Ok(super::csp_nonce().unwrap_or_default())
    });

    engine.register_function("head", |_| {
        crate::head::render()
            .map(Html::into_string)
            .map_err(|e| e.to_string())
    });

    engine.register_function("js", |args| {
        let val = args.first().cloned().unwrap_or(Value::Null);
        super::js(&val)
            .map(Html::into_string)
            .map_err(|e| e.to_string())
    });

    if let Some(session) = template.session() {
        let token = session.token();
        let token_clone = token.clone();
        engine.register_function("csrf_token", move |_| Ok(token_clone.clone()));
        engine.register_function("csrf_field", move |_| {
            Ok(crate::session::token_field(&token).into_string())
        });
    }

    engine.register_function("route", |args| {
        let name = args.first().and_then(Value::as_str).unwrap_or("");
        let context = crate::context::Context::expect("route()");
        let params = crate::routing::url::Params::default();
        let destination = context
            .part::<crate::routing::RouteTable>()
            .destination_named(name, params, context.origin())
            .map_err(|e| e.to_string())?;
        Ok(destination.url())
    });

    engine
}

impl Engine for Blade {
    fn render(&self, template: &Template<'_>) -> Result<Html> {
        let cache = self.cache_for(template);
        let ctx = build_context(template);
        let engine = build_engine(template);
        let resolver = FinderResolver {
            finder: template.finder(),
            extension: template.extension(),
        };
        let options = RenderOptions {
            escape_html: !template.is_plain_text() && template.extension() != "blade.txt",
            fragment: template.block(),
        };

        let html = render_cached_with_options(
            &engine,
            template.name(),
            &cache,
            &ctx,
            &resolver,
            options,
        )
        .map_err(|err| {
            let mut located = TemplateError::new(err.message.clone(), template.path());
            if let Some(span) = err.span {
                located = located.line(span.line as usize);
            }
            if let Ok(src) = template.source() {
                located = located.contents(src);
            }
            located
        })?;

        Ok(Html::raw(html))
    }
}
