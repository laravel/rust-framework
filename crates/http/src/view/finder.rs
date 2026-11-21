use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use crate::embed::{Embedded, EmbeddedInternals as _};

/// Finds view files by name, for engines that resolve the templates a template refers to, from
/// [`Template::finder`](super::Template::finder).
///
/// Names use dots for directories, and leave out the extension: `users.index` is
/// `resources/views/users/index.html`, or the file with another registered extension, tried in
/// order. A name may also be a path with its extension, such as `users/index.html`. Views of a
/// namespace, such as a package's, are named like `billing::invoice`. An application overrides
/// them with its own files in `resources/views/vendor/billing`.
pub struct ViewFinder {
    directory: PathBuf,
    namespaces: BTreeMap<String, ViewSource>,
    extensions: Vec<String>,
    debug: bool,
    found: Option<RwLock<HashMap<String, Arc<ViewFile>>>>,
    /// Each name's Markdown template, or `None` for a view without one, outside debug mode.
    markdown: Option<RwLock<HashMap<String, Option<Arc<ViewFile>>>>>,
}

/// Where a namespace's views are: a directory, or files embedded in the binary with
/// [`embed!`](crate::embed!), as a package's are.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum ViewSource {
    /// A directory. A relative directory resolves against the application's base path.
    Directory(PathBuf),
    /// Files embedded in the binary.
    Embedded(Embedded),
}

impl From<Embedded> for ViewSource {
    fn from(files: Embedded) -> Self {
        Self::Embedded(files)
    }
}

impl From<PathBuf> for ViewSource {
    fn from(directory: PathBuf) -> Self {
        Self::Directory(directory)
    }
}

impl<T: AsRef<OsStr> + ?Sized> From<&T> for ViewSource {
    fn from(directory: &T) -> Self {
        Self::Directory(directory.into())
    }
}

impl From<String> for ViewSource {
    fn from(directory: String) -> Self {
        Self::Directory(directory.into())
    }
}

/// A view's file, and the extension that picks its engine.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ViewFile {
    /// The file, or where it was embedded from, for messages.
    pub path: PathBuf,
    /// Its extension, without the dot.
    pub extension: String,
    embedded: Option<&'static [u8]>,
}

impl ViewFile {
    /// The file's contents, from the binary when it's embedded, and otherwise read from its
    /// path.
    ///
    /// # Errors
    ///
    /// Fails when the file can't be read, or isn't UTF-8.
    pub fn contents(&self) -> io::Result<Cow<'static, str>> {
        self.embedded.map_or_else(
            || std::fs::read_to_string(&self.path).map(Cow::Owned),
            |bytes| {
                std::str::from_utf8(bytes)
                    .map(Cow::Borrowed)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
            },
        )
    }

    /// Whether the file is embedded in the binary, rather than read from disk.
    #[must_use]
    pub const fn is_embedded(&self) -> bool {
        self.embedded.is_some()
    }
}

impl fmt::Debug for ViewFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewFile")
            .field("path", &self.path)
            .field("extension", &self.extension)
            .field("embedded", &self.is_embedded())
            .finish()
    }
}

enum Location<'a> {
    Directory(Cow<'a, Path>),
    Embedded(&'a Embedded),
}

/// Why a view's file can't be found.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ViewError {
    /// No file has the name with any of the extensions.
    #[error("the view `{name}` doesn't exist: there's no {}", list(.tried))]
    NotFound {
        /// The view's name.
        name: String,
        /// The files the finder looked for.
        tried: Vec<PathBuf>,
    },
    /// The name is empty, has an empty part, as in `users..index`, or could reach outside its
    /// views directory.
    #[error("`{name}` isn't a view name: names are like `users.index`")]
    InvalidName {
        /// The name.
        name: String,
    },
    /// The name's namespace was never registered.
    #[error("the view `{name}` is in the namespace `{namespace}`, which isn't registered")]
    UnknownNamespace {
        /// The view's name.
        name: String,
        /// Its namespace.
        namespace: String,
    },
    /// No engine is registered, so no view can be rendered.
    #[error(
        "the view `{name}` can't be rendered: no view engine is registered; turn on Laravel's `minijinja` \
         feature, or register an engine with `views.engine(..)`"
    )]
    NoEngines {
        /// The view's name.
        name: String,
    },
}

