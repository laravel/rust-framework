//! The native functions behind the runtime's console, `TextEncoder`, `TextDecoder` and `URL`.

#![allow(
    clippy::needless_pass_by_value,
    reason = "V8 passes a native function's arguments by value"
)]

use super::{Level, Log, State, throw};

/// The parts of a `URL`, in the order the runtime reads them.
const URL_PARTS: [&str; 11] = [
    "href", "origin", "protocol", "username", "password", "host", "hostname", "port", "pathname", "search", "hash",
];

/// An object with the native functions, which the runtime receives as `host`.
pub(super) fn object<'s>(scope: &mut v8::PinScope<'s, '_>) -> v8::Local<'s, v8::Object> {
    let host = v8::Object::new(scope);

    install(scope, host, "log", log);
    install(scope, host, "encode", encode);
    install(scope, host, "decode", decode);
    install(scope, host, "parseUrl", parse_url);
    install(scope, host, "setUrl", set_url);
    install(scope, host, "parseQuery", parse_query);
    install(scope, host, "serializeQuery", serialize_query);

    host
}

fn install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host: v8::Local<'s, v8::Object>,
    name: &str,
    callback: impl v8::MapFnTo<v8::FunctionCallback>,
) {
    if let (Some(key), Some(function)) = (v8::String::new(scope, name), v8::Function::new(scope, callback)) {
        host.set(scope, key.into(), function.into());
    }
}

fn log(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, _: v8::ReturnValue<v8::Value>) {
    let level = match args.get(0).to_rust_string_lossy(scope).as_str() {
        "error" => Level::Error,
        "warn" => Level::Warn,
        "info" => Level::Info,
        _ => Level::Debug,
    };
    let message = args.get(1).to_rust_string_lossy(scope);

    if let Some(state) = scope.get_slot_mut::<State>() {
        state.logs.push(Log { level, message });
    }
}

fn encode(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue<v8::Value>) {
    let bytes = args.get(0).to_rust_string_lossy(scope).into_bytes();
    let length = bytes.len();
    let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
    let buffer = v8::ArrayBuffer::with_backing_store(scope, &store);

    if let Some(array) = v8::Uint8Array::new(scope, buffer, 0, length) {
        rv.set(array.into());
    }
}

fn decode(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue<v8::Value>) {
    let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(args.get(0)) else {
        throw::<()>(scope, "TextDecoder can only decode bytes");
        return;
    };
    let mut bytes = vec![0; view.byte_length()];
    view.copy_contents(&mut bytes);

    if let Some(text) = v8::String::new(scope, &String::from_utf8_lossy(&bytes)) {
        rv.set(text.into());
    }
}

fn parse_url(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue<v8::Value>) {
    let input = args.get(0).to_rust_string_lossy(scope);
    let base = args.get(1);
    let parsed = if base.is_undefined() {
        url::Url::parse(&input)
    } else {
        url::Url::parse(&base.to_rust_string_lossy(scope)).and_then(|base| base.join(&input))
    };

    match parsed {
        Ok(url) => rv.set(url_parts(scope, &url).into()),
        Err(_) => drop(throw::<()>(scope, &format!("Invalid URL: {input}"))),
    }
}

fn set_url(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue<v8::Value>) {
    let href = args.get(0).to_rust_string_lossy(scope);
    let part = args.get(1).to_rust_string_lossy(scope);
    let value = args.get(2).to_rust_string_lossy(scope);
    let Ok(mut url) = url::Url::parse(&href) else {
        throw::<()>(scope, &format!("Invalid URL: {href}"));
        return;
    };

    // As in browsers, a part that doesn't fit the URL leaves it as it was, except a whole `href`...
    match part.as_str() {
        "href" => {
            if url::quirks::set_href(&mut url, &value).is_err() {
                throw::<()>(scope, &format!("Invalid URL: {value}"));
                return;
            }
        }
        "protocol" => drop(url::quirks::set_protocol(&mut url, &value)),
        "username" => drop(url::quirks::set_username(&mut url, &value)),
        "password" => drop(url::quirks::set_password(&mut url, &value)),
        "host" => drop(url::quirks::set_host(&mut url, &value)),
        "hostname" => drop(url::quirks::set_hostname(&mut url, &value)),
        "port" => drop(url::quirks::set_port(&mut url, &value)),
        "pathname" => url::quirks::set_pathname(&mut url, &value),
        "search" => url::quirks::set_search(&mut url, &value),
        "hash" => url::quirks::set_hash(&mut url, &value),
        _ => {}
    }

    rv.set(url_parts(scope, &url).into());
}

fn url_parts<'s>(scope: &mut v8::PinScope<'s, '_>, url: &url::Url) -> v8::Local<'s, v8::Array> {
    let parts = URL_PARTS.map(|part| match part {
        "href" => url::quirks::href(url).to_owned(),
        "origin" => url::quirks::origin(url),
        "protocol" => url::quirks::protocol(url).to_owned(),
        "username" => url::quirks::username(url).to_owned(),
        "password" => url::quirks::password(url).to_owned(),
        "host" => url::quirks::host(url).to_owned(),
        "hostname" => url::quirks::hostname(url).to_owned(),
        "port" => url::quirks::port(url).to_owned(),
        "pathname" => url::quirks::pathname(url).to_owned(),
        "search" => url::quirks::search(url).to_owned(),
        _ => url::quirks::hash(url).to_owned(),
    });

    strings(scope, parts.iter().map(String::as_str))
}

fn parse_query(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue<v8::Value>) {
    let query = args.get(0).to_rust_string_lossy(scope);
    let pairs: Vec<String> = url::form_urlencoded::parse(query.as_bytes())
        .flat_map(|(name, value)| [name.into_owned(), value.into_owned()])
        .collect();

    rv.set(strings(scope, pairs.iter().map(String::as_str)).into());
}

fn serialize_query(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue<v8::Value>) {
    let Ok(flat) = v8::Local::<v8::Array>::try_from(args.get(0)) else {
        return;
    };
    let flat: Vec<String> = (0..flat.length())
        .filter_map(|index| flat.get_index(scope, index))
        .map(|value| value.to_rust_string_lossy(scope))
        .collect();

    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for pair in flat.chunks(2) {
        if let [name, value] = pair {
            serializer.append_pair(name, value);
        }
    }

    if let Some(query) = v8::String::new(scope, &serializer.finish()) {
        rv.set(query.into());
    }
}

fn strings<'s, 'a>(
    scope: &mut v8::PinScope<'s, '_>,
    values: impl Iterator<Item = &'a str>,
) -> v8::Local<'s, v8::Array> {
    let values: Vec<v8::Local<v8::Value>> = values
        .map(|value| {
            v8::String::new(scope, value)
                .unwrap_or_else(|| v8::String::empty(scope))
                .into()
        })
        .collect();

    v8::Array::new_with_elements(scope, &values)
}
