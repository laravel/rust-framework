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

This guide follows an application from startup through a request and back out with a response. Knowing where each step happens helps you choose where to register services, add middleware and handle errors. You can return to it as you explore the individual guides.

<a name="starting-up"></a>
## Starting Up

<a name="creating-the-application"></a>
### Creating the Application

Your application begins in `src/app.rs`, with `Application::configure()`. Like PHP Laravel's `bootstrap/app.php`, it describes your application: its config files, service providers, routes, middleware and error handling. The builder collects your choices; event listeners are registered during configuration, and services are built later, during boot.

When the application is created, by `try_create()` in your `main` function or `create()` in your tests, Laravel Omega puts it together, in this order:

1. **Configuration.** The environment and the working directory's `.env` file are read into an `Env` value. Every service provider sets its config defaults, then your config files run, so your application has the last word. If any environment variable was invalid, the application stops here, listing them all.
2. **Providers register.** Each provider's `register` runs in provider order with final configuration. Its `Registrar` declares services and exposes mutable builders for events, sessions, the cache, routing, middleware, views, logging, exceptions, commands and the schedule. Services are not built yet.
3. **Application overrides.** All application registration callbacks run after all providers, wherever their `with_*` calls appear in the builder. Tagged listeners in the `app` crate are discovered before `with_events`. Configuration overrides belong to the earlier configuration phase.
4. **Definitions freeze.** `try_create` validates and freezes the service and subsystem definitions. Invalid command definitions or conflicting aliases, scheduled tasks for unknown commands, two log channels writing to the same place, an unknown session driver or cache store driver, and conflicting routes stop creation. Registering the same command name replaces its earlier definition rather than causing a conflict.

Because all of this happens when the application is created, it happens in every test, too. A mistake in your routes fails your test suite right away, never in the middle of a request.

<a name="booting"></a>
### Booting

Asynchronous boot builds every registered singleton once, in dependency order, then runs every provider's `boot` method in provider order, followed by the application's `booted` callbacks. Serving and ordinary commands boot before execution; the first test request, `Application::scope` and application service resolution also trigger boot.

Booting runs in an [application context](context.md) of its own, without a request, whichever request, health check, command or test starts it. A task a boot hook starts with `laravel::task::spawn` keeps that context, rather than the request's that happened to boot the application.

Every console invocation boots before argument parsing, including help, route listing and key generation. A service construction or boot-hook failure stops the invocation before it can run.

The eager container is intentional: services are ready for synchronous access after boot, and factory failures fail startup rather than a later request. Services can defer opening connections internally when needed; every registered singleton is still constructed during boot.

Services are shared from construction onward: factories and boot hooks receive `Arc<T>` handles, and requests and command invocations access the same instances through `Inject<T>`. Configure settings inside factories; boot hooks receive `&Container` for validation and integration initialization. Each request or command gets a fresh context, while the application boots only once. A service that needs mutable state uses its own synchronization.

<a name="handling-a-request"></a>
## Handling a Request

<a name="the-kernel"></a>
### The Kernel

Every request first passes through Laravel Omega's HTTP kernel, which does the work every request needs:

1. **Trusted proxies.** `X-Forwarded-*` headers are removed unless the request came through a [trusted proxy](middleware.md#trusting-proxies), so clients can't pretend to be on another host, scheme or IP address.
2. **The request ID and log span.** The request gets its [ID](logging.md#request-ids), and everything that follows runs in a span that tags every log line with it.
3. **The context.** The request gets its [context](context.md), which helpers such as `laravel::url::route` and `laravel::resolve` read.
4. **Errors and panics.** Failures are [rendered as responses](errors.md), with route boundaries handling errors close to their source. The kernel catches any remaining panics and renders a `500`.
5. **Services.** The application boots, if it hasn't yet, and the request gets its services.

Requests for the [health route](routing.md#the-health-route) are answered here, once the application has booted, before any middleware runs.

On the way back out, the kernel returns the request's ID in `X-Request-Id`, and logs a line with the method, path, status and duration.

<a name="global-middleware-and-routing"></a>
### Global Middleware and Routing

Next, the request passes through the global [middleware](middleware.md), which runs before routing for requests other than health checks: by default, `TrustHosts`, `HandleCors`, `SpoofMethods`, `TrimStrings` and `ConvertEmptyStringsToNull`, plus any you've appended.

Then the router finds the route that matches the request. If no route matches, a file in `public/` is served, if there is one; otherwise your fallback route handles the request, or the response is a `404`.

<a name="the-route"></a>
### The Route

The matched route runs its middleware, then its handler:

1. **The route file's group.** Routes from your web route file run the `web` group (`EncryptCookies`, `StartSession`, `PreventRequestForgery` and, in the skeleton, `HandleInertiaRequests`). API routes run the `api` group.
2. **The route's own middleware**, from the route and the groups it's in.
3. **The handler**, within the route's [limits](middleware.md#limits) on body size and time, which returns a response.

A boundary around the handler renders its errors and panics before route middleware see the response. Another boundary just inside the route file's group handles errors returned by the route's own middleware. Both have access to what the group set up, such as the session. The finished response travels back through the middleware in reverse.

<a name="focus-on-service-providers"></a>
## Focus on Service Providers

Service providers are the key to how packages plug into a Laravel Omega application. They configure, register and boot services, and add routes and middleware.

Your application has the same hooks without a provider: `src/app.rs` registers its own services with `with_services` and validates or initializes them with `booted`, after every package's provider has run. You can read all about them in the [service provider documentation](providers.md).
