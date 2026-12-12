use std::fmt::Write as _;

use super::super::pattern::{Segment, encode_text};
use super::super::router::ANY;
use super::super::signature::{Parameter, Signature};
use super::super::{ChannelInfo, RouteInfo};
use super::typescript::{Module, TypeScript, key, literal};
use crate::wayfinder::Type;

pub(super) enum Endpoint<'a> {
    Route(&'a RouteInfo, Signature),
    Channel(&'a ChannelInfo, Vec<Parameter>),
}

impl TypeScript<'_> {
    /// A handler with several endpoints exports a dictionary keyed by URI or channel pattern.
    pub(super) fn write_handler(
        &self,
        file: &mut Module,
        path: &str,
        module: &str,
        function: &str,
        endpoints: &[Endpoint],
    ) {
        let name = safe(function);
        let mut doc = format!("/**\n * @see {module}::{function}\n");
        let mut export = String::new();
        let multiple = endpoints.len() > 1;

        for (index, endpoint) in endpoints.iter().enumerate() {
            let local = if multiple {
                format!("{name}${index}")
            } else {
                name.clone()
            };
            let (key, expression) = match endpoint {
                Endpoint::Route(info, signature) => {
                    let route = Route::new(info, signature);
                    let methods = route.methods.join("|").to_ascii_uppercase();
                    let _ = writeln!(doc, " * @route {methods} {}", route.url);
                    let expression = route.write(file, path, &local, self);
                    (route.key(endpoints), expression)
                }
                Endpoint::Channel(channel, params) => {
                    let kind = if channel.presence { "presence" } else { "private" };
                    let _ = writeln!(doc, " * @channel {kind} {}", channel.pattern);
                    let expression = channel_expression(&channel.pattern, kind, params, |ty| {
                        self.render(ty, path, &mut file.imports)
                    });
                    (channel.pattern.clone(), expression)
                }
            };

            if multiple {
                let _ = writeln!(file.body, "const {local} = {expression};\n");
                let _ = writeln!(export, "    {}: {local},", literal(&key));
            } else {
                export = expression;
            }
        }
        if multiple {
            export = format!("{{\n{export}}}");
        }
        let _ = writeln!(file.body, "{doc} */\nexport const {name} = {export};\n");
        file.exports.push(name);
    }
}

struct Route<'a> {
    info: &'a RouteInfo,
    signature: &'a Signature,
    url: String,
    methods: Vec<String>,
}

impl<'a> Route<'a> {
    fn new(info: &'a RouteInfo, signature: &'a Signature) -> Self {
        let url = match &info.domain {
            Some(domain) => format!("//{domain}{}", info.uri),
            None => info.uri.clone(),
        };
        let methods = if info.methods == ["ANY"] {
            ANY.iter().map(|method| method.as_str().to_ascii_lowercase()).collect()
        } else {
            info.methods.iter().map(|method| method.to_ascii_lowercase()).collect()
        };
        Self {
            info,
            signature,
            url,
            methods,
        }
    }

    fn key(self, endpoints: &[Endpoint]) -> String {
        let same_uri = endpoints.iter().filter(|endpoint| {
            matches!(endpoint, Endpoint::Route(other, _) if self.info.uri == other.uri && self.info.domain == other.domain)
        });
        if same_uri.count() == 1 {
            return self.url;
        }

        // GET also registers HEAD, but callers select this route by GET alone...
        let get = self.methods.iter().any(|method| method == "get");
        let methods: Vec<_> = self
            .methods
            .into_iter()
            .filter(|method| !get || method != "head")
            .collect();
        format!("{} {}", methods.join("|"), self.url)
    }

    fn write(&self, file: &mut Module, from: &str, local: &str, ts: &TypeScript<'_>) -> String {
        let source = &mut file.body;
        let mut render = |ty: &Type| ts.render(ty, from, &mut file.imports);
        let signature = self.signature;
        let query_required = signature
            .query
            .as_ref()
            .and_then(|ty| ts.types.fields(ty))
            .is_some_and(|fields| fields.iter().any(|field| !field.optional));
        let params = &signature.parameters;
        let path = path_expression(self.info);
        let (args, path_call, call) = if params.is_empty() {
            let _ = writeln!(source, "const {local}$path = (): string => {path};\n");
            (String::new(), format!("{local}$path()"), "options")
        } else {
            let (ty, parse) = arguments(params, &mut render);
            let arg = match (params.iter().all(|param| param.optional), query_required) {
                (true, true) => format!("args: {ty} | undefined"),
                (true, false) => format!("args?: {ty}"),
                (false, _) => format!("args: {ty}"),
            };
            let _ = writeln!(
                source,
                "const {local}$path = ({arg}): string => {{\n    {parse}\n\n    return {path};\n}};\n"
            );
            (format!("{arg}, "), format!("{local}$path(args)"), "args, options")
        };
        let query = signature
            .query
            .as_ref()
            .map(&mut render)
            .unwrap_or_else(|| "__wayfinder.QueryParams".to_owned());
        let input = signature
            .input
            .as_ref()
            .map_or_else(String::new, |ty| format!(", {}", render(ty)));
        let optional = if query_required { "" } else { "?" };
        let signature = format!("({args}options{optional}: __wayfinder.RouteQueryOptions<{query}>)");
        let _ = writeln!(
            source,
            "const {local}$url = {signature}: string => {path_call} + __wayfinder.queryParams(options);\n"
        );

        let primary = &self.methods[0];
        let mut verbs = Vec::new();
        let mut forms = Vec::new();
        for method in &self.methods {
            let _ = writeln!(
                source,
                r#"const {local}${method} = {signature}: __wayfinder.RouteDefinition<"{method}"{input}> => ({{
    url: {local}$url({call}),
    method: "{method}",
}});
"#
            );
            verbs.push(format!("    {method}: {local}${method},"));

            // HTML forms send only GET and POST, so other methods go in `_method`...
            let (form_method, override_method) = match method.as_str() {
                "get" | "head" => ("get", String::new()),
                "post" => ("post", String::new()),
                _ => ("post", format!(", \"{method}\"")),
            };
            let _ = writeln!(
                source,
                r#"const {local}$form${method} = {signature}: __wayfinder.RouteFormDefinition<"{form_method}"> => ({{
    action: {path_call} + __wayfinder.queryParams(options{override_method}),
    method: "{form_method}",
}});
"#
            );
            forms.push(format!("{method}: {local}$form${method}"));
        }

        let methods: Vec<String> = self.methods.iter().map(|method| literal(method)).collect();
        format!(
            "Object.assign({local}${primary}, {{
    definition: {{ methods: [{}], url: {} }} as const,
    url: {local}$url,
{}
    form: Object.assign({local}$form${primary}, {{ {} }}),
}})",
            methods.join(", "),
            literal(&self.url),
            verbs.join("\n"),
            forms.join(", ")
        )
    }
}

