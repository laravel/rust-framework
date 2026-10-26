# Strings

- [Introduction](#introduction)
- [Available methods](#available-methods)
    - [Case](#case)
    - [Plurals](#plurals)
    - [Substrings](#substrings)
    - [Replacing](#replacing)
    - [Shortening and wrapping](#shortening-and-wrapping)
    - [Padding, masking, and cleaning](#padding-masking-and-cleaning)
    - [Matching](#matching)
- [Random strings and identifiers](#random-strings-and-identifiers)

<a name="introduction"></a>
## Introduction

Applications are full of small string chores, like turning a post's title into a URL slug or a field name into a database column. Laravel Omega has helpers for these. They're methods on every string, provided by the `Str` trait, which the [prelude](README.md#the-prelude) imports for you:

```rust
use laravel::str::Str;

let slug = "Laravel Omega Is Here!".slug();             // laravel-omega-is-here
let column = "createdAt".snake();                       // created_at
let heading = "email_notification_sent".headline();     // Email Notification Sent
let file = "app/Http/Kernel.rs".after_last("/");        // Kernel.rs
let preview = post.body.limit(100);
```

They work on a `String` too. You may also call them as functions, such as `Str::snake("createdAt")`. Lengths, positions, and widths count characters, not bytes, so `"这是一段中文".take(2)` is `这是`.

Methods that return part of the string, such as `after` and `take`, return a `&str` that borrows it. The rest return a new `String`.

<a name="available-methods"></a>
## Available methods

<a name="case"></a>
### Case

| Method | Result |
| --- | --- |
| `"LaravelOmegaFramework".snake()` | `laravel_omega_framework` |
| `"LaravelOmegaFramework".kebab()` | `laravel-omega-framework` |
| `"laravel_omega_framework".studly()` | `LaravelOmegaFramework` |
| `"laravel_omega_framework".camel()` | `laravelOmegaFramework` |
| `"a nice title uses the correct case".title()` | `A Nice Title Uses The Correct Case` |
| `"EmailNotificationSent".headline()` | `Email Notification Sent` |
| `"taylor otwell".upper_first()` | `Taylor otwell` |
| `"Taylor".lower_first()` | `taylor` |
| `"laravelOmega".split_upper()` | `["laravel", "Omega"]` |
| `"Hello World!".slug()` | `hello-world` |
| `"Hello World!".slug_with("_")` | `hello_world` |
| `"Ünïcödé".ascii()` | `Unicode` |

`snake` and `kebab` start a new word at each capital letter and at whitespace, so `"Laravel Omega Framework".snake()` is also `laravel_omega_framework`. They return a string that's already all lowercase letters unchanged. `studly` and `camel` split words at whitespace, `-`, and `_`.

`title` capitalizes the first letter of each word and lowercases the rest. A word starts after any character that isn't a letter, a digit, or an apostrophe, so `"o'neil's first-class"` is `O'neil's First-Class`. `headline` also splits words at `-`, `_`, and, in a single word, at capitals.

A slug keeps letters and digits, including accented letters, in lowercase, so `"Café".slug()` is `café`. It joins words with the separator and drops everything else. An `@` becomes `at`, so `"user@host".slug()` is `user-at-host`. To drop the accents too, call `ascii` first.

<a name="plurals"></a>
### Plurals

| Method | Result |
| --- | --- |
| `"photo".plural()` | `photos` |
| `"category".plural()` | `categories` |
| `"child".plural()` | `children` |
| `"BlogPost".plural()` | `BlogPosts` |
| `"blog_posts".singular()` | `blog_post` |
| `"people".singular()` | `person` |

`plural` and `singular` use the [`pluralizer`](https://docs.rs/pluralizer) crate's English rules, which cover irregular words such as `person` and `wolf`, and uncountable words such as `sheep` and `data`. In a name, they change the last word, after the last `-`, `_`, or capital, and keep its case, so `"CHILD".plural()` is `CHILDREN`. A word already in the form you ask for stays as it is, so `"photos".plural()` is `photos`. A word that ends in a letter outside ASCII, such as `café`, also stays as it is.

<a name="substrings"></a>
### Substrings

| Method | Result |
| --- | --- |
| `"app/Http/Kernel".after("/")` | `Http/Kernel` |
| `"app/Http/Kernel".after_last("/")` | `Kernel` |
| `"app/Http/Kernel".before("/")` | `app` |
| `"app/Http/Kernel".before_last("/")` | `app/Http` |
| `"[a] and [b]".between("[", "]")` | `a] and [b` |
| `"[a] and [b]".between_first("[", "]")` | `a` |
| `"https://laravel.com".chop_start("https://")` | `laravel.com` |
| `"Photograph.rs".chop_end(".rs")` | `Photograph` |
| `"Build something amazing!".take(5)` | `Build` |

When the string doesn't contain the search, or the search is empty, these return the whole string. `between` reads to the last `to`, and `between_first` to the first one after `from`. `chop_start` and `chop_end` remove the prefix or suffix once.

<a name="replacing"></a>
### Replacing

| Method | Result |
| --- | --- |
| `"this/string".start("/")` | `/this/string` |
| `"this/string".finish("/")` | `this/string/` |
| `"the fox the dog".replace_last("the", "a")` | `the fox a dog` |
| `"Hello World".replace_start("Hello", "Laravel")` | `Laravel World` |
| `"Hello World".replace_end("World", "Laravel")` | `Hello Laravel` |
| `"Tacos are great!".swap(&[("Tacos", "Burritos"), ("great", "fantastic")])` | `Burritos are fantastic!` |

`start` and `finish` leave a single copy of the prefix or suffix, so `"//this/string".start("/")` is also `/this/string`. `replace_start` and `replace_end` change the string only when it starts or ends with the search. `swap` makes every replacement in one pass, trying longer keys first, so `"ab".swap(&[("a", "b"), ("b", "a")])` is `ba`. For the first match, use the standard library's `replacen(search, replace, 1)`.

<a name="shortening-and-wrapping"></a>
### Shortening and wrapping

| Method | Result |
| --- | --- |
| `"The quick brown fox".limit(9)` | `The quick...` |
| `"The quick brown fox".limit_with(9, " →")` | `The quick →` |
| `"Perfectly balanced, as all things should be.".words(3)` | `Perfectly balanced, as...` |
| `"Perfectly balanced, as all things should be.".words_with(3, " >>>")` | `Perfectly balanced, as >>>` |
| `"This is my name".excerpt("my", 3)` | `Some("...is my na...")` |
| `"The quick brown fox".word_wrap(10)` | `The quick\nbrown fox` |
| `"Hello   world".word_count()` | `2` |

`limit` and `words` add the ending only when they cut the string, and trim the whitespace before it. `excerpt` finds the phrase without regard to case, keeps up to the radius in characters on each side, and returns `None` when the phrase isn't there. `word_wrap` breaks lines at spaces and keeps a word that's longer than the width on a line of its own.

<a name="padding-masking-and-cleaning"></a>
### Padding, masking, and cleaning

| Method | Result |
| --- | --- |
| `"42".pad_start(5, '0')` | `00042` |
| `"James".pad_end(10, '-')` | `James-----` |
| `"James".pad_both(10, '_')` | `__James___` |
| `"taylor@example.com".mask('*', 3..)` | `tay***************` |
| `"4242424242424242".mask('*', ..12)` | `************4242` |
| `"  laravel    framework  ".squish()` | `laravel framework` |
| `"The   Laravel   Framework".deduplicate(' ')` | `The Laravel Framework` |
| `"(555) 123-4567".digits()` | `5551234567` |

`mask` takes any range of character positions, and positions past the end are left alone. `squish` trims the string and replaces each run of whitespace with one space. `digits` keeps only the characters `0` to `9`.

<a name="matching"></a>
### Matching

`resembles` checks a string against a pattern in which `*` matches any characters, including none:

```rust
"posts/1/edit".resembles("posts/*");   // true
"posts/1/edit".resembles("*/edit");    // true
"posts".resembles("posts/*");          // false
```

The match is case-sensitive and covers the whole string. For anything more, use the [`regex`](https://docs.rs/regex) crate.

<a name="random-strings-and-identifiers"></a>
## Random strings and identifiers

The `laravel::str` module also has functions for random strings and unique IDs. They use the operating system's secure random number generator:

```rust
use laravel::str;

let token = str::random(40);         // 40 letters and digits
let password = str::password(16);    // letters, digits, and symbols
let id = str::uuid();                // a version 4 UUID
let ordered = str::uuid7();          // a version 7 UUID, which sorts by time
let ulid = str::ulid();              // a ULID, such as 01K7XRWX0E4CMFRGZ8F5T0XFJN
```

`password` includes at least one letter, one digit, and one symbol when it's at least three characters long. `uuid7` and `ulid` start with the system time in milliseconds, so they sort by the millisecond they were created in, which keeps database indexes compact. IDs from the same millisecond sort in random order. They return the `Uuid` and `Ulid` types, which `laravel::str` re-exports. Laravel Omega's database layer and route parameters accept both.

These functions panic if the operating system can't provide random numbers.
