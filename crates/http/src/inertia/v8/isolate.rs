//! One V8 isolate with the SSR bundle loaded. It renders one page at a time, on the thread that
//! created it.

use std::ffi::c_void;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};

use super::pool::{Engine, Interrupt};

mod host;

/// The web APIs that the bundle uses and V8 leaves to its host, and the glue that renders a page.
const RUNTIME: &str = include_str!("runtime.js");

/// How far the heap limit rises once a render reaches it, at least, so that the render can stop
/// where V8 would otherwise abort the process. The pool replaces the isolate afterwards.
const HEADROOM: usize = 256 * 1024 * 1024;

pub(super) struct Isolate {
    // The handles go before the isolate, which they need while they're dropped...
    render: v8::Global<v8::Function>,
    run_timer: v8::Global<v8::Function>,
    context: v8::Global<v8::Context>,
    isolate: v8::OwnedIsolate,
    // After the isolate, whose heap limit callback reads them...
    signals: Arc<Signals>,
}

/// Why a render stopped early. Either way, the isolate may be left mid-render, so it doesn't
/// render again.
struct Signals {
    isolate: v8::IsolateHandle,
    exhausted: AtomicBool,
    interrupted: AtomicBool,
}

/// What the isolate's callbacks share: the modules it loaded, and the console lines of the render.
#[derive(Default)]
struct State {
    modules: Vec<(v8::Global<v8::Module>, PathBuf)>,
    builtins: Option<v8::Global<v8::Object>>,
    logs: Vec<Log>,
}

/// A line that the bundle wrote to the console.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Log {
    pub(super) level: Level,
    pub(super) message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Isolate {
    /// Loads the bundle into a new isolate whose heap may hold up to `heap_limit` bytes.
    pub(super) fn load(bundle: &Path, heap_limit: usize) -> Result<Self, String> {
        initialize();

        let source =
            std::fs::read_to_string(bundle).map_err(|error| format!("can't read {}: {error}", bundle.display()))?;
        let bundle = std::path::absolute(bundle).map_err(|error| error.to_string())?;

        let mut isolate = v8::Isolate::new(v8::CreateParams::default().heap_limits(0, heap_limit));
        isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
        isolate.set_host_import_module_dynamically_callback(import_dynamically);
        isolate.set_slot(State::default());
        let signals = Arc::new(Signals {
            isolate: isolate.thread_safe_handle(),
            exhausted: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
        });
        isolate.add_near_heap_limit_callback(near_heap_limit, Arc::as_ptr(&signals).cast_mut().cast());

        let loaded = {
            v8::scope!(let scope, &mut isolate);
            let context = v8::Context::new(scope, v8::ContextOptions::default());
            let scope = &mut v8::ContextScope::new(scope, context);

            start(scope, &bundle, &source)
                .map(|(render, run_timer)| (v8::Global::new(scope, context), render, run_timer))
        };

        match loaded {
            Ok((context, render, run_timer)) => Ok(Self {
                render,
                run_timer,
                context,
                isolate,
                signals,
            }),
            Err(error) => {
                drop(isolate.remove_slot::<State>());
                drop(isolate);
                Err(error)
            }
        }
    }
}

impl Engine for Isolate {
    fn render(&mut self, page: &str) -> Result<String, String> {
        let result = {
            v8::scope_with_context!(let scope, &mut self.isolate, &self.context);
            call(scope, &self.render, &self.run_timer, page)
        };

        if self.signals.exhausted.load(Ordering::SeqCst) {
            return Err("the render reached the heap limit and was stopped".to_owned());
        }

        result
    }

    fn interrupt(&self) -> Interrupt {
        let signals = Arc::clone(&self.signals);

        Arc::new(move || {
            signals.interrupted.store(true, Ordering::SeqCst);
            signals.isolate.terminate_execution();
        })
    }

    fn resume(&mut self) {
        self.isolate.cancel_terminate_execution();
    }

    fn is_usable(&self) -> bool {
        !self.signals.exhausted.load(Ordering::SeqCst) && !self.signals.interrupted.load(Ordering::SeqCst)
    }

    fn logs(&mut self) -> Vec<Log> {
        self.isolate
            .get_slot_mut::<State>()
            .map(|state| std::mem::take(&mut state.logs))
            .unwrap_or_default()
    }
}

impl Drop for Isolate {
    fn drop(&mut self) {
        // The modules are handles too...
        drop(self.isolate.remove_slot::<State>());
    }
}