fn list(paths: &[PathBuf]) -> String {
    let paths: Vec<String> = paths.iter().map(|path| path.display().to_string()).collect();
    match paths.as_slice() {
        [] => "file for it".to_owned(),
        [path] => path.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

impl ViewFinder {
    pub(super) fn new(
        directory: PathBuf,
        namespaces: BTreeMap<String, ViewSource>,
        extensions: Vec<String>,
        debug: bool,
    ) -> Self {
        Self {
            directory,
            namespaces,
            extensions,
            debug,
            found: (!debug).then(RwLock::default),
            markdown: (!debug).then(RwLock::default),
        }
    }

    /// A view's Markdown template, its `.md` file, if it has one. Outside debug mode, the finder
    /// looks each name up once, including names without one, since every HTML response asks.
    pub(super) fn find_markdown(&self, name: &str) -> Option<Arc<ViewFile>> {
        // Always the name's own file, so `sizes.md` is `sizes/md.md` rather than `sizes.md`...
        let search = || {
            let (locations, view) = self.locations(name).ok()?;
            let relative = relative_path(view, '.')?;
            let candidates = [(format!("{relative}.{}", super::MARKDOWN), super::MARKDOWN)];

            self.probe(name, &locations, &candidates).ok().map(Arc::new)
        };
        let Some(cache) = &self.markdown else {
            return search();
        };

        if let Some(found) = cache.read().unwrap_or_else(PoisonError::into_inner).get(name) {
            return found.clone();
        }
        let found = search();
        cache
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), found.clone());
        found
    }

    /// Find a view's file, with any registered extension. Outside debug mode, the finder looks
    /// each name up once and then returns the same file.
    ///
    /// # Errors
    ///
    /// Fails when the name isn't valid, its namespace isn't registered, or no file has it.
    pub fn find(&self, name: &str) -> Result<Arc<ViewFile>, ViewError> {
        if let Some(found) = self.cached(name) {
            return Ok(found);
        }

        let extensions: Vec<&str> = self.extensions.iter().map(String::as_str).collect();
        let found = Arc::new(self.search(name, &extensions)?);

        if let Some(cache) = &self.found {
            cache
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(name.to_owned(), Arc::clone(&found));
        }
        Ok(found)
    }

    /// Find a view's file with one of the given extensions. An engine uses this to find the
    /// templates a template refers to, which must have the engine's own extensions.
    ///
    /// # Errors
    ///
    /// Fails when the name isn't valid, its namespace isn't registered, or no file has it.
    pub fn find_with(&self, name: &str, extensions: &[&str]) -> Result<ViewFile, ViewError> {
        self.search(name, extensions)
    }

    fn cached(&self, name: &str) -> Option<Arc<ViewFile>> {
        self.found
            .as_ref()?
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .cloned()
    }

    fn search(&self, name: &str, extensions: &[&str]) -> Result<ViewFile, ViewError> {
        let invalid = || ViewError::InvalidName { name: name.to_owned() };
        let (locations, view) = self.locations(name)?;

        let explicit = extensions.iter().find_map(|extension| {
            let stem = view.strip_suffix(extension)?.strip_suffix('.')?;
            Some((stem, *extension))
        });

        let candidates: Vec<(String, &str)> = if let Some((stem, extension)) = explicit {
            let relative = relative_path(stem, '/').ok_or_else(invalid)?;
            vec![(format!("{relative}.{extension}"), extension)]
        } else {
            let relative = relative_path(view, '.').ok_or_else(invalid)?;
            extensions
                .iter()
                .map(|extension| (format!("{relative}.{extension}"), *extension))
                .collect()
        };

        self.probe(name, &locations, &candidates)
    }

    /// The first of a view's candidate files, as relative paths with their extensions, that
    /// exists in one of its locations.
    fn probe(
        &self,
        name: &str,
        locations: &[Location<'_>],
        candidates: &[(String, &str)],
    ) -> Result<ViewFile, ViewError> {
        let mut tried = Vec::new();
        for location in locations {
            for (relative, extension) in candidates {
                let (path, embedded) = match location {
                    Location::Directory(directory) => (directory.join(relative), None),
                    Location::Embedded(files) if files.on_disk(self.debug) => (files.path(relative), None),
                    Location::Embedded(files) => {
                        if let Some(contents) = files.get(relative) {
                            (files.path(relative), Some(contents))
                        } else {
                            tried.push(files.path(relative));
                            continue;
                        }
                    }
                };

                if embedded.is_some() || path.is_file() {
                    return Ok(ViewFile {
                        path,
                        extension: (*extension).to_owned(),
                        embedded,
                    });
                }
                tried.push(path);
            }
        }

        Err(ViewError::NotFound {
            name: name.to_owned(),
            tried,
        })
    }

    fn locations<'a>(&'a self, name: &'a str) -> Result<(Vec<Location<'a>>, &'a str), ViewError> {
        let Some((namespace, view)) = name.split_once("::") else {
            return Ok((vec![Location::Directory(Cow::Borrowed(&self.directory))], name));
        };
        let Some(source) = self.namespaces.get(namespace) else {
            return Err(ViewError::UnknownNamespace {
                name: name.to_owned(),
                namespace: namespace.to_owned(),
            });
        };

        let overrides = Location::Directory(Cow::Owned(self.directory.join("vendor").join(namespace)));
        let source = match source {
            ViewSource::Directory(directory) => Location::Directory(Cow::Borrowed(directory)),
            ViewSource::Embedded(files) => Location::Embedded(files),
        };
        Ok((vec![overrides, source], view))
    }
}

