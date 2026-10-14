# Request Lifecycle

- [Introduction](#introduction)
- [Starting Up](#starting-up)
    - [Creating the Application](#creating-the-application)
    - [Booting](#booting)
- [Handling a Request](#handling-a-request)
    - [The Kernel](#the-kernel)
    - [Global Middleware and Routing](#global-middleware-and-routing)
    - [The Route](#the-route)
- [Focus on Service Providers](#focus-on-service-providers)

<a name="introduction"></a>
## Introduction

You'll feel more confident with any tool once you know how it works. This guide follows a Laravel Omega application from startup, through a request, and back out with a response, so you know where to register services, add middleware and handle errors. Don't worry if every term doesn't click right away. Your understanding will grow as you explore the rest of the documentation.

<a name="starting-up"></a>
## Starting Up

<a name="creating-the-application"></a>
### Creating the Application

Your application begins in `src/app.rs`, with `Application::configure()`. Like PHP Laravel's `bootstrap/app.php`, it describes your application: its config files, service providers, routes, middleware and error handling. The builder only collects your choices. Nothing runs until the application is created.

When the application is created, by `run()` in your `main` function or `create()` in your tests, Laravel Omega puts it together in this order:

1. **Configuration.** The environment and the working directory's `.env` file are read. Every service provider sets its config defaults, then your application's derived sections are read, then your config files run, so your application has the last word. If any environment variable is invalid, the application stops here and lists them all.
2. **Providers register.** Each provider's `register` method runs, in order, with the final configuration. It declares services and configures the rest of the framework, such as events, sessions, the cache, routes, middleware, views, logging, error handling, commands and the schedule. Nothing is built yet.
3. **Your application registers.** Your [service functions](container.md#service-functions) are discovered, then your `with_services`, `with_routing`, `with_middleware` and other callbacks run after every provider, wherever they appear in the builder. Tagged listeners in your `app` crate are discovered just before your `with_events` callbacks run.
4. **Everything is checked.** Conflicting routes, invalid commands or aliases, scheduled tasks for unknown commands, two log channels writing to the same place, and an unknown session or cache driver all stop the application, with a list of what's wrong.

Because all of this happens when the application is created, it happens in every test too, so a mistake in your routes fails your test suite right away instead of in the middle of a request.

<a name="booting"></a>
### Booting

The application boots before any console command runs, including `serve`, `help` and `list`, or on the first request a test sends. Entering `Application::scope` or resolving a service through the application boots it too.

Booting runs every provider's `boot` method, followed by your application's `booted` callbacks. If a boot hook fails, the application stops before it handles anything.

Your services aren't built at boot. Each is built the first time something resolves it, such as a handler's `Inject<T>` argument or a boot hook, and then shared. If a service fails to build, only what resolved it fails, such as one request with a server error, and the next resolution tries again.

The application boots only once, and every request and command shares the same [services](container.md#services-are-shared), while each gets a fresh [context](context.md). Booting runs in a context of its own, so a task a boot hook starts with `laravel::task::spawn` doesn't hold on to whichever request happened to boot the application. Services' factories also run in a context of their own, whichever request first resolves them.

<a name="handling-a-request"></a>
## Handling a Request

<a name="the-kernel"></a>
### The Kernel

Every request first passes through Laravel Omega's HTTP kernel, which takes care of the work every request needs:

1. **Trusted proxies.** `X-Forwarded-*` headers are removed unless the request came through a [trusted proxy](middleware.md#trusting-proxies), so clients can't pretend to be on another host, scheme or IP address.
2. **The request ID.** The request gets its [ID](logging.md#request-ids), and every log line written while handling it is tagged with it.
3. **The context.** The request gets its [context](context.md), which helpers such as `laravel::url::route` and `laravel::resolve` read.
4. **Errors and panics.** Failures are [rendered as responses](errors.md). Any panic that escapes everything else becomes a `500`.
5. **Services.** The application boots, if it hasn't yet, and the request gets its services.

Requests for the [health route](routing.md#the-health-route) are answered right here, once the application has booted, before any middleware runs. On the way back out, the kernel adds the request's ID to the `X-Request-Id` header and logs the method, path, status and duration.

<a name="global-middleware-and-routing"></a>
### Global Middleware and Routing

Next, the request passes through the global [middleware](middleware.md), which run before routing. By default, these are `TrustHosts`, `HandleCors`, `SpoofMethods`, `TrimStrings` and `ConvertEmptyStringsToNull`, plus any you've appended.

Then the router finds the matching route. If no route matches, a matching file in `public/` is served. Otherwise, your fallback route handles the request, or the response is a `404`.

<a name="the-route"></a>
### The Route

The matched route runs its middleware, then its handler:

1. **The route file's group.** Routes from your web route file run the `web` group (`EncryptCookies`, `StartSession`, `PreventRequestForgery` and, in the skeleton, `HandleInertiaRequests`). API routes run the `api` group.
2. **The route's own middleware**, from the route and the groups it's in.
3. **The handler**, which returns a response, within the route's [limits](middleware.md#limits) on body size and time.

Errors and panics from the handler are rendered into a response before the route's middleware see it, and errors returned by the route's own middleware are rendered just inside the group. Either way, the error page still has access to what the group set up, such as the session. The finished response then travels back out through the middleware in reverse.

<a name="focus-on-service-providers"></a>
## Focus on Service Providers

Service providers are how packages plug into a Laravel Omega application. They configure, register and boot services, and add routes, middleware and more.

Your application doesn't need a provider of its own. `src/app.rs` has the same hooks, such as `with_services` and `booted`, and they always run after every package's provider. You can read all about them in the [service provider documentation](providers.md).
