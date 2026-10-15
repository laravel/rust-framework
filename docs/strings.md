# Strings

- [Introduction](#introduction)
- [Available methods](#available-methods)
- [Coming from `Str`](#coming-from-str)

<a name="introduction"></a>
## Introduction

Applications are full of small string chores, like turning a post's title into a URL slug or a field name into a database column. Like Laravel Classic's `Str` class, Laravel Omega has helpers for these. They're methods on every string, provided by the `Str` trait, which the [prelude](README.md#the-prelude) imports for you:

```rust
use laravel::str::Str;

let slug = "Laravel Omega Is Here!".slug();   // laravel-omega-is-here
let column = "createdAt".snake();             // created_at
let component = "user-profile".studly();      // UserProfile
```

They work on a `String` too. You may also call them as functions, such as `Str::snake("createdAt")`, the way you would in Laravel Classic.

<a name="available-methods"></a>
## Available methods

| Method | Result |
| --- | --- |
| `"LaravelPhpFramework".snake()` | `laravel_php_framework` |
| `"LaravelPhpFramework".kebab()` | `laravel-php-framework` |
| `"laravel_php_framework".studly()` | `LaravelPhpFramework` |
| `"laravel_php_framework".camel()` | `laravelPhpFramework` |
| `"Hello World!".slug()` | `hello-world` |
| `"Hello World!".slug_with("_")` | `hello_world` |

`snake` and `kebab` start a new word at each capital letter and at whitespace, so `"Laravel Php Framework".snake()` is also `laravel_php_framework`. They return a string that's already all lowercase letters unchanged. `studly` and `camel` split words at whitespace, `-`, and `_`.

A slug keeps letters and digits in lowercase, joins words with the separator, and drops everything else. An `@` becomes `at`, so `"user@host".slug()` is `user-at-host`.

<a name="coming-from-str"></a>
## Coming from `Str`

| Laravel Classic | Laravel Omega |
| --- | --- |
| `Str::snake($value)` | `value.snake()` |
| `Str::kebab($value)` | `value.kebab()` |
| `Str::studly($value)` | `value.studly()` |
| `Str::camel($value)` | `value.camel()` |
| `Str::slug($value)` | `value.slug()` |
| `Str::slug($value, '_')` | `value.slug_with("_")` |

> [!NOTE]
> Laravel Classic's `Str::slug` transliterates letters to ASCII, so `Café` becomes `cafe`. Laravel Omega keeps accented letters, so `"Café".slug()` is `café`.
