# Request lifecycle

- [Introduction](#introduction)
- [Starting up](#starting-up)
    - [Creating the application](#creating-the-application)
    - [Booting](#booting)
- [Handling a request](#handling-a-request)
    - [The kernel](#the-kernel)
    - [Global middleware and routing](#global-middleware-and-routing)
    - [The route](#the-route)
- [Focus on service providers](#focus-on-service-providers)

<a name="introduction"></a>
## Introduction

You use a tool with more confidence once you know how it works. This guide follows a Laravel Omega application from startup, through a request, and back out with a response, so you know where to register services, add middleware, and handle errors. If some terms don't make sense yet, keep going. The rest of the documentation covers each one in detail.

<a name="starting-up"></a>
## Starting up

<a name="creating-the-application"></a>
### Creating the application

Your application begins in `src/app.rs`, with `Application::configure()`. Like Laravel Classic's `bootstrap/app.php`, it describes your application: its config files, service providers, routes, middleware, and error handling. The builder only collects your choices. Nothing runs until the application is created.

You create the application with `run()` in your `main` function or with `create()` in your tests. Laravel Omega then puts it together in this order:

1. **Configuration.** Laravel Omega reads the environment and the `.env` file in the working directory. Every service provider sets its config defaults, then Laravel Omega reads your application's derived sections, then your config files run, so your application has the last word. If any environment variable is invalid, the application stops here and lists every invalid variable.
2. **Providers register.** Each provider's `register` method runs, in order, with the final configuration. A provider declares services and configures the rest of the framework, such as events, sessions, the cache, routes, middleware, views, logging, error handling, commands, and the schedule. Nothing is built yet.
3. **Your application registers.** Laravel Omega discovers your [service functions](container.md#service-functions). Then your `with_services`, `with_routing`, `with_middleware`, and other callbacks run after every provider, wherever they appear in the builder. Laravel Omega discovers the tagged listeners in your `app` crate just before your `with_events` callbacks run.
4. **Everything is checked.** Any of these problems stops the application with a list of what's wrong: conflicting routes, invalid commands or aliases, scheduled tasks for unknown commands, two log channels that write to the same place, and an unknown session or cache driver.

All of these steps happen when the application is created, so they happen in every test too. A mistake in your routes fails your test suite right away instead of in the middle of a request.

<a name="booting"></a>
### Booting

The application boots before any console command runs, including `serve`, `help`, and `list`. In tests, it boots on the first request a test sends. Entering `Application::scope` or resolving a service through the application also boots it.

Booting runs every provider's `boot` method, followed by your application's `booted` callbacks. If a boot hook fails, the application stops before it handles anything.

Laravel Omega doesn't build your services at boot. It builds each service the first time something resolves it, such as a handler's `Inject<T>` argument or a boot hook, and then shares it. If a service fails to build, only the code that resolved it fails, such as one request with a server error, and the next resolution tries again.

The application boots only once. Every request and command shares the same [services](container.md#services-are-shared), and each gets a fresh [context](context.md). Booting runs in its own context, so a task that a boot hook starts with `laravel::task::spawn` doesn't keep the context of the request that happened to boot the application. Service factories also run in their own context, whichever request resolves them first.

<a name="handling-a-request"></a>
## Handling a request

<a name="the-kernel"></a>
### The kernel

Every request first passes through Laravel Omega's HTTP kernel, which does the work every request needs:

1. **Trusted proxies.** The kernel removes `X-Forwarded-*` headers unless the request came through a [trusted proxy](middleware.md#trusting-proxies), so clients can't pretend to be on another host, scheme, or IP address.
2. **The request ID.** The request gets its [ID](logging.md#request-ids), and the kernel tags every log line written while it handles the request with that ID.
3. **The context.** The request gets its [context](context.md), which helpers such as `laravel::url::route` and `laravel::resolve` read.
4. **Errors and panics.** The kernel [renders failures as responses](errors.md). Any panic that escapes everything else becomes a `500`.
5. **Services.** The application boots, if it hasn't yet, and the request gets its services.

The kernel answers requests for the [health route](routing.md#the-health-route) itself, once the application has booted and before any middleware runs. On the way back out, the kernel adds the request's ID to the `X-Request-Id` header and logs the method, path, status, and duration.

<a name="global-middleware-and-routing"></a>
### Global middleware and routing

Next, the request passes through the global [middleware](middleware.md), which run before routing. By default, the global middleware are `TrustHosts`, `HandleCors`, `SpoofMethods`, `TrimStrings`, and `ConvertEmptyStringsToNull`, plus any you've appended.

Then the router finds the matching route. If no route matches, Laravel Omega serves a matching file from `public/`. If no file matches either, your fallback route handles the request, or the response is a `404`.

<a name="the-route"></a>
### The route

The matched route runs its middleware, then its handler:

1. **The route file's group.** Routes from your web route file run the `web` group, which holds `EncryptCookies`, `StartSession`, `PreventRequestForgery`, and, in the skeleton, `HandleInertiaRequests`. API routes run the `api` group.
2. **The route's own middleware.** These come from the route and from the groups it's in.
3. **The handler.** It returns a response within the route's [limits](middleware.md#limits) on body size and time.

Laravel Omega renders errors and panics from the handler into a response before the route's middleware see it. It renders errors that the route's own middleware return just inside the group. In both cases, the error page still has access to what the group set up, such as the session. The finished response then travels back out through the middleware in reverse order.

<a name="focus-on-service-providers"></a>
## Focus on service providers

Packages plug into a Laravel Omega application through service providers. A provider configures, registers, and boots services, and it can add routes, middleware, and more.

Your application doesn't need a provider of its own. `src/app.rs` has the same hooks, such as `with_services` and `booted`, and they always run after every package's provider. [Service providers](providers.md) covers these hooks in detail.