/// Runs the runtime, then loads the bundle and returns the functions that render a page and run a
/// timer.
fn start(
    scope: &mut v8::PinScope<'_, '_>,
    bundle: &Path,
    source: &str,
) -> Result<(v8::Global<v8::Function>, v8::Global<v8::Function>), String> {
    v8::tc_scope!(let tc, scope);

    let runtime = v8::String::new(tc, RUNTIME).ok_or("the runtime is too large for V8")?;
    let origin = origin(tc, "laravel:inertia-ssr", false);
    let runtime = v8::Script::compile(tc, runtime, Some(&origin))
        .and_then(|script| script.run(tc))
        .and_then(|runtime| v8::Local::<v8::Function>::try_from(runtime).ok())
        .ok_or_else(|| exception(tc))?;

    let host = host::object(tc);
    let undefined = v8::undefined(tc).into();
    let exports = runtime
        .call(tc, undefined, &[host.into()])
        .and_then(|exports| v8::Local::<v8::Object>::try_from(exports).ok())
        .ok_or_else(|| exception(tc))?;
    let builtins = get(tc, exports, "builtins")
        .and_then(|builtins| v8::Local::<v8::Object>::try_from(builtins).ok())
        .ok_or("the runtime has no builtins")?;
    let builtins = v8::Global::new(tc, builtins);
    if let Some(state) = tc.get_slot_mut::<State>() {
        state.builtins = Some(builtins);
    }

    let namespace = compile(tc, source, bundle)
        .and_then(|module| evaluate(tc, module))
        .ok_or_else(|| exception(tc))?;
    let render_page = v8::Local::<v8::Object>::try_from(namespace)
        .ok()
        .and_then(|namespace| get(tc, namespace, "default"))
        .and_then(|render| v8::Local::<v8::Function>::try_from(render).ok())
        .ok_or("the bundle's default export isn't a render function")?;

    let prepare = function(tc, exports, "prepare")?;
    let render = prepare
        .call(tc, undefined, &[render_page.into()])
        .and_then(|render| v8::Local::<v8::Function>::try_from(render).ok())
        .ok_or_else(|| exception(tc))?;
    let run_timer = function(tc, exports, "runTimer")?;

    Ok((v8::Global::new(tc, render), v8::Global::new(tc, run_timer)))
}

fn call(
    scope: &mut v8::PinScope<'_, '_>,
    render: &v8::Global<v8::Function>,
    run_timer: &v8::Global<v8::Function>,
    page: &str,
) -> Result<String, String> {
    v8::tc_scope!(let tc, scope);

    let render = v8::Local::new(tc, render);
    let run_timer = v8::Local::new(tc, run_timer);
    let page = v8::String::new(tc, page).ok_or("the page is too large for V8")?;
    let undefined = v8::undefined(tc).into();

    let promise = render
        .call(tc, undefined, &[page.into()])
        .and_then(|promise| v8::Local::<v8::Promise>::try_from(promise).ok())
        .ok_or_else(|| exception(tc))?;

    loop {
        tc.perform_microtask_checkpoint();
        if tc.has_terminated() || tc.is_execution_terminating() {
            return Err(stopped());
        }

        match promise.state() {
            v8::PromiseState::Fulfilled => return Ok(promise.result(tc).to_rust_string_lossy(tc)),
            v8::PromiseState::Rejected => {
                let reason = promise.result(tc);
                return Err(describe(tc, reason));
            }
            v8::PromiseState::Pending => {}
        }

        let ran = run_timer.call(tc, undefined, &[]).ok_or_else(|| exception(tc))?;
        if !ran.is_true() {
            return Err("the render waits on something that never finishes, such as a request".to_owned());
        }
    }
}

fn origin<'s>(scope: &v8::PinScope<'s, '_>, name: &str, module: bool) -> v8::ScriptOrigin<'s> {
    let name = v8::String::new(scope, name).unwrap_or_else(|| v8::String::empty(scope));

    v8::ScriptOrigin::new(scope, name.into(), 0, 0, false, 0, None, false, false, module, None)
}

/// Compiles the module at `path` and remembers it, so the imports it makes resolve against it.
/// Returns `None` with an exception pending when the module doesn't compile.
fn compile<'s>(scope: &mut v8::PinScope<'s, '_>, source: &str, path: &Path) -> Option<v8::Local<'s, v8::Module>> {
    let Some(source) = v8::String::new(scope, source) else {
        return throw(scope, &format!("{} is too large for V8", path.display()));
    };
    let origin = origin(scope, &path.to_string_lossy(), true);
    let mut source = v8::script_compiler::Source::new(source, Some(&origin));
    let module = v8::script_compiler::compile_module(scope, &mut source)?;

    let global = v8::Global::new(scope, module);
    if let Some(state) = scope.get_slot_mut::<State>() {
        state.modules.push((global, path.to_owned()));
    }

    Some(module)
}

