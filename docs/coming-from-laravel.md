# Coming from Laravel Classic

- [Introduction](#introduction)
- [The big ideas](#the-big-ideas)
    - [The compiler is your first test](#the-compiler-is-your-first-test)
    - [Errors are values](#errors-are-values)
    - [Modules and dependencies are explicit](#nothing-is-discovered-everything-is-declared)
    - [Your application has no service providers](#your-application-has-no-service-providers)
    - [Mistakes stop the application from starting](#mistakes-stop-the-application-from-starting)
- [A little Rust for PHP developers](#a-little-rust-for-php-developers)
- [Side by side](#side-by-side)
    - [A controller](#a-controller)
    - [A middleware](#a-middleware)
    - [Your application's services](#your-applications-services)
    - [A test](#a-test)
- [The translation table](#the-translation-table)
    - [Blade templates](#translation-blade)
    - [Carbon dates](#translation-carbon)
- [Behavior that differs](#behavior-that-differs)
    - [Configuration and the environment](#differs-configuration)
    - [Database connections](#differs-database)
    - [Migrations](#differs-migrations)
    - [Cache](#differs-cache)
    - [File storage](#differs-storage)
    - [Redis](#differs-redis)
    - [HTTP client](#differs-http-client)
    - [Routing and URLs](#differs-routing)
    - [Requests and input](#differs-requests)
    - [Responses and errors](#differs-responses)
    - [Sessions, cookies, and CSRF](#differs-sessions)
    - [Encryption](#differs-encryption)
    - [Authentication](#differs-authentication)
    - [Middleware and proxies](#differs-middleware)
    - [Rate limiting](#differs-rate-limiting)
    - [Validation](#differs-validation)
    - [Views and templates](#differs-views)
    - [Vite and Inertia](#differs-vite-inertia)
    - [The console](#differs-console)
    - [Task scheduling](#differs-scheduling)
    - [Queues](#differs-queues)
    - [Services, `once`, and testing](#differs-services)
    - [Strings](#differs-strings)
    - [Broadcasting](#differs-broadcasting)
    - [Mail](#differs-mail)
    - [Notifications](#differs-notifications)
    - [SMS](#differs-sms)
- [What isn't here yet](#what-isnt-here-yet)

<a name="introduction"></a>
## Introduction

Welcome! If you've built applications with Laravel Classic, you already know most of Laravel Omega. Service providers, the service container, middleware, sessions, flash data, `abort(404)`, `once`, and HTTP tests that read like sentences are all here, under names you'll recognize.

This page maps the Laravel Classic you know to Laravel Omega and lists the behavior that differs. To learn Rust itself, read [The Rust Programming Language](https://doc.rust-lang.org/book/).

<a name="the-big-ideas"></a>
## The big ideas

<a name="the-compiler-is-your-first-test"></a>
### The compiler is your first test

Laravel Omega uses types instead of strings wherever it can, so the compiler catches mistakes that PHP finds only when the line runs:

- **Config values are fields, not dot-notation strings.** `config('app.nmae')` returns `null` without complaint, but `config.app.nmae` doesn't compile.
- **Routes are identified by their handlers, not by names.** `route('users.show', $user)` becomes `laravel::url::route(users::show, user.id)`, so renaming `users::show` breaks the build instead of your links. Templates use the handler's path: `{{ route("users::show", user) }}`.
- **Services are found by type.** `Inject<Stripe>` gives you a `Stripe`, never whatever was bound to a string key.
- **Middleware parameters are typed arguments.** `'role:editor'` becomes `ensure_role(Role::Editor)`, and a typo in the role is a compile error.

<a name="errors-are-values"></a>
### Errors are values

A function that can fail returns a `Result`, either `Ok(value)` or `Err(error)`. The `?` operator passes an error up to the caller, like an exception that bubbles up:

```php
public function show(int $id)
{
    $user = User::findOrFail($id);   // throws, and Laravel renders a 404

    return view('users.show', ['user' => $user]);
}
```

```rust
pub async fn show(users: Inject<Users>, Params(id): Params<u64>) -> laravel::Result<Response> {
    let user = users.find(id).await?.or_abort(404)?;   // returns early, and Laravel renders a 404

    inertia::render("Users/Show", props! { user })
}
```

<a name="nothing-is-discovered-everything-is-declared"></a>
### Modules and dependencies are explicit

Rust has no runtime reflection, so where Laravel Classic uses package discovery, reflection-based dependency injection, and controllers resolved from strings, Laravel Omega has you declare things:

- You declare your modules with `mod users;`, much like telling Composer's autoloader where a namespace lives.
- You list your packages' service providers in `src/app.rs`.
- Handlers take their dependencies as arguments, rather than through a constructor.

Event listeners are the exception. Functions marked `#[listener]` in your `app` crate are [discovered automatically](events.md#discovering-tagged-listeners), while packages opt in explicitly.

<a name="your-application-has-no-service-providers"></a>
### Your application has no service providers

Laravel Omega registers services in `src/app.rs`, alongside the rest of the setup that Laravel Classic keeps in `bootstrap/app.php`, so a new application needs no `AppServiceProvider`.

Providers have three hooks: `config`, `register`, and `boot`. In `register`, the registrar gives a provider services and builders such as `app.routing()` and `app.views()`. Your application uses `with_services`, `with_routing`, `with_views`, and the other builder callbacks instead. These callbacks always run after every package's provider, so your config overrides the packages' defaults. Your `booted` callbacks run once every provider has booted. See [Your application's services](#your-applications-services) for an example.

Packages still plug in through service providers. To group a large part of your application, such as billing, give it a provider of its own, such as a `BillingServiceProvider`, and move its setup into `register`. See [Service providers](providers.md#your-application-doesnt-need-one).

<a name="mistakes-stop-the-application-from-starting"></a>
### Mistakes stop the application from starting

Laravel Omega checks as much as it can at startup, and refuses to start when it finds a mistake such as one of these:

- an invalid environment variable, such as `APP_DEBUG=maybe`
- two routes for the same method and URI
- a session driver or cache store that isn't registered
- a service that depends on itself or on a service nobody registered

Your tests create the application too, so your test suite catches these mistakes.

<a name="a-little-rust-for-php-developers"></a>
## A little Rust for PHP developers

| PHP | Rust | Notes |
| --- | --- | --- |
| `string` | `String` and `&str` | `String` owns its text, and `&str` borrows someone else's. Functions usually take `&str` and return `String`. |
| `?string`, `null` | `Option<String>` | `Some("Taylor")` or `None`, and you must handle both. |
| Exceptions | `Result<T, E>` and `?` | See [Errors are values](#errors-are-values). |
| Arrays | `Vec<T>`, `HashMap<K, V>`, and structs | A struct with named fields replaces most associative arrays. |
| Interfaces | Traits | Traits can have default methods, like Laravel Omega's `ServiceProvider`. |
| Namespaces | Modules | `use crate::http::handlers::users;` is your `use App\Http\Controllers\UserController;`. |
| Closures, `fn () =>` | Closures, `\|x\| x + 1` | `move \|\|` takes ownership of what the closure uses. |
| `json_encode` and casts | `#[derive(Serialize, Deserialize)]` | [serde](https://serde.rs) turns your types into JSON and back. |
| `dd($value)` | `dbg!(value)` | Prints the value, with its file and line, and keeps going. |
| Composer | Cargo | `composer require` is `cargo add`, and `composer.json` is `Cargo.toml`. |
| `php artisan` | `cargo run --` | Your application's binary is its [console](console.md). |

<a name="side-by-side"></a>
## Side by side

<a name="a-controller"></a>
### A controller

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

    Ok(Redirect::route(show, user.id).with("status", "User created!"))
}
```

A controller becomes a module of [handlers](handlers.md), functions that take what they need as arguments. `parse` rejects input that doesn't match `NewUser` with a `422`, but it checks only the input's shape, not whether `email` is a valid address. For rules like that, and for automatic form redirects, extract [`Valid<T>`](validation.md) and declare `#[validate(required, email)]` on the field.

<a name="a-middleware"></a>
### A middleware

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
#[middleware]
pub async fn ensure_user_is_admin(request: Request, next: Next) -> laravel::Result<Response> {
    laravel::abort_unless(current_user(&request).is_admin(), 403)?;

    Ok(next.run(request).await)
}
```

`next.run(request)` replaces `$next($request)`. Parameters come after `next`, as they do after `$next`. See [Middleware parameters](middleware.md#middleware-parameters).

<a name="your-applications-services"></a>
### Your application's services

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
// src/config/services.rs
#[derive(Clone, Section)]
pub struct Services {
    #[env("STRIPE_KEY", required)]
    pub stripe_key: String,
}

// src/services.rs
#[singleton]
async fn stripe(services: Section<Services>) -> laravel::Result<Stripe> {
    Ok(Stripe::new(&services.stripe_key))
}

// src/listeners.rs
#[listener]
async fn send_receipt(event: Event<PaymentSucceeded>) -> laravel::Result<()> {
    // ...
}
```

Instead of an `AppServiceProvider` and `config/services.php`, Laravel Omega finds [config sections](configuration.md#your-own-config-sections), [service functions](container.md#service-functions), and [listeners](events.md#discovering-tagged-listeners) in your application automatically, after every package's provider. You can also register and boot services directly in `src/app.rs`, with `with_services` and `booted`. `with_services` can't resolve services, because nothing can be built yet. `booted` gets the container for validation and initialization, and the container builds each service it resolves. Configure services in their factories.

<a name="a-test"></a>
### A test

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
        .json(json!({ "name": "Taylor", "email": "taylor@laravel.com" }))
        .await
        .assert_redirect_to_route(users::show, 1);
}
```

To learn more about HTTP tests, see [Testing](testing.md).

<a name="the-translation-table"></a>
## The translation table

| Laravel Classic | Laravel Omega |
| --- | --- |
| `bootstrap/app.php` | `src/app.rs`, with `Application::configure()` |
| `bootstrap/providers.php` | `with_providers` in `src/app.rs` |
| `artisan`, `public/index.php` | `src/main.rs` |
| `tests/TestCase.php` | `src/testing.rs` |
| `<env>` entries in `phpunit.xml` | `with_env` or `with_envs` after `for_testing` in `src/testing.rs` |
| `app/Console/Commands`, `routes/console.php` | `src/console/` |
| `app/Events`, `app/Listeners` | `src/events/`, `src/listeners/` |
| `app/Jobs` | Any module, such as `src/jobs/`, with `#[job]` on each job's `impl` |
| `routes/web.php`, `routes/api.php` | `src/routes/web.rs`, `src/routes/api.rs` |
| `app/Http/Controllers` | `src/http/handlers/` |
| `app/Http/Middleware` | `src/http/middleware/` |
| `AppServiceProvider` | `with_services` and `booted` in `src/app.rs` |
| `config/*.php` | `.env`, and functions in `src/config/*.rs` that return typed sections when you need code |
| `config('app.name')` | `laravel::config().app.name` |
| `env('KEY', $default)` | `env.get("KEY").unwrap_or(default)`, in a config file |
| `Env::getOrFail('KEY')` | [`env.require("KEY")`](configuration.md#required-variables), which stops startup when the variable is missing |
| `Str::snake($value)`, `kebab`, `studly`, `camel`, `slug` | `value.snake()`, `kebab()`, `studly()`, `camel()`, `slug()`, from the [`Str`](strings.md) trait in the prelude, or as functions, such as `Str::snake("createdAt")` |
| `Str::slug($value, '_')` | `value.slug_with("_")` |
| `Str::after($value, '/')`, `Str::limit($value, 100)`, and most other `Str` methods | The same names in snake case, such as `value.after("/")` and `value.limit(100)`. See [Strings](strings.md) |
| `Str::random(40)`, `Str::uuid()`, `Str::ulid()` | `laravel::str::random(40)`, `str::uuid()`, `str::ulid()` |
| `App\` namespace | The `app` crate |
| `base_path()`, `storage_path(..)` | `config.app.base_path`, `config.app.storage_path(..)` |
| `php artisan serve` | `cargo run`, which stops gracefully on `SIGTERM` |
| `php artisan route:list` | `cargo run -- route:list` |
| `php artisan key:generate` | `cargo run -- key:generate` |
| Command `$signature` | A [`#[command("mail:send")]`](console.md#writing-commands) function whose typed arguments are the arguments and options |
| Command `$description` | A doc comment on the command function |
| `handle(DripEmailer $drip)` | An `Inject<DripEmailer>` argument of the command function |
| Commands in `app/Console/Commands` are discovered | `#[command]` functions in the `app` crate are discovered, and you register command structs with `commands.add::<T>()` |
| `Artisan::command('mail:send {user}', fn ($user) => ...)` | A `#[command("mail:send")]` function |
| `Inspiring::quote()` | `inspiring.quote()`, with an `Inject<laravel::foundation::Inspiring>` argument |
| `$this->info('Sent.')` | `console.info("Sent.")` |
| `$this->secret('Password?')` | `console.password("Password?").await?` |
| `$this->anticipate('Language?', [...])` | `console.ask("Language?").autocomplete([...]).await?` |
| `Process::run('ls -la')` | `process::run(["ls", "-la"]).await?` |
| `Process::run(...)->throw()` | `process::run(...).await?.ensure_successful()?` |
| `Route::get('/', ...)` | `route.get("/", ...)`, in a route file |
| `Route::view('/about', 'about')`, `Route::inertia('/about', 'About')` | [`route.view("/about", "about")`](routing.md#view-and-inertia-routes), `route.inertia("/about", "About")`, without data or props of their own |
| `Route::resource('photos', PhotoController::class)` | [`resource!(photos)`](routing.md#resource-routes), for a module with handlers named after the actions |
| `->only([...])`, `->except([...])`, `Route::apiResource(..)` | `resource!(photos::{index, show})`, `.except(Action::Destroy)`, or a module without `create` and `edit` |
| `Route::singleton('profile', ...)`, `->creatable()` | `resource!(profile).single()`, creatable when the module has `create` and `store` |
| `Route::resource('photos.comments', ..)`, `->shallow()`, `->parameters([...])` | `resource!(photos::comments)` for `handlers/photos/comments.rs`, `.shallow()`, `.parameters([("users", "admin_user")])` |
| `->middlewareFor('show', 'auth')`, `->withoutMiddlewareFor('index', 'auth')` | `.middleware_for(Action::Show, authenticate)`, `.without_middleware_for::<authenticate>(Action::Index)` |
| `->name('users.show')` | Not needed, since handlers identify routes |
| `route('users.show', $user)` | `laravel::url::route(users::show, user.id)?`, or `{{ route("users::show", user) }}` in a template |
| `url('/about')` | `laravel::url::to("/about")` |
| `URL::signedRoute(...)` | `laravel::url::signed_route(handler, params)?` |
| `URL::temporarySignedRoute(..., now()->addDay(), ...)` | `laravel::url::temporary_signed_route(handler, 1.day(), params)?` |
| `->middleware('signed')` | `.middleware(ValidateSignature::new())` |
| `$request->hasValidSignature()` | `request.has_valid_signature()` |
| `ValidateSignature::except([...])` | `APP_SIGNED_URL_IGNORE=utm_source,..` |
| `redirect()->route(...)` | `Redirect::route(users::show, user.id)` |
| `back()` | `Redirect::back()` |
| `->with('status', ...)` | `.with("status", ..)` on a `Redirect` |
| `response()->download($path, $name)` | `File::download(path).name(name)` |
| `response()->file($path)` | `File::new(path)` |
| `response($content, 201)` | `Response::new(content).with_status(201)` |
| `response()->json($user, 201)`, `response()->noContent()` | [`Created(user)`](responses.md#created-and-no-content), `NoContent` |
| `->header('X-Header', 'Value')` | `.with_header("x-header", "Value")`, on any response |
| `->withHeaders([...])` | `.with_headers([..])` |
| `response()->download($path)->deleteFileAfterSend()` | `File::download(path).delete_after_send()` |
| `response()->streamDownload(fn () => ..., 'users.csv')` | `Download::stream("users.csv", chunks)`, or `Download::new(name, bytes)` |
| `response()->stream(...)` | `Streamed::new(chunks)`, or `Streamed::channel(async \|sender\| { .. })` |
| `response()->streamJson([...])` | `JsonStream::new(items).key("users")` |
| `response()->eventStream(...)` | `laravel::http::sse::EventStream` |
| `Cache::get('key')`, `cache('key')` | `cache::get::<T>("key").await?` |
| `Cache::put('key', $value, 300)` | `cache::put("key", &value, 5.minutes()).await?` |
| `Cache::remember('key', 300, fn () => ...)` | `cache::remember("key", ttl, async \|\| { .. }).await?` |
| `Cache::store('redis')` | `cache::store("redis")?` |
| `php artisan cache:clear` | `cargo run -- cache:clear` |
| `Redis::get('key')` | `redis::default_connection()?.get("key").await?` |
| `Redis::connection('cache')` | `redis::connection("cache")?` |
| `Redis::pipeline(fn ($pipe) => ...)`, `Redis::transaction(fn ($redis) => ...)` | `connection.pipeline(\|pipe\| { .. })`, `connection.transaction(\|tx\| { .. })` |
| `Redis::publish('orders', json_encode($order))` | `redis::default_connection()?.publish("orders", order).await?` |
| `Redis::command('CLIENT', ['INFO'])` | `connection.command("CLIENT").arg("INFO").await?` |
| `Redis::eval($script, 1, 'key', $value)` | `connection.eval(script).key("key").arg(value).await?` |
| `Redis::subscribe(['orders'], fn ($message) => ...)` | `redis::default_connection()?.subscribe("orders").await?`, a stream of messages |
| `->middleware('cache.headers:public;max_age=300;etag')` | `.middleware(CacheHeaders::new().public().max_age(..).etag())` |
| `resources/views/errors/404.blade.php` | `resources/views/errors/404.html`, and `4xx.html` and `5xx.html` for a whole class of statuses |
| Controller classes | Modules of handler functions |
| Constructor injection | `Inject<T>` handler arguments |
| An invokable controller | A module with a single handler |
| `app(Stripe::class)`, `resolve(Stripe::class)` | `laravel::resolve::<Stripe>().await?` |
| `app(Stripe::class)` in a test | `app.resolve::<Stripe>().await` |
| `$this->swap(Stripe::class, $fake)` in a test | `app.swap(fake)`, or `app.swap_as(fake as Arc<dyn Billing>)` for a contract |
| `$this->app->singleton(...)` | A [`#[singleton]`](container.md#service-functions) function, or `app.singleton(async \|app\| { .. })` |
| `$request->input('user.name')` | `request.input("user.name")` |
| `$request->boolean('subscribe')` | `request.boolean("subscribe")` |
| `$request->date('since')`, `enum(..)`, `float(..)` | `request.get::<T>("since")?` |
| `$request->fullUrlWithQuery([...])`, `fullUrlWithoutQuery` | `request.full_url_with_query([..])`, `full_url_without_query` |
| `$request->host()`, `secure()` | `request.host()`, `is_secure()` |
| `$request->prefers([...])`, `accepts(..)` | `request.prefers(&[..])`, `accepts(&[..])` |
| `$request->getContent()` | `request.content()` |
| `$request->json()->all()` | `request.json::<T>()?` |
| `$request->file('avatar')`, `hasFile`, `allFiles` | `request.file("avatar")`, `has_file`, `all_files`, and `files("photos")` for a list |
| `FormRequest` | An input struct that derives `Deserialize` and `Validate` and implements `ValidatesRequest`, extracted with `Valid<T>`. The trait's `authorize` and `rules` functions take the request, and [`ValidRequest<T>`](validation.md#reading-the-request-with-the-input) gives the handler the request too |
| `$request->validate([...])` | `request.validate::<T>().await?` |
| `redirect()->back()->withErrors(..)` | `Redirect::back().with_errors(errors)` |
| `old('name')` | `request.old("name")`, or `old('name', default)` in a template |
| `@error('name') {{ $message }} @enderror` | `{% if error('name') %}{{ error('name') }}{% endif %}` |
| `$request->merge([...])` | `request.merge(json!({ .. })).await?` |
| `TransformsRequest` middleware | `request.transform_input(\|input\| ..)` in a middleware |
| `config/auth.php` guards and providers | `with_auth(\|auth, _\| auth.session::<Users>())`, with `UserProvider` implemented for your `Users` service |
| `Auth::attempt($credentials, $remember)` | `auth.attempt(&email, &password).remember(remember).await?`, with an `Auth<User>` argument |
| `Auth::user()`, `Auth::id()`, `Auth::check()` | `auth.user().await?`, `auth.id().await?`, `auth.check().await?` |
| `Auth::login($user)`, `Auth::logout()` | `auth.login(&user).await?`, `auth.logout().await?` |
| `auth` and `guest` middleware | `Authenticate` and `RedirectIfAuthenticated` |
| `Auth::viaRequest('api-key', fn ($request) => ...)` and `auth:api-key` | A service that implements `RequestGuard`, such as `ApiKeys`, and `Authenticate::via::<ApiKeys>()` on the routes |
| `redirect()->intended(route('dashboard'))` | `Redirect::intended(dashboard::show, ())` |
| `Password::sendResetLink($credentials)` | `passwords.send_reset_link(&email).await?`, with a `Passwords<User>` argument |
| The `login` and `password.reset` route names, `redirectGuestsTo`, and `redirectUsersTo` | `#[auth::page(login)]`, `#[auth::page(reset_password)]`, and `#[auth::page(home)]` on the handlers of those pages |
| The `ResetPassword` notification and `ResetPassword::toMailUsing` | `laravel::auth::ResetPasswordEmail`. To change it, copy its view to `resources/views/vendor/laravel/auth/`. To send a mailable of your own, use `passwords.send_reset_link_with(&email, async \|user, token\| { .. })` |
| `ResetPassword::createUrlUsing(..)` | `send_reset_link_with`, with a closure that queues `ResetPasswordEmail { url }` with your URL |
| `Password::reset($credentials, fn ($user, $password) => ...)` | `passwords.reset(&email, &token, &password).await?`, which saves the password itself |
| The `verified` middleware, and the `verification.notice` and `verification.verify` route names | `EnsureEmailIsVerified`, and `#[auth::page(verification_notice)]` and `#[auth::page(verify_email)]` on the handlers of those pages |
| `VerifyEmail::toMailUsing` and `VerifyEmail::createUrlUsing` | Copy the `verify-email` view to `resources/views/vendor/laravel/auth/`, or queue a mailable of your own with the link from `verification.url(&user)` |
| `$this->actingAs($user)` | `.acting_as(&user)` on a test request |
| `max_file_uploads` and `max_input_vars` in `php.ini` | `SERVER_MAX_FILE_UPLOADS` and `SERVER_MAX_INPUT_VARS`, 20 and 1,000 by default |
| `DB::select('select * from users where email = ?', [$email])` | `db::query!("SELECT * FROM users WHERE email = {email}").select().await?` |
| `DB::connection('reporting')->select(..)` | `db::query!(db::connection("reporting")?, "..").select().await?` |
| `DB::transaction(fn () => ..)`, `DB::beginTransaction()` | `db::transaction(async \|tx\| { .. }).await?`, `db::begin().await?` |
| `DB::listen(fn ($query) => ..)` | `db::listen(\|query\| { .. })` |
| `abort(404)` | `laravel::abort!(404)` |
| `abort(429, headers: [...])` | `laravel::abort(429).with_header(..)` |
| An exception's status | [`#[derive(Status)]`](errors.md#errors-with-their-own-status) with `#[status(402)]` on the error type, or `exceptions.status::<E>(402)` for another crate's type |
| An exception's `render()` | `exceptions.render(..)` |
| `ValidationException` | `validation::InvalidInput`, with Laravel Classic's JSON shape |
| `throw ValidationException::withMessages([...])` | `invalid!(field => "message")` |
| `Log::info('...', [...])` | `tracing::info!(field = .., "...")` |
| `Log::withContext([...])` | `laravel::context::add(..)`. Every line already has the request's ID, method, path, and route |
| `Context::add('tenant', $tenant)`, `get`, `addHidden` | `laravel::context::add("tenant", tenant)`, `get::<T>(..)`, `add_hidden` |
| `report($e)` | `laravel::report(error)` |
| `LOG_STACK=daily,stderr` | `LOG_CHANNEL=daily,stderr` |
| `LOG_LEVEL=notice`, `warning`, `critical`, `alert`, `emergency` | The closest level. `notice` is `info`, `warning` is `warn`, and the rest are `error` |
| A Sentry log channel | `with_logging(..)`, adding Sentry's `tracing` layer |
| An OpenTelemetry package | The `opentelemetry` feature, which reads the standard `OTEL_*` variables. Laravel Omega [traces](tracing.md) requests, commands, queries, cache operations, Redis commands, and outgoing requests without code of your own |
| `$exceptions->report(fn (Throwable $e) => ...)` | `exceptions.report_all(\|error\| ..)` |
| `withRouting(health: '/up')` | `routing.health("/up")` |
| `config/cors.php` | `config.cors`, in a config file |
| `$middleware->trustHosts()` | On by default outside `local` and `testing`, and configured with `middleware.trust_hosts([..])` |
| `@method('DELETE')` | A hidden `_method` field, as in Laravel Classic |
| `abort_if(...)` | `laravel::abort_if(..)?` |
| `findOrFail`, `firstOrFail` | `.or_abort(404)?` |
| `->withExceptions(...)` | `.with_exceptions(..)` |
| `$exceptions->render(fn (CardDeclined $e, Request $request) => ...)` | `exceptions.render(\|error: &CardDeclined, request, status\| ..)` |
| `$exceptions->dontFlash(['ssn'])` | `exceptions.dont_flash(["ssn"])` |
| `throw new RuntimeException('Checkout failed.', previous: $e)` | `error.context("checkout failed")`, which keeps the error's type and status |
| `$exceptions->shouldRenderJsonWhen(fn ($request) => $request->is('api/*'))` | Nothing, since `api` routes always expect JSON |
| `$request->session()->flash(...)`, `session()->flash(...)` | `session.flash(..)`, with a `Session` handler argument |
| `SessionHandlerInterface` | `laravel::session::SessionStore` |
| `$request->cookie(...)`, `$response->withCookie(...)`, `$response->withoutCookie(...)` | `request.cookie(..)`, `response.with_cookie(..)`, `response.without_cookie(..)` |
| `cookie('remember', '1', 60 * 24 * 30)`, `Cookie::forever(...)` | `Cookie::new("remember", "1").max_age(30.days())`, `.forever()` |
| `Crypt::encryptString(...)` | `laravel::crypt::encrypt_string(..)` |
| `once(fn () => ...)` | A [`#[laravel::once]`](context.md#memoizing-with-once) function, or `laravel::once(async \|\| { .. }).await` |
| `Inertia::render('Page', [...])`, `inertia('Page', [...])` | `inertia::render("Page", props! { .. })` |
| `Inertia::render(...)->flash('key', $value)`, `Inertia::flash(...)->render(...)`, `Inertia::flash(...)->back()` | [`inertia::render(..)?.flash("key", value)`](inertia.md#flash-data), `inertia.flash(..).render(..)`, `inertia.flash(..).back()` |
| `HandleInertiaRequests::share()` | `inertia::Middleware::share` |
| `view('users.index', [...])` and Blade | `view("users.index", data! { .. })`, with Jinja templates. See [Blade templates](#translation-blade) |
| `view(...)->with('key', $value)` | `data! { key => value }`, or `with_html` for markup |
| `new HtmlString($html)` | `with_html("name", Html::raw(html))` |
| `View::exists('users.index')` | `laravel::view::exists("users.index")` |
| `View::addExtension(...)` | `views.engine("ext", engine)` |
| `@vite([...])` | `{{ vite(...) }}`, in a view |
| `@csrf`, `csrf_token()` | `{{ csrf_field() }}` and `{{ csrf_token() }}` in a view, or `laravel::session::csrf_token()` in Rust |
| `View::share(...)` | `views.share(..)` in `with_views`, or `laravel::view::share(..)` for one request |
| `$this->mergeConfigFrom(...)` | A package's config section, with its defaults. Apps change a setting with `config.section_mut::<T>()` |
| `$this->loadViewsFrom(...)` | `app.views().namespace("courier", laravel::embed!("resources/views"))`, in a provider's `register` |
| `$this->publishes([... => public_path('vendor/courier')])` | `routing.assets("courier", laravel::embed!("public"))`, which serves the files from the binary, so there's nothing to publish |
| `$this->get('/')->assertOk()` | `app.get("/").await.assert_ok()` |
| `assertViewIs`, `assertViewHas`, `assertViewMissing` | `assert_view_is`, `assert_view_has`, `assert_view_missing` |
| `assertJsonCount(3)`, `assertJsonCount(3, 'data')` | `assert_json_count(3)`, `assert_json_count_at("data", 3)` |
| `assertInvalid(['name' => 'required'])` | `assert_invalid_messages(&[("name", "required")])` |
| `$this->withServerVariables(['REMOTE_ADDR' => '10.0.0.1'])` | `.with_ip([10, 0, 0, 1])` |
| `now()` | `laravel::now()`, which returns a `laravel::time::Zoned`. See [Dates and time](time.md) |
| `$this->travel(5)->minutes()`, `travelTo`, `freezeTime`, `travelBack` | `app.travel(5.minutes())`, `travel_to`, `freeze_time`, `travel_back` |
| `$this->withSession([...])`, `assertSessionHas`, `assertSessionMissing` | `.with_session(json!({ .. }))`, `assert_session_has(key, value)`, `assert_session_missing` |
| `$this->followingRedirects()->post(...)` | `app.post(..).follow_redirects().await` |
| `$this->withCookie(...)`, `withUnencryptedCookie(...)` | `.cookie(name, value)` |
| `assertCookie`, `assertCookieExpired` | `assert_cookie(name, value)`, `assert_cookie_expired(name)` |
| `Http::withToken($token)->get($url)` | `client::get(url).token(token).await?`, from `laravel::http::client` |
| `Http::post($url, [...])`, `Http::asForm()->post(...)` | `client::post(url).json(..)`, `.form(..)` |
| `Http::macro('github', fn () => Http::baseUrl(...))` | A function or service holding `client::base_url(..)`, started with `.get(..)` |
| `$response->throw()->json()` | `response.ensure_successful()?.json::<T>()?` |
| `Http::fake([...])`, `Http::assertSent(...)` | `client::fake().with(..)`, `http.assert_sent(..)` |
| `dd($value)` | `dbg!(value)` |

<a name="translation-blade"></a>
### Blade templates

Laravel Omega's [templates](templates.md) use Jinja syntax. Everything you display is escaped for HTML, as with Blade's `{{ }}`. There's no `@php`, so put logic in your handler and pass the results to the template.

| Blade | Laravel Omega |
| --- | --- |
| `{{ $name }}` | `{{ name }}` |
| `{!! $html !!}` | `{{ html\|safe }}` |
| `{{-- comment --}}` | `{# comment #}` |
| `{{ $active ? 'On' : 'Off' }}` | `{{ "On" if active else "Off" }}` |
| `@if`, `@elseif`, `@else`, `@endif` | `{% if %}`, `{% elif %}`, `{% else %}`, `{% endif %}` |
| `@unless` | `{% if not .. %}` |
| `@isset($user)` | `{% if user is defined and user is not none %}`, since `is defined` alone counts `None` as defined |
| `@foreach`, `@forelse`, `@empty` | `{% for %}`, with `{% else %}` for none |
| `@continue`, `@break` | `{% continue %}`, `{% break %}` |
| `$loop->iteration`, `$loop->index`, `$loop->first` | `loop.index`, `loop.index0`, `loop.first` |
| `@php $x = ...; @endphp` | `{% set x = ... %}` |
| `@extends('layouts.app')` | `{% extends "layouts.app" %}` |
| `@section`, `@yield` | `{% block %}`, in both the page and the layout |
| `@parent` | `{{ super() }}` |
| `@push`, `@stack` | No equivalent. Use blocks, which a page fills, or pass what a layout needs as data |
| `@include('partials.nav')` | `{% include "partials.nav" %}` |
| `@include('partials.nav', [...])` | `{% with .. %}{% include "partials.nav" %}{% endwith %}` |
| `@includeIf('partials.promo')` | `{% include "partials.promo" ignore missing %}` |
| `<x-button>` components | [Macros](templates.md#components-with-macros), with `{% call %}` for their slot |
| `$attributes->merge([...])` | `attributes(attrs).merge(...)` |
| `@class([...])` | A `class` list given to `attributes(..)` or `merge` |
| `@verbatim` | `{% raw %}` |
| `@viteReactRefresh` | `{{ vite_react_refresh() }}` |
| `@inertia`, `@inertiaHead` | `{{ inertia }}`, `{{ inertia_head }}`, in the Inertia root view |
| `$page` in the Inertia root view | `{{ page }}`, with its `component`, `props`, `url`, and `version` |
| `Js::from($data)` | `{{ data\|js }}` |
| `session('status')` | `{{ session("status") }}` |
| `url('/about')` | `{{ url("/about") }}` |
| `asset('vendor/courier/app.css')` | `{{ vendor_asset("courier", "app.css") }}` |
| `@dump($var)` | `{{ debug() }}` |
| `__('Welcome')`, `@lang` | Not available yet, and neither is Jinja's `{% trans %}` |

The [translation table](#the-translation-table) covers `@vite`, `@csrf`, `@error`, `@method`, `old`, and `route`, and [Views and templates](#differs-views) lists the template behavior that differs.

<a name="translation-carbon"></a>
### Carbon dates

Laravel Omega uses [Jiff](time.md) for dates. A `Zoned` is like a Carbon instance, a `Timestamp` is like a Unix timestamp, and a `civil::Date` is a calendar date without a time, like `Carbon::parse('2026-10-05')->startOfDay()`. Jiff's dates are always immutable, like `CarbonImmutable`, so each method returns a new date. The `Dates` trait, in the prelude, adds Carbon's everyday methods to `Zoned`, `Timestamp`, and `civil::Date`.

| Carbon | Laravel Omega |
| --- | --- |
| `->addDays(3)`, `->subWeek()` | `.plus(3.days())`, `.minus(1.week())` |
| `->addMonthNoOverflow()` | `.plus(1.month())`, since months never overflow |
| `->startOfDay()`, `->endOfMonth()` | `.start_of_day()?`, `.last_of_month()?` |
| `->diffInDays($other)` | `.diff_in_days(&other)` |
| `->diffForHumans()` | `.for_humans()`, or `{{ date\|for_humans }}` in a view |
| `->isPast()`, `->isFuture()`, `->isToday()` | `.is_past()`, `.is_future()`, `.is_today()` |
| `->isWeekend()`, `->isSameDay($other)`, `->between($a, $b)` | `.is_weekend()`, `.is_same_day(&other)`, `.is_between(&a, &b)` |
| `->format('F j, Y')` | `.format("%B %-d, %Y")` |
| `Carbon::today()` | `laravel::time::today()` |
| `->setTimezone('Asia/Tokyo')` | `.in_tz("Asia/Tokyo")?` |
| `Carbon::parse('2026-10-05')` | `"2026-10-05".parse::<civil::Date>()?` |
| `->timestamp` | `.timestamp().as_second()` |

The translation table covers `now()` and time travel in tests. Formatting and the app timezone differ, as [Views and templates](#differs-views) and [Services, `once`, and testing](#differs-services) describe.

<a name="behavior-that-differs"></a>
## Behavior that differs

The tables below list what to watch for when you move an application over.

<a name="differs-configuration"></a>
### Configuration and the environment

| Laravel Classic | Laravel Omega |
| --- | --- |
| The default session driver is `database` | `cookie`, which needs no table. The `database` driver works once you [create its table](session.md#the-database-session-table) |
| The in-memory session and cache drivers are named `array` | They're named `memory`, as in `SESSION_DRIVER=memory` and `CACHE_STORE=memory` |
| Database connections use individual `DB_HOST`, `DB_DATABASE`, and credential settings, or `DB_URL` | Each named connection has a SQLx URL or SQLx's typed options. `DB_CONNECTION` and `DATABASE_URL`, not `DB_URL`, configure the default |
| Connection lookup and query results are dynamically typed | Lookup is driver-neutral and decodes primitive values by default. `default_connection_for` and `typed` give typed SQLx access |
| Logs go to `storage/logs/laravel.log` at `debug` | Logs go to standard error at `info`. `LOG_CHANNEL` lists channels, such as `daily,stderr`, instead of naming a `stack` |
| Daily files are named `laravel-2026-10-05.log` | `laravel.2026-10-05.log` |
| A log file that can't be written fails the request that logs | It stops every command, including `serve`, from starting |
| `yes`, `on`, `no`, and `off` are plain strings | They're booleans, as are `1` and `0` |
| `.env` replaces only `${NAME}` and keeps any other `$` | `.env` also replaces `$NAME` in unquoted and double-quoted values, so single-quote a value that contains `$`, such as a password |
| `APP_NAME=` is an empty string | An empty value is no value, like `null` and `empty`, so the default applies |
| `.env.testing` is read when `APP_ENV=testing`, and `--env` picks another file | Startup reads only `.env` in the working directory. The skeleton's tests build their own environment |
| A broken setting fails when it's used | A broken setting or route stops the application and every command, including `key:generate`, from starting. A missing or invalid `APP_KEY` fails only what needs encryption |
| The session cookie is named `Str::slug(APP_NAME)` followed by `-session`, as in `laravel-session` | It's the app's name as `slug_with("_")`, without letters outside ASCII, followed by `_session`, as in `laravel_session` |
| Cookies are `Secure` when the request is HTTPS, unless `SESSION_SECURE_COOKIE` says otherwise | They're `Secure` when `APP_URL` is `https://`, unless `SESSION_SECURE_COOKIE` says otherwise |
| CORS also covers `sanctum/csrf-cookie`, sends `Max-Age: 0`, and answers preflights with `204` | CORS covers only `api/*`, sends no `Max-Age`, and answers preflights with `200` |
| CORS origin patterns match anywhere in the origin, unless they say otherwise, so `example\.com` also allows `https://example.com.attacker.dev` | They match the whole origin, as if wrapped in `^` and `$` |
| Inertia's SSR is on by default, with `INERTIA_SSR_ENABLED` | It's off by default, with `INERTIA_SSR` |

<a name="differs-database"></a>
### Database connections

Read and write routing, sticky reads, zero-row updates, and sticky state after a rollback work as they do in Laravel Classic, and the [database guide](database.md) explains the API. These differ:

| Laravel Classic | Laravel Omega |
| --- | --- |
| New applications default to SQLite, and every bundled driver is available | New applications default to PostgreSQL. Each driver is a Cargo feature, and none is on by default, so a build skips the drivers an application doesn't use. The skeleton enables `database-postgres`. Add `database-sqlite` or `database-mysql` for the other drivers |
| Sticky and forced-write flags live on a mutable connection object | They're scoped to one request, command, or application scope, per logical connection, so shared pools never leak them between requests |
| Queries through a connection join its active transaction automatically | They do too. A query from a `task::spawn` task returns an error instead, and `task::background` work runs outside the transaction |
| `cursor()` inside a transaction streams through PDO, which buffers MySQL results | On PostgreSQL it fetches 1000 rows at a time, so a callback can query between batches. On MySQL and SQLite it holds the transaction's connection, so other queries fail until it finishes |
| Cache locks join the open transaction unless `lock_connection` is set | On PostgreSQL and MySQL, cache locks run outside the transaction, so other processes see them straight away. On SQLite they join the transaction, as in Laravel Classic |
| `statement` marks the connection modified after PDO prepares and binds, before execution | SQLx prepares and executes in one step, so Laravel Omega marks the connection after acquiring it and encoding values. A server preparation failure can enable sticky reads too |
| Lost-connection handling may replay a query, including a write | Acquiring a connection can fail over, and `.retry_on_lost_connection()` allows one replay of an idempotent, non-streaming query outside transactions. Beginning a root transaction can reconnect once. An ambiguous commit is never replayed |
| `purge` disconnects the cached connection object | `purge` gives future lookups a new identity, while handles and transactions already held stay usable. The old pools close once those are dropped. Disconnecting and reconnecting retire the identity's pools without canceling checked-out transactions |
| A cached PDO holds one successful read or write host | A writer pool group caches its working host, and the reader host is chosen once per scope. Capacity and acquisition timeout apply to each host's pool |
| `name::read` aliases can also send writes and transactions to a replica | Names are literal. Use a query's explicit writer override or native pool access instead. Normal writes and transactions always use the writer |
| An inner commit only decrements the transaction depth | An inner commit releases its SQLx savepoint, and only the outer commit makes data durable |
| The transaction helper takes an ordinary synchronous callback | The callback is an async closure, `async \|tx\| { ... }`, which borrows the transaction across awaits |
| `DB::transaction($callback, attempts: 3)` retries the synchronous callback | `transaction_with_attempts(3, callback)` builds a new future for each attempt, retrying the whole callback, and recognizes concurrency errors by driver code rather than by message |
| After-commit callbacks attach to the manager's last pending transaction | `db::after_commit` attaches to the current task's innermost transaction, so concurrent branches never take each other's callbacks. Manual transactions use `tx.scope` or `tx.after_commit` |
| A transaction started inside another on the same connection becomes a savepoint | It does too, and `transaction_with_attempts` there runs once without retries. On another connection, it starts a separate transaction with its own callbacks and retries |
| Callback exceptions propagate after commit | A failing callback returns an `AfterCommitError`. The data is already committed, and the transaction is never retried |
| PDO connection state follows transaction depth | Laravel Omega holds the physical connection and uses SQLx's transaction manager. An InnoDB deadlock invalidates every savepoint, so Laravel Omega discards the connection and returns the deadlock, rather than masking it with savepoint cleanup errors |
| Connectors apply Laravel Classic's SQL modes, isolation level, timezone, and SQLite pragmas | SQLx's defaults stand unless you configure them, with native SQLx builders and ordered `initialize` SQL that runs on each new physical connection. For example, SQLite foreign keys stay off unless you enable them |
| Connections keep query logs and a cumulative duration, with threshold handlers | Listeners see each query's metadata and timing. Your own tooling keeps history and totals. Bindings are redacted unless disclosed with `bind_visible` |
| `DB::afterRollBack` registers callbacks that run when a transaction rolls back | There are no rollback callbacks. Clean up where the transaction returns its error, and give locks and claims an expiry |

<a name="differs-migrations"></a>
### Migrations

Migrations run in file name order, in batches, and record themselves in a `migrations` table with the same columns as Laravel Classic's. An application ported with the same migration names can take over an existing database. The [migrations guide](migrations.md) explains the API. These differ:

| Laravel Classic | Laravel Omega |
| --- | --- |
| A migration is a class with `up` and `down` methods, loaded from `database/migrations` when it runs | A migration is a Rust file with one `migrate` function. `migrations!` compiles the directory into the binary, and the skeleton's `build.rs` rebuilds it when you add a file |
| `down` methods, `migrate:rollback`, `migrate:reset`, and `migrate:refresh` undo migrations | Migrations only run forward. To undo a change, add a new migration. To rebuild a development database, run `migrate:fresh`. A file that defines `up` or `down` is a compile error that names the fix |
| `migrate --step` gives each migration its own batch, so rollbacks undo them one at a time | There's no `--step`. Each `migrate` run records its migrations in one new batch, which `migrate:status` shows |
| `$withinTransaction = false` opts a migration out of its transaction | The function's parameter decides. `&mut AnyTransaction<'_>` runs in a transaction and `&AnyConnection` runs without one |
| The migrator records a migration after its transaction commits | The record is written in the migration's transaction, so they commit or roll back together |
| Migrations on MySQL don't run in a transaction | They do, so a migration without DDL rolls back as a whole. A DDL statement still commits the transaction, as it does in Laravel Classic |
| `migrate:status` shows whether each migration ran, and its batch | It also flags pending migrations older than one that has run, and recorded migrations the application no longer includes |
| A migration's `$connection` property picks its connection | `--database` picks the connection for a whole run, and makes it the default while migrations run |
| `migrate:fresh --drop-views --drop-types` drops views and PostgreSQL types too | `migrate:fresh` drops tables, and on PostgreSQL the views that depend on them. It has no `--drop-views` or `--drop-types` |
| `migrate` offers to create a missing SQLite file | Add `?mode=rwc` to a SQLite URL, and the file is created on first use. `migrate` offers to create missing PostgreSQL and MySQL databases, as Laravel Classic does |
| `make:migration --create` and `--table` start the migration with a `Schema::create` or `Schema::table` call | `make:migration` always creates an empty migration |
| `migrate:install`, `schema:dump`, `--pretend`, `--seed`, `--path`, and `--isolated` | None of these exist. `migrate` creates the `migrations` table. Run `migrate` from one server per deploy |
| `DB::prohibitDestructiveCommands()` blocks commands in production | `migrate` and `migrate:fresh` ask for confirmation in production, and `--force` skips the question |
| The `RefreshDatabase` trait runs `migrate:fresh` once per test process, then wraps each test in a transaction. Parallel tests use a database for each worker | `refresh_database()` gives each test that runs at the same time a database of its own, and rebuilds it only when the migrations change or a test committed to it. It creates a missing database, and wraps every connection that the application defines in a transaction, not only the default one |
| `DatabaseMigrations` and `DatabaseTruncation` rebuild or empty the database after each test | They don't exist. Use `refresh_database()` |

<a name="differs-cache"></a>
### Cache

The [cache](cache.md) keeps Laravel Classic's named stores, `CACHE_STORE`, `CACHE_PREFIX`, the `DB_CACHE_*` variables, and the familiar repository methods. These differ:

| Laravel Classic | Laravel Omega |
| --- | --- |
| The default store is `database` | `memory`, which needs no table. The database cache table has no migration yet, so create it from the [schema](cache.md#the-database-cache-table) |
| The default `CACHE_PREFIX` is `Str::slug(APP_NAME)` followed by `-cache-`, as in `laravel-cache-` | It's the app's name as `slug_with("_")`, without letters outside ASCII, followed by `_cache_`, as in `laravel_cache_` |
| The `array` driver keeps values in a PHP array for one request, unserialized by default | The `memory` driver keeps them as JSON for as long as the application runs, so it caches across requests within one process |
| Values are PHP-serialized | Values are JSON, through Serde. Reading a value as another type is an error, not a miss |
| `null` means a miss, so `remember` runs again for a `null` result | `None` is cached like any other value |
| TTLs are seconds, a `DateTime`, or `null` for forever, and `forever` and `rememberForever` store values without one | Every value has a lifetime, a span like `5.minutes()` or a `Duration`. There's no `forever` or `remember_forever`, so give long-lived values a long lifetime |
| Incrementing a missing key creates it, without an expiry, in some stores, and fails in others | `increment` never creates a key, in any store. `increment_or_add(key, by, lifetime)` creates it with a lifetime |
| Expired database cache rows that are never read again stay in the table. A lottery cleans up only expired locks | The `database` store prunes expired values and locks in the background, once an hour across all servers, and `cache:prune` prunes them on demand |
| The database store's counters lock the row in a transaction | Counters compare-and-swap without a transaction, so they never hold a row lock |
| `Cache::lock('foo')` with no seconds holds the lock until it's released | A lock's lifetime is required, and zero is an error |
| `$lock->get()`, and `$lock->get($callback)` | `lock.acquire()`, and `lock.get(callback)`, which returns `None` when the lock is held |
| `$lock->block(5, $callback)` | `lock.block(wait).get(callback)`. Await `lock.block(wait)` alone to take the lock |
| An uncaught `LockTimeoutException` is a reported `500` | An uncaught `LockTimeout` is an unreported `423 Locked`, with a message for the user |
| The database store lets a lock's owner acquire it again | No store does. Extend a held lock with `refresh` |
| `Cache::flexible` defers its refresh until after the response | The refresh starts on a background task right away, without delaying the response |
| `Cache::many(['a', 'b'])` returns values keyed by key | `cache::many(["a", "b"])` returns them in the keys' order |
| `CacheHit`, `CacheMissed`, `KeyWritten`, `KeyForgotten`, and the other cache events | A `debug` [log line](cache.md#logging) for each read, write, removal, and flush, with the store, key, and duration but not the value. A failed operation returns its error |
| `Cache::extend('mongo', fn ($app, $config) => ...)` with an array of settings | `app.cache().extend("mongo", async \|app, definition\| { .. })`, registered like session drivers. A store's own settings are the driver's type, read with `definition.settings::<T>()`, and factories run on the store's first operation |
| `Cache::memo()` forgets a value written through the memoized repository, but not one written through `Cache::put` | Any write to the store forgets the memoized value, so a request always reads its own writes |
| The `null` cache driver keeps nothing | The driver and its store are named `discard`, so `CACHE_STORE=discard` selects it. A `null` value counts as unset for every environment variable |
| `CACHE_STORE` can name the `array` or `file` store | Neither store exists, so naming one stops the application from starting |
| A `failover` store whose stores aren't defined fails on first use | Unknown stores, and failover stores that lead back to themselves, stop the application from starting |
| A `failover` store tries each store in order on every operation | A store that fails is skipped for 10 seconds, so an outage costs one timeout every 10 seconds. An error about the value, such as incrementing text, doesn't fail over |
| Tags, `funnel`, `withoutOverlapping`, and file, Memcached, and DynamoDB stores | Not yet implemented |

<a name="differs-storage"></a>
### File storage

[File storage](filesystem.md) supports local and S3-compatible disks. Read-through disks follow Laravel Classic's rules for choosing a disk, copying fallback reads to the primary, and deleting files from both disks.

| Laravel Classic | Laravel Omega |
| --- | --- |
| Flysystem adapters, including FTP and SFTP | Local and S3-compatible disks only. S3 requires the `s3` Cargo feature |
| `Storage` facade | `laravel::storage`, named `Disk` handles, and an injectable `StorageManager` |
| Writes may return `false`, depending on `throw`, and a missing file is a `FileNotFoundException` | Operations return `laravel::Result`. A missing file is a `storage::NotFound` error and an invalid path a `storage::InvalidPath`, both reported server errors unless you match them with `is`. File responses of a missing file are a `404` |
| Object visibility and ACL methods | No visibility API. Bucket policy controls S3 access. Local disks serve files publicly or through signed URLs. Files on public local disks are `0644` and files on other local disks are `0600`, regardless of the umask |
| `Storage::fake` builds unsigned temporary URLs with an `expiration` parameter | Fakes of disks without a mount build unsigned URLs with `expires` and `operation` parameters, under the disk's name |
| `storage:link` publishes local files | Configurable URL paths serve files without symlinks. Signed URLs permit either a download or an upload, never both |
| `get` reads the whole object | `get` reads at most 8 MiB by default. `get_with_limit` accepts a different limit, and `read_stream` avoids loading the whole file into memory |
| `files` returns a collected list | Listings return streams that can fail while being read. S3 results arrive one page at a time |
| Paths are normalized by Flysystem | Disk keys reject absolute paths, parent traversal, backslashes, and the reserved `.omega-storage-` prefix |
| `Storage::fake` replaces a resolved disk | Fakes must be installed before disk handles are resolved. Each application has separate temporary disks |

Moving a file between buckets copies it first, then deletes the original. If deletion fails, both copies can remain.

<a name="differs-redis"></a>
### Redis

[Redis](redis.md) keeps Laravel Classic's named connections, its `default` and `cache` connections, and the `REDIS_URL`, `REDIS_DB`, and `REDIS_CACHE_DB` variables. After a lost connection, including a `READONLY` reply from a primary that a failover demoted, safe commands such as `GET` run once more, as they do with PhpRedis. These differ:

| Laravel Classic | Laravel Omega |
| --- | --- |
| Redis settings live in `database.redis` | They're a section of their own, `config.redis`, and connections need the `redis` Cargo feature |
| `REDIS_HOST`, `REDIS_PORT`, `REDIS_USERNAME`, `REDIS_PASSWORD`, and the `scheme` option | One URL per connection, in `REDIS_URL`, holds the scheme, credentials, host, and port |
| `REDIS_PREFIX` prefixes every key, with `laravel-database-` by default | Laravel Omega writes keys exactly as given, because the client can't tell which arguments of a command are keys. The cache keeps its own prefix. When several applications share a server, give each its own database or prefix your keys |
| `REDIS_CLIENT` chooses PhpRedis or Predis | There's one client, the `redis` crate |
| PhpRedis serializers and compression | Values are strings. Serialize structured values with Serde |
| Commands are dynamic methods on the facade | The `Commands` trait has a typed method for each command, with a fixed return type. `connection.command("NAME").arg(..)` runs any other command |
| `Redis::pipeline` and `Redis::transaction` return an array of results | `pipeline` and `transaction` decode the results into the type you give them, such as a tuple. Write `let () =` when you don't need them |
| `Redis::publish` sends the string you give it, so you `json_encode` other values yourself | `publish` sends strings, numbers and booleans as they are, and structs and collections as JSON, which `message.json()` reads |
| `Redis::eval($script, $numberOfKeys, ...$arguments)` | `eval` takes keys with `key` and other values with `arg`, so you never count the keys |
| `Redis::subscribe` takes a callback and blocks | `subscribe` returns a stream of `Message` values, on a connection of its own |
| A subscription throws an exception when its connection drops | A subscription reconnects and subscribes again for up to 30 seconds. If it can't, its stream ends |
| Each PHP process has its own connection, so blocking commands such as `BLPOP` run on it | Every request shares one connection per name, so blocking commands and `WATCH` run on a `dedicated()` connection |
| The `max_retries` and `backoff_*` settings control reconnecting | Reconnecting tries three times, waiting up to a second between attempts, and isn't configurable |
| Predis can shard keys across servers on the client | Only Redis Cluster spreads keys across servers |
| `CommandExecuted` events | A `debug` [log line](logging.md#framework-log-lines) for each command and pipeline, with the connection, command name, and duration but not the arguments |
| `Redis::funnel` and `Redis::throttle` | Not yet implemented |

<a name="differs-http-client"></a>
### HTTP client

The [HTTP client](http-client.md) keeps Laravel Classic's request methods, retries, and fakes, as a builder you await:

| Laravel Classic | Laravel Omega |
| --- | --- |
| Options come before the verb: `Http::withToken($t)->post($url, $data)` | The verb comes first, as in test requests: `client::post(url).token(t).json(data).await?`. A request without a URL is a template for others |
| `post`, `put`, and `patch` take the data, sent as JSON unless `asForm` | Bodies are explicit, with `json`, `form`, or `body`, and query parameters use `query` |
| Booleans in query parameters and form bodies are sent as `1` and `0` | They're sent as `true` and `false`. Send `1` and `0` as numbers where an API expects them |
| `timeout(3)` and `retry(3, 100)` take seconds and milliseconds, and `retry([100, 200])` lists the waits | `timeout(3.seconds())` and `retry(3, 100.milliseconds())` take spans or a `Duration`, and `Backoff::exponential(..)` grows the waits |
| `throw()` fails on `4xx` and `5xx` responses | `ensure_successful()`, named like the process method, fails on any status outside `2xx` |
| `ConnectionException` and `RequestException` | One `Error` enum with the variants `Connection`, `Status`, `Decode`, and `Invalid`. `Status` holds the response |
| `RequestException` messages show the start of the body, 120 characters by default | The same, plus the URL without its query string. The length is fixed |
| Each response check has a method: `notFound()`, `tooManyRequests()` | Compare the status, as in `response.status() == 404`. `successful`, `failed`, `client_error`, `server_error`, and `redirect` remain |
| `$response['name']` | `response.json::<Value>()?["name"]`, or decode into your own type |
| Faked requests sleep between retries, unless `Sleep` is faked | Faked requests never wait between retries |
| Once faked, unmatched URLs reach the network unless `preventStrayRequests` is called | Unmatched URLs get an empty `200`, as unmatched faked processes get empty results. `prevent_stray_requests()` fails them, and `allow_stray_requests` lets chosen URLs reach the network |
| `Http::fake()` lasts until the test ends | A fake lasts while its handle is alive, and belongs to one application |
| `Http::response(...)`, `Http::sequence()`, `Http::failedConnection()` | `client::response()`, `client::sequence()`, `client::failed_connection()`. A fake can also be a status number, a string, a JSON value, or a closure |
| `Http::pool`, `Http::batch` | `task::try_join!`, or a stream's `buffered(n)` |
| `RequestSending`, `ResponseReceived`, and `ConnectionFailed` events | A `debug` log line and tracing span for each request, and the client's `before_sending` and `after_response` hooks |
| `withUrlParameters([...])` with RFC 6570 templates | `url_parameters(..)` with `{name}`, encoded as one path segment, and `{+name}`, inserted as it is. Other template forms aren't supported, and a missing value or an empty, `.`, or `..` segment is an error |
| A Guzzle `stream` option and `toPsrResponse()->getBody()` to read a body as it arrives | `.stream()` returns a `StreamedResponse` with `chunks()` and parsed server-sent `events()`. Its timeout limits each wait, not the whole stream |
| `attach($name, $contents, $filename, $headers)`, with contents or a stream resource | `attach(name, Attachment::from_data(contents, file_name))`, `Attachment::from_path(path)` to stream from disk, or a received file as it is, like mail attachments' `fromData` and `fromPath`. The test client's `attach` takes the same `Attachment`. `named` and `mime` replace `as` and `withMime`, and there are no per-file headers |
| `withBody($contents, 'image/jpeg')` with a stream resource | `body(contents, "image/jpeg")`, or `body_file(path, "image/jpeg")` to stream from disk |
| `$request->hasFile('photo', ...)` in assertions | `request.has_file("photo", "taylor.png")`, and `files()` for each file's contents |
| Guzzle options and middleware, `withoutRedirecting`, and TLS options | `configure_transport` on a client or pending request configures reqwest's builder, including redirect policy, certificates, and proxies. Explicit clients can send requests with their own connection pools, and still use application fakes. Request hooks inspect the resolved URL, method, configured headers, and buffered body |
| `connectTimeout` per request, cookies, `sink`, and digest authentication | No dedicated helpers. You set `connect_timeout` on the client, and you can write streamed chunks to a file |

<a name="differs-routing"></a>
### Routing and URLs

| Laravel Classic | Laravel Omega |
| --- | --- |
| The fallback route answers `GET` requests only | It answers every method |
| Routes match in registration order, so an earlier `/users/{user}` hides `/users/create` | The most specific route matches, whatever the order. Static segments beat parameters, and domain routes beat routes on any host |
| `where` constraints restrict route matching | Not yet. A parameter that doesn't parse into its `Params` type is a `404` |
| Implicit route model binding resolves `Post $post` from `{post}` | Implement [`RouteModel`](routing.md#records-in-route-parameters) for the type, and take `Bound<Post>`. Each request finds a record once. Scoped bindings and `{post:slug}` aren't built yet |
| `route()` can be relative | URLs from `route()` are always absolute |
| Positional parameters without a placeholder are added to the query string | They're an error, since the link would be wrong. Pass query parameters by name |
| Query strings encode spaces as `%20`, and parameters keep `/` and `@` | Spaces are `+`, and `/` and `@` in a parameter are encoded |
| A parameter of `.` or `..` stays as it is, so browsers resolve it away | It's encoded as `%2E` or `%2E%2E`, so the link reaches its route |
| Signed URLs can be relative, and their parameters are sorted | They're absolute, with parameters in the order given. When both applications share an `APP_KEY`, absolute links that Laravel Classic signs validate here, and the other way around |
| Optional route parameters can have defaults on handler arguments | Trailing whole segments are optional. Handlers use `Option` fields or `Params<Option<T>>` and choose defaults in Rust |
| Domain placeholders can appear within a host label | Domain parameters capture whole labels, and the host pattern has no scheme or port |
| URL parameter defaults can be set for the request | Domain parameters must be given explicitly when generating a URL |
| Every signature failure says "Invalid signature." | An expired link says "This link has expired." |

<a name="differs-requests"></a>
### Requests and input

| Laravel Classic | Laravel Omega |
| --- | --- |
| `$file->store('avatars')` saves an upload to a disk | `avatar.store("avatars").await?` saves to the default disk. `.disk("public")` selects another disk before awaiting |
| Invalid input in a form redirects back with its errors and old input | So does any `InvalidInput`, whether from [`Valid<T>`](validation.md), `request.validate()`, `request.parse()`, or the handler itself. JSON requests get the same `422` JSON as in Laravel Classic |
| A body that isn't valid JSON is ignored | It's a `400`. Laravel Omega parses `application/json` and `+json` media types as JSON |
| A JSON body that's a list or a single value is input, keyed `0`, `1`, … | It isn't input. Read it with `request.json::<T>()?` |
| `items[0][name]` is an array | It's an object keyed `"0"` |
| `filled([])` is true, and `only` and `except` take dot paths | `filled([])` is false, and `only` and `except` take top-level names |
| `withInput()` flashes every field, and only the exception handler applies `dontFlash` | `Redirect::with_input` leaves out passwords and the `dont_flash` fields too |

<a name="differs-responses"></a>
### Responses and errors

| Laravel Classic | Laravel Omega |
| --- | --- |
| A returned string is `text/html` | It's `text/plain`. Return `Html` for markup |
| `php.ini` limits time and body size, with `post_max_size` and `upload_max_filesize` | Every route has a 30 second timeout (`503`). A body over its `LimitBody`, 2 MB, or a multipart form over its `LimitUploads`, 16 MB, is a `413`. Each is configurable per route |
| HTTP exceptions, even `abort(500)`, and expected types such as validation and authorization failures are never reported, but other exceptions are | Server error statuses are reported and other statuses, such as client errors, aren't, whatever the error's type |
| `Context` values are a log record's `extra` | They're a JSON line's `context`, and follow the message's fields in text |
| `Context` has stacks, counters, `remember`, and `scope`, and travels with queued jobs | It has `add`, `get`, `has`, `forget`, and `all`, and hidden twins of `add`, `get`, and `forget`, for the request or scope. Its values, hidden ones included, travel with queued jobs |
| An error page's message is the status's ("Not Found"), and `abort(404)` JSON has an empty message | A client error's page shows its message, and its JSON message is "Not Found". A server error's message is hidden, in JSON too |
| A `419` page reads "Page Expired" | It reads "CSRF token mismatch.", as the JSON does in both |
| `response()->file()` of a missing file is a `500` | It's a `404` |
| An event stream stops when an event fails | The failing event is reported and skipped, and the stream carries on |
| `/up` is a route, through global middleware, answering `500` when a `DiagnosingHealth` listener fails | It's answered before any middleware, with a `503` page when the application can't boot |

<a name="differs-sessions"></a>
### Sessions, cookies, and CSRF

| Laravel Classic | Laravel Omega |
| --- | --- |
| Cookies can be queued independently of the returned response | Attach cookies to the response with `with_cookie` or `without_cookie`. A discarded response sends none. Outside `web`, cookies are unencrypted |
| CSRF protection is off in tests | It's on. The test client sends requests as the same origin, so they pass |
| `invalidate()` leaves the session without a CSRF token until `regenerateToken()` | It generates a new one |
| `flush()` removes the CSRF token too, so the response's `XSRF-TOKEN` cookie is empty | `flush()` keeps the CSRF token |
| `Route::block()` makes a route wait for other requests on the same session | There's no `block`. Overlapping requests on one session each save the whole session, and the last to finish wins. See [concurrent requests](session.md#concurrent-requests) |
| `regenerate()` keeps the old ID's stored session until `regenerate(true)` or garbage collection | `regenerate()` always destroys it, as logging in does in Laravel Classic |
| The `cookie` driver keeps the session ID in the session cookie and the data in a second cookie, named by the ID | The session cookie holds both, so cookie sessions can't be shared with a Laravel Classic application. Other drivers' session cookies can |
| The `redis` driver keeps sessions through the `redis` cache store, PHP-serialized, under `REDIS_PREFIX` and the cache prefix, and `SESSION_STORE` can pick another store | It keeps the JSON payload directly on `SESSION_CONNECTION`, under the cache prefix alone, so Redis sessions can't be shared with a Laravel Classic application. There's no `SESSION_STORE` |
| The `sessions` table's `payload` is base64 and its `last_activity` an `INTEGER` | The `payload` is the JSON as it is, and `last_activity` is a `BIGINT`, so it lasts past 2038. Payloads are JSON rather than PHP's `serialize`, so a table can't be shared with a Laravel Classic application. |

<a name="differs-encryption"></a>
### Encryption

Laravel Omega's encrypted payloads match Laravel Classic's `Crypt`. When both applications share an `APP_KEY`, a string that one encrypts decrypts in the other.

| Laravel Classic | Laravel Omega |
| --- | --- |
| `Crypt::encrypt` serializes values other than strings with PHP's `serialize` | [`encrypt`](encryption.md#encrypting-other-types) serializes them as JSON, so only strings are interchangeable |

<a name="differs-authentication"></a>
### Authentication

| Laravel Classic | Laravel Omega |
| --- | --- |
| `session`, `token`, and request guards, with `eloquent` and `database` user providers | One session guard and any number of [request guards](authentication.md#request-guards). The session guard finds users through a [`UserProvider`](authentication.md#your-user-provider) that you implement. There's no `token` guard, and no second session guard for `Auth::guard('admin')`. Give administrators a role instead |
| `attempt` takes an array of credentials and returns `false` on failure | `attempt` takes the login and the password. On failure, it returns a validation error on `email`. Put conditions that only keep users from logging in, such as the current tenant, in `find_for_login`. Put conditions that also end existing logins, such as a suspended account, in [`find`](authentication.md#your-user-provider) too. [`validate`](authentication.md#handling-a-failed-login-yourself) returns `None` instead, for handling failure yourself |
| A password change logs out other sessions only with the `AuthenticateSession` middleware, or `logoutOtherDevices` | Every session and remember cookie checks a fingerprint of the password hash, so any new hash logs out the user's other sessions. `update_password` keeps the current one. To [log out other devices](authentication.md#logging-out-other-devices), pass `update_password` the current password. A login that [rehashes the password](hashing.md#determining-if-a-password-needs-to-be-rehashed), such as after you raise `BCRYPT_ROUNDS`, also logs out the user's other devices, once |
| Policies, `$user->can('update', $post)`, and `Gate::authorize` | [Policies](authorization.md) are `impl` blocks marked `#[policy]`. You check one by passing the method, as in `user.can(PostPolicy::update, &post)` or `user.authorize(PostPolicy::update, &post)`, so a misspelled ability doesn't compile. There's no registration or discovery. Extra arguments go in a tuple. `Access` replaces `Illuminate\Auth\Access\Response` |
| Gates, `Gate::before`, `inspect`, `any`, and `allowIf` | Not built. Put an ability without a model in a policy of its own, such as `AdminPolicy::view_dashboard`, and an administrator bypass in each policy's `before`. Use `abort_unless` for a one-off check |
| The `can` middleware and `@can` | Check abilities in the handler, or name the policy method on a form type with `#[validate(authorize(PostPolicy::update, route("post")))]`. Pass abilities to templates and Inertia pages as booleans, from `can` |
| `logout` cycles the remember token only when the user has one, and the controller invalidates the session and regenerates its token | `logout` always gives a new remember token, and invalidates the session itself |
| The remember cookie is `remember_web_<hash>`, and the session stores the user under `login_web_<hash>` | The remember cookie is `remember_web`, and the session stores the user under `_auth.web`. Their contents differ too, so a Laravel Classic application and a Laravel Omega application don't share logins |
| Reset tokens live in the `password_reset_tokens` table, or in the cache, as bcrypt hashes | Reset tokens live in the cache's default store, as HMACs keyed with the application key. There's no table. See [resetting passwords](authentication.md#resetting-passwords) |
| `sendResetLink` reports "We can't find a user with that email address." for an unknown email, and "Please wait before retrying." within the throttle window | `send_reset_link` returns the same result for every email and every request, so the response's content doesn't reveal who has an account |
| `reset` reports "We can't find a user with that email address." for an unknown email | `reset` reports "This password reset token is invalid." for an unknown email too |
| The reset callback saves the password and cycles the remember token | `reset` saves the password and deletes the user's stored sessions itself. It doesn't cycle the remember token, because the password fingerprint already logs out old remember cookies |
| The `MustVerifyEmail` contract and trait on the model, which saves `email_verified_at` itself | `#[derive(MustVerifyEmail)]` on your user type reads the fields and turns verification on, and your provider saves the verification in [`mark_email_as_verified`](authentication.md#setting-up-verification) |
| The `Registered` event's listener sends the `VerifyEmail` notification | Call [`verification.send_link(&user)`](authentication.md#sending-verification-links) where the user signs up. The email is a `VerificationEmail` mailable, not a notification |
| The `signed` middleware and `EmailVerificationRequest::fulfill` on the `verification.verify` route | [`verification.verify()`](authentication.md#verifying-the-email) checks the signature itself, so the route needs no `ValidateSignature` |
| `Login`, `Logout`, `Failed`, `PasswordReset`, and other authentication events | Not yet |

<a name="differs-middleware"></a>
### Middleware and proxies

| Laravel Classic | Laravel Omega |
| --- | --- |
| `TrustHosts` is off unless you call `trustHosts()`, takes regular expressions, and keeps `APP_URL`'s subdomains | It's on outside `local` and `testing`, takes names and `*.` patterns, and the hosts you list replace `APP_URL`'s |
| `$middleware->replace(..)` replaces global middleware | It replaces the middleware in every group |
| Every proxy is trusted at `*.on-forge.com` and `*.on-vapor.com` | Only on Laravel Cloud, unless you say which proxies to trust |
| Untrusted `X-Forwarded-*` headers are ignored but readable, and `X-Forwarded-Port` and `-Prefix` shape URLs | They're removed, and only the host and scheme shape URLs |
| `TrimStrings::except` takes wildcards, and trimming removes invisible characters too | It takes exact paths, and trimming removes only whitespace |

<a name="differs-rate-limiting"></a>
### Rate limiting

[Rate limiting](rate-limiting.md) keeps the `X-RateLimit-*` and `Retry-After` headers. These differ:

| Laravel Classic | Laravel Omega |
| --- | --- |
| `throttle:60,1` | `.middleware(Throttle::new(Limit::per_minute(60)))` |
| `RateLimiter::for('api', fn ($request) => ..)` and `throttle:api` | A `#[middleware]` function that builds a `Throttle` and calls its `handle` method |
| `throttle:60,1,uploads`, with a prefix | `Throttle::new(Limit::per_minute(60)).bucket("uploads")` |
| `Limit::perMinute(60)->by($request->user()->team_id)` | `Throttle::new(Limit::per_minute(60)).bucket(format!("team:{}", user.team_id)).global()` in a `#[middleware]` function |
| `GlobalLimit` | `Throttle::new(Limit::per_minute(1_000)).bucket("signups").global()` |
| `Limit::none()` | Call `next.run(request)` in a `#[middleware]` function |
| `Limit::response(..)` | A renderer for `TooManyAttempts` in `with_exceptions` |
| `Limit::after(..)`, which counts only some responses | `rate_limit::check` before your code, then `rate_limit::hit` for the outcomes that count |
| `RateLimiter::attempt($key, $max, $callback)` | `rate_limit::attempt(key, limit).await??`, then your code |
| `tooManyAttempts`, `remaining`, and `availableIn` | `rate_limit::check`, which returns a `Quota` with `remaining()` or a `TooManyAttempts` with `retry_after()` |
| `RateLimiter::clear($key)` | `rate_limit::clear(key, limit)` |
| A key's window starts at its first attempt, and every attempt becomes available again when the window ends | A token bucket: a client can use all of a limit at once, then gets one attempt back every `span / max` |
| Concurrent requests can each pass the check before any of them counts, and get past the limit | An attempt is checked and counted in one atomic compare and swap, so concurrent requests can't get past the limit |
| `ThrottleRequestsWithRedis` | `Throttle` works with the memory, database, and Redis stores, and any store that implements `compare_and_swap` |
| A user's key is their ID, so users of different types with the same ID share a count | A user's key is their type and ID |
| A guest's key includes the route's domain | A guest's key is their IP address |
| `RateLimiter::increment($key, amount: 5)` and `decrement` | Not available |
| `RateLimited` queue job middleware | Not built yet. A job can match `TooManyAttempts` and call `attempt.release(..)` |

<a name="differs-validation"></a>
### Validation

| Laravel Classic | Laravel Omega |
| --- | --- |
| `nullable` is declared in the rules | The derive infers it from `Option<T>`. Manual rules use `.nullable("field")` |
| `min` and `max` measure strings, numbers, arrays, and files | `min_length` and `max_length` count a string's characters, `min_items` and `max_items` count a collection's entries, `min_value`, `max_value`, and `between` compare numbers, and `min_kilobytes` and `max_kilobytes` measure files |
| `$request->validated('avatar')` is an `UploadedFile` | An `UploadedFile` field of the validated struct holds the file, and `Vec<UploadedFile>` replaces `photos.*` rules. `mimes` and `mime_types` detect the format from the file's bytes, and formats without a signature, such as CSV, need `extensions`. `dimensions` and the `File` rule builder don't exist yet |
| `decimal` counts places after converting numeric input to PHP text | `decimal` counts places in the submitted numeric string or the original JSON number, including trailing zeroes, so JSON `12.00` passes `decimal(2)`. `multiple_of` uses exact decimal digits within Laravel Omega's finite numeric range, and a zero or nonfinite divisor fails |
| `gt`, `gte`, `lt`, and `lte` compare numbers, string lengths, collection counts, or file sizes, and accept literal numeric bounds | They compare numbers against another field, relative to the declaring object. A missing, null, or nonnumeric field fails, and the message uses its label. For literal bounds, use `min_value`, `max_value`, or `between` |
| `date` accepts many formats, and before and after rules also accept date-times, literal bounds, and relative expressions | `date` requires a real `YYYY-MM-DD` date, with a year from `0001` to `9999`. `datetime` requires an RFC 3339 timestamp with an explicit offset, without leap seconds or fractions longer than nine digits. Before and after rules compare another field of the same kind, timestamps to the nanosecond, and a missing, null, or malformed field fails. Typed values use `laravel::time::civil::Date` and `laravel::time::Timestamp` |
| `date_equals` compares against literal dates or other fields | `date_equals` compares another field, in the same formats as before and after rules, timestamps to the nanosecond |
| `date_format` uses PHP's format characters, and its message names the first format | `date_format` uses Jiff's strftime directives, checks that the date is real and round-trips exactly, and lists every accepted format in its message. Input in an alternate format stays a `String` for the handler to parse |
| `timezone` can filter identifiers by region or country | `timezone` uses the IANA database Jiff reads, accepting aliases and any case, without region or country filters |
| Custom rules run synchronously | Custom rules use `async fn validate`, can await services, and separate invalid input from operational errors |
| RFC email validation with selectable modes, including DNS checks | One mailbox syntax, with Unicode and IDNA domains and 64-byte and 254-byte limits. Display names, comments, domain literals, and control characters are rejected. Do DNS checks in an async custom rule |
| `url` accepts a long default list of protocols | HTTP and HTTPS by default, and `url("https", "wss")` picks others. An explicit `scheme://` and host are required, and malformed URLs are rejected |
| A versioned `uuid` rule can accept other parser formats | UUIDs must be hyphenated. `uuid = 1` through `uuid = 8` restrict the version and RFC variant, and `uuid = 0` requires the nil UUID. Fields can decode into `uuid::Uuid`, `ulid::Ulid`, or the standard library's IP types |
| `regex` and `not_regex` use PCRE patterns with delimiters | Rust regex syntax without delimiters, with inline flags and Unicode classes but no look-around or backreferences. Derive patterns are checked at compile time and compiled once. Use `\A` and `\z` to match the whole value, since Rust's `$` doesn't match before a trailing newline |
| `in` and `not_in` compare against a list of choices | `one_of` and `not_one_of` do the same, since `in` is a Rust keyword |
| `bail` stops rules on an attribute | `bail` stops that field. A failed parent also skips its typed children's validation and decoding messages |
| Nested wildcard paths such as `items.*.name` | Bare `#[validate]` on a typed list uses the item type's rules, and `each(...)` applies rules to scalar entries. Typed lists require numeric keys |
| Nested object rules use dotted paths | Bare `#[validate]` runs the child type's rules, built lazily as objects and lists are traversed. Explicit `nested` and `each` still work |
| `validated()` returns the fields that have rules | `Valid<T>` returns the struct's declared fields, since Serde ignores extra keys by default. Maps and `serde_json::Value` keep everything |
| `distinct` compares loosely by default and applies to item paths | `distinct` checks the whole collection with strict JSON equality, ignoring object key order, and reports on the collection field |
| `contains` compares loosely, and membership builders turn values into strings | `contains` and `doesnt_contain` use strict JSON equality and keep parameter types, ignoring object key order. Integers, floats, and strings never equal each other |
| `array_keys` and `required_array_keys` constrain PHP array keys | `allowed_keys` and `required_keys` check literal JSON object keys or decimal array indices. Dots and asterisks are ordinary characters, with no escaping or wildcards |
| `list` requires consecutive keys starting at zero | The optional `list` rule does the same, checking the original keys and their order before decoding. Without it, typed `Vec` fields accept sparse numeric keys |
| `same` and `different` compare PHP arrays strictly | They compare submitted JSON strictly, including object key order, and arrays never equal objects |
| Conditional rule parameters compare loosely | Strings match exactly. Booleans and numbers use the request decoder's conversions. Field references are relative to the current object |
| Custom messages and attribute names | `messages(...)` and `label` on each field, with their own settings inside scalar `each(...)`. Typed children keep their own. Error keys keep the submitted names and indices |
| `unique` and `exists` take a connection-prefixed table, extra `where` clauses, and `ignore($id, $column)` | `unique` and `exists` take a table and a column on the default connection. They bind the value as the field's Rust type. The `unique` attribute can skip the logged-in user's row or a route parameter's row, by `id` or another column. For any other ID, add `Rule::unique::<T>(..).ignore(id)` in the type's [`rules` function](validation.md#adding-rules-from-the-request) or with [`request.validate_with`](validation.md#adding-rules-in-the-handler). For other conditions, write an [async rule](validation.md#async-rules) |
| `unique` and `exists` without a column use the input key, such as `emailAddress` | They use the field's Rust name, such as `email_address`, even when serde renames the input |
| A `FormRequest` without `authorize()` allows every request, and `rules()` is synchronous | Every validated type implements `ValidatesRequest`, whose `authorize` is required, or is marked `#[validate(public)]` or `#[validate(authorize(..))]`. A handler that validates a type without any of them doesn't compile. Both functions are async and return a `laravel::Result` |
| `current_password` can name a guard | `current_password` checks the request's user: the one a request guard authenticated, or else the session guard's |
| A large rule catalog and translations | Built-in shape, text, format, collection, presence, conditional, and file rules, plus your own and packages' `ValidationRule`s. There are no translation catalogs or application-wide message overrides yet |

<a name="differs-views"></a>
### Views and templates

| Laravel Classic | Laravel Omega |
| --- | --- |
| `view('users/index')` is `users.index` | View names use dots only |
| Blade recompiles edited views in production | Templates are read once outside debug mode |
| `HtmlString` is never escaped, wherever it is | Only markup given with `with_html` skips escaping. `Html` inside other data is escaped |
| `$errors` is a `ViewErrorBag` flashed across redirects, with `@error` | `errors` maps each field to its messages, and `error('email')` returns the first, shared from the session or given with `View::with_errors` |
| `$errors->login`, `@error('email', 'login')`, and `validateWithBag('login', ..)` | Named forms: `form_errors.login`, `error('email', form='login')`, and `#[validate(form = "login")]` or `InvalidInput::for_form` |
| `@method`, `asset()`, composers, and creators | Not yet |
| `{{ 10.0 }}` prints `10`, and a `true` attribute is `disabled="disabled"` | `10.0`, and a bare `disabled` |
| `{{ true }}` prints `1`, and `{{ false }}` prints nothing | They print `true` and `false` |
| Registering a view namespace again adds paths | It replaces them |
| A Blade directive's line leaves no blank line | Use `{%-` and `-%}` to trim |
| Dates are Carbon objects, formatted with PHP's letters: `->format('F j, Y')` | Dates are [Jiff's](time.md), formatted with strftime's directives: `.strftime("%B %-d, %Y")`, or `\|date("%B %-d, %Y")` in a template |

<a name="differs-vite-inertia"></a>
### Vite and Inertia

| Laravel Classic | Laravel Omega |
| --- | --- |
| `@vite` URLs are absolute, honor `ASSET_URL`, and support nonces, integrity, and prefetching | They're relative to your site's root, without those features |
| `@vite` preloads the entry and its CSS | It preloads imports only |
| A missing manifest or entry is an exception | It's logged. A missing manifest leaves a comment in the page, and a missing entry is left out |
| `@inertiaHead` prints nothing without SSR | `inertia_head` prints the application's name as the `<title>` |
| `HandleInertiaRequests` has `shareOnce`, `withoutSsr`, and hooks such as `onVersionChange` | Not yet. `errors` is shared without calling a parent `share` |

<a name="differs-console"></a>
### The console

| Laravel Classic | Laravel Omega |
| --- | --- |
| `key:generate` replaces a key outside production, and needs a `.env` with an `APP_KEY` line | It never replaces one without `--force`, and starts `.env` from `.env.example` when there isn't one |
| `route:list` sorts by URI, and filters with `--action`, `--method`, `--name`, and more | It lists routes in order, and filters with `--handler` and `--path` |
| `serve` tries the next port when one is taken | It fails |
| `confirm` defaults to declining | Every prompt needs an explicit default when interaction is disabled, including confirmations |
| `expectsQuestion('Name?', '')` answers with an empty string | An empty scripted answer takes the prompt's default, as pressing Enter does |
| `password()` accepts a placeholder | `password` offers only `default`, `required`, and `validate`. Placeholders, autocomplete, and multiline editing are `ask` options, and calling them on a password prompt doesn't compile |
| `info`, `warn`, and `error` write to stdout, and `expectsOutput` checks them | Messages, notes, and progress write to stderr, keeping stdout for `line` and tables. Test them with `assert_error_output_contains` |
| A `trap` callback can change fields on the command directly | `console.trap(signals, callback)?` takes an owned, synchronous callback. Share a service or stop flag with the handler, and await cleanup there |
| `untrap` restores previous signal handlers | Traps end with the invocation. Laravel Omega keeps its OS hooks, and applies the default signal action when no Laravel Omega listener remains |

<a name="differs-scheduling"></a>
### Task scheduling

The [scheduler](scheduling.md) keeps the one-minute `schedule:run` cron entry, runs due tasks in the order they're defined, and has the familiar frequency helpers and constraints. Configure it with `with_schedule`, or with `Registrar::schedule()` in a provider.

| Laravel Classic | Laravel Omega |
| --- | --- |
| Scheduled closures are synchronous, and command strings can include arguments | Callbacks are async, with `Inject<T>` services. You give command names and exact process arguments separately |
| `exec('node script.js')` runs a shell command line | `exec("node").args(["script.js"])` runs a program directly, without a shell. `shell("...")` runs a trusted command line |
| Tasks block later tasks by default | Tasks run concurrently by default, and the invocation owns and awaits them. A `sequential()` task holds back later tasks until it and its completion hooks finish, without waiting for earlier concurrent tasks |
| Schedules use the app timezone, with per-task overrides, and listings can convert expressions into a display timezone | Schedules and listings always use UTC, without timezone overrides or conversion |
| `between` compares the moment the schedule was defined, so a run starting just after its end time is excluded | `between` and `unless_between` compare the invocation's minute, including both boundary minutes |
| `schedule:list --json` describes PHP commands and callback locations | The same 13.x JSON fields and UTC date formatting. Commands have an `app` prefix, functions their Rust path, and closures their location, as in `Closure at: src/console/mod.rs:12`. Human-readable next-due labels are in English |
| `runInBackground` starts commands independently | There's no background option for tasks. [Dispatch a queued job](queues.md#dispatching-jobs) from a callback instead |
| `thenPing`, ping hooks, and `emailOutputTo` send external notifications | There's no ping or email-output API. Use typed hooks and your own services |
| `onOneServer` elects one invocation for a minute and reuses the result for sub-minute repeats | `on_one_runner()` uses [cache locks](cache.md#atomic-locks) with the same election lifetime, in the store `Schedule::use_cache` selects. Callbacks need explicit names, and the JSON keeps the `on_one_server` field |
| Callback election identities use their names, and process identities use the cron expression and command | Identities include the name, cron expression, repeat interval, action kind, and exact process arguments, and keys include the full UTC minute, so they aren't shared with Laravel Classic. Names can tell identical process definitions apart |
| `withoutOverlapping` defaults to a 24-hour expiration, with an override in minutes | `without_overlapping()` has the same default, and `without_overlapping_for(10.minutes())` takes any positive duration. Locks cover completion hooks, are released with an owner token, and aren't renewed automatically |
| `schedule:clear-cache` removes registered overlap mutexes | It clears only registered overlap keys in the selected store, not cached values or runner elections. Clearing live work can allow overlap |
| Shared scheduler pause and interrupt controls | Not yet |
| Sub-minute tasks repeat within the invocation minute | The familiar second-frequency helpers, on monotonic deadlines. A run that's still going, including its completion hooks, skips its own ticks, without catch-up bursts |
| Maintenance-mode controls | Not yet |
| Callback failures may stop the rest of `schedule:run`, and command failures don't set its exit status | Failing tasks, filters, hooks, and events are reported, later tasks still run, and the invocation exits with status `1` |
| Command completion hooks receive the captured output | Hooks receive `Event<TaskResult>`, with the status, duration, and an optional output file path. Output isn't loaded into memory |

<a name="differs-queues"></a>
### Queues

[Queues](queues.md) keep Laravel Classic's named connections, `QUEUE_CONNECTION`, the `DB_QUEUE_*`, `REDIS_QUEUE*`, and `SQS_*` variables, Laravel Cloud's managed queues, and the `database`, `redis`, `sqs`, and `sync` drivers. These differ:

| Laravel Classic | Laravel Omega |
| --- | --- |
| A job is a class implementing `ShouldQueue`, with `Queueable` and a `handle` method | A job is a struct deriving `Serialize` and `Deserialize`, with `#[job]` on the `impl` holding its async `handle`. Services are `Inject<T>` arguments |
| `$tries`, `$maxExceptions`, `$backoff`, `$timeout`, `retryUntil()`, and `#[Queue]` are properties, methods, or attributes | They're `#[job(tries = 3, max_errors = 2, backoff = [..], timeout = 2.minutes(), retry_for = 1.hours(), queue = "..")]` options, read from the job's type when it runs rather than stored with it. `$maxExceptions` is `max_errors`, since Rust has errors, not exceptions |
| The `jobs` and `failed_jobs` tables come from migrations | There's no migration yet, so create the tables from the [jobs](queues.md#the-jobs-table) and [failed jobs](queues.md#the-failed-jobs-table) schemas. `failed_jobs` has `job_id` and `error` where Laravel Classic has `uuid` and `exception`, with `failed_at` as a Unix timestamp |
| Jobs are stored with PHP's serialization, under their class name | Jobs are stored as JSON, under their type's path or the `#[job(name = "..")]` you give them. Payloads aren't compatible with Laravel Classic's workers |
| `ProcessPodcast::dispatch($podcast)` dispatches when the pending dispatch is destroyed | `ProcessPodcast { .. }.dispatch().await?` dispatches when it's awaited, and returns the job's ID |
| `afterCommit`, `beforeCommit`, and the connection's `after_commit` choose whether jobs wait for transactions | Every dispatch inside a transaction waits for it to commit, and is discarded on rollback. `dispatch_sync` doesn't wait |
| `delay` takes seconds or a `DateTime` | `delay` takes a span, a duration, a `Timestamp`, or a `Zoned` |
| `$this->release()`, `$this->delete()`, and `$this->fail()` act on the job straight away | `attempt.release(..)`, `attempt.delete()`, and `attempt.fail(..)` on an `&Attempt` argument take effect when `handle` returns |
| `$maxExceptions` counts exceptions in the cache, and `#[CountCrashesAsExceptions]` counts a run that crashed its worker | `max_errors` counts errors in the default cache store, and always counts a run that stopped its worker |
| Closures can be dispatched as jobs | A closure can't be serialized, so make it a job, or use [`task::background`](tasks.md#managed-background-work) for in-process work |
| `Bus::chain([..])`, `withChain`, `->chain([..])`, `Bus::dispatchChain`, `dispatchIf`, and `dispatchUnless` start a chain | `queue::chain((first, second)).await?` takes a tuple of jobs of any types, or a `Vec` or array of one type, in place of an array. `then(..)` adds more jobs in the same forms, so a conditional chain adds jobs inside an `if`. A chain with no jobs fails to dispatch |
| A chained job's own `onConnection`, `onQueue`, and `delay` override the chain's `onConnection` and `onQueue` | A job in a chain has no dispatch settings of its own. The chain's `on_connection` and `on_queue` apply to every job in the chain. As on a single dispatch, `on_queue` overrides each job's `queue` option. `delay` applies only to the first job |
| `catch` takes closures, which are serialized with the chain and receive the `Throwable` | `catch` takes a `#[callback]` struct whose `catch` method receives the `&laravel::Error`. Rust can't serialize closures, so the struct's fields carry its data. The worker calls it straight away, as Laravel Classic calls the closure. See [Callbacks](queues.md#callbacks) |
| Closures can be chained | A closure can't be serialized, so make each step a job |
| `$this->prependToChain(..)` and `$this->appendToChain(..)` | `attempt.prepend_to_chain(..)` and `attempt.append_to_chain(..)`, which take a job, a tuple, or a `Vec`. The added jobs join the chain only when the attempt succeeds or deletes the job |
| On the `sync` connection, a job that fails deep in a chain also fails every job before it, which runs their `failed` methods and the chain's `catch` callbacks again | Only the job that failed fails. Its `failed` hook and the chain's `catch` callbacks run once, and its error is returned from the dispatch |
| If dispatching the next job throws, the finished job fails like any other job | The finished job fails the same way. It also stays on its queue until the worker dispatches the next job, so a retry keeps the rest of the chain |
| `Bus::assertChained([..])`, `assertDispatchedWithoutChain`, `Queue::assertPushedWithChain`, and a job's `assertHasChain` | `queue.assert_chained::<(A, B, C)>()`, `assert_pushed_without_chain::<T>()`, and `job.chain()` on a `Pushed` job. For a job that adds to its chain, `app.job(job).await.chain()` lists the added jobs |
| The `null` queue driver discards jobs, and the `null` failed job driver discards failed jobs | The queue driver and its connection are named `discard`, so `QUEUE_CONNECTION=discard` selects it. A `null` value counts as unset for every environment variable. To discard failed jobs, set `queue.failed` to `FailedJobs::Discard` |
| `Queue::fake()` and `Bus::fake()`, with `assertPushedOn` and job class names | `queue::fake()`, with typed assertions such as `assert_pushed_where::<T>(\|job\| job.queue() == "podcasts")` |
| `withFakeQueueInteractions()` and `assertReleased` | `app.job(job).await.assert_released()`, from the `RunsJobs` testing trait |
| `queue:work` checks a job against the connection's `retry_after`, so `--timeout` must be shorter, or a long job runs twice | The worker renews a running job's reservation every 15 seconds, so there's no `retry_after`. Another worker takes a job a minute after its worker dies, and the interrupted run counts as an attempt |
| `queue:work --tries`, `--backoff`, and `--timeout` set defaults for every job | Each job sets its own. A job without them gets one try, no backoff, and a 60-second timeout |
| `queue:work --memory`, `--rest`, `--name`, and `--force` | Not available. `--concurrency=N` runs several jobs in one worker |
| `queue:listen` runs each job in a fresh process, so code changes apply | There's no `queue:listen`. A worker runs the code it was compiled with. In development, `npm run dev` restarts the worker when your code changes |
| `queue:restart`, `queue:pause`, and `queue:resume` keep their signals in the cache. A worker that can't read the cache exits with an error. `Worker::$restartable`, `Worker::$pausable`, and `Queue::withoutInterruptionPolling()` turn the checks off | The commands work the same way, through the default cache store, and fail when that store is `discard`. A worker that can't read the cache logs a warning, keeps working, and uses the pauses it last read. The checks can't be turned off. `queue:resume` is `queue:continue`, with no `queue:resume` alias |
| `Queue::pause`, `pauseFor`, `pauseAll`, `resume`, `isPaused`, and the `QueuePaused` and `WorkerQueuePaused` families of events | Pause and resume queues with the `queue:pause` and `queue:continue` commands. A worker prints a line when a queue it works is paused or resumed |
| `Queue::extend` registers a connector that returns a `Queue` and its `Job` classes | `app.queue().extend(..)` registers a factory for a `Driver`, whose reserved jobs implement `ReservedJob`. The worker applies the retry rules, and a driver only pushes, reserves, renews, deletes, and releases. See [Writing a driver](queues.md#writing-a-driver) |
| `Queue::size`, `pendingSize`, `delayedSize`, `reservedSize`, and `creationTimeOfOldestPendingJob` are separate calls that every driver defines | `queue::manager().sizes(connection, queue)` returns every count in one `QueueSizes`, or `None` when a custom driver can't count. Due delayed jobs and lapsed reservations count as pending. On SQS, the counts say they're approximate, and there's no oldest time. See [Counting jobs](queues.md#counting-jobs) |
| `Queue::bulk($jobs, $data, $queue)` pushes an array of jobs, and SQS and Laravel Cloud push them one at a time | `queue::bulk(jobs).on_queue(..).await?` returns the jobs' IDs and takes no `$data`. It and batches push in bulk on every driver: one statement per 500 jobs on `database`, one script per 1,000 on `redis`, and one `SendMessageBatch` per 10 on `sqs` and Laravel Cloud. Without `on_queue`, each job goes to its own queue. Bulk jobs have no delay, and a debounced job is pushed on its own. See [Dispatching jobs in bulk](queues.md#dispatching-jobs-in-bulk) |
| The `redis` driver keeps each job's payload, with its attempts inside, in a list. It moves lapsed and released jobs to the back of the queue, and its `block_for` and `migration_batch_size` are array settings | The `redis` driver gives each pushed job a UUID v7 and keeps a list of those IDs, with each job's payload and attempts in hashes, under keys such as `queues:{emails}`. Released jobs go to the back of the queue, but the next worker takes a lapsed job over before any available job. `block_for` is a `RedisQueue` setting, and there's no `REDIS_QUEUE_RETRY_AFTER` or `migration_batch_size`. Queues on Redis aren't compatible with Laravel Classic's workers |
| On FIFO queues, a job's `delay` is ignored | Dispatching a delayed job to a FIFO queue fails, since the job would hold up its group. Dispatch delays longer than SQS's 15 minutes work on standard queues. `on_group` and `deduplication_id` replace `onGroup` and `withDeduplicator`, and overflow to the cache is `SqsOverflow`, without `delete_after_processing` or `flush_on_clear`. SQS queue settings are `SqsQueue` fields, not an array with `key` and `secret` |
| `queue:retry` takes IDs, `all`, `--queue`, and `--range`, and `queue:prune-failed` deletes old failed jobs | `queue:retry` takes IDs or `all`. `queue:flush --hours=N` deletes old failed jobs, and there's no `queue:prune-failed` or `queue:flush --queue` |
| `Queue::before`, `Queue::after`, `Queue::failing`, and the `JobProcessing` family of events | Listen for `JobProcessed`, which has the attempt's outcome and duration, and `JobFailed` |
| A job's `middleware()` method returns job middleware objects, and `through()` adds more to a dispatch | A `middleware(&self)` method on the `#[job]` impl returns a middleware or a tuple of them, and Laravel Omega calls it before each attempt. Middleware aren't stored with the job, so a dispatch can't add any. To choose middleware for one dispatch, store the choice in a field that `middleware` reads. See [Job middleware](queues.md#job-middleware) |
| A job middleware's `handle` receives the job and `$next`, and calls `$job->release()` | A job middleware is a `#[middleware]` function or a `Middleware` type. It receives an `&Attempt` and `next`, and calls `next.run().await` and `attempt.release(..)`. Values it needs from the job are parameters that the job's `middleware` method passes. A panic in `handle` reaches it as an error |
| `#[DebounceFor(30, maxWait: 120)]` with a `debounceId()` method, and `debounceVia()` to choose the cache store | `#[job(debounce_for = 30.seconds(), max_wait = 2.minutes())]` with a `debounce_id(&self)` method. Debounced jobs use the default cache store, and there's no `debounceVia` |
| A debounced job claims its debounce ID when it's dispatched, and a transaction that rolls back gives the claim back | A dispatch inside a transaction claims its debounce ID when the transaction commits. A dispatch whose connection refuses the job gives its claim back, so the job it replaced still runs |
| A dispatch made after `maxWait` runs without waiting, but a later dispatch can still replace it | A dispatch made after `max_wait` runs without waiting, and no later dispatch replaces it |
| A replaced job dispatches `JobDebounced` | The worker prints `DEBOUNCED`, and dispatches `JobProcessed` with the outcome `JobOutcome::Debounced` |
| `Bus::batch([..])` with the `Batchable` trait | `queue::batch([..]).await?`, which returns the `BatchId`. Jobs need no trait. An array inside a batch is a chain, so use `queue::chain(..)` in the batch's tuple instead |
| `then`, `catch`, `finally`, and `progress` take closures, which are serialized with the batch and receive the `Batch` and the `Throwable` | `then`, `catch`, and `finally` take `#[callback]` structs, whose methods receive the `&Batch` and, for `catch`, the `&laravel::Error`. The worker calls them straight away, as Laravel Classic calls the closures, and reports their errors. There's no `progress` or `before` callback. Read the progress with `queue::find_batch`, or listen for `JobProcessed` |
| `allowFailures(closure)` runs the closure for each failure | `allow_failures()` takes no closure. Use each job's `failed` hook for its own failure |
| A job checks `$this->batch()->cancelled()` or uses `SkipIfBatchCancelled` | The worker skips the jobs of a cancelled batch for you, and reports them as `DELETED`. `attempt.cancel_batch()` cancels it |
| `$this->batch()->add(..)` adds jobs, and a cancelled batch whose jobs skip themselves still runs `then` | `attempt.add_to_batch(..)` adds jobs once the attempt succeeds. A cancelled batch never calls its `then` callbacks |
| A job that runs twice is counted twice, and a chain that stops in a batch keeps the batch from finishing | Each job of a batch has a row, so a job that runs twice is counted once, and the rest of a stopped chain counts as skipped |
| An empty batch never finishes | It calls its `then` and `finally` callbacks as soon as it's dispatched |
| A failure while adding the jobs deletes the batch | It cancels the batch, and the jobs not yet dispatched count as skipped |
| `job_batches` keeps `failed_job_ids`, and batches can be stored in DynamoDB | A `job_batch_jobs` table keeps each job's status, and batches are stored only in a database. There's no `make:queue-batches-table`, so create the [batches tables](queues.md#the-batches-tables) yourself. `queue:prune-batches` deletes each batch's job rows with it |
| `queue:retry-batch` pushes back the failed jobs of any batch, and is isolatable | `queue:retry-batch` refuses a cancelled batch, whose retried jobs the worker would skip, and reports a batch without failed jobs as information, not a failure. There's no `--isolated` |
| `BatchDispatched`, `BatchStarted`, `BatchFinished`, and `BatchCanceled` events, and `dispatchIf` | Not available. Use `then` and `finally` callbacks, and put the dispatch in an `if` |
| `Bus::assertBatched`, `assertBatchCount`, `assertNothingBatched`, `Bus::chainedBatch`, and `withFakeBatch` | `queue.assert_batched(\|batch\| ..)`, `assert_batch_count`, `assert_nothing_batched`, `job.chain().batch(index)`, and `app.job(job).in_batch()` |
| Unique jobs, built-in job middleware such as `WithoutOverlapping` and `RateLimited`, `Bus::pipeThrough`, `queue:monitor`, and the Beanstalkd driver | Not yet |

<a name="differs-services"></a>
### Services, `once`, and testing

| Laravel Classic | Laravel Omega |
| --- | --- |
| `now()` and date defaults use `config('app.timezone')` | Framework time, calendar time travel, and default view date formatting use UTC, with no app timezone setting. Convert explicitly for local display or calendar input |
| `Concurrency::run` runs serialized closures in child processes, and `defer` starts after the response | [`task::join!` and `try_join!`](tasks.md) poll futures in the calling task. `spawn` schedules work independently, and `background` starts it right away, in-process, tracked for server shutdown |
| `defer` callbacks run when an Artisan command finishes successfully, or always with `always()`, without a time limit | [`task::background`](tasks.md#managed-background-work) work starts immediately and runs alongside the command. [When the command finishes](console.md#background-work), whatever its exit status, the binary waits for that work up to `SERVER_SHUTDOWN_TIMEOUT`, then cuts it off. Ctrl+C or `SIGTERM` during the wait cuts it off immediately. Nested invocations don't wait |
| Octane's `Octane::tick('name', fn)->seconds(10)->immediate()` runs on Swoole only, every interval | [Ticks](tasks.md#ticks) run on every server: `ticks.every(10.seconds(), callback).name("name").immediately()`. The name is optional. The interval counts from when the previous tick finishes, so ticks never overlap. Callbacks take `Inject<T>` services, and `run_on_shutdown()` runs a tick once more as the server stops |
| Events can use string names, wildcards, and propagation controls | [Events](events.md) are typed structs with async listeners. `OrderPlaced::dispatch(..)` becomes `OrderPlaced { .. }.dispatch().await`. Tagged listeners in `app` are discovered automatically, other crates opt in, and an error stops dispatch |
| Events implementing `ShouldDispatchAfterCommit` wait for the transaction, and listeners implementing `ShouldHandleEventsAfterCommit` wait individually | Event types marked [`#[event(after_commit)]`](events.md#database-transactions) hold their whole dispatch until commit. Listeners marked `#[listener(after_commit)]` or registered with `listen_after_commit` wait individually |
| `Process::run('ls -la')` runs a string with a shell, from the current directory, and `Process::fake([...])` runs unmatched commands for real | [Processes](processes.md) are argument lists, run without a shell unless you use `Process::shell`. They start in the base path, and a fake gives unmatched commands empty results. There are no pools, so run processes concurrently with `task::try_join!`. To give a process only the variables you set with `env`, call `without_inheriting_env()` |
| Listeners implementing `ShouldQueue`, with `viaConnection`, `viaQueue`, `withDelay`, `shouldQueue`, `middleware`, and `failed` | [Queued listeners](events.md#queued-listeners) use `#[listener(queued, connection = .., queue = .., delay = ..)]` and the job options. Listener structs add `should_queue`, `middleware`, `debounce_id`, and `failed` as associated functions taking the event. Events must be serializable. The job waits for the transaction to commit, as every queued dispatch does, so there's no `ShouldQueueAfterCommit`. `queueable` closures, unique listeners, and encrypted listeners aren't available |
| Event facade fakes stay active until replaced or a scoped callback ends | [Event fakes](events.md#testing-events) belong to one application and last while their handle is alive. Assertions inspect typed payloads |
| `Event::fake([OrderPlaced::class])` and `Event::fakeExcept([OrderShipped::class])` | `event::fake().only::<OrderPlaced>()` and `event::fake().except::<OrderShipped>()`, chained once per type |
| The container autowires classes, resolves interfaces, and has `bind`, `scoped`, `extend`, and tags | Services are registered instances and singletons, found by type and built on first resolution. Structs are built from their fields only when they [derive `Service`](container.md#services-built-from-their-fields), and trait contracts are registered explicitly. A factory that fails is called again on the next resolution, as in Laravel Classic |
| `app()` and `resolve()` are synchronous, and throw when a service can't be built | `laravel::resolve::<T>()` is awaited, since it may build the service, and returns a `laravel::Result` |
| Each request has the process to itself, and singleton services can be configured by changing their fields during boot | Services are shared as `Arc<T>` from construction onward, by every request on many threads at once, and boot hooks get a read-only container. Configure services in their factories, and keep per-user or per-tenant request state out of them. A service whose state changes as requests use it has to handle concurrent changes itself |
| `once` is keyed by its call site and captured variables, per object | It's keyed by call site, per request. A `#[laravel::once]` function is keyed by its arguments, and a `once` closure can't capture variables, so use `once_for` with a key. An error result is kept too. Concurrent calls share one computation, so the computation must be `Send` and own what it uses |
| `assertSee` matches only the escaped text, and `assertViewHas` sees shared data | `assert_see` matches the text escaped or as written, so a template's own `Don't` matches too, and `assert_view_has` sees the view's own data |
| `assertJson` compares values loosely, so `'1'` matches `1` | [`assert_json`](testing.md#testing-json-apis) matches keys and lists the same way, but compares values exactly, as `assert_exact_json` and `assert_similar_json` do, so a string never matches a number |
| `withCookie` encrypts the cookie, so a route that doesn't decrypt cookies reads the encrypted value, and `getCookie` decrypts a response's cookie | [`cookie`](testing.md#cookies-and-sessions) sends the plain value, which every route reads as given, and the response's `cookie` and `cookies` both decrypt |
| `followingRedirects` follows every redirect with a `GET`, sending only the test's own cookies | `follow_redirects` repeats the method and body for a `307` or `308`, and stops at a redirect to another scheme or host. It sends the cookies each response set, as a browser does, and `with_cookies_from` the final response sends all of them |
| `assertDatabaseHas` and `assertDatabaseMissing` compare in SQL, so MySQL matches `'Failed'` to `failed`, and JSON columns need `castAsJson` | [`assert_database_has`](testing.md#testing-the-database) and `assert_database_missing` are awaited and compare each column's text in Rust. Strings match exactly on every driver, numbers match by value, and JSON matches as JSON in any key order |
| The database assertions take the connection as their last argument, accept models and lists of rows, and include `assertSoftDeleted` and `expectsDatabaseQueryCount` | Name the connection with `.connection("reporting")`, and assert each row on its own. To assert a soft delete, assert that the row exists with `assert_database_has`, and that it's missing with `"deleted_at": null`. To count queries, use [`db::listen`](database.md#query-diagnostics) |

<a name="differs-strings"></a>
### Strings

| Laravel Classic | Laravel Omega |
| --- | --- |
| `Str::slug` transliterates letters to ASCII, so `Café` is `cafe` | [`slug`](strings.md) keeps letters as they are, so `"Café".slug()` is `café` |
| `Str::limit` measures display width, so wide characters count double | [`limit`](strings.md#shortening-and-wrapping) counts characters |
| `Str::wordCount` counts only runs of letters | `word_count` counts words separated by whitespace, so `"Laravel 12"` has 2 |
| `Str::plural('car', $count)` takes a count | `plural` doesn't. Choose the form yourself, as in `if count == 1` |
| `Str::is`, `Str::mask`, and `Str::padLeft` accept lists of patterns, negative positions, and multi-character padding | `resembles` takes one pattern, `mask` takes a range of positions, and padding is one character |
| `Str::ucfirst`, `lcfirst`, `ucsplit`, `padLeft`, `padRight`, `is`, and `numbers` | `upper_first`, `lower_first`, `split_upper`, `pad_start`, `pad_end`, `resembles`, and `digits`, following Rust's naming. `$request->is('admin/*')` is `request.resembles("admin/*")` |
| Methods such as `Str::take(-5)` count from the end with negative numbers | Counts are never negative. Take the end with `value.chars().rev()` or a range |

<a name="differs-broadcasting"></a>
### Broadcasting

[Broadcasting](broadcasting.md) publishes events to Reverb over HTTP. Declare channels with `#[event(broadcast(private = "orders.{order_id}"))]`, or use `#[event(broadcast)]` and implement `Broadcast` for custom behavior. Both forms run ordinary event listeners.

| Laravel Classic | Laravel Omega |
| --- | --- |
| `ShouldBroadcast` queues an event for broadcasting | The event derive registers broadcasting. The dispatcher prepares one delivery job before local listeners |
| The default payload contains public properties | The default payload contains unrestricted `pub` fields, excluding private and restricted-public fields. `#[event(skip)]` excludes a field, and `#[event(rename = "...")]` changes its payload key |
| The worker evaluates channels and payload, and may restore models | The dispatcher stores channels and payload when the event executes. Retries reuse those values without deserializing the application event or reloading models |
| The default event name is the class's qualified name | The default is the struct name without its Rust module path. Echo uses a leading dot to listen to an exact name |
| Queue configuration and event options choose after-commit behavior | Queued delivery always waits for the transaction. `#[event(after_commit)]` holds the whole event. `broadcast_now` bypasses queue deferral |
| `broadcast($event)->toOthers()` dispatches on destruction | `broadcast::event(event).to_others().await?` dispatches only when awaited. Both exclude the `X-Socket-ID` connection, not the user's other sockets |
| Anonymous broadcasts use `Broadcast::on(...)->as(...)->with(...)->send()` | Use `broadcast::public`, `broadcast::private`, or `broadcast::presence`, then `send(name, payload).await?`. One-offs do not dispatch local events. `send_now` bypasses the queue |
| Reverb, Pusher, Ably, Redis, and other transports | Reverb publishing and subscription authorization for private and presence channels, plus log and discard connections |
| The `null` broadcaster discards events, and it's the default connection | The connection is named `discard`, so `BROADCAST_CONNECTION=discard` selects it. It's still the default, including when `BROADCAST_CONNECTION` is empty or `null`, which counts as unset |
| Log and null broadcasters return no authorization response | Log and discard connections return 403 without issuing subscription grants |
| Channel callbacks receive the authenticated user from a guard | Channel handlers use ordinary extractors, so they take `Auth<User>` and call `user()`. Registration alone does not authenticate the request |
| Channel callbacks return an access decision or member information | Private handlers return `bool` or `Result<bool>`. Presence handlers return `Option<Member>` or `Result<Option<Member>>`, with a trusted member ID and public information |
| Authorization accepts GET and POST, without CSRF checks | `routing.channels` installs POST only, with the web group's CSRF protection. Both preserve session flash data |
| One channel registry. Null callback results may fall through | Private and presence channels have separate registrations. The first matching handler decides access. `false` and `None` deny without trying later registrations |
| Channel patterns support parameter captures within literal text | Captures occupy whole dot-separated segments, with exact case-sensitive matching and no regex or wildcard syntax |

<a name="differs-mail"></a>
### Mail

[Mail](mail.md) sends through Resend, Amazon SES, the log, or a transport that a package registers.

| Laravel Classic | Laravel Omega |
| --- | --- |
| SMTP, Sendmail, Mailgun, Postmark, Resend, SES, and other transports | Resend, SES with the `ses` feature, `log`, and `failover`. A package can add SMTP or another provider with `app.mail().extend(...)` |
| A mailable defines `envelope`, `content`, `attachments`, and `headers` | A mailable derives `Mailable`, and its fields become the view's data, as a mailable's public properties do. `#[mail(..)]` sets the view, the subject, recipients, and attachments. For tags, headers, or other fields, implement `Mailable`, whose one `build` method returns a `Message` |
| `content` names the view, and the subject defaults to the class name as words | A derived mailable's view defaults to `mail.` and the struct's name in kebab case, such as `mail.order-shipped`. The subject defaults to the struct's name as words, such as `Order Shipped` |
| `Mail::to($user)->send(new OrderShipped($order))` | `mail::to(&user).send(OrderShipped { order }).await?`, with `From<&User> for Address` |
| `ShouldQueue` on a mailable, or `Mail::to(...)->queue(...)` | `mail::to(...).queue(...).await?`. Whether to queue is the caller's choice, not the mailable's |
| A queued mailable serializes itself, and the worker renders it | `queue` renders the email in the caller. The job holds the rendered email, encrypted with the application key. A delayed email shows data as it was when queued. The worker doesn't reload models |
| Sending after the response uses a queued or after-response job | `send_background` renders the email, then sends it as managed background work, without retries |
| `Attachment::fromStorageDisk`, `fromData`, `fromPath` | `Attachment::from_storage_disk`, `from_bytes`, `from_path`, `from_upload`, and `from_url` |
| `$message->embed($path)` returns a generated content ID | `embed("logo", attachment)` takes the content ID, and the view uses `cid:logo` |
| `Mail::alwaysTo` | Not supported. Use the `log` mailer in development |
| `MessageSending` and `MessageSent` events | No mail events. `mail.render` and `mail.send` spans trace each email |
| Markdown mailables with `<x-mail::message>`, `<x-mail::button>`, and other components | Views extend `laravel::mail.message` and import macros from `laravel::mail.components`. `Message::view` generates the text body from the same view. There's no Markdown, no CSS inlining, and no themes. The components carry inline styles. To show a logo in the header, set `MAIL_LOGO_URL` |
| `php artisan vendor:publish --tag=laravel-mail` | Copy a view into `resources/views/vendor/laravel/mail/` |
| `Mail::fake()` with `assertSent(fn ($mail) => ...)` | `mail::fake()` with `assert_sent_where::<T>(\|email\| ...)`. Predicates receive the rendered `Email`, not the mailable. `assert_queued_where` predicates also read the job's `queue()`, `connection()`, and `delay()` |

<a name="differs-notifications"></a>
### Notifications

[Notifications](notifications.md) send email, text messages, and messages on package channels. The compiler checks each notification's channels.

| Laravel Classic | Laravel Omega |
| --- | --- |
| `via($notifiable)` returns `['mail', 'vonage']` | A `#[notification]` impl sends each channel it has a method for: `mail`, `sms`, or both. To choose for each notifiable, add a `channels` method that calls `channels.add(Sms)`. It can't query the database, so load preferences before you send |
| `toMail` returns a `MailMessage` built with `line`, `action`, and other methods, or a `Mailable` that sets its own `to` | `mail` returns any mailable, such as a derived `Mailable` with its own view. The send adds the notifiable's address to the mailable's recipients |
| `toVonage` returns a `VonageMessage` | `sms` returns the text, or an `sms::Message` to set `from` |
| The `Notifiable` trait, with `routeNotificationForMail` and `routeNotificationForVonage` | `impl ReceivesMail for User` and `impl ReceivesSms for User`, whose methods return the address and number, or `None` to skip that channel |
| `$user->notify(new InvoicePaid($invoice))` and `Notification::send($users, ...)` | `notification::to(&user).send(InvoicePaid { invoice }).await?`, and `notification::to(&users)` for several |
| `ShouldQueue` on a notification, or `sendNow` | `queue` or `send`. Whether to queue is the caller's choice, not the notification's |
| A queued notification serializes itself, and the worker builds each channel's message | `queue` builds every message in the caller and queues one delivery job for each notifiable and channel |
| `shouldSend($notifiable, $channel)` runs in the worker | There's no check in the worker. To decide at delivery time, dispatch a job of your own that checks, then sends the notification |
| `Notification::route('mail', $address)` for on-demand notifications | Send a mailable with `mail::to(address)` or a text with `sms::to(number)` |
| `Notification::fake()` with `assertSentTo($user, InvoicePaid::class)` | `notification::fake()` with `assert_sent_to::<InvoicePaid>(&user)`. `assert_sent_to_where` predicates read the rendered `mail()` and `sms()` |
| A custom channel class with `send($notifiable, $notification)`, which calls a `toSlack` method on the notification | A unit struct with `#[notification::channel]` on an `impl` that holds `async fn send(route, message)`. The notification marks the method that builds the message with `#[via(Slack)]`, and the compiler checks that the method exists |
| `routeNotificationForSlack` on the notifiable | `impl Receives<Slack> for User`, whose `route` method returns the route, or `None` to skip the channel |
| The `database` and `broadcast` channels | Not built yet |

<a name="differs-sms"></a>
### SMS

Laravel Classic sends text messages through notification channel packages, such as `laravel/vonage-notification-channel`. Laravel Omega sends them with [`laravel::sms`](sms.md), through Telnyx.

| Laravel Classic | Laravel Omega |
| --- | --- |
| A notification's `toVonage` returns a `VonageMessage` | `sms::to(number).send(text).await?`, or `send(Message::new(text).from(..))` |
| `routeNotificationForVonage` returns the number | Pass the number to `sms::to`, in E.164 form |
| `VONAGE_KEY`, `VONAGE_SECRET`, and `VONAGE_SMS_FROM` | `SMS_SENDER=telnyx`, `TELNYX_KEY`, and `SMS_FROM` |
| `ShouldQueue` on the notification | `sms::to(..).queue(..).await?`. The job holds the checked message, encrypted with the application key |
| `Notification::fake()` | `sms::fake()` with `assert_sent_where(\|sms\| ...)` |

<a name="what-isnt-here-yet"></a>
## What isn't here yet

These aren't built yet: Eloquent and a query builder, scoped and implicit route model binding, route parameter constraints, the rest of the validation rule catalog, unique queued jobs, shared scheduler controls such as `schedule:interrupt`, and maintenance mode. Use [the database](database.md) for raw SQL through named SQLx connections, and integrate Rust crates through services and middleware for the rest. The [documentation index](README.md#whats-next) keeps the full list.
