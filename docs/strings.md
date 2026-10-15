# Strings

- [Introduction](#introduction)
- [Available methods](#available-methods)

<a name="introduction"></a>
## Introduction

Applications are full of small string chores, like turning a post's title into a URL slug or a field name into a database column. Laravel Omega has helpers for these. They're methods on every string, provided by the `Str` trait, which the [prelude](README.md#the-prelude) imports for you:

```rust
use laravel::str::Str;

let slug = "Laravel Omega Is Here!".slug();   // laravel-omega-is-here
let column = "createdAt".snake();             // created_at
let component = "user-profile".studly();      // UserProfile
```

They work on a `String` too. You may also call them as functions, such as `Str::snake("createdAt")`.

<a name="available-methods"></a>
## Available methods

| Method | Result |
| --- | --- |
| `"LaravelOmegaFramework".snake()` | `laravel_omega_framework` |
| `"LaravelOmegaFramework".kebab()` | `laravel-omega-framework` |
| `"laravel_omega_framework".studly()` | `LaravelOmegaFramework` |
| `"laravel_omega_framework".camel()` | `laravelOmegaFramework` |
| `"Hello World!".slug()` | `hello-world` |
| `"Hello World!".slug_with("_")` | `hello_world` |

`snake` and `kebab` start a new word at each capital letter and at whitespace, so `"Laravel Omega Framework".snake()` is also `laravel_omega_framework`. They return a string that's already all lowercase letters unchanged. `studly` and `camel` split words at whitespace, `-`, and `_`.

A slug keeps letters and digits, including accented letters, in lowercase, so `"Café".slug()` is `café`. It joins words with the separator and drops everything else. An `@` becomes `at`, so `"user@host".slug()` is `user-at-host`.
