<p align="center">
  <a href="https://laravel.com" target="_blank">
    <img src="https://raw.githubusercontent.com/laravel/art/master/logo-lockup/5%20SVG/2%20CMYK/1%20Full%20Color/laravel-logolockup-cmyk-red.svg" width="400" alt="Laravel for Rust logo">
  </a>
</p>

<p align="center">
  <a href="https://github.com/laravel/rust-framework/actions/workflows/ci.yml"><img src="https://github.com/laravel/rust-framework/actions/workflows/ci.yml/badge.svg?branch=0.x" alt="CI status"></a>
  <a href="https://github.com/laravel/rust-framework/blob/0.x/LICENSE.md"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License"></a>
  <a href="https://laravel.com/rust/docs"><img src="https://img.shields.io/badge/docs-laravel.com-red.svg" alt="Documentation"></a>
</p>

<p align="center">
  <a href="#getting-started">Getting Started</a> ·
  <a href="https://laravel.com/rust/docs">Documentation</a> ·
  <a href="#contributing">Contributing</a> ·
  <a href="#contributors">Contributors</a> ·
  <a href="#license">License</a>
</p>

## About Laravel for Rust

> **Note:** This repository contains the core code of the Laravel for Rust framework. To build an application with Laravel for Rust, visit the main [Laravel for Rust repository](https://github.com/laravel/rust).

Laravel for Rust is a full-stack web framework for ambitious applications. It handles the foundational pieces of modern web development so you can focus on your product:

- [Simple, fast routing engine](https://laravel.com/rust/docs/routing).
- Expressive [request validation](https://laravel.com/rust/docs/validation).
- Multiple back-ends for [session](https://laravel.com/rust/docs/session) and [cache](https://laravel.com/rust/docs/cache) storage.
- Expressive, intuitive [database ORM](https://laravel.com/rust/docs/models).
- Database agnostic [schema migrations](https://laravel.com/rust/docs/migrations).
- [Robust background job processing](https://laravel.com/rust/docs/queues).
- [Concurrent task management](https://laravel.com/rust/docs/tasks).
- [Durable, fault-tolerant workflows](https://laravel.com/rust/docs/workflows).
- [Real-time event broadcasting](https://laravel.com/rust/docs/broadcasting).
- Modern full-stack frontend integration with [Inertia](https://laravel.com/rust/docs/inertia).

## Getting Started

New to Laravel for Rust? Start with the [installation guide](https://laravel.com/rust/docs/installation) and the rest of the [documentation](https://laravel.com/rust/docs).

To work on this repository itself:

```bash
git clone https://github.com/laravel/rust-framework.git
cd rust-framework
cargo test
```

The minimum supported Rust version is set by `rust-version` in [`Cargo.toml`](Cargo.toml).

## Contributing

Contributions are welcome. Before you open a pull request:

1. Check [open issues](https://github.com/laravel/rust-framework/issues) and [open pull requests](https://github.com/laravel/rust-framework/pulls) to avoid duplicate work.
2. Open an issue first for larger changes so the design can be discussed.
3. Add tests for behavior changes, and run `cargo test` and `cargo fmt --check` before pushing.
4. Keep each pull request focused on one change.

Please also follow the [Code of Conduct](https://laravel.com/docs/contributions#code-of-conduct).

## Contributors

Thanks to everyone who has contributed to Laravel for Rust.

<table>
  <tr><td align="center" valign="top" width="14.28%"><a href="https://github.com/ampagent"><img src="https://github.com/ampagent.png?s=100" width="100px;" alt="ampagent"/><br /><sub><b>ampagent</b></sub></a><br /><sub>1802 commits</sub></td><td align="center" valign="top" width="14.28%"><a href="https://github.com/taylorotwell"><img src="https://github.com/taylorotwell.png?s=100" width="100px;" alt="taylorotwell"/><br /><sub><b>taylorotwell</b></sub></a><br /><sub>555 commits</sub></td><td align="center" valign="top" width="14.28%"><a href="https://github.com/AlfonsoCampodonico"><img src="https://github.com/AlfonsoCampodonico.png?s=100" width="100px;" alt="AlfonsoCampodonico"/><br /><sub><b>AlfonsoCampodonico</b></sub></a><br /><sub>2 commits</sub></td><td align="center" valign="top" width="14.28%"><a href="https://github.com/m1guelpf"><img src="https://github.com/m1guelpf.png?s=100" width="100px;" alt="m1guelpf"/><br /><sub><b>m1guelpf</b></sub></a><br /><sub>2 commits</sub></td><td align="center" valign="top" width="14.28%"><a href="https://github.com/shuvroroy"><img src="https://github.com/shuvroroy.png?s=100" width="100px;" alt="shuvroroy"/><br /><sub><b>shuvroroy</b></sub></a><br /><sub>2 commits</sub></td><td align="center" valign="top" width="14.28%"><a href="https://github.com/joetannenbaum"><img src="https://github.com/joetannenbaum.png?s=100" width="100px;" alt="joetannenbaum"/><br /><sub><b>joetannenbaum</b></sub></a><br /><sub>2 commits</sub></td></tr>
  <tr><td align="center" valign="top" width="14.28%"><a href="https://github.com/drevantonder"><img src="https://github.com/drevantonder.png?s=100" width="100px;" alt="drevantonder"/><br /><sub><b>drevantonder</b></sub></a><br /><sub>1 commits</sub></td><td align="center" valign="top" width="14.28%"><a href="https://github.com/cole-robertson"><img src="https://github.com/cole-robertson.png?s=100" width="100px;" alt="cole-robertson"/><br /><sub><b>cole-robertson</b></sub></a><br /><sub>1 commits</sub></td><td align="center" valign="top" width="14.28%"><a href="https://github.com/ryangjchandler"><img src="https://github.com/ryangjchandler.png?s=100" width="100px;" alt="ryangjchandler"/><br /><sub><b>ryangjchandler</b></sub></a><br /><sub>1 commits</sub></td><td align="center" valign="top" width="14.28%"><a href="https://github.com/WendellAdriel"><img src="https://github.com/WendellAdriel.png?s=100" width="100px;" alt="WendellAdriel"/><br /><sub><b>WendellAdriel</b></sub></a><br /><sub>1 commits</sub></td></tr>
</table>

## Security Vulnerabilities

Please review [our security policy](https://github.com/laravel/rust-framework/security/policy) on how to report security vulnerabilities.

## License

The Laravel for Rust framework is open-sourced software licensed under the [MIT license](https://github.com/laravel/rust-framework/blob/0.x/LICENSE.md).
