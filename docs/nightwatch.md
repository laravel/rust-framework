# Nightwatch

- [Introduction](#introduction)
- [Installation](#installation)
- [Running the agent](#running-the-agent)
    - [On Laravel Cloud](#on-laravel-cloud)
    - [Checking the agent](#checking-the-agent)
- [What's reported](#whats-reported)
- [Sampling](#sampling)

<a name="introduction"></a>
## Introduction

Once your application is in production, you need to know which requests are slow, which ones fail, and what your console commands did overnight. [Laravel Nightwatch](https://nightwatch.laravel.com) monitors all of that. Laravel reports your requests, failures, logs, and console commands to it, so your application appears in Nightwatch beside your team's other applications.

Your application doesn't talk to Nightwatch directly. It sends its records to the Nightwatch agent, a small process running beside it, which batches them and sends them on. Your application's own binary can be the agent, so a server that runs only your application needs nothing else.

<a name="installation"></a>
## Installation

Enable Laravel's `nightwatch` feature in your `Cargo.toml`:

```toml
laravel-rust = { path = "../rust-framework", features = ["nightwatch"] }
```

Then copy your environment's token from your application's settings in Nightwatch, and set it in production:

```ini
NIGHTWATCH_TOKEN=your-environment-token
```

You don't write any code. Nothing is reported without a token, so your local environment and your tests report nothing unless you give them one.

These are the other variables you may set:

| Variable | What it does |
| --- | --- |
| `NIGHTWATCH_REQUEST_SAMPLE_RATE`, `NIGHTWATCH_COMMAND_SAMPLE_RATE`, `NIGHTWATCH_EXCEPTION_SAMPLE_RATE` | The share of executions to report, from `0.0` to `1.0`. See [Sampling](#sampling). |
| `NIGHTWATCH_DEPLOY` | The deployment that records belong to, such as a commit. Laravel Cloud's deployment ID by default. |
| `NIGHTWATCH_SERVER` | The server's name. The host's name by default. |
| `NIGHTWATCH_INGEST_URI` | The agent's address, `127.0.0.1:2407` by default. |

<a name="running-the-agent"></a>
## Running the agent

Run the agent wherever your application runs, with the same `NIGHTWATCH_TOKEN`. The `nightwatch:agent` command runs it from your application's binary, as a long-running process under a process manager such as systemd:

```shell
./storefront nightwatch:agent
```

It listens on `NIGHTWATCH_INGEST_URI`, or on the address you pass with `--listen-on`. When it's told to stop, it first sends what's waiting, for up to `SERVER_SHUTDOWN_TIMEOUT`. Nightwatch's own agent works too.

Only your application should be able to reach the agent, never the internet. The agent ignores payloads sent with another token, but that isn't authentication.

<a name="on-laravel-cloud"></a>
### On Laravel Cloud

On Laravel Cloud, run the agent as a background process on each cluster that runs your application, with your binary's path:

```shell
/var/www/bin/storefront nightwatch:agent
```

Connecting Nightwatch in your environment's dashboard sets `NIGHTWATCH_TOKEN` for you, and sets your log channels to `stack` and `nightwatch`, which [Logging](logging.md#channels) reads. Each request's `Cloud-Request-ID` becomes its trace ID in Nightwatch.

<a name="checking-the-agent"></a>
### Checking the agent

The `nightwatch:status` command checks that your application can reach the agent:

```shell
cargo run -- nightwatch:status
```

<a name="whats-reported"></a>
## What's reported

Each request and console command is an execution, and the failures and logs within it share its ID, so Nightwatch shows them together.

- **Requests**, with their route, handler, status, client IP, headers, and how long the middleware, the handler, and sending the response took. Request bodies are never sent, and the values of credential headers, such as `Authorization` and `Cookie`, are replaced with their length. Files from `public/` and [health checks](routing.md#the-health-route) aren't reported.
- **Failures** that Laravel [reports](errors.md#failures-and-expected-outcomes), with their type, the file and line they were made at, and their causes. Failures you report yourself with [`laravel::report`](errors.md#reporting-and-carrying-on) show as handled.
- **Logs** written during a request or command, at your [logging level](logging.md#log-levels), with your [context](context.md) values. Nightwatch receives them whatever your log channels are.
- **Console commands**, with their arguments and exit code. Long-running commands, such as `serve` and `queue:work`, aren't reported, but the requests that `serve` handles are.

Your application never waits for the agent while it handles a request. A thread of its own sends the records, and if the agent is slow or isn't running, records that don't fit in its queue are dropped, with a warning in your logs. A console command waits briefly for its records to reach the agent before it exits, and so does the server as it stops.

<a name="sampling"></a>
## Sampling

Reporting every request of a busy application uses up your Nightwatch quota quickly, so you may report a share of them:

```ini
NIGHTWATCH_REQUEST_SAMPLE_RATE=0.1
```

A request or command that isn't sampled reports nothing, unless a failure is reported during it. It's then sampled again at `NIGHTWATCH_EXCEPTION_SAMPLE_RATE`, which is `1.0` by default, so Nightwatch receives everything that execution did, along with the failure.