fn channel_expression(pattern: &str, kind: &str, params: &[Parameter], render: impl FnMut(&Type) -> String) -> String {
    if params.is_empty() {
        return format!("(): {0} => __wayfinder.channelName({0}, \"{kind}-\")", literal(pattern));
    }

    let mut shape = Vec::new();
    let mut name = Vec::new();
    for segment in pattern.split('.') {
        if let Some(param) = segment.strip_prefix('{').and_then(|part| part.strip_suffix('}')) {
            shape.push("${string}");
            name.push(format!(
                "${{__wayfinder.channelSegment(parsed[{0}], {0})}}",
                literal(param)
            ));
        } else {
            shape.push(segment);
            name.push(segment.to_owned());
        }
    }
    let (ty, parse) = arguments(params, render);
    format!(
        "(args: {ty}): `{}` => {{\n    {parse}\n\n    return __wayfinder.channelName(`{}`, \"{kind}-\");\n}}",
        shape.join("."),
        name.join("."),
    )
}

/// Derive the accepted argument shapes and the runtime parser from the same ordered parameters.
fn arguments(params: &[Parameter], mut render: impl FnMut(&Type) -> String) -> (String, String) {
    let mut object = Vec::new();
    let mut tuple = Vec::new();
    let mut names = Vec::new();
    let mut keys = Vec::new();
    let mut scalar = String::new();
    for param in params {
        let name = key(&param.name);
        names.push(literal(&param.name));
        let mut ty = match &param.ty {
            Type::Unknown => "string | number".to_owned(),
            ty => render(ty),
        };
        if let Some(field) = param.model_key {
            ty = format!("{ty} | {{ {}: {ty} }}", key(field));
            keys.push(format!("{name}: {}", literal(field)));
        }
        if params.len() == 1 {
            scalar = format!(" | {ty}");
        }
        if param.optional {
            object.push(format!("{name}?: {ty}"));
            tuple.push(format!("({ty})?"));
        } else {
            object.push(format!("{name}: {ty}"));
            tuple.push(ty);
        }
    }
    let ty = format!("{{ {} }} | [{}]{scalar}", object.join("; "), tuple.join(", "));
    let parse = format!(
        "const parsed = __wayfinder.routeArgs(args, [{}], {{ {} }});",
        names.join(", "),
        keys.join(", ")
    );
    (ty, parse)
}

fn path_expression(route: &RouteInfo) -> String {
    let mut pieces = Vec::new();
    let mut text = String::new();
    let mut code = |text: &mut String, code: String| {
        if !text.is_empty() {
            pieces.push(literal(text));
            text.clear();
        }
        pieces.push(code);
    };
    let fill = |function: &str, name: &str| format!("__wayfinder.{function}(parsed[{0}], {0})", literal(name));

    if let Some(domain) = &route.domain {
        text.push_str("//");
        for (index, label) in domain.split('.').enumerate() {
            if index > 0 {
                text.push('.');
            }
            match label.strip_prefix('{').and_then(|label| label.strip_suffix('}')) {
                Some(name) => code(&mut text, fill("segment", name)),
                None => text.push_str(label),
            }
        }
    }

    let mut optional = Vec::new();
    let mut has_path = false;
    for segment in route.uri.split('/').filter(|segment| !segment.is_empty()) {
        let segment = Segment::parse(segment);
        if let Some(param) = &segment.placeholder
            && param.optional
        {
            optional.push(format!("[{0}, parsed[{0}]]", literal(param.name)));
            continue;
        }
        has_path = true;
        text.push('/');
        text.push_str(&encode_text(&segment.text));
        if let Some(param) = segment.placeholder {
            let function = if param.wildcard { "wildcard" } else { "segment" };
            code(&mut text, fill(function, param.name));
        }
    }
    if !optional.is_empty() {
        let call = format!("__wayfinder.optional([{}])", optional.join(", "));
        let call = if has_path { call } else { format!("({call} || \"/\")") };
        code(&mut text, call);
    } else if !has_path {
        text.push('/');
    }
    if !text.is_empty() {
        pieces.push(literal(&text));
    }

    pieces.join(" + ")
}

fn safe(name: &str) -> String {
    if RESERVED.contains(&name) {
        format!("{name}Method")
    } else {
        name.to_owned()
    }
}

const RESERVED: &[&str] = &[
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
];
