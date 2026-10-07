//! The types of each page's props, learned as pages render.
//!
//! Rust can't see which props a handler passes to `inertia.render`, but the
//! page can, as it renders: `props!` remembers the type of each value. In
//! debug mode, each render records its page's types under
//! `storage/framework/wayfinder`, one file per handler and component, and
//! `resources/js/wayfinder/types.ts` is written from every record. Test
//! runs render the same pages, so they learn the types too, in each test
//! binary's own process: the records are how they meet.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use ::inertia::typescript::{PageShape, PropShape};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use specta::datatype::{DataType, Field, Primitive, Struct};
use specta::{Format, Type, Types};
use specta_typescript::{Layout, Typescript, collect_references, define, primitives};
use specta_util::Remapper;

use super::HEADER;
use crate::config::Config;
use crate::routing::RouteTable;

/// Where the types file goes, in the output directory.
pub(crate) const TYPES: &str = "wayfinder/types.ts";

/// The prefix `specta` gives references to named types in namespaces.
/// Removing it leaves the type's module path, such as `app.models.Order`.
const NAMESPACE_ROOT: &str = "$s$.";

/// Records each rendered page's types, for one request.
pub(crate) struct Recorder {
    records: PathBuf,
    output: PathBuf,
    handler: Option<String>,
}

impl Recorder {
    pub(crate) fn new(config: &Config, handler: Option<String>) -> Self {
        Self {
            records: records_dir(config),
            output: config.app.resource_path("js"),
            handler,
        }
    }

    /// Record a page's types, and update the types file if they changed.
    /// A failure is logged: learning types never fails a request.
    pub(crate) fn record(&self, page: &PageShape) {
        if let Err(error) = self.try_record(page) {
            tracing::warn!("The types of page `{}` couldn't be recorded: {error:#}", page.component);
        }
    }

    fn try_record(&self, page: &PageShape) -> anyhow::Result<()> {
        let record = Record::render(page, self.handler.clone())?;
        let contents = serde_json::to_string_pretty(&record)?;
        let path = self.records.join(record.file_name());

        // Most renders repeat one already recorded.
        static RECORDED: Mutex<Option<HashMap<PathBuf, String>>> = Mutex::new(None);
        let unchanged = |recorded: &Option<HashMap<PathBuf, String>>| {
            recorded.as_ref().and_then(|recorded| recorded.get(&path)) == Some(&contents)
        };
        if unchanged(&RECORDED.lock().unwrap_or_else(PoisonError::into_inner)) {
            return Ok(());
        }

        let _lock = lock(&self.records)?;
        if fs::read_to_string(&path).ok().as_ref() != Some(&contents) {
            write_file(&path, &contents)?;
            let types = types_file(&load(&self.records)?);
            write_file(&self.output.join(TYPES), &types)?;
        }
        RECORDED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_default()
            .insert(path, contents);
        Ok(())
    }
}

/// The types file, from every page recorded, forgetting the pages of
/// handlers that are no longer routed. `None` when no page has been.
pub(crate) fn render(config: &Config, routes: &RouteTable) -> io::Result<Option<String>> {
    let dir = records_dir(config);
    if !dir.is_dir() {
        return Ok(None);
    }
    let _lock = lock(&dir)?;
    let handlers: HashSet<&str> = routes.iter().map(|route| route.handler.as_str()).collect();

    let mut records = Vec::new();
    for (path, record) in load_paths(&dir)? {
        match &record.handler {
            Some(handler) if !handlers.contains(handler.as_str()) => fs::remove_file(path)?,
            _ => records.push(record),
        }
    }
    Ok((!records.is_empty()).then(|| types_file(&records)))
}

fn records_dir(config: &Config) -> PathBuf {
    config.app.storage_path("framework/wayfinder")
}

/// Hold the records' lock, so test binaries running at once take turns.
fn lock(dir: &Path) -> io::Result<fs::File> {
    fs::create_dir_all(dir)?;
    let file = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".lock"))?;
    file.lock()?;
    Ok(file)
}

/// Replace a file in one step, so Vite and `tsc` never see it half written.
fn write_file(path: &Path, contents: &str) -> io::Result<()> {
    if fs::read_to_string(path).is_ok_and(|current| current == contents) {
        return Ok(());
    }
    let parent = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    io::Write::write_all(&mut file, contents.as_bytes())?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// Every record, oldest first, so the newest declaration of a type wins.
fn load(dir: &Path) -> io::Result<Vec<Record>> {
    Ok(load_paths(dir)?.into_iter().map(|(_, record)| record).collect())
}

fn load_paths(dir: &Path) -> io::Result<Vec<(PathBuf, Record)>> {
    let mut records = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let modified = fs::metadata(&path)?.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        // A record from another version of Laravel Omega is learned again.
        if let Ok(record) = serde_json::from_str::<Record>(&fs::read_to_string(&path)?) {
            records.push((modified, path, record));
        }
    }
    records.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    Ok(records.into_iter().map(|(_, path, record)| (path, record)).collect())
}

