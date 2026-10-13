# Strings

- [Introduction](#introduction)
- [Available Methods](#available-methods)
- [Coming From `Str`](#coming-from-str)

<a name="introduction"></a>
## Introduction

Like PHP Laravel's `Str` class, Laravel Omega has helpers for the strings applications work with every day, such as URL slugs and identifiers in another case. They're methods on every string, from the `Str` trait, which the [prelude](README.md#the-prelude) imports:

```rust
use laravel::str::Str;

let slug = "Laravel Omega Is Here!".slug();   // laravel-omega-is-here
let column = "createdAt".snake();             // created_at
let component = "user-profile".studly();      // UserProfile
```

They work on a `String` too, and can be called as `Str::snake("createdAt")`, the way PHP Laravel's are.

<a name="available-methods"></a>
## Available Methods

| Method | Result |
| --- | --- |
| `"LaravelPhpFramework".snake()` | `laravel_php_framework` |
| `"LaravelPhpFramework".kebab()` | `laravel-php-framework` |
| `"laravel_php_framework".studly()` | `LaravelPhpFramework` |
| `"laravel_php_framework".camel()` | `laravelPhpFramework` |
| `"Hello World!".slug()` | `hello-world` |
| `"Hello World!".slug_with("_")` | `hello_world` |

`snake` and `kebab` split words before each capital letter and at whitespace, so `"Laravel Php Framework".snake()` is `laravel_php_framework` too, and a string of lowercase letters stays as it is. `studly` and `camel` split words at whitespace, `-` and `_`.

A slug keeps letters and digits in lowercase, joined by the separator, and drops everything else: `"user@host".slug()` is `user-at-host`.

<a name="coming-from-str"></a>
## Coming From `Str`

| PHP Laravel | Laravel Omega |
| --- | --- |
| `Str::snake($value)` | `value.snake()` |
| `Str::kebab($value)` | `value.kebab()` |
| `Str::studly($value)` | `value.studly()` |
| `Str::camel($value)` | `value.camel()` |
| `Str::slug($value)` | `value.slug()` |
| `Str::slug($value, '_')` | `value.slug_with("_")` |

`Str::slug` transliterates letters to ASCII first, so `Café` is `cafe`. Laravel Omega keeps letters as they are: `"Café".slug()` is `café`.