/// Links and runs a module and the modules it imports, and returns its namespace. Returns `None`
/// with an exception pending when a module fails.
fn evaluate<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    module: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Value>> {
    if module.get_status() == v8::ModuleStatus::Uninstantiated {
        module.instantiate_module(scope, resolve)?;
    }
    let evaluated = module.evaluate(scope)?;
    scope.perform_microtask_checkpoint();

    if let Ok(promise) = v8::Local::<v8::Promise>::try_from(evaluated)
        && promise.state() == v8::PromiseState::Rejected
    {
        let reason = promise.result(scope);
        scope.throw_exception(reason);
        return None;
    }
    if module.get_status() == v8::ModuleStatus::Errored {
        let error = module.get_exception();
        scope.throw_exception(error);
        return None;
    }

    Some(module.get_module_namespace())
}

/// Resolves the static imports of a module that V8 links.
fn resolve<'s>(
    context: v8::Local<'s, v8::Context>,
    specifier: v8::Local<'s, v8::String>,
    _attributes: v8::Local<'s, v8::FixedArray>,
    referrer: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Module>> {
    v8::callback_scope!(unsafe scope, context);

    let specifier = specifier.to_rust_string_lossy(scope);
    let referrer = scope.get_slot::<State>().and_then(|state| {
        state
            .modules
            .iter()
            .find(|(module, _)| *module == referrer)
            .map(|(_, path)| path.clone())
    });

    load(scope, &specifier, referrer.as_deref())
}

/// Loads, links and runs a module for an `import()`, such as a page's chunk.
fn import_dynamically<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _options: v8::Local<'s, v8::Data>,
    referrer: v8::Local<'s, v8::Value>,
    specifier: v8::Local<'s, v8::String>,
    _attributes: v8::Local<'s, v8::FixedArray>,
) -> Option<v8::Local<'s, v8::Promise>> {
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope);

    let specifier = specifier.to_rust_string_lossy(scope);
    let referrer = referrer
        .is_string()
        .then(|| PathBuf::from(referrer.to_rust_string_lossy(scope)));

    v8::tc_scope!(let tc, scope);
    match load(tc, &specifier, referrer.as_deref()).and_then(|module| evaluate(tc, module)) {
        Some(namespace) => resolver.resolve(tc, namespace),
        None => {
            let error = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            resolver.reject(tc, error)
        }
    };

    Some(promise)
}

/// Returns the module `specifier` names, from the module at `referrer`: a file of the bundle, or
/// one of the Node modules that the runtime stands in for. Returns `None` with an exception
/// pending when the module can't load.
fn load<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    specifier: &str,
    referrer: Option<&Path>,
) -> Option<v8::Local<'s, v8::Module>> {
    if let Some(name) = builtin_name(specifier) {
        return builtin(scope, specifier, name);
    }

    let relative = specifier.starts_with("./") || specifier.starts_with("../");
    let path = match (specifier.strip_prefix("file://"), referrer.and_then(Path::parent)) {
        (Some(path), _) => PathBuf::from(path),
        (None, Some(directory)) if relative => normalize(&directory.join(specifier)),
        _ if specifier.starts_with('/') => PathBuf::from(specifier),
        _ => {
            return throw(
                scope,
                &format!(
                    "the SSR bundle imports `{specifier}` without including it: bundle every dependency with \
                     `ssr.noExternal` in your Vite config, as the Inertia guide describes"
                ),
            );
        }
    };

    if let Some(module) = loaded(scope, &path) {
        return Some(module);
    }

    match std::fs::read_to_string(&path) {
        Ok(source) => compile(scope, &source, &path),
        Err(error) => throw(scope, &format!("can't read {}: {error}", path.display())),
    }
}

fn loaded<'s>(scope: &mut v8::PinScope<'s, '_>, path: &Path) -> Option<v8::Local<'s, v8::Module>> {
    let state = scope.get_slot::<State>()?;
    let module = state
        .modules
        .iter()
        .find(|(_, loaded)| loaded == path)
        .map(|(module, _)| module.clone())?;

    Some(v8::Local::new(scope, module))
}