/// A page as one handler rendered it, in TypeScript.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Record {
    component: String,
    handler: Option<String>,
    /// The page's own props, as an object type.
    props: String,
    shared: String,
    /// The declaration of each type the props use, by its Rust path.
    types: BTreeMap<String, String>,
}

impl Record {
    fn render(page: &PageShape, handler: Option<String>) -> anyhow::Result<Self> {
        let mut types = Types::default();
        let props = object(&page.props, &mut types);
        let shared = object(&page.shared, &mut types);

        let remapper = remapper(&mut types, page.preserve_big_integers);
        let types = remapper.remap_types(types);
        let format = specta_serde::PhasesFormat;
        let mut types = format
            .map_types(&types)
            .map_err(anyhow::Error::from_boxed)?
            .into_owned();
        let [props, shared] = [props, shared].map(|object| {
            let object = remapper.remap_dt(object);
            format
                .map_type(&types, &object)
                .map(|object| specta_serde::select_phase_datatype(&object, &types, specta_serde::Phase::Serialize))
                .map_err(anyhow::Error::from_boxed)
        });
        let (props, shared) = (props?, shared?);
        // Props are only serialized, so their types' serialized shapes are the types.
        types.iter_mut(|named| {
            if let Some(name) = named.name.strip_suffix("_Serialize") {
                named.name = name.to_owned().into();
            }
        });

        let typescript = Typescript::default().layout(Layout::Namespaces);
        let mut queue = VecDeque::new();
        let mut inline = |object: &DataType| -> anyhow::Result<String> {
            let (rendered, references) = collect_references(|| primitives::inline(&typescript, &types, object));
            queue.extend(references);
            let rendered = rendered?;
            // `specta`'s empty object type would make every shared prop `never`
            // in the page's `SharedProps & {..}`.
            if rendered == "Record<string, never>" {
                return Ok("{}".to_owned());
            }
            Ok(typescript_text(&rendered))
        };
        let props = inline(&props)?;
        let shared = inline(&shared)?;

        let mut declarations = BTreeMap::new();
        while let Some(reference) = queue.pop_front() {
            let Some(named) = types.get(&reference) else { continue };
            let path = if named.module_path.is_empty() {
                named.name.to_string()
            } else {
                format!("{}::{}", named.module_path, named.name)
            };
            if declarations.contains_key(&path) {
                continue;
            }
            let (declaration, references) =
                collect_references(|| primitives::export(&typescript, &types, std::iter::once(named), ""));
            queue.extend(references);
            declarations.insert(path, typescript_text(declaration?.trim_end()));
        }

        Ok(Self {
            component: page.component.clone(),
            handler,
            props,
            shared,
            types: declarations,
        })
    }

    /// The record's file: readable, and unique to its handler and component.
    fn file_name(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(self.handler.as_deref().unwrap_or_default());
        hash.update([0]);
        hash.update(&self.component);
        let readable: String = self
            .component
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() {
                    character
                } else {
                    '-'
                }
            })
            .collect();
        format!("{readable}.{}.json", &hex::encode(hash.finalize())[..16])
    }
}

/// An object type with a property for each prop, nesting dotted paths.
fn object(props: &[PropShape], types: &mut Types) -> DataType {
    enum Node {
        Prop(DataType, bool),
        Object(IndexMap<String, Node>),
    }

    fn insert(nodes: &mut IndexMap<String, Node>, path: &[String], node: Node) {
        match path {
            [] => {}
            [key] => {
                nodes.insert(key.clone(), node);
            }
            [key, rest @ ..] => {
                let entry = nodes
                    .entry(key.clone())
                    .or_insert_with(|| Node::Object(IndexMap::new()));
                if !matches!(entry, Node::Object(_)) {
                    *entry = Node::Object(IndexMap::new());
                }
                if let Node::Object(children) = entry {
                    insert(children, rest, node);
                }
            }
        }
    }

    /// The node's type, and whether it may be missing.
    fn build(node: Node) -> (DataType, bool) {
        match node {
            Node::Prop(datatype, optional) => (datatype, optional),
            Node::Object(children) => {
                let mut object = Struct::named();
                let mut optional = true;
                for (key, child) in children {
                    let (datatype, child_optional) = build(child);
                    optional &= child_optional;
                    let mut field = Field::new(datatype);
                    field.optional = child_optional;
                    object = object.field(key, field);
                }
                (object.build(), optional)
            }
        }
    }

    let mut nodes = IndexMap::new();
    for prop in props {
        let datatype = match prop.definition {
            Some(definition) => definition(types),
            None => DataType::Reference(define("unknown")),
        };
        insert(&mut nodes, &prop.path, Node::Prop(datatype, prop.optional));
    }
    build(Node::Object(nodes)).0
}

