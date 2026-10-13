# Coming From PHP Laravel

- [Introduction](#introduction)
- [The Big Ideas](#the-big-ideas)
    - [The Compiler Is Your First Test](#the-compiler-is-your-first-test)
    - [Errors Are Values](#errors-are-values)
    - [Everything Is Async](#everything-is-async)
    - [Modules and Dependencies Are Explicit](#nothing-is-discovered-everything-is-declared)
    - [Your Application Has No Service Providers](#your-application-has-no-service-providers)
    - [Mistakes Stop the Application From Starting](#mistakes-stop-the-application-from-starting)
- [A Little Rust for PHP Developers](#a-little-rust-for-php-developers)
- [Side by Side](#side-by-side)
    - [A Controller](#a-controller)
    - [A Middleware](#a-middleware)
    - [Your Application's Services](#your-applications-services)
    - [A Test](#a-test)
- [The Translation Table](#the-translation-table)
- [Behavior That Differs](#behavior-that-differs)
- [What Isn't Here Yet](#what-isnt-here-yet)

<a name="introduction"></a>
## Introduction

If you've built applications with PHP Laravel, you already know most of Laravel Omega. Service providers, the service container, middleware, sessions, flash data, `abort(404)`, `once`, HTTP tests that read like sentences: they're all here, under names you'll recognize, in the places you'd look for them.

What's different is the language, and Rust changes a few things about how a framework feels. This page walks you through those differences, translates the PHP Laravel you know into Laravel Omega, and shows a few familiar pieces of code side by side. It isn't a Rust tutorial (for that, [The Rust Programming Language](https://doc.rust-lang.org/book/) is wonderful), but it covers the Rust you'll meet on your first day.

<a name="the-big-ideas"></a>
## The Big Ideas

<a name="the-compiler-is-your-first-test"></a>
### The Compiler Is Your First Test

In PHP, many mistakes wait for the line of code to run: a typo in a config key, a route name that no longer exists, a service you forgot to bind. Rust checks your program before it runs, and Laravel Omega leans into that by replacing strings with types wherever it can:

- **Config values are fields**, not dot-notation strings. `config('app.nmae')` quietly returns `null`; `config.app.nmae` doesn't compile.
- **Routes are identified by their handlers**, not names. `route('users.show', $user)` becomes `laravel::url::route(users::show, user.id)`, and if you rename `users::show`, every link to it fails to compile instead of failing in production. Templates name the handler's path: `{{ route("users::show", user) }}`.
- **Services are found by type.** `Inject<Stripe>` gives you exactly a `Stripe`, never "whatever was bound to that key".
- **Middleware parameters are fields.** `'role:editor'` becomes `EnsureUserHasRole::new(Role::Editor)`, and a typo in the role is a compile error.

You'll spend a little more time getting your code to compile, and a lot less time finding out what's wrong with it later.

<a name="errors-are-values"></a>
### Errors Are Values

PHP throws exceptions; Rust returns errors. A function that can fail returns a `Result`, which is either `Ok(value)` or `Err(error)`, and the `?` operator returns the error to the caller for you, much like letting an exception bubble up:

```php
public function show(int $id)
{
    $user = User::findOrFail($id);   // throws, and Laravel renders a 404

    return view('users.show', ['user' => $user]);
}
```

```rust
pub async fn show(inertia: Inertia, users: Inject<Users>, Params(id): Params<u64>) -> laravel::Result<Response> {
    let user = users.find(id).await?.or_abort(404)?;   // returns early, and Laravel renders a 404

    Ok(inertia.render("Users/Show", props! { "user" => user }))
}
```

The `?` marks places where an error is returned to the caller. You can also handle errors locally with `match` or other `Result` methods. And there's no `null` either. A value that might be missing is an `Option`, either `Some(value)` or `None`, and Rust makes you decide what to do about `None` before you can use the value.

<a name="everything-is-async"></a>
### Everything Is Async

A PHP request runs from top to bottom, blocking while it waits on the database. A Laravel Omega application serves many requests at once on a handful of threads, so anything that waits (a query, an HTTP call, reading a request's body) is `async`, and you `.await` it:

```rust
let user = users.find(id).await?;
```

The good news is that `.await` reads like ordinary sequential code, and it marks exactly where your code might wait. Your handlers are `async fn`s, and that's most of what you need to know to begin.

<a name="nothing-is-discovered-everything-is-declared"></a>
### Modules and Dependencies Are Explicit

PHP Laravel finds things for you: package discovery, reflection-based dependency injection, controllers resolved from strings. Rust has no runtime reflection, so in Laravel Omega things are declared instead:

- Your **modules** are declared, with `mod users;`, much like Composer's autoloader needing to know where a namespace lives.
- Your **packages' service providers** are listed in `src/app.rs`.
- **Dependencies** are asked for explicitly: a handler names the services it needs as its arguments, rather than having them injected into a constructor.

It's a little more typing, and it makes dependencies visible where they are used.

Event listeners are discovered automatically when a compiled function in the `app` crate has `#[listener]`. Package listeners and applications with other library names opt into discovery explicitly. See [Events](events.md#discovering-tagged-listeners).

<a name="your-application-has-no-service-providers"></a>
### Your Application Has No Service Providers

Laravel 11 moved most of an application's setup into `bootstrap/app.php`, but kept `AppServiceProvider` for services. Laravel Omega uses `src/app.rs` for its services too, so a new application needs no providers of its own.

Providers have three hooks: `config`, `register` and `boot`. In `register`, the registrar exposes services and mutable subsystem builders such as `app.routing()` and `app.views()`. Applications use `with_services`, `with_routing`, `with_views` and the other builder callbacks instead. Provider config defaults precede application config overrides; all provider registrations precede application registration callbacks. Application `booted` callbacks run once every provider has booted, just like PHP Laravel's. See [Your Application's Services](#your-applications-services) for both side by side.

Service providers are still how packages plug in. When a part of your application grows large, you may give it a provider of its own, such as a `BillingServiceProvider`, by grouping its setup in `register` and using the registrar's builders. See [Service Providers](providers.md#your-application-doesnt-need-one).

<a name="mistakes-stop-the-application-from-starting"></a>
### Mistakes Stop the Application From Starting

PHP Laravel checks most things lazily, on the request that needs them. Laravel Omega checks as much as it can when the application starts, and refuses to start if something's wrong, listing every problem at once:

- an invalid environment variable, such as `APP_DEBUG=maybe`;
- two routes for the same method and URI;
- a service that depends on a service nobody registered, or on itself;
- an encryption key of the wrong length.

Since your tests create the application too, your test suite catches all of these before your users ever could.

<a name="a-little-rust-for-php-developers"></a>
## A Little Rust for PHP Developers

| PHP | Rust | Notes |
| --- | --- | --- |
| `string` | `String` and `&str` | `String` owns its text; `&str` borrows someone else's. Functions usually take `&str` and return `String`. |
| `?string`, `null` | `Option<String>` | `Some("Taylor")` or `None`, and you must handle both. |
| Exceptions | `Result<T, E>` and `?` | See [Errors Are Values](#errors-are-values). |
| Arrays | `Vec<T>`, `HashMap<K, V>` and structs | A struct with named fields replaces most associative arrays. |
| Interfaces | Traits | Traits can have default methods, like Laravel Omega's `ServiceProvider`. |
| Namespaces | Modules | `use crate::http::handlers::users;` is your `use App\Http\Controllers\UserController;`. |
| Closures, `fn () =>` | Closures, `\|x\| x + 1` | `move \|\|` takes ownership of what the closure uses. |
| `json_encode` / casts | `#[derive(Serialize, Deserialize)]` | [serde](https://serde.rs) turns your types into JSON and back. |
| `dd($value)` | `dbg!(value)` | Prints the value, with its file and line, and keeps going. |
| Composer | Cargo | `composer require` is `cargo add`, and `composer.json` is `Cargo.toml`. |
| `php artisan` | `cargo run --` | Your application's binary is its [console](console.md). |

A word on **ownership**, the concept that's newest to most PHP developers: every value in Rust has one owner, and other code can *borrow* it (`&value`) without taking it. You'll mostly see this as `&` in function arguments, and as the occasional `.clone()` when two places each need their own copy. The compiler will tell you when you need either, and its suggestions are usually right.

<a name="side-by-side"></a>
## Side by Side

<a name="a-controller"></a>
### A Controller

```php
class UserController extends Controller
{
    public function store(Request $request)
    {
        $user = User::create($request->validate([
            'name' => 'required',
            'email' => 'required|email',
        ]));

        return redirect()->route('users.show', $user)->with('status', 'User created!');
    }
}
```

```rust
#[derive(Deserialize)]
struct NewUser {
    name: String,
    email: String,
}

pub async fn store(users: Inject<Users>, request: Request) -> laravel::Result<Redirect> {
    let user = users.create(request.parse::<NewUser>()?).await?;

    Ok(Redirect::route(show, user.id)?.with("status", "User created!"))
}
```

A controller becomes a module of [handlers](handlers.md), functions rather than a class, and each handler asks for what it needs as arguments. Input that doesn't match `NewUser` is rejected with a `422`. This checks the input's shape, not business rules: the Rust example doesn't yet check whether `email` is a valid address. Use [`Valid<T>`](validation.md) to add declared rules and automatic form redirects; declare `#[validate(required, email)]` on the email field.

<a name="a-middleware"></a>
### A Middleware

```php
class EnsureUserIsAdmin
{
    public function handle(Request $request, Closure $next): Response
    {
        abort_unless($request->user()->isAdmin(), 403);

        return $next($request);
    }
}
```

```rust
pub struct EnsureUserIsAdmin;

impl Middleware for EnsureUserIsAdmin {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        laravel::abort_unless(current_user(&request).is_admin(), 403)?;

        Ok(next.run(request).await)
    }
}
```

The same shape, with `next.run(request)` for `$next($request)`. See [Middleware](middleware.md).

<a name="your-applications-services"></a>
### Your Application's Services

```php
class AppServiceProvider extends ServiceProvider
{
    public function register(): void
    {
        $this->app->singleton(Stripe::class, fn ($app) => new Stripe(config('services.stripe.key')));
    }

    public function boot(): void
    {
        Event::listen(PaymentSucceeded::class, SendReceipt::class);
    }
}
```

```rust
// src/app.rs
Application::configure()
    .with_services(|app| {
        app.singleton(|app| async move {
            Ok(Stripe::new(&app.config().section::<Services>().stripe_key))
        });
    })
    .with_events(|events, _| {
        events.listen(send_receipt);
    })
```

Laravel Omega applications have no `AppServiceProvider`: `src/app.rs` registers and boots its services directly, after every package's provider. The phases are enforced by types: `with_services` can't use services, because nothing has been built yet, and `booted` gets shared handles to every service for validation and initialization. Configure services in their factories. Packages, and larger applications that want to group things, still write [service providers](providers.md), with the same two hooks as `register` and `boot`.

<a name="a-test"></a>
### A Test

```php
public function test_users_can_be_created(): void
{
    $this->postJson('/users', ['name' => 'Taylor', 'email' => 'taylor@laravel.com'])
        ->assertRedirect(route('users.show', 1));
}
```

```rust
#[laravel::test]
async fn users_can_be_created(app: laravel::Application) {
    app.post("/users")
        .json(&json!({ "name": "Taylor", "email": "taylor@laravel.com" }))
        .await
        .assert_redirect_to_route(users::show, 1);
}
```

See [HTTP Tests](testing.md).

<a name="the-translation-table"></a>
## The Translation Table

| PHP Laravel | Laravel Omega |
| --- | --- |
| `bootstrap/app.php` | `src/app.rs`, with `Application::configure()` |
| `bootstrap/providers.php` | `with_providers` in `src/app.rs` |
| `AppServiceProvider` | `with_services` and `booted` in `src/app.rs` |
| `config/*.php` | `.env`, and `src/config/*.rs` when you need code: functions returning typed sections |
| `config('app.name')` | `laravel::config().app.name` |
| `env('KEY', $default)` | `env.get("KEY").unwrap_or(default)`, in a config file |
| `Env::getOrFail('KEY')` | `env.require("KEY")`, which stops startup when it's missing |
| `Str::snake($value)`, `Str::slug($value)` | `value.snake()`, `value.slug()`, from the [`Str`](strings.md) trait in the prelude |
| `App\` namespace | the `app` crate |
| `base_path()`, `storage_path(..)` | `config.app.base_path`, `config.app.storage_path(..)` |
| `php artisan serve` | `cargo run`, which stops gracefully on `SIGTERM` |
| `php artisan route:list` | `cargo run -- route:list` |
| `php artisan key:generate` | `cargo run -- key:generate` |
| Command `$signature` | A `clap::Parser` struct with typed arguments and options |
| Command `$description` | A doc comment on the command struct, or `#[command(about = "...")]` |
| `handle(Mailer $mailer)` | An async `handle` method with `Inject<Mailer>`, adapted by `#[laravel::console::command]` |
| `$this->info('Sent.')` | `console.info("Sent.")?` |
| `$this->secret('Password?')` | `console.password("Password?").await?` |
| `$this->anticipate('Language?', [...])` | `console.ask("Language?").autocomplete([...]).await?` |
| `Route::get('/', ...)` | `route.get("/", ...)`, in a route file |
| `->name('users.show')` | Not needed: routes are identified by their handlers |
| `route('users.show', $user)` | `laravel::url::route(users::show, user.id)?`, or `{{ route("users::show", user) }}` in a template |
| `url('/about')` | `laravel::url::to("/about")` |
| `URL::signedRoute(...)` | `laravel::url::signed_route(handler, params)?` |
| `URL::temporarySignedRoute(..., now()->addDay(), ...)` | `laravel::url::temporary_signed_route(handler, 1.day(), params)?` |
| `->middleware('signed')` | `.middleware(ValidateSignature::new())` |
| `$request->hasValidSignature()` | `request.has_valid_signature()` |
| `ValidateSignature::except([...])` | `APP_SIGNED_URL_IGNORE=utm_source,..` |
| `redirect()->route(...)` | `Redirect::route(users::show, user.id)?` |
| `back()` | `Redirect::back()` |
| `->with('status', ...)` | `.with("status", ..)` on a `Redirect` |
| `response()->download($path, $name)` | `File::download(path).name(name)` |
| `response()->file($path)` | `File::new(path)` |
| `response($content, 201)` | `Response::new(content).with_status(201)` |
| `->header('X-Header', 'Value')` | `.with_header("x-header", "Value")`, on any response |
| `->withHeaders([...])` | `.with_headers([..])` |
| `response()->download($path)->deleteFileAfterSend()` | `File::download(path).delete_after_send()` |
| `response()->streamDownload(fn () => ..., 'users.csv')` | `Download::stream("users.csv", chunks)`, or `Download::new(name, bytes)` |
| `response()->stream(...)` | `Streamed::new(chunks)`, or `Streamed::channel(\|sender\| async { .. })` |
| `response()->streamJson([...])` | `JsonStream::new(items).key("users")` |
| `response()->eventStream(...)` | `laravel::http::sse::EventStream` |
| `Cache::get('key')`, `cache('key')` | `cache::get::<T>("key").await?` |
| `Cache::put('key', $value, 300)` | `cache::put("key", &value, 5.minutes()).await?` |
| `Cache::remember('key', 300, fn () => ...)` | `cache::remember("key", ttl, \|\| async { .. }).await?` |
| `Cache::store('redis')` | `cache::store("redis")?` |
| `php artisan cache:clear` | `cargo run -- cache:clear` |
| `->middleware('cache.headers:public;max_age=300;etag')` | `.middleware(CacheHeaders::new().public().max_age(..).etag())` |
| `resources/views/errors/404.blade.php` | `resources/views/errors/404.html`, and `4xx.html`/`5xx.html` |
| Controller classes | Modules of handler functions |
| Constructor injection | `Inject<T>` handler arguments |
| `app(Stripe::class)`, `resolve(Stripe::class)` | `laravel::resolve::<Stripe>()` |
| `app(Stripe::class)` in a test | `app.resolve::<Stripe>().await` |
| `$this->app->singleton(...)` | `app.singleton(\|app\| async { .. })` |
| `$request->input('user.name')` | `request.input("user.name")` |
| `$request->boolean('subscribe')` | `request.boolean("subscribe")` |
| `$request->date('since')`, `enum(..)`, `float(..)` | `request.get::<T>("since")?` |
| `$request->fullUrlWithQuery([...])`, `fullUrlWithoutQuery` | `request.full_url_with_query([..])`, `full_url_without_query` |
| `$request->host()`, `secure()` | `request.host()`, `is_secure()` |
| `$request->prefers([...])`, `accepts(..)` | `request.prefers(&[..])`, `accepts(&[..])` |
| `$request->getContent()` | `request.content()` |
| `$request->json()->all()` | `request.json::<T>()?` |
| `$request->file('avatar')`, `hasFile`, `allFiles` | `request.file("avatar")`, `has_file`, `all_files`, and `files("photos")` for a list |
| `FormRequest` | A `Deserialize` + `Validate` input struct, extracted with `Valid<T>`; authorization stays in handlers or middleware |
| `$request->validate([...])` | `request.validate::<T>().await?` |
| `redirect()->back()->withErrors(..)` | `Redirect::back().with_errors(errors)` |
| `old('name')` | `request.old("name")`, or `old('name', default)` in a template |
| `@error('name')` | `{% if errors.name %}{{ errors.name[0] }}{% endif %}` |
| `$request->merge([...])` | `request.merge(json!({ .. })).await?` |
| `abort(404)` | `laravel::abort!(404)` |
| `abort(429, headers: [...])` | `laravel::abort(429).with_header(..)` |
| An exception's `render()` or status | `exceptions.status::<E>(402)` |
| `ValidationException` | `validation::InvalidInput`, with PHP Laravel's JSON shape |
| `Log::info('...', [...])` | `tracing::info!(field = .., "...")` |
| `Log::withContext([...])` | `laravel::context::add(..)`; the request's ID, method, path and route are on every line already |
| `Context::add('tenant', $tenant)`, `get`, `addHidden` | `laravel::context::add("tenant", tenant)`, `get::<T>(..)`, `add_hidden` |
| `report($e)` | `laravel::report(error)` |
| `LOG_STACK=daily,stderr` | `LOG_CHANNEL=daily,stderr` |
| A Sentry log channel | `with_logging(..)`, adding Sentry's `tracing` layer |
| `$exceptions->report(fn (Throwable $e) => ...)` | `exceptions.report_all(\|error\| ..)` |
| `withRouting(health: '/up')` | `routing.health("/up")` |
| `config/cors.php` | `config.cors`, in a config file |
| `$middleware->trustHosts()` | On by default outside `local` and `testing`; `middleware.trust_hosts([..])` |
| `@method('DELETE')` | A hidden `_method` field, as in PHP Laravel |
| `abort_if(...)` | `laravel::abort_if(..)?` |
| `findOrFail` | `.or_abort(404)?` |
| `->withExceptions(...)` | `.with_exceptions(..)` |
| `$exceptions->render(fn (CardDeclined $e, Request $request) => ...)` | `exceptions.render(\|error: &CardDeclined, request, status\| ..)` |
| `$exceptions->shouldRenderJsonWhen(fn ($request) => $request->is('api/*'))` | Nothing: `api` routes always expect JSON |
| `$request->session()->flash(...)`, `session()->flash(...)` | `request.session()?.flash(..)` |
| `$request->cookie(...)`, `$response->withCookie(...)`, `$response->withoutCookie(...)` | `request.cookie(..)`, `response.with_cookie(..)`, `response.without_cookie(..)` |
| `cookie('remember', '1', 60 * 24 * 30)`, `Cookie::forever(...)` | `Cookie::new("remember", "1").max_age(30.days())`, `.forever()` |
| `Crypt::encryptString(...)` | `laravel::crypt::encrypt_string(..)` |
| `once(fn () => ...)` | `laravel::once(\|\| async { .. }).await` |
| `Inertia::render('Page', [...])` | `inertia.render("Page", props! { .. })` |
| `HandleInertiaRequests::share()` | `inertia::Middleware::share` |
| `view('users.index', [...])` and Blade | `view("users.index", data! { .. })`, with Jinja templates: see [Coming From Blade](templates.md#coming-from-blade) |
| `@vite([...])` | `{{ vite(...) }}`, in a view |
| `@csrf`, `csrf_token()` | `{{ csrf_field() }}` and `{{ csrf_token() }}` in a view; `laravel::session::csrf_token()` in Rust |
| `View::share(...)` | `views.share(..)` in `with_views`, or `laravel::view::share(..)` for one request |
| `$this->mergeConfigFrom(...)` | A package's config section, with its defaults; apps change a setting with `config.section_mut::<T>()` |
| `$this->loadViewsFrom(...)` | `app.views().namespace("courier", laravel::embed!("resources/views"))`, in a provider's `register` |
| `$this->publishes([... => public_path('vendor/courier')])` | `routing.assets("courier", laravel::embed!("public"))`: served from the binary, nothing to publish |
| `$this->get('/')->assertOk()` | `app.get("/").await.assert_ok()` |
| `$this->withServerVariables(['REMOTE_ADDR' => '10.0.0.1'])` | `.with_ip([10, 0, 0, 1])` |
| `now()` | `laravel::now()`, a `laravel::time::Zoned`: see [Dates and Time](time.md) |
| `$this->travel(5)->minutes()`, `travelTo`, `freezeTime`, `travelBack` | `app.travel(5.minutes())`, `travel_to`, `freeze_time`, `travel_back` |
| `$this->withSession([...])`, `assertSessionHas`, `assertSessionMissing` | `.with_session(json!({ .. }))`, `assert_session_has(key, value)`, `assert_session_missing` |
| `$this->followingRedirects()->post(...)` | `app.post(..).follow_redirects().await` |
| `assertCookie`, `assertCookieExpired` | `assert_cookie(name, value)`, `assert_cookie_expired(name)` |
| `dd($value)` | `dbg!(value)` |

<a name="behavior-that-differs"></a>
## Behavior That Differs

Laravel Omega isn't a copy of PHP Laravel: it aims to feel like it, with the same ideas and the behavior you rely on, while making the most of Rust. The differences below help you decide what to adjust when moving an application. Some differences are improvements Rust makes possible, some are Rust's own way of doing things, and some are things that haven't been built yet.

<a name="differs-configuration"></a>
### Configuration and the Environment

| PHP Laravel | Laravel Omega |
| --- | --- |
| The default session driver is `database` | `cookie`; a database session driver is not yet implemented |
| The in-memory session and cache drivers are named `array` | They're named `memory`: `SESSION_DRIVER=memory` and `CACHE_STORE=memory` |
| Database connections use individual `DB_HOST`, `DB_DATABASE` and credential settings, or `DB_URL` | Each named connection has a SQLx URL or SQLx's typed options; `DB_CONNECTION` and `DATABASE_URL`, not `DB_URL`, configure the default |
| Connection lookup and query results are dynamically typed | Driver-neutral lookup and primitive decoding by default; typed SQLx access remains available through `connection_for` or `typed` |
| Logs go to `storage/logs/laravel.log` at `debug` | Logs go to standard error at `info`; `LOG_CHANNEL` lists channels, such as `daily,stderr`, rather than naming a `stack` |
| Daily files are named `laravel-2026-10-05.log` | `laravel.2026-10-05.log` |
| A log file that can't be written fails the request that logs | It stops every command, including `serve`, from starting |
| `yes`, `on`, `no` and `off` are just strings | They're booleans, as are `1` and `0` |
| `.env` replaces only `${NAME}`; a `$` is otherwise kept | `.env` also replaces `$NAME`, in unquoted and double-quoted values: single-quote a value with a `$`, such as a password |
| `APP_NAME=` is an empty string | An empty value is no value, so the default applies |
| `.env.testing` is read when `APP_ENV=testing`, and `--env` picks another | Startup reads `.env` in the working directory; the skeleton's test factory supplies an independent environment |
| A broken setting fails when it's used | A broken setting or route stops the application, and every command, from starting, including `key:generate`; a missing or invalid `APP_KEY` only fails what needs encryption |
| The session cookie is named `Str::slug(APP_NAME)` and `-session`, as `laravel-session` | The app's name as `slug_with("_")`, without letters outside ASCII, and `_session`, as `laravel_session` |
| Cookies are `Secure` when the request is HTTPS, unless `SESSION_SECURE_COOKIE` says | When `APP_URL` is `https://`, unless `SESSION_SECURE_COOKIE` says |
| CORS also covers `sanctum/csrf-cookie`, sends `Max-Age: 0`, and answers preflights with `204` | `api/*` only, no `Max-Age`, and `200` |
| CORS origin patterns match anywhere in the origin, unless they say otherwise | They match the whole origin |
| Inertia's SSR is on by default, with `INERTIA_SSR_ENABLED` | Off by default, with `INERTIA_SSR` |

<a name="differs-database"></a>
### Database Connections

Read/write operation routing, sticky reads, zero-row update behavior and sticky state after rollback follow Laravel Classic. The [database guide](database.md) explains the API. These differences adapt connection ownership to an async, pooled server:

| PHP Laravel | Laravel Omega |
| --- | --- |
| Sticky and forced-write flags live on a mutable connection object | Flags are scoped to one request, command or application scope, keyed by logical connection identity; shared pools never leak them between requests |
| Queries through a connection automatically join its active transaction | Participating queries explicitly borrow `Transaction`; independent pool queries never join it, though reads route to the writer while a transaction is active in their scope |
| `statement` marks modified after PDO preparation/binding, before execution | SQLx combines server preparation and execution; Omega marks after acquisition/value encoding, before that combined operation, so a server preparation failure can conservatively enable sticky reads too |
| Lost-connection handling may replay a query, including a write | Acquisition can fail over; `.retry_on_lost_connection()` explicitly permits one replay of an idempotent non-streaming query outside transactions. Root begin can reconnect once; ambiguous commits never replay |
| `purge` disconnects the cached connection object | Purge gives future lookups a new identity; already held handles and transactions stay usable. Disconnect/reconnect retire pools on the existing identity without canceling checked-out transactions |
| A cached PDO holds one successful read/write host | A writer pool group caches its working host; reader host selection is cached per scope. Capacity and acquisition timeout apply per host pool |
| `name::read` aliases can also send writes and transactions to a replica | Names are literal; use explicit query writer overrides or native pool access. Omega's normal writes and transactions always use the writer |
| Inner commit only decrements logical transaction depth | Inner commit releases the SQLx savepoint; only outer commit makes data durable |
| The transaction helper accepts an ordinary synchronous callback | The async callback returns `Box::pin(async move { ... })`, pinning its future while borrowing the transaction across awaits |
| `DB::transaction($callback, attempts: 3)` retries the synchronous callback | `transaction_with_attempts(3, callback)` creates a new async future per attempt; concurrency errors use driver codes rather than message matching, with retries only at the outermost callback scope |
| After-commit registration targets the manager's last pending transaction | `db::after_commit` targets a task-local, transaction-owned callback frame; concurrent branches never borrow another branch's ownership. Manual transactions use `tx.scope` or direct `tx.after_commit` registration |
| Callback exceptions propagate after commit | Deferred failures return a distinct `AfterCommitError`; data is already committed and the database transaction is never retried |
| PDO connection state follows transaction depth | Omega retains the physical pool lease and uses SQLx's transaction manager; an InnoDB deadlock invalidates all savepoints and discards that lease instead of masking the deadlock with stale savepoint cleanup errors |
| Connector policy applies Laravel session defaults | Native SQLx builders and ordered `initialize` SQL expose session policy on every new physical connection; SQLx defaults remain unless explicitly configured |
| Connections retain query logs and cumulative duration with threshold handlers | Listeners expose individual query metadata/timing; history and aggregation belong to application tooling. Bindings redact values unless explicitly disclosed with `bind_visible` |
| Rollback callbacks run synchronously during rollback | Async `after_rollback` callbacks run on awaited rollback, including failed retry attempts; drop/cancellation/unknown commit outcomes discard them. Callback failures return `AfterRollbackError` |

<a name="differs-cache"></a>
### Cache

The [cache](cache.md) keeps Laravel Classic's named stores, `CACHE_STORE`, `CACHE_PREFIX`, the `DB_CACHE_*` variables and the familiar repository methods. These differences follow from Rust's types and a long-running server:

| PHP Laravel | Laravel Omega |
| --- | --- |
| The default store is `database` | `memory`, which needs no table; the database cache table has no migration yet, so create it from the [schema](cache.md#the-database-cache-table) |
| The `array` driver keeps values in a PHP array for one request, unserialized by default | The `memory` driver keeps them as JSON for as long as the application runs, so it caches across requests within one process |
| Values are PHP-serialized | Values are JSON, with Serde; reading a value as another type is an error rather than a miss |
| `null` means a miss, so `remember` runs again for a `null` result | `None` is cached like any other value |
| TTLs are seconds, a `DateTime` or `null` for forever, and `forever` and `rememberForever` store values without one | Every value has a lifetime, a span like `5.minutes()` or a `Duration`; there's no `forever` or `remember_forever`, so give long-lived values a long lifetime |
| Incrementing a missing key creates it, without an expiry, in some stores, and fails in others | `increment` never creates a key, in any store; `increment_or_add(key, by, lifetime)` creates it with a lifetime |
| Expired database cache rows that are never read again stay in the table; only expired locks are cleaned up, by a lottery | The `database` store prunes expired values and locks in the background, once an hour across all servers; `cache:prune` does it on demand |
| The database store's counters lock the row in a transaction | Counters compare-and-swap without a transaction, so they never hold a row lock |
| `Cache::lock('foo')` with no seconds holds the lock until it's released | A lock's `Duration` is required, and zero is an error |
| `$lock->get()`, and `$lock->get($callback)` | `lock.acquire()`, and `lock.get(callback)`, which returns `None` when the lock is held |
| `$lock->block(5, $callback)` | `lock.block(wait).get(callback)`; await `lock.block(wait)` alone to take the lock |
| An uncaught `LockTimeoutException` is a reported `500` | An uncaught `LockTimeout` is an unreported `423 Locked`, with a message for the user |
| The database store lets a lock's owner acquire it again | No store does: a held lock is extended with `refresh` |
| `Cache::flexible` defers its refresh until after the response | It runs on a background task right away, without delaying the response; outside the application it runs before returning |
| `Cache::many(['a', 'b'])` returns values keyed by key | `cache::many(["a", "b"])` returns them in the keys' order |
| Events come in pairs, `RetrievingKey` before `CacheHit` and `WritingKey` before `KeyWritten`, with `KeyWriteFailed` and `KeyForgetFailed` for failures | `CacheHit`, `CacheMissed`, `KeyWritten`, `KeyForgotten` and `CacheFlushed` carry the operation's `duration` instead; a failed operation returns its error |
| `Cache::extend('mongo', fn ($app, $config) => ...)` with an array of settings | `app.cache().extend("mongo", \|app, definition\| async { .. })`, registered like session drivers; a store's own settings are the driver's type, read with `definition.settings::<T>()`; factories run at boot |
| `Cache::memo()` forgets a value written through the memoized repository, but not one written through `Cache::put` | Any write to the store forgets the memoized value, so a request always reads its own writes |
| A `failover` store whose stores aren't defined fails on first use | Unknown stores, and failover stores that lead back to themselves, stop the application from starting |
| Tags, `funnel`, `withoutOverlapping`, and file, Redis, Memcached and DynamoDB stores | Not yet implemented |

<a name="differs-routing"></a>
### Routing and URLs

| PHP Laravel | Laravel Omega |
| --- | --- |
| The fallback route answers `GET` requests only | It answers every method |
| Routes match in registration order, so an earlier `/users/{user}` hides `/users/create` | The most specific route matches, whatever the order: static segments beat parameters, and domain routes beat routes on any host |
| `where` constraints restrict route matching | Not yet; a parameter that does not parse into its `Params` type is a `404` |
| `route()` can be relative | URLs from `route()` are always absolute |
| Positional parameters without a placeholder are added to the query string | They're an error, since the link would be wrong; query parameters are passed by name |
| Query strings encode spaces as `%20`; parameters keep `/` and `@` | Spaces are `+`; `/` and `@` in a parameter are encoded |
| Signed URLs can be relative, and their parameters are sorted | They're absolute, in the order given; links PHP Laravel signs absolutely validate here, and the other way around |
| Optional route parameters can have defaults on handler arguments | Trailing whole segments are optional; handlers use `Option` fields or `Params<Option<T>>` and choose defaults in Rust |
| Domain placeholders can appear within a host label | Domain parameters capture whole labels; the host pattern has no scheme or port |
| URL parameter defaults can be set for the request | Domain parameters must be supplied explicitly when generating a URL |
| Every signature failure says "Invalid signature." | An expired link says "This link has expired." |

<a name="differs-requests"></a>
### Requests and Input

| PHP Laravel | Laravel Omega |
| --- | --- |
| `$file->store('avatars')` saves an upload to a disk | Not yet: copy the file from its `path` |
| Invalid input in a form redirects back with its errors and old input | [`Valid<T>`](validation.md) and `request.validate()` do too; `request.parse()` only decodes, so its errors are a `422` page. JSON requests get the same `422` JSON as PHP Laravel's |
| A body that isn't valid JSON is ignored | It's a `400`; `application/json` and `+json` media types are parsed as JSON |
| A JSON body that's a list or a single value is input, keyed `0`, `1`, … | It isn't input: read it with `request.json::<T>()?` |
| `items[0][name]` is an array | It's an object keyed `"0"` |
| `filled([])` is true, and `only`/`except` take dot paths | `filled([])` is false, and `only`/`except` take top-level names |

<a name="differs-responses"></a>
### Responses and Errors

| PHP Laravel | Laravel Omega |
| --- | --- |
| A returned string is `text/html` | It's `text/plain`; return `Html` for markup |
| Time and body size are limited by `php.ini`, as `post_max_size` and `upload_max_filesize` | Every route has a 30 second timeout (`503`), and a `413` for a body over its `LimitBody`, 2 MB, or a multipart form over its `LimitUploads`, 16 MB, each configurable per route |
| HTTP exceptions are never reported, even `abort(500)`; other exceptions always are | Server statuses are reported and others, such as client statuses, aren't, whatever the error's type |
| `Context` values are a log record's `extra` | They're a JSON line's `context`, and follow the message's fields in text |
| `Context` has stacks, counters, `remember` and `scope`, and travels with queued jobs | It has `add`, `get`, `has`, `forget`, `all` and hidden twins, for the request or scope; there are no queues yet |
| An error page's message is the status's ("Not Found"), and `abort(404)` JSON has an empty message | A client error's message is shown on its page, and is "Not Found" in JSON; a server error's is hidden, in JSON too |
| A `419` reads "Page Expired" | It reads "CSRF token mismatch." |
| `response()->file()` of a missing file is a `500` | It's a `404` |
| An event stream stops when an event fails | The failing event is reported and skipped, and the stream carries on |
| `/up` is a route, through global middleware, with a `500` and `{"status": "down"}` JSON when down | It's answered before any middleware, with a `503` page when the application can't boot |

<a name="differs-sessions"></a>
### Sessions, Cookies and CSRF

| PHP Laravel | Laravel Omega |
| --- | --- |
| Cookies can be queued independently of the returned response | Attach cookies directly with `with_cookie` or `without_cookie`; discarded responses do not send cookies. Outside `web`, cookies are unencrypted |
| CSRF protection is off in tests | It's on: the test client sends requests as the same site, so they pass |
| `invalidate()` leaves the session without a CSRF token until `regenerateToken()` | It generates a new one |
| The `cookie` driver keeps the session ID in the session cookie and the data in a second cookie, named by the ID | The session cookie holds both, so cookie sessions can't be shared with a PHP Laravel application; other drivers' session cookies can |

<a name="differs-middleware"></a>
### Middleware and Proxies

| PHP Laravel | Laravel Omega |
| --- | --- |
| `TrustHosts` is off unless you call `trustHosts()`, takes regular expressions, and keeps `APP_URL`'s subdomains | It's on outside `local` and `testing`, takes names and `*.` patterns, and the hosts you list replace `APP_URL`'s |
| `$middleware->replace(..)` replaces global middleware | It replaces the middleware in every group |
| Every proxy is trusted at `*.on-forge.com` and `*.on-vapor.com` | Only on Laravel Cloud, unless you say which to trust |
| Untrusted `X-Forwarded-*` headers are ignored but readable, and `X-Forwarded-Port` and `-Prefix` shape URLs | They're removed, and only the host and scheme shape URLs |
| `TrimStrings::except` takes wildcards, and trimming removes invisible characters too | Exact paths, and whitespace only |

<a name="differs-validation"></a>
### Validation

| Laravel Classic | Laravel Omega |
| --- | --- |
| `nullable` is declared in the rules | The derive infers nullable input from `Option<T>`; manual rules use `.nullable("field")` |
| `min` and `max` measure strings, numbers, arrays and files | `min_length` and `max_length` measure string characters; `min_items` and `max_items` count collection entries; `min_value`, `max_value` and `between` compare numeric values |
| `decimal` counts places after converting numeric input to PHP text | `decimal` counts the submitted numeric string or the original JSON number representation, including trailing zeroes. JSON `12.00` passes `decimal(2)` here. `multiple_of` uses exact decimal digits within Omega's finite numeric domain; zero or nonfinite divisors fail |
| `gt`, `gte`, `lt` and `lte` compare numbers, string lengths, collection counts or file sizes, and can accept literal numeric bounds | These rules compare submitted numeric values against another input field, relative to the declaring object. Missing, null or nonnumeric references fail; messages use the reference's label when it is invalid or absent. Literal bounds use `min_value`, `max_value` or `between` |
| `date` accepts multiple formats; before/after rules also accept date-time values, literal bounds and relative expressions | `date` requires a real `YYYY-MM-DD` calendar date with a year from `0001` through `9999`. `datetime` requires an RFC 3339 timestamp with an explicit offset, rejecting leap seconds and fractions longer than nine digits. Before/after rules compare scoped field references of the same kind; timestamps compare instants with nanosecond precision. Missing, null or malformed references fail. Typed values use `laravel::time::civil::Date` and `laravel::time::Timestamp` |
| `date_equals` can compare parsed dates against literal dates or field references | `date_equals` compares scoped field references using the same canonical formats as before/after rules, including nanosecond precision for timestamps |
| `date_format` uses PHP date-format characters and its default message names the first format | `date_format` uses Jiff strftime directives, checks real components and exact text round-tripping, and lists all accepted formats in the message. Alternate-format input stays `String`; handlers parse it explicitly |
| `timezone` can filter timezone identifiers by region or country | `timezone` uses the IANA database Jiff reads, including aliases and case-insensitive names, without region or country filters |
| Custom rules execute synchronously | Custom rules use `async fn validate`, can await services, and separate invalid input from operational errors |
| RFC email validation with selectable modes, including DNS checks | Single mailbox syntax with Unicode and IDNA domains; display names, comments, domain literals and controls are rejected, with 64/254-byte limits. DNS checks belong in async custom rules |
| `url` accepts a broad default protocol list | `url` defaults to HTTP and HTTPS; `url("https", "wss")` selects schemes. An explicit `scheme://` and host are required, and malformed syntax is rejected |
| A versioned `uuid` rule can accept additional parser formats | UUID rules always require hyphenated text. `uuid = 1` through `uuid = 8` restrict the version and RFC variant; `uuid = 0` requires nil. Fields can decode into `uuid::Uuid`, `ulid::Ulid` or standard library IP types |
| `regex` and `not_regex` use PCRE patterns with delimiters | Rust regex syntax without delimiters; inline flags and Unicode classes are supported, but look-around and backreferences are not. Derive patterns are checked at compile time and compiled once for reuse. Use `\A` and `\z` for whole-value checks; Rust's default `$` rejects a terminal newline |
| `in` and `not_in` compare against configured choices | `one_of` and `not_one_of` preserve that behavior with names that avoid Rust keywords |
| `bail` stops rules on an attribute | `bail` stops that field; a failed parent also skips typed child validation and decoding messages |
| Nested wildcard paths such as `items.*.name` | Bare `#[validate]` on a typed list uses the item type's rules; `each(...)` applies rules to scalar entries. Typed lists require numeric keys |
| Nested object rules use dotted paths | Bare `#[validate]` runs the child type's rules; object and list traversal build child rules lazily. Explicit `nested` and `each` remain supported |
| `validated()` selects fields from the rule set | `Valid<T>` returns the struct's declared fields; serde ignores extra keys by default. Maps and `serde_json::Value` keep their contents |
| `distinct` uses loose comparisons by default and applies to item paths | `distinct` checks the whole collection with strict JSON equality and reports on the collection field; object key order is ignored |
| `contains` compares loosely; membership builders turn configured values into strings | `contains` and `doesnt_contain` use strict submitted JSON equality and preserve parameter types. Both check collection values, ignoring object key order; integers, floats and strings differ |
| `array_keys` and `required_array_keys` constrain PHP array keys | `allowed_keys` and `required_keys` check literal JSON object keys or decimal array indices. Dots and asterisks are ordinary key characters, with no escaping or wildcard expansion |
| `list` requires consecutive keys starting at zero | The optional `list` rule preserves that behavior, checking original keys and their order before decoding. Without it, typed `Vec` fields continue to accept sparse numeric keys |
| `same` and `different` compare PHP arrays strictly | Strict submitted JSON comparisons, including object key order; JSON arrays and objects retain distinct shapes |
| Conditional rule parameters use PHP's loose comparisons | String expectations match exactly; boolean and numeric expectations use the typed request decoder's scalar conversions. References are relative to the current input object |
| Custom messages and attribute names | Field `messages(...)` and `label` declarations, with separate settings inside scalar `each(...)`; typed children own their settings. Error keys preserve submitted names and indices |
| A large rule catalog and translations | Built-in shape, text, format, collection, presence and conditional rules plus application and package `ValidationRule` implementations; translation catalogs and application-wide message overrides are not yet available |

<a name="differs-views"></a>
### Views and Templates

| PHP Laravel | Laravel Omega |
| --- | --- |
| `view('users/index')` is `users.index` | Dots only |
| Blade recompiles edited views in production | Templates are read once outside debug mode |
| `HtmlString` is never escaped, wherever it is | Only markup given with `with_html` is; `Html` inside other data is escaped |
| `$errors` is a `ViewErrorBag` flashed across redirects, with `@error` | `errors` is a map of each field's messages (`errors.email[0]`), shared from the session or given with `View::with_errors` |
| `@method`, `asset()`, composers and creators | Not yet |
| `{{ 10.0 }}` prints `10`, and a `true` attribute is `disabled="disabled"` | `10.0`, and a bare `disabled` |
| Registering a view namespace again adds paths | It replaces them |
| A Blade directive's line leaves no blank line | Use `{%-` and `-%}` to trim |
| Dates are Carbon objects, formatted with PHP's letters: `->format('F j, Y')` | Dates are [Jiff's](time.md), formatted in strftime's format: `.strftime("%B %-d, %Y")`, or `\|date("%B %-d, %Y")` in a template |

<a name="differs-vite-inertia"></a>
### Vite and Inertia

| PHP Laravel | Laravel Omega |
| --- | --- |
| `@vite` URLs are absolute, honor `ASSET_URL`, and support nonces, integrity and prefetching | They're relative to your site's root, without those |
| `@vite` preloads the entry and its CSS | It preloads imports only |
| A missing manifest or entry is an exception | It's logged, and leaves a comment in the page |
| `@inertiaHead` prints nothing without SSR | `inertia_head` prints the application's name as the `<title>` |
| `HandleInertiaRequests` has `shareOnce`, `withoutSsr` and hooks such as `onVersionChange` | Not yet; and `errors` is shared without calling a parent `share` |

<a name="differs-console"></a>
### The Console

| PHP Laravel | Laravel Omega |
| --- | --- |
| `key:generate` replaces a key outside production, and needs a `.env` with an `APP_KEY` line | It never replaces one without `--force`, and starts `.env` from `.env.example` when there isn't one |
| `route:list` sorts by URI, filters with `--action`, `--method`, `--name` and more | Routes are listed in order, filtered with `--handler` and `--path` |
| `serve` tries the next port when one is taken | It fails |
| `confirm` defaults to declining | Every prompt needs an explicit default when interaction is disabled, including confirmations |
| `info`, `warn` and `error` write to stdout, and `expectsOutput` checks them | Messages, notes and progress write to stderr, keeping stdout for `line` and tables; test them with `assert_error_output_contains` |
| A `trap` callback can change fields on the command directly | `self.trap(signals, callback)?` uses an owned synchronous callback; share a service or stop flag with the handler, and await cleanup there |
| `untrap` restores previous signal handlers | Traps end with the invocation; Omega retains its OS hooks and applies the default signal action when no Omega listener remains |

### Task Scheduling

The [scheduler](scheduling.md) retains the one-minute `schedule:run` cron entry, definition-order admission, familiar frequency helpers and runtime constraints. Configure it with `with_schedule` or `Registrar::schedule()`.

| PHP Laravel | Laravel Omega |
| --- | --- |
| Scheduled closures are synchronous; command strings can include arguments | Callbacks are async with `Inject<T>` services; command names and exact process arguments are separate |
| `exec('node script.js')` runs a shell command line | `exec("node").args(["script.js"])` runs a program directly, without a shell; `shell("...")` runs a trusted command line |
| Tasks block subsequent tasks by default | Tasks run concurrently by default, owned and awaited by the invocation. `sequential()` waits through completion hooks before admitting later tasks, without waiting for earlier concurrent tasks |
| Schedules use the app timezone with per-task overrides; listings can convert expressions into a display timezone | Schedules and listings always use UTC, with no timezone override or expression conversion |
| `between` compares the moment the schedule was defined, so a run starting just after its end time is excluded | `between` and `unless_between` compare the invocation's minute, including both boundary minutes |
| `schedule:list --json` describes PHP commands and callback locations | Same 13.x JSON fields and UTC date formatting; commands use an `app` prefix, functions their Rust path, and closures their location, as in `Closure at: src/console/mod.rs:12`. Human next-due labels are English |
| `runInBackground` starts commands independently | No task-background API; dispatch durable jobs from callbacks once queues are available |
| `thenPing`, ping hooks and `emailOutputTo` integrate external notifications | No ping or email-output API; use typed hooks and application services |
| `onOneServer` elects one invocation for a minute and reuses the result for sub-minute repeats | `on_one_runner()` uses [cache locks](cache.md#atomic-locks) with the same election lifetime; `Schedule::use_cache` selects a store. Callbacks require explicit names. JSON retains the `on_one_server` field |
| Callback election identities use their names; process identities use the cron expression and command | Omega identities include name, cron, repeat interval, action kind and exact process arguments; keys include the full UTC minute and are not shared with Classic. Names can distinguish identical process definitions |
| `withoutOverlapping` defaults to a 24-hour expiration, with an override in minutes | `without_overlapping()` uses the same default; `without_overlapping_for(10.minutes())` accepts a positive duration. Locks cover completion hooks and release with an owner token; no automatic renewal |
| `schedule:clear-cache` removes registered overlap mutexes | Clears only registered overlap keys in the selected store, not cached values or runner-election claims; force-clearing live work can permit overlap |
| Shared scheduler pause/interrupt controls | Deferred |
| Sub-minute tasks repeat within the invocation minute | Familiar second-frequency helpers with monotonic deadlines; active executions skip their own ticks through completion hooks, without catch-up bursts |
| Maintenance-mode controls | Deferred |
| Callback failures may stop the rest of `schedule:run`; command failures do not determine its exit status | Task, filter, hook and event failures are reported; later tasks still run, and the invocation exits with status `1` |
| Command completion hooks receive captured output | Hooks receive `Event<TaskResult>` with status, duration and an optional output-file path; output is not loaded into memory |

<a name="differs-services"></a>
### Services, `once` and Testing

| PHP Laravel | Laravel Omega |
| --- | --- |
| `now()` and date defaults use `config('app.timezone')` | Framework time, calendar time travel and default view date formatting use UTC; no app timezone setting. Convert explicitly for local display or calendar input |
| `Concurrency::run` runs serialized closures in child processes; `defer` starts after the response | [`task::join!` and `try_join!`](tasks.md) poll futures in the calling task; `spawn` schedules independently and `background` starts immediately in-process, with server shutdown tracking |
| `defer` callbacks run when an Artisan command finishes successfully, or always with `always()`, without a time limit | [`task::background`](tasks.md#managed-background-work) work starts immediately and runs alongside the command. [When the binary's command finishes](console.md#background-work), whatever its exit status, it waits for that work up to `SERVER_SHUTDOWN_TIMEOUT`, then cuts it off; Ctrl+C or `SIGTERM` during the wait cuts it off immediately. Nested invocations don't wait |
| Events can use string names, wildcards and propagation controls | [Events](events.md) are typed structs with async listeners; tagged listeners in `app` are discovered automatically, other crates opt in, and errors stop dispatch |
| Events implementing `ShouldDispatchAfterCommit` wait for the transaction; listeners implementing `ShouldHandleEventsAfterCommit` wait individually | Event types marked [`#[after_commit]`](events.md#database-transactions) hold their whole dispatch until commit; listeners marked `#[listener(after_commit)]` or registered with `listen_after_commit` wait individually |
| Event facade fakes remain active until replaced or a scoped callback ends | [Event fakes](events.md#testing-events) belong to an application and remain active while their handle is alive; assertions inspect typed payloads |
| `Event::fake([OrderPlaced::class])` and `Event::fakeExcept([OrderShipped::class])` | `event::fake().only::<OrderPlaced>()` and `event::fake().except::<OrderShipped>()`, chained once per type |
| The container autowires classes, resolves interfaces, and has `bind`, `scoped`, `extend` and tags | Services are registered instances and singletons, found by type and built at boot |
| Singleton services can be configured by changing their fields during boot | Services are shared from construction onward; factories and boot hooks resolve `Arc<T>`, and boot hooks receive a read-only container. Configure settings in factories, and keep per-user or per-tenant request state out of singleton fields |
| `once` is keyed by its call site and captured variables, per object | By call site, per request, and a closure can't capture: use `once_for` with a key. A result that's an error is kept too |
| `assertSee` escapes its text, and `assertViewHas` sees shared data | `assert_see` matches the raw text, and `assert_view_has` sees the view's own data |
| `assertJson` compares values loosely, so `'1'` matches `1` | [`assert_json`](testing.md#testing-json-apis) matches keys and lists the same way, but compares values exactly, as `assert_exact_json` and `assert_similar_json` do: a string never matches a number |
| `followingRedirects` follows every redirect with a `GET` | `follow_redirects` repeats the method and body for a `307` or `308`, and stops at a redirect to another scheme or host |

<a name="what-isnt-here-yet"></a>
## What Isn't Here Yet

Laravel Omega is young, and a few things you'll reach for aren't here yet: Eloquent and a database query builder, the rest of the validation rule catalog, queues, shared scheduler controls, authentication and more. [Database support](database.md) provides named, lazy SQLx connections for raw SQL. The [documentation index](README.md#whats-next) keeps the list. You can use Rust crates for the remaining areas in the meantime, integrating them through services and middleware.
