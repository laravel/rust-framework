//! MCP apps: HTML pages rendered by the client in a sandboxed frame (`io.modelcontextprotocol/ui`).

use serde_json::{Map, Value, json};

use crate::view::Html;

pub(crate) const MIME_TYPE: &str = "text/html;profile=mcp-app";
pub(crate) const EXTENSION: &str = "io.modelcontextprotocol/ui";

const SDK: &str = include_str!("../../resources/mcp-sdk.min.js");
const CLAUDE_DOMAIN_SUFFIX: &str = ".claudemcpcontent.com";

/// A browser permission an app's page asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    Camera,
    Microphone,
    Geolocation,
    ClipboardWrite,
}

impl Permission {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::Geolocation => "geolocation",
            Self::ClipboardWrite => "clipboardWrite",
        }
    }
}

/// A front-end library that the `laravel::mcp.app` layout loads from its CDN.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Library {
    Tailwind,
    Alpine,
}

impl Library {
    const fn domain(self) -> &'static str {
        match self {
            Self::Tailwind => "https://cdn.tailwindcss.com",
            Self::Alpine => "https://cdn.jsdelivr.net",
        }
    }

    const fn scripts(self) -> &'static str {
        match self {
            Self::Tailwind => {
                "<script src=\"https://cdn.tailwindcss.com\"></script>\n<script>tailwind.config = { darkMode: ['selector', '[data-theme=\"dark\"]'] }</script>"
            }
            Self::Alpine => {
                "<style>[x-cloak] { display: none !important; }</style>\n<script defer src=\"https://cdn.jsdelivr.net/npm/alpinejs@3/dist/cdn.min.js\"></script>"
            }
        }
    }
}

/// Who may call a tool that renders an app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Model,
    App,
}

impl Visibility {
    pub(crate) const fn as_str(&self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::App => "app",
        }
    }
}

/// Sandbox CSP, permissions, and libraries for an MCP app page.
#[derive(Debug, Clone)]
pub struct AppMeta {
    connect_domains: Vec<String>,
    resource_domains: Vec<String>,
    frame_domains: Vec<String>,
    base_uri_domains: Vec<String>,
    permissions: Vec<Permission>,
    libraries: Vec<Library>,
    prefers_border: bool,
    domain: Domain,
}

#[derive(Debug, Clone)]
enum Domain {
    Derived,
    Given(String),
    None,
}

impl Default for AppMeta {
    fn default() -> Self {
        Self {
            connect_domains: Vec::new(),
            resource_domains: Vec::new(),
            frame_domains: Vec::new(),
            base_uri_domains: Vec::new(),
            permissions: Vec::new(),
            libraries: Vec::new(),
            prefers_border: true,
            domain: Domain::Derived,
        }
    }
}

impl AppMeta {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn connect_domains<S: Into<String>>(mut self, domains: impl IntoIterator<Item = S>) -> Self {
        self.connect_domains = domains.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub fn resource_domains<S: Into<String>>(mut self, domains: impl IntoIterator<Item = S>) -> Self {
        self.resource_domains = domains.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub fn frame_domains<S: Into<String>>(mut self, domains: impl IntoIterator<Item = S>) -> Self {
        self.frame_domains = domains.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub fn base_uri_domains<S: Into<String>>(mut self, domains: impl IntoIterator<Item = S>) -> Self {
        self.base_uri_domains = domains.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub fn permissions(mut self, permissions: impl IntoIterator<Item = Permission>) -> Self {
        self.permissions = permissions.into_iter().collect();
        self
    }

    #[must_use]
    pub fn libraries(mut self, libraries: impl IntoIterator<Item = Library>) -> Self {
        self.libraries = libraries.into_iter().collect();
        self
    }

    #[must_use]
    pub fn prefers_border(mut self, prefers_border: bool) -> Self {
        self.prefers_border = prefers_border;
        self
    }

    #[must_use]
    pub fn domain(mut self, domain: impl Into<String>) -> Self {
        self.domain = Domain::Given(domain.into());
        self
    }

    #[must_use]
    pub fn without_domain(mut self) -> Self {
        self.domain = Domain::None;
        self
    }

    pub(crate) fn to_value(&self) -> Value {
        let mut resource_domains = self.resource_domains.clone();
        for library in &self.libraries {
            let domain = library.domain();
            if !resource_domains.iter().any(|existing| existing == domain) {
                resource_domains.push(domain.to_owned());
            }
        }
        let mut csp = Map::new();
        for (key, domains) in [
            ("connectDomains", &self.connect_domains),
            ("resourceDomains", &resource_domains),
            ("frameDomains", &self.frame_domains),
            ("baseUriDomains", &self.base_uri_domains),
        ] {
            if !domains.is_empty() {
                csp.insert(key.into(), json!(domains));
            }
        }
        let mut ui = json!({ "prefersBorder": self.prefers_border });
        if !csp.is_empty() {
            ui["csp"] = Value::Object(csp);
        }
        if !self.permissions.is_empty() {
            ui["permissions"] = Value::Object(
                self.permissions
                    .iter()
                    .map(|p| (p.as_str().to_owned(), json!({})))
                    .collect(),
            );
        }
        match &self.domain {
            Domain::Given(domain) => ui["domain"] = json!(domain),
            Domain::Derived => {
                if crate::context::Context::current().is_some() {
                    let digest = rmcp::model::sha256_digest(crate::url::to("/").as_bytes());
                    let hash = digest.strip_prefix("sha256:").unwrap_or(&digest);
                    ui["domain"] = json!(format!("{}{CLAUDE_DOMAIN_SUFFIX}", &hash[..32]));
                }
            }
            Domain::None => {}
        }
        ui
    }

    pub(crate) fn head(&self) -> Html {
        let mut head = format!("<script>{SDK}</script>");
        for library in &self.libraries {
            head.push('\n');
            head.push_str(library.scripts());
        }
        Html::raw(head)
    }
}
