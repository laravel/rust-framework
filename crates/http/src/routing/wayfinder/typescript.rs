use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use super::{File, HEADER};
use crate::wayfinder::{Type, Types};

#[derive(Default)]
pub(super) struct Module {
    pub imports: Imports,
    pub body: String,
    pub exports: Vec<String>,
}

impl Module {
    pub fn into_file(mut self, path: &str) -> File {
        let mut contents = HEADER.to_owned();
        if !self.exports.is_empty() {
            let _ = writeln!(contents, "import * as __wayfinder from \"{}index\";", relative(path));
            let _ = writeln!(self.body, "export default {{ {} }};", self.exports.join(", "));
        }
        contents.push_str(&self.imports.render(path));
        contents.push('\n');
        contents.push_str(&self.body);
        File {
            path: format!("{path}.ts"),
            contents,
        }
    }
}

pub(super) struct TypeScript<'a> {
    pub types: &'a Types,
    pub handlers: BTreeSet<&'a str>,
}

impl TypeScript<'_> {
    fn file(&self, path: &str) -> String {
        match path.rsplit_once("::") {
            Some((module, _)) if self.handlers.contains(module) => super::file_of(module),
            _ => module_of(path),
        }
    }

    pub fn modules(&self) -> Result<BTreeMap<String, Module>, String> {
        let mut named = BTreeMap::new();
        for declaration in self.types.declarations() {
            let file = self.file(declaration.path);
            let name = name_of(declaration.path);
            if let Some(other) = named.insert((file.clone(), name), declaration) {
                let mut paths = [other.path, declaration.path];
                paths.sort_unstable();
                return Err(format!(
                    "`{}` and `{}` would both be `{name}` in `{file}.ts`: give one of them another name with `#[wayfinder(rename = \"..\")]`",
                    paths[0], paths[1]
                ));
            }
        }
        let mut modules = BTreeMap::<_, Module>::new();
        for ((path, name), declaration) in named {
            let module = modules.entry(path.clone()).or_default();
            if !module.body.is_empty() {
                module.body.push('\n');
            }
            comment(&mut module.body, declaration.docs, "");
            if let Type::Enum(variants) = &declaration.body {
                let _ = writeln!(module.body, "export const {name} = {{");
                for (variant, value) in variants {
                    let _ = writeln!(module.body, "    {}: {},", key(variant), literal(value));
                }
                let _ = writeln!(
                    module.body,
                    "}} as const;\n\nexport type {name} = (typeof {name})[keyof typeof {name}];"
                );
            } else {
                let body = self.render(&declaration.body, &path, &mut module.imports);
                let _ = writeln!(module.body, "export type {name} = {body};");
            }
        }
        Ok(modules)
    }

    pub fn echo(&self, events: &BTreeMap<String, Type>) -> File {
        let mut imports = Imports::default();
        let mut entries = String::new();
        for (name, reference) in events {
            let payload = self.render(reference, "echo", &mut imports);
            let _ = writeln!(entries, "        {}: {payload};", key(name));
        }
        File {
            path: "echo.d.ts".to_owned(),
            contents: format!(
                "{HEADER}{}\ndeclare global {{\n    interface Events {{\n{entries}    }}\n}}\n",
                imports.render("echo"),
            ),
        }
    }

    pub fn inertia(&self, shared: &Type) -> File {
        let mut imports = Imports::default();
        let props = self.render(shared, "inertia", &mut imports);
        File {
            path: "inertia.d.ts".to_owned(),
            contents: format!(
                "{HEADER}{}\ndeclare module \"@inertiajs/core\" {{\n    export interface InertiaConfig {{\n        \
                 sharedPageProps: {props};\n    }}\n}}\n",
                imports.render("inertia"),
            ),
        }
    }

    pub fn render(&self, ty: &Type, from: &str, imports: &mut Imports) -> String {
        let mut render = |ty: &Type| self.render(ty, from, imports);
        match ty {
            Type::Boolean => "boolean".into(),
            Type::Integer | Type::Number => "number".into(),
            Type::String => "string".into(),
            Type::Literal(value) => literal(value),
            Type::Null => "null".into(),
            Type::Unknown => "unknown".into(),
            Type::Nullable(inner) => format!("{} | null", render(inner)),
            Type::Array(inner) => {
                let item = render(inner);
                match inner.as_ref() {
                    Type::Nullable(_) | Type::Union(_) | Type::Intersection(_) | Type::Enum(_) => format!("({item})[]"),
                    _ => format!("{item}[]"),
                }
            }
            Type::Map(inner) => format!("Record<string, {}>", render(inner)),
            Type::Tuple(items) => format!("[{}]", items.iter().map(render).collect::<Vec<_>>().join(", ")),
            Type::Union(items) if items.is_empty() => "never".into(),
            Type::Union(items) => items.iter().map(render).collect::<Vec<_>>().join(" | "),
            Type::Enum(items) => items
                .iter()
                .map(|(_, value)| literal(value))
                .collect::<Vec<_>>()
                .join(" | "),
            Type::Intersection(items) => items
                .iter()
                .map(|item| {
                    let text = render(item);
                    match item {
                        Type::Union(_) | Type::Nullable(_) | Type::Enum(_) => format!("({text})"),
                        _ => text,
                    }
                })
                .collect::<Vec<_>>()
                .join(" & "),
            Type::Object(fields) => {
                let mut body = String::from("{\n");
                for field in fields {
                    comment(&mut body, field.docs, "    ");
                    let optional = if field.optional { "?" } else { "" };
                    let ty = render(&field.ty).replace('\n', "\n    ");
                    let _ = writeln!(body, "    {}{optional}: {ty};", key(field.name));
                }
                body.push('}');
                body
            }
            Type::Reference(id) => {
                let path = self.types.get(*id).expect("registered type").path;
                let name = name_of(path);
                let file = self.file(path);
                if file != from {
                    imports.0.entry(file).or_default().insert(name.to_owned());
                }
                name.to_owned()
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Imports(BTreeMap<String, BTreeSet<String>>);

impl Imports {
    /// The `import type` lines of the file at `from`, such as `http/handlers/posts`.
    fn render(&self, from: &str) -> String {
        let prefix = relative(from);
        let mut lines = String::new();
        for (module, names) in &self.0 {
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            let _ = writeln!(
                lines,
                "import type {{ {} }} from \"{prefix}{module}\";",
                names.join(", ")
            );
        }
        lines
    }
}

/// The path from the file at `from` to the output directory, such as `../../` for
/// `http/handlers/posts`.
fn relative(from: &str) -> String {
    match from.matches('/').count() {
        0 => "./".to_owned(),
        depth => "../".repeat(depth),
    }
}

fn name_of(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}

/// The file of a type: its crate's top-level module that holds it, or `types` at the crate's root.
fn module_of(path: &str) -> String {
    let mut segments = path.split("::").skip(1);
    match (segments.next(), segments.next()) {
        (Some(module), Some(_)) => module.to_owned(),
        _ => "types".to_owned(),
    }
}

fn comment(output: &mut String, docs: &str, indent: &str) {
    if docs.trim().is_empty() {
        return;
    }
    let _ = writeln!(output, "{indent}/**");
    for line in docs.trim().replace("*/", "*\\/").lines() {
        let line = line.strip_prefix(' ').unwrap_or(line).trim_end();
        let _ = writeln!(output, "{indent} *{}{line}", if line.is_empty() { "" } else { " " });
    }
    let _ = writeln!(output, "{indent} */");
}

/// A TypeScript string literal.
#[must_use]
pub fn literal(text: &str) -> String {
    serde_json::to_string(text).expect("strings serialize")
}

/// An object key, quoted unless it's an identifier.
#[must_use]
pub fn key(name: &str) -> String {
    let mut chars = name.chars();
    let identifier = chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_' || first == '$')
        && chars.all(|next| next.is_ascii_alphanumeric() || next == '_' || next == '$');
    if identifier { name.to_owned() } else { literal(name) }
}