/// How Rust's numbers and JSON values arrive in the browser.
fn remapper(types: &mut Types, preserve_big_integers: bool) -> Remapper {
    let big = if preserve_big_integers {
        "number | bigint"
    } else {
        "number"
    };
    let json = <serde_json::Value as Type>::definition(types);

    let mut remapper = Remapper::new()
        .rule(json, DataType::Reference(define("Inertia.JsonValue")))
        // `NaN` and infinities arrive as `null`, which is rarely worth typing.
        .rule(Primitive::f64.into(), DataType::Reference(define("number")))
        .rule(Primitive::f32.into(), DataType::Reference(define("number")));
    for primitive in [
        Primitive::u64,
        Primitive::i64,
        Primitive::u128,
        Primitive::i128,
        Primitive::usize,
        Primitive::isize,
    ] {
        remapper = remapper.rule(primitive.into(), DataType::Reference(define(big)));
    }
    remapper
}

/// `specta`'s output as the types file writes it: references by module path,
/// indented by four spaces.
fn typescript_text(rendered: &str) -> String {
    rendered
        .replace(NAMESPACE_ROOT, "")
        .lines()
        .map(|line| {
            let tabs = line.len() - line.trim_start_matches('\t').len();
            format!("{}{}", "    ".repeat(tabs), &line[tabs..])
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The types file: every page's props, as `Inertia.Pages`, the shared props
/// for Inertia's `usePage`, and the Rust types they use, by module path.
fn types_file(records: &[Record]) -> String {
    let mut pages: BTreeMap<Vec<String>, BTreeSet<&str>> = BTreeMap::new();
    let mut modules: BTreeMap<&str, BTreeMap<&str, &str>> = BTreeMap::new();
    for record in records {
        pages
            .entry(page_path(&record.component))
            .or_default()
            .insert(&record.props);
        for (path, declaration) in &record.types {
            let (module, name) = path.rsplit_once("::").unwrap_or(("", path));
            modules.entry(module).or_default().insert(name, declaration);
        }
    }
    let shared = records.last().map_or("{}", |record| &record.shared);

    let mut file = format!(
        "{HEADER}\n// The props of each page, learned as pages render in debug mode and in tests.\n\n\
         import '@inertiajs/core';\n\ndeclare global {{\n    namespace Inertia {{\n"
    );
    file.push_str(
        "        export type JsonValue = string | number | boolean | null | JsonValue[] | { [key: string]: JsonValue };\n",
    );
    let _ = writeln!(file, "\n        export type SharedProps = {};", indent(shared, 2));

    let mut namespaces: BTreeMap<&[String], Vec<(&String, &BTreeSet<&str>)>> = BTreeMap::new();
    for (path, variants) in &pages {
        let (name, namespace) = path.split_last().expect("a page path has a name");
        namespaces.entry(namespace).or_default().push((name, variants));
    }
    for (namespace, pages) in namespaces {
        let namespace: Vec<&str> = std::iter::once("Pages")
            .chain(namespace.iter().map(String::as_str))
            .collect();
        let pages = pages.into_iter().map(|(name, variants)| {
            let props = variants
                .iter()
                .map(|props| indent(props, 3))
                .collect::<Vec<_>>()
                .join(" | ");
            let props = if variants.len() > 1 {
                format!("({props})")
            } else {
                props
            };
            format!("            export type {name} = Inertia.SharedProps & {props};")
        });
        let _ = writeln!(
            file,
            "\n        export namespace {} {{\n{}\n        }}",
            namespace.join("."),
            pages.collect::<Vec<_>>().join("\n\n")
        );
    }
    file.push_str("    }\n");

    for (module, declarations) in modules {
        let depth = if module.is_empty() { 1 } else { 2 };
        let declarations = declarations
            .values()
            .map(|declaration| indent_all(declaration, depth))
            .collect::<Vec<_>>()
            .join("\n\n");
        if module.is_empty() {
            let _ = writeln!(file, "\n{declarations}");
        } else {
            let _ = writeln!(
                file,
                "\n    namespace {} {{\n{declarations}\n    }}",
                module.replace("::", ".")
            );
        }
    }
    file.push_str(
        "}\n\ndeclare module '@inertiajs/core' {\n    export interface InertiaConfig {\n        \
         sharedPageProps: Inertia.SharedProps;\n    }\n}\n",
    );
    file
}

/// A page's path in `Inertia.Pages`, as Wayfinder names it: `users/show-all`
/// is `Users.ShowAll`.
fn page_path(component: &str) -> Vec<String> {
    component
        .split('/')
        .map(|segment| {
            let studly: String = segment
                .split(|character: char| !character.is_ascii_alphanumeric())
                .flat_map(|word| {
                    let mut characters = word.chars();
                    characters
                        .next()
                        .map(|first| first.to_ascii_uppercase())
                        .into_iter()
                        .chain(characters)
                })
                .collect();
            match studly.chars().next() {
                Some(first) if !first.is_ascii_digit() => studly,
                _ => format!("_{studly}"),
            }
        })
        .collect()
}

/// Indent every line but the first, for text that continues a line.
fn indent(text: &str, depth: usize) -> String {
    text.replace('\n', &format!("\n{}", "    ".repeat(depth)))
}

/// Indent every line.
fn indent_all(text: &str, depth: usize) -> String {
    let indentation = "    ".repeat(depth);
    text.lines()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("{indentation}{line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