/// The Node module `specifier` names, without its `node:` prefix, when the runtime stands in for it.
fn builtin_name(specifier: &str) -> Option<&str> {
    let name = specifier.strip_prefix("node:").unwrap_or(specifier);

    matches!(name, "cluster" | "fs" | "http" | "https" | "os" | "path" | "process").then_some(name)
}

/// A module that exports the runtime's stand-in for a Node module, with each of its properties.
fn builtin<'s>(scope: &mut v8::PinScope<'s, '_>, specifier: &str, name: &str) -> Option<v8::Local<'s, v8::Module>> {
    let path = PathBuf::from(format!("node:{name}"));
    if let Some(module) = loaded(scope, &path) {
        return Some(module);
    }

    let builtins = scope.get_slot::<State>().and_then(|state| state.builtins.clone())?;
    let builtins = v8::Local::new(scope, builtins);
    let Some(exports) = get(scope, builtins, name).and_then(|exports| v8::Local::<v8::Object>::try_from(exports).ok())
    else {
        return throw(scope, &format!("the runtime doesn't stand in for `{specifier}`"));
    };
    let names = exports.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())?;
    let names: Vec<String> = (0..names.length())
        .filter_map(|index| names.get_index(scope, index))
        .map(|name| name.to_rust_string_lossy(scope))
        .collect();

    let key = v8::String::new(scope, "laravel.node")?;
    let key = v8::Symbol::for_key(scope, key);
    let global = scope.get_current_context().global(scope);
    global.set(scope, key.into(), builtins.into())?;

    let source = format!(
        "const module = globalThis[Symbol.for('laravel.node')].{name};\nexport default module;\nexport const {{ {} }} = module;\n",
        names.join(", ")
    );

    compile(scope, &source, &path)
}

/// Lexically resolves the `.` and `..` segments of a path, as a URL does.
fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            component => normalized.push(component),
        }
    }

    normalized
}

fn get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    key: &str,
) -> Option<v8::Local<'s, v8::Value>> {
    let key = v8::String::new(scope, key)?;

    object.get(scope, key.into()).filter(|value| !value.is_undefined())
}

fn function<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    key: &str,
) -> Result<v8::Local<'s, v8::Function>, String> {
    get(scope, object, key)
        .and_then(|function| v8::Local::<v8::Function>::try_from(function).ok())
        .ok_or_else(|| format!("the runtime has no `{key}` function"))
}

/// Throws a `TypeError` with `message`, and returns `None`, as a function that failed does.
fn throw<T>(scope: &mut v8::PinScope<'_, '_>, message: &str) -> Option<T> {
    let message = v8::String::new(scope, message).unwrap_or_else(|| v8::String::empty(scope));
    let error = v8::Exception::type_error(scope, message);
    scope.throw_exception(error);

    None
}

fn exception(tc: &mut v8::PinnedRef<'_, v8::TryCatch<'_, '_, v8::HandleScope<'_>>>) -> String {
    if tc.has_terminated() {
        return stopped();
    }

    match tc.exception() {
        Some(exception) => describe(tc, exception),
        None => "the script failed without an exception".to_owned(),
    }
}

fn stopped() -> String {
    "the render was stopped before it finished".to_owned()
}

/// An error's stack, which starts with its message, or the value as a string.
fn describe<'s>(scope: &mut v8::PinScope<'s, '_>, value: v8::Local<'s, v8::Value>) -> String {
    if let Ok(object) = v8::Local::<v8::Object>::try_from(value)
        && let Some(stack) = get(scope, object, "stack")
        && stack.is_string()
    {
        return stack.to_rust_string_lossy(scope);
    }

    value.to_rust_string_lossy(scope)
}

/// Stops the render near the heap limit and raises the limit so that the render can unwind, where
/// V8 would otherwise abort the process.
unsafe extern "C" fn near_heap_limit(
    data: *mut c_void,
    current_heap_limit: usize,
    _initial_heap_limit: usize,
) -> usize {
    // SAFETY: `data` is the isolate's `Signals`, which outlive the isolate.
    let signals = unsafe { &*data.cast::<Signals>() };

    signals.exhausted.store(true, Ordering::SeqCst);
    signals.isolate.terminate_execution();

    current_heap_limit.saturating_add(current_heap_limit.max(HEADROOM))
}

fn initialize() {
    static INITIALIZE: Once = Once::new();

    INITIALIZE.call_once(|| {
        v8::V8::initialize_platform(v8::new_default_platform(0, false).make_shared());
        v8::V8::initialize();
    });
}