/// A name's parts, split on the separator and joined as a relative path.
///
/// Every part must be a plain file or directory name. No part may be empty,
/// start with a dot, or hold another separator. A name therefore can't leave
/// its directory, and each file has exactly one name. Caches keyed by name
/// then can't grow with spellings such as `users..index`.
fn relative_path(name: &str, separator: char) -> Option<String> {
    let parts: Vec<&str> = name.split(separator).collect();
    let valid = parts
        .iter()
        .all(|part| !part.is_empty() && !part.starts_with('.') && !part.contains(['/', '\\', ':']));
    valid.then(|| parts.join("/"))
}

impl fmt::Debug for ViewFinder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewFinder")
            .field("directory", &self.directory)
            .field("namespaces", &self.namespaces)
            .field("extensions", &self.extensions)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finder(name: &str, files: &[&str]) -> (ViewFinder, PathBuf) {
        let root = std::env::temp_dir().join(format!("laravel-finder-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for file in files {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }

        let namespaces = BTreeMap::from([("package".to_owned(), ViewSource::Directory(root.join("package")))]);
        let extensions = vec!["html".to_owned(), "txt".to_owned()];
        (ViewFinder::new(root.join("views"), namespaces, extensions, true), root)
    }

    #[test]
    fn dots_are_directories_and_extensions_are_tried_in_order() {
        let (finder, root) = finder(
            "order",
            &["views/users/index.html", "views/users/index.txt", "views/notes.txt"],
        );

        assert_eq!(
            finder.find("users.index").unwrap().path,
            root.join("views/users/index.html")
        );
        assert_eq!(finder.find("notes").unwrap().extension, "txt");
    }

    #[test]
    fn names_may_be_paths_with_their_extension() {
        let (finder, root) = finder("paths", &["views/users/index.txt"]);

        assert_eq!(
            finder.find("users/index.txt").unwrap().path,
            root.join("views/users/index.txt")
        );
    }

    #[test]
    fn namespaces_have_their_own_directories() {
        let (finder, root) = finder("namespaces", &["package/welcome.html"]);

        assert_eq!(
            finder.find("package::welcome").unwrap().path,
            root.join("package/welcome.html")
        );
        assert!(matches!(
            finder.find("other::welcome"),
            Err(ViewError::UnknownNamespace { .. })
        ));
    }

    #[test]
    fn applications_override_a_namespaces_views() {
        let (finder, root) = finder(
            "overrides",
            &["package/welcome.html", "views/vendor/package/welcome.html"],
        );

        assert_eq!(
            finder.find("package::welcome").unwrap().path,
            root.join("views/vendor/package/welcome.html")
        );
    }

    #[test]
    fn missing_views_list_the_files_looked_for() {
        let (finder, root) = finder("missing", &[]);

        let error = finder.find("users.show").unwrap_err();

        assert_eq!(
            error.to_string(),
            format!(
                "the view `users.show` doesn't exist: there's no {} or {}",
                root.join("views/users/show.html").display(),
                root.join("views/users/show.txt").display()
            )
        );
    }

    #[test]
    fn names_cant_leave_their_directory_or_be_spelled_two_ways() {
        let (finder, _) = finder("invalid", &["views/pages/about.html"]);

        for name in [
            "../secret.html",
            "/etc/passwd.html",
            "",
            "package::../x.html",
            "pages..about",
            ".pages.about",
            "pages.about.",
            "pages//about.html",
            "pages/./about.html",
            "pages\\about.html",
        ] {
            assert!(
                matches!(finder.find(name), Err(ViewError::InvalidName { .. })),
                "{name}"
            );
        }
        assert!(finder.find("pages.about").is_ok());
    }

    static EMBEDDED: &[(&str, &[u8])] = &[("welcome.html", b"embedded")];

    fn embedded_finder(name: &str, files: &[&str], debug: bool) -> (ViewFinder, PathBuf) {
        let (_, root) = finder(name, files);
        let directory: &'static str = Box::leak(root.join("package").to_str().unwrap().to_owned().into_boxed_str());
        let source = ViewSource::Embedded(Embedded::__new(directory, EMBEDDED));
        let namespaces = BTreeMap::from([("package".to_owned(), source)]);
        let extensions = vec!["html".to_owned()];
        (ViewFinder::new(root.join("views"), namespaces, extensions, debug), root)
    }

    #[test]
    fn embedded_views_are_read_from_the_binary() {
        let (finder, root) = embedded_finder("embedded", &[], false);

        let file = finder.find("package::welcome").unwrap();
        assert!(file.is_embedded());
        assert_eq!(file.path, root.join("package/welcome.html"));
        assert_eq!(file.contents().unwrap(), "embedded");
    }

    #[test]
    fn embedded_views_are_read_from_their_directory_in_debug_mode() {
        let (finder, _) = embedded_finder("embedded-debug", &["package/welcome.html"], true);

        let file = finder.find("package::welcome").unwrap();
        assert!(!file.is_embedded());
        assert_eq!(file.contents().unwrap(), "");
    }

    #[test]
    fn applications_override_embedded_views() {
        let (finder, root) = embedded_finder("embedded-overrides", &["views/vendor/package/welcome.html"], false);

        assert_eq!(
            finder.find("package::welcome").unwrap().path,
            root.join("views/vendor/package/welcome.html")
        );
    }
}
