# Templates

- [Introduction](#introduction)
- [Displaying Data](#displaying-data)
    - [Escaping](#escaping)
    - [Missing Data](#missing-data)
    - [Comments](#comments)
- [Expressions](#expressions)
    - [Values, Attributes and Items](#values-attributes-and-items)
    - [Operators](#operators)
- [Control Structures](#control-structures)
    - [If Statements](#if-statements)
    - [Loops](#loops)
    - [The Loop Variable](#the-loop-variable)
    - [Setting Variables](#setting-variables)
- [Filters](#filters)
    - [Available Filters](#available-filters)
    - [Custom Filters and Functions](#custom-filters-and-functions)
- [Tests](#tests)
- [Functions](#functions)
- [Layouts](#layouts)
    - [Including Views](#including-views)
- [Components With Macros](#components-with-macros)
    - [Component Attributes](#component-attributes)
- [Laravel Omega's Helpers](#laravels-helpers)
    - [Assets With Vite](#assets-with-vite)
    - [URLs](#urls)
    - [Forms and CSRF](#forms-and-csrf)
    - [Session Data](#session-data)
    - [Passing Data to Scripts](#passing-data-to-scripts)
- [Whitespace and Raw Blocks](#whitespace-and-raw-blocks)
- [What Isn't Supported](#what-isnt-supported)
- [Debugging Templates](#debugging-templates)
- [Coming From Blade](#coming-from-blade)

<a name="introduction"></a>
## Introduction

Laravel Omega's [views](views.md) are templates, rendered by [MiniJinja](https://docs.rs/minijinja): a Rust implementation of the [Jinja](https://jinja.palletsprojects.com) template language. If you know Blade, you'll find most of what you use every day: `{{ }}` displays data, `{% %}` holds control structures, layouts are extended and their blocks filled, and every value is escaped.

```html
<!-- resources/views/users/index.html -->

{% extends "layouts.app" %}

{% block content %}
    <h1>{{ title }}</h1>

    <ul>
        {% for user in users %}
            <li>{{ user.name }}</li>
        {% else %}
            <li>No users yet.</li>
        {% endfor %}
    </ul>
{% endblock %}
```

This page covers what you'll need to write templates for a Laravel Omega application. For everything MiniJinja can do, see its [syntax documentation](https://docs.rs/minijinja/latest/minijinja/syntax/index.html), and the lists of its [filters](https://docs.rs/minijinja/latest/minijinja/filters/index.html), [tests](https://docs.rs/minijinja/latest/minijinja/tests/index.html) and [functions](https://docs.rs/minijinja/latest/minijinja/functions/index.html). Jinja's own [template designer documentation](https://jinja.palletsprojects.com/en/stable/templates/) is a friendly tour of the language, though MiniJinja doesn't do [everything it describes](#what-isnt-supported).

<a name="displaying-data"></a>
## Displaying Data

Display the data a view is given by wrapping it in curly braces:

```html
<h1>Hello, {{ name }}</h1>
```

Any [expression](#expressions) works between the braces, such as a value transformed by a [filter](#filters):

```html
Hello, {{ name|upper }}. You have {{ orders|length }} orders.
```

<a name="escaping"></a>
### Escaping

Everything you display is escaped for HTML, as with Blade's `{{ }}` and PHP Laravel's `e()`, so data can't inject markup into your page. A value given as `None` displays nothing, and booleans display as `true` and `false` (where Blade displays `1` and nothing), so they're useful in attributes such as `aria-expanded="{{ open }}"`.

To display a value without escaping it, like Blade's `{!! !!}`, use the `safe` filter:

```html
<article>{{ post.body_html|safe }}</article>
```

> [!WARNING]
> Only display data you trust this way. Anything a user typed could inject scripts into your page. For markup your handler builds, such as HTML rendered from Markdown, prefer passing it with [`with_html`](views.md#passing-markup), which keeps the decision in Rust.

Lists and maps display as their contents, in a debugging form such as `["a", "b"]`. To display one the way you want, join it: `{{ tags|join(", ") }}`.

<a name="missing-data"></a>
### Missing Data

Displaying or looping over a variable the view wasn't given is an error, rather than nothing, so a misspelled name shows up the first time the view renders, with its file and line on the [debug page](errors.md#debug-mode). Check for data that may be missing with `is defined`, like Blade's `@isset`, except that a value given as `None` is defined; add `and user is not none` to rule it out too:

```html
{% if user is defined %}
    Hello, {{ user.name }}
{% else %}
    Hello, guest
{% endif %}
```

A bare `{% if user %}` works too, though it's also false for an empty string, zero, or an empty list or map. Reaching into a missing variable, as in `{% if user.name %}`, is an error, like displaying it. The `default` filter gives a fallback instead:

```html
<title>{{ title|default("Laravel") }}</title>
```

<a name="comments"></a>
### Comments

Comments are left out of the rendered HTML, like Blade's `{{-- --}}`:

```html
{# This comment won't be in the page. #}
```

<a name="expressions"></a>
## Expressions

<a name="values-attributes-and-items"></a>
### Values, Attributes and Items

Expressions are written much as in Rust or JavaScript. Strings are quoted with either kind of quote, and lists and maps are written as in JSON:

```html
{{ "Hello" }} {{ 'world' }} {{ 42 }} {{ 3.14 }} {{ true }} {{ none }}

{% set colors = ["red", "green"] %}
{% set sizes = {"small": 12, "large": 18} %}
```

The fields of a struct or map are reached with a dot, or with brackets when the name isn't a valid identifier. Items of a list are reached by index, counting back from the end with negative ones, and slices of a list by a range:

```html
{{ user.name }}
{{ user["first-name"] }}
{{ orders[0].number }}
{{ orders[-1].number }}
{{ items[1:3]|join(", ") }}
```

<a name="operators"></a>
### Operators

| Operators | |
| --- | --- |
| `+` `-` `*` `/` `%` | Arithmetic: `10 / 4` is `2.5`. |
| `//` `**` | Division rounded down, and powers: `7 // 2` is `3`, `2 ** 3` is `8`. |
| `==` `!=` `<` `<=` `>` `>=` | Comparison. |
| `and` `or` `not` | Logic. |
| `in` | Membership, in a list, string or map: `"admin" in roles`. |
| `~` | Joins values as strings: `"Order #" ~ order.id`. |
| `x if condition else y` | A conditional value, like PHP's `? :` ternary: `{{ "Active" if user.active else "Inactive" }}`. |
| `x is test` | A [test](#tests), such as `count is odd`. |
| `x\|filter` | A [filter](#filters), such as `name\|upper`. |

<a name="control-structures"></a>
## Control Structures

<a name="if-statements"></a>
### If Statements

`if`, `elif` and `else` work as Blade's `@if`, `@elseif` and `@else` do:

```html
{% if orders|length == 1 %}
    You have one order.
{% elif orders %}
    You have {{ orders|length }} orders.
{% else %}
    You haven't ordered anything yet.
{% endif %}
```

For Blade's `@unless`, use `not`: `{% if not user.verified %}`.

<a name="loops"></a>
### Loops

`for` loops over a list, like Blade's `@foreach`. Its `else` renders when there's nothing to loop over, like `@forelse`:

```html
<ul>
    {% for user in users %}
        <li>{{ user.name }}</li>
    {% else %}
        <li>No users.</li>
    {% endfor %}
</ul>
```

To loop over a map, use the `items` filter for its keys and values together:

```html
{% for name, score in scores|items %}
    {{ name }}: {{ score }}
{% endfor %}
```

A loop may skip items with a condition, and `{% continue %}` and `{% break %}` work as in Blade:

```html
{% for user in users if user.active %}
    {% if loop.index > 10 %}{% break %}{% endif %}
    <li>{{ user.name }}</li>
{% endfor %}
```

For nested data, such as a tree of categories, a `recursive` loop calls itself with `loop(..)`:

```html
<ul>
    {% for category in categories recursive %}
        <li>
            {{ category.name }}
            {% if category.children %}<ul>{{ loop(category.children) }}</ul>{% endif %}
        </li>
    {% endfor %}
</ul>
```

<a name="the-loop-variable"></a>
### The Loop Variable

Inside a loop, `loop` holds information about it, like Blade's `$loop`:

| Property | |
| --- | --- |
| `loop.index` | The current iteration, starting at 1, like `$loop->iteration`. |
| `loop.index0` | The current index, starting at 0, like `$loop->index`. |
| `loop.revindex`, `loop.revindex0` | The iterations remaining, counting down to 1, or to 0. |
| `loop.first`, `loop.last` | Whether this is the first, or the last, iteration. |
| `loop.length` | The number of items. |
| `loop.depth`, `loop.depth0` | How deep a `recursive` loop is, starting at 1, or at 0. |
| `loop.previtem`, `loop.nextitem` | The previous and next items, undefined at either end. |
| `loop.cycle(..)` | Cycles through its arguments, as in `loop.cycle("odd", "even")`. |
| `loop.changed(..)` | Whether its argument differs from the last iteration's, such as a group heading. |

<a name="setting-variables"></a>
### Setting Variables

`set` assigns a variable, like Blade's `@php` blocks:

```html
{% set total = orders|map(attribute="total")|sum %}
```

A block form captures rendered markup:

```html
{% set greeting %}Welcome back, {{ user.name }}!{% endset %}
```

`with` sets variables for its block only:

```html
{% with heading = "Users", count = users|length %}
    <h2>{{ heading }} ({{ count }})</h2>
{% endwith %}
```

A variable set inside a loop is forgotten when the iteration ends. To keep a running value, set it on a `namespace`:

```html
{% set totals = namespace(paid=0) %}
{% for order in orders if order.paid %}
    {% set totals.paid = totals.paid + order.total %}
{% endfor %}
Paid: {{ totals.paid }}
```

<a name="filters"></a>
## Filters

A filter transforms a value, written after it with `|`. Filters may take arguments, and chain from left to right:

```html
{{ name|title }}
{{ tags|join(", ") }}
{{ users|selectattr("active")|map(attribute="email")|join(", ") }}
```

A `filter` block applies a filter to a whole block of markup:

```html
{% filter upper %}
    This is shouting.
{% endfilter %}
```

<a name="available-filters"></a>
### Available Filters

| Strings | |
| --- | --- |
| `upper`, `lower` | Changes the case. |
| `title`, `capitalize` | Capitalizes each word, or just the first. |
| `trim` | Removes whitespace from either end. |
| `replace(from, to)` | Replaces text. |
| `split(separator)`, `lines` | Splits into a list, or into lines. |
| `format(..)` | Fills `%s` placeholders: `"%s of %s"\|format(page, pages)`. |
| `indent(width)` | Indents lines after the first. |
| `urlencode` | Encodes for a URL's query string. |
| `string` | Converts to a string. |

| Lists | |
| --- | --- |
| `length`, `count` | The number of items, also of a string or map. |
| `join(separator)` | Joins items into a string. |
| `first`, `last` | The first or last item. |
| `min`, `max`, `sum` | The smallest, largest, or total. |
| `sort`, `reverse`, `unique` | Sorts, reverses, or removes duplicates. `sort(attribute="name")` sorts by a field. |
| `map(attribute=..)` | Takes a field of each item: `users\|map(attribute="email")`. `map("upper")` applies a filter to each instead. |
| `select(test)`, `reject(test)` | Keeps, or drops, items that pass a test: `numbers\|select("odd")`. |
| `selectattr(field)`, `rejectattr(field)` | Keeps, or drops, items whose field is true, or passes a test: `users\|selectattr("role", "eq", "admin")`. |
| `groupby(field)` | Groups items by a field, each with a `grouper` and its `list`. |
| `batch(size)`, `slice(count)` | Splits into rows of a size, or into a number of columns. |
| `chain(..)`, `zip(..)` | Joins lists end to end, or pairs their items. |
| `list` | Converts to a list. |

| Numbers | |
| --- | --- |
| `round(precision)` | Rounds: `price\|round(2)`. |
| `abs` | The absolute value. |
| `int`, `float` | Converts to a number. |

| Dates | |
| --- | --- |
| `date(format)` | A date in [strftime's format](https://docs.rs/jiff/latest/jiff/fmt/strtime/), in UTC: `created_at\|date` is `October 5, 2026`, and `created_at\|date("%b %-d, %H:%M")` is `Oct 5, 14:30`. `tz="America/Chicago"` explicitly converts it for local display. Laravel Omega's own. |
| `ago` | How long ago, or until: `created_at\|ago` is `3 minutes ago`, or `in 2 hours`, from [`laravel::now()`](time.md#the-current-time), so tests can move it. Laravel Omega's own. |

Both take a date as your data serializes it, whichever library made it: a timestamp such as `2026-10-05T14:30:00Z`, a date and time without a zone, a date such as `2026-10-05`, or a Unix timestamp. Values without an offset are interpreted in UTC, or the explicit `date(tz=...)` timezone. A missing date displays nothing.

| Maps | |
| --- | --- |
| `items` | The keys and values, for a loop. |
| `dictsort` | The keys and values, sorted by key. |
| `attr(name)` | A field by name. |

| Other | |
| --- | --- |
| `default(value)`, `d(value)` | A fallback for a missing value. |
| `safe` | Marks a value as markup, to display without escaping. |
| `escape`, `e` | Escapes a value now, as displaying it would. |
| `js` | A value as JavaScript, safe anywhere in the page. See [Passing Data to Scripts](#passing-data-to-scripts). Laravel Omega's own. |
| `tojson` | A value as JSON. |
| `bool` | Converts to `true` or `false`. |
| `pprint` | A readable form of any value, for debugging. |

<a name="custom-filters-and-functions"></a>
### Custom Filters and Functions

To add filters and functions of your own, configure MiniJinja with `minijinja`, in `with_views` or through `app.views().minijinja(...)` in a service provider's `register`. Each is a Rust function or closure, whose arguments are converted from the template's values:

```rust
Application::configure()
    .with_views(|views, _| {
        views.minijinja(|environment| {
            environment.add_filter("money", |cents: i64| format!("${}.{:02}", cents / 100, cents % 100));
            environment.add_function("year", || 2026);
        });
    })
```

```html
{{ order.total|money }} &copy; {{ year() }}
```

Each call adds to the engine, so packages and your application add filters without replacing each other's. Your application's `with_views` runs after every provider's `register`, so its filters win when names collide.

Laravel Omega re-exports MiniJinja as `laravel::view::minijinja`, for its types, such as `Value`. The [`minijinja-contrib`](https://docs.rs/minijinja-contrib) crate has many more filters ready to add, such as `truncate` and `wordcount`.

<a name="tests"></a>
## Tests

A test checks a value, written after it with `is`, and negated with `is not`:

```html
{% if user is defined %} ... {% endif %}
{% if loop.index is divisibleby(3) %}<hr>{% endif %}
{% if name is not none %} ... {% endif %}
```

| Test | Passes when the value |
| --- | --- |
| `defined`, `undefined` | Was, or wasn't, given to the view. |
| `none` | Is `None`. |
| `true`, `false`, `boolean` | Is `true`, `false`, or either. |
| `odd`, `even`, `divisibleby(n)` | Is an odd or even number, or a multiple of `n`. |
| `number`, `integer`, `float`, `string` | Is of that type. |
| `sequence`, `mapping`, `iterable` | Is a list, a map, or anything a loop can go over. |
| `lower`, `upper` | Is a string all in lower, or upper, case. |
| `startingwith(text)`, `endingwith(text)` | Is a string that starts, or ends, with the text. |
| `in(list)` | Is in the list, as with the `in` operator. |
| `eq`, `ne`, `lt`, `le`, `gt`, `ge` | Compares as `==`, `!=`, `<`, `<=`, `>`, `>=` do, for filters such as `selectattr`. |
| `safe` | Is markup, which won't be escaped. |

<a name="functions"></a>
## Functions

MiniJinja's own functions:

| Function | |
| --- | --- |
| `range(stop)`, `range(start, stop, step)` | A list of numbers: `{% for i in range(1, 6) %}`. |
| `dict(..)` | A map from its arguments: `dict(size="large", color="red")`. |
| `namespace(..)` | An object that keeps values set inside loops. See [Setting Variables](#setting-variables). |
| `debug()` | Everything the template can see. See [Debugging Templates](#debugging-templates). |

Laravel Omega adds its [helpers](#laravels-helpers): `vite(..)`, `vite_react_refresh()`, `url(..)`, `route(..)`, `vendor_asset(..)`, `csrf_token()`, `csrf_field()`, `old(..)` and `session(..)`, and `attributes(..)`, for [components](#component-attributes).

<a name="layouts"></a>
## Layouts

Most pages share a layout. Define it once, with `block` tags marking the parts each page fills:

```html
<!-- resources/views/layouts/app.html -->

<!DOCTYPE html>
<html lang="en">
    <head>
        <title>{% block title %}{% endblock %} - Laravel</title>
        {{ vite("resources/css/app.css", "resources/js/app.ts") }}
    </head>
    <body>
        {% block content %}{% endblock %}
    </body>
</html>
```

A page extends the layout and fills its blocks, like Blade's `@extends` and `@section`:

```html
<!-- resources/views/users/index.html -->

{% extends "layouts.app" %}

{% block title %}Users{% endblock %}

{% block content %}
    <ul>
        {% for user in users %}
            <li>{{ user.name }}</li>
        {% endfor %}
    </ul>
{% endblock %}
```

A block may keep the layout's own content and add to it with `{{ super() }}`, like Blade's `@parent`. Layouts may extend layouts of their own, and a page's blocks are what Laravel Omega renders on its own as a [fragment](views.md#rendering-fragments).

<a name="including-views"></a>
### Including Views

To include one view in another, like Blade's `@include`, use `include`. The included view sees the same data:

```html
{% include "partials.nav" %}
```

To give it data of its own, like `@include('partials.header', ['heading' => 'Users'])`, wrap it in `with`:

```html
{% with heading = "Users" %}
    {% include "partials.header" %}
{% endwith %}
```

To include a view that may not exist, like `@includeIf`, add `ignore missing`: `{% include "partials.promo" ignore missing %}`.

<a name="components-with-macros"></a>
## Components With Macros

A macro is a reusable piece of markup that takes arguments, like a Blade component. Arguments may have defaults, and are given by position or by name. Define macros in their own view, and import them where you use them:

```html
<!-- resources/views/components.html -->

{% macro button(label, type="button", variant="primary") %}
    <button type="{{ type }}" class="button button-{{ variant }}">{{ label }}</button>
{% endmacro %}

{% macro card(title) %}
    <section class="card">
        <h2>{{ title }}</h2>
        {{ caller() }}
    </section>
{% endmacro %}
```

```html
{% import "components" as ui %}

{{ ui.button("Save", type="submit") }}

{% call ui.card("Orders") %}
    <p>{{ orders|length }} this week</p>
{% endcall %}
```

`call` passes markup to a macro, which displays it with `caller()`, like a Blade component's `$slot`. To import macros by name instead, use `from`: `{% from "components" import button, card %}`.

<a name="component-attributes"></a>
### Component Attributes

A component usually takes HTML attributes too, such as a class or a data attribute, to put on its element. Take them as a map, and display them with `attributes(..)`, like Blade's `$attributes`. Its `merge` method sets the component's defaults: a `class` or `style` it's given is added to its own, and any other attribute takes the place of its default:

```html
<!-- resources/views/components/button.html -->

{% macro button(variant="primary", attrs={}) -%}
    <button {{ attributes(attrs).merge(type="button", class=["btn", {"btn-primary": variant == "primary", "btn-ghost": variant == "ghost"}]) }}>
        {{ caller() }}
    </button>
{%- endmacro %}
```

```html
{% from "components.button" import button %}

{% call button(variant="ghost", attrs={
    "class": "mr-2",
    "type": "submit",
    "data-order": order.id,
    "title": "Ship to " ~ order.customer,
    "disabled": not order.can_ship,
}) %}
    Ship order
{% endcall %}
```

```html
<button type="submit" class="btn btn-ghost mr-2" data-order="42" title="Ship to O&#039;Brien &amp; Sons" disabled>
    Ship order
</button>
```

Attributes are a map, rather than arguments of the macro, because a macro can't take arguments it doesn't name, and most attributes, such as `data-order` or `aria-label`, aren't names an argument could have.

Each value is displayed as it would be on its own:

- Text and numbers are escaped. A value marked `safe` isn't, except for any `"`, which would end the attribute.
- `true` displays the attribute's bare name, as `disabled`, and `false`, `none` or a missing value leave it out.
- `class` may be a list of classes, and maps of classes to conditions, like Blade's `@class`: `["btn", {"active": is_active}]`. Any other attribute that's a list or map is an error.

To display a value without escaping it, such as text that already holds entities, mark that value `safe`, in the map. A filter applies before `~` does, so mark a value you build in parentheses, or only its last part is safe:

```html
{% call button(attrs={
    "title": "Tom &amp; Jerry"|safe,
    "data-label": ("&times; " ~ label)|safe,
}) %}
    Close
{% endcall %}
```

Each value is marked on its own: marking the whole map `safe` turns it into a string, which `attributes(..)` doesn't take. What `attributes(..)` displays is already markup, so it never needs `safe` itself. Markup passed with [`with_html`](views.md#passing-markup) is already safe, and so is markup from Laravel Omega's helpers. Most attributes are better as plain text, escaped: `"Tom & Jerry"` displays the same as the `safe` value above.

`merge` takes defaults whose names aren't valid arguments as a map, before the others: `.merge({"aria-label": label}, class="icon")`. Classes it adds leave out any that are already there, and styles are each ended with `;`. The component's defaults come first, then the other attributes, in the order they were given.

| Method | |
| --- | --- |
| `merge(..)` | The attributes, with the component's defaults. |
| `only(..)`, `except(..)` | Only the attributes with the given names, or all but them: `attributes(attrs).except("id")`. |
| `has(name)` | Whether there's an attribute with the name. |
| `get(name)` | An attribute's value, or `none`. |

Attributes are a value you can pass on, so a component built on another can add to its attributes and hand them over. `attributes(..)` gives attributes back as they are:

```html
{% macro icon_button(icon, attrs={}) -%}
    {% call button(attrs=attributes(attrs).merge({"aria-label": icon}, class="icon-button")) %}
        <i class="icon-{{ icon }}"></i>
    {% endcall %}
{%- endmacro %}
```

Attribute names that aren't valid in HTML, such as one with a space or a quote, are errors, since they could add attributes of their own. In Rust, attributes are `laravel::view::Attributes`, for engines of your own.

<a name="laravels-helpers"></a>
## Laravel Omega's Helpers

<a name="assets-with-vite"></a>
### Assets With Vite

The `vite` function renders the tags for your [Vite](https://vite.dev) entry points, like Blade's `@vite` directive. While the dev server runs (`npm run dev`), they point at it, with hot reloading. Otherwise, they come from your build (`npm run build`):

```html
<head>
    {{ vite("resources/css/app.css", "resources/js/app.ts") }}
</head>
```

It also takes a list, as in `{{ vite(["resources/css/app.css", "resources/js/app.ts"]) }}`. For React, put `{{ vite_react_refresh() }}` before it, like Blade's `@viteReactRefresh`.

<a name="urls"></a>
### URLs

The `url` function makes a full URL to a path of your application, like PHP Laravel's `url()` helper:

```html
<a href="{{ url("/about") }}">About us</a>
```

`vendor_asset` makes the URL of an asset a [package](packages.md#assets) serves, versioned with a hash of the file:

```html
<link rel="stylesheet" href="{{ vendor_asset("inspire", "inspire.css") }}">
```

`route` makes the URL of one of your routes. Rust code names a route's handler itself, which a template can't, so a template names the handler's path instead, as `route:list` prints it. Its last segments are enough, as long as only one handler's path ends with them:

```html
{# route.get("/posts/{post}", posts::show), with app::http::handlers::posts::show #}
<a href="{{ route("posts::show", post) }}">{{ post.title }}</a>
```

Its arguments fill the route's `{placeholders}` in order, as with [`laravel::url::route`](urls.md#route-parameters). A string or number is used as it is, and a map, such as a post, uses its `id`; pass another value yourself, such as `post.slug`. Keyword arguments fill placeholders by name, or are added to the query string:

```html
{{ route("posts::index") }}                       {# http://localhost/posts #}
{{ route("posts::show", post) }}                  {# http://localhost/posts/1 #}
{{ route("comments::show", post, comment) }}      {# http://localhost/posts/1/comments/2 #}
{{ route("posts::index", page=2) }}               {# http://localhost/posts?page=2 #}
```

A package's handlers are named by their own paths, such as `route("inspire::show")`. When more than one handler's path ends with the segments you name, such as yours and a package's `posts::show`, or none does, rendering the view fails with an error listing the handlers you might mean, so name more of the path.

The compiler can't check these names as it checks `laravel::url::route`. So renaming a handler or its module breaks the templates that name it when they render, as a renamed route breaks Blade's `route(..)`. Tests that render your views catch it.

View data may have the same name as one of Laravel Omega's helpers, such as a `url` you display. In that view, the data takes the function's place, so calling `url(..)` there fails with an error that says so.

<a name="forms-and-csrf"></a>
### Forms and CSRF

Forms in the `web` group need the session's [CSRF token](csrf.md). `csrf_field()` renders the hidden field for it, like Blade's `@csrf`:

```html
<form method="POST" action="/profile">
    {{ csrf_field() }}
    <!-- ... -->
</form>
```

`csrf_token()` gives the token itself. JavaScript clients can send it in an `X-CSRF-TOKEN` header. Read the current token when sending each request, since a login regenerates it. See [CSRF Protection](csrf.md#javascript-and-inertia).

A form re-rendered after failing validation is given its `errors`, each field's messages, as PHP Laravel's are. Every view has an `errors`, empty unless it's given one, so checking a field's needs no guard:

```html
<input name="email" value="{{ email }}">
{% if errors.email %}
    <p class="error">{{ errors.email[0] }}</p>
{% endif %}
```

A form that failed validation and was redirected back keeps what was typed with `old(..)`, like PHP Laravel's `old()` helper: the value the field was submitted with, or else its second argument. Name a nested field with dots, as in `old("address.city")`. Password fields are never kept:

```html
<input name="email" value="{{ old("email", user.email) }}">
```

See [Validation](validation.md#validating-in-a-handler) for handing a form its errors.

<a name="session-data"></a>
### Session Data

The `session` function reads a value from the [session](session.md), such as a flashed status message. A missing value is nothing:

```html
{% if session("status") %}
    <div class="alert">{{ session("status") }}</div>
{% endif %}
```

`csrf_token()`, `csrf_field()` and `session(..)` need a session, so they work in views rendered for the `web` group's routes.

<a name="passing-data-to-scripts"></a>
### Passing Data to Scripts

To hand data to JavaScript, convert it with the `js` filter, like Blade's `Js::from`, though always as a `` JSON.parse(`…`) `` expression, where `Js::from` writes strings and numbers as they are. It's a JavaScript expression that's safe anywhere in the page: in a script, and in any attribute, such as Alpine's `x-data`:

```html
<div x-data="{ points: {{ points|js }} }"></div>

<script>
    const points = {{ points|js }};
</script>
```

To put JSON itself in an attribute, for a script to read and parse, use the `tojson` filter, in a single-quoted attribute only:

```html
<div id="chart" data-points='{{ points|tojson }}'></div>
```

> [!WARNING]
> `tojson` doesn't escape double quotes, so in a double-quoted attribute, data could end the attribute and add attributes of its own. Use `js`, or single quotes.

<a name="whitespace-and-raw-blocks"></a>
## Whitespace and Raw Blocks

A `-` inside a tag's delimiter removes the whitespace on that side of it, including newlines, to keep the rendered HTML tidy:

```html
<ul>
    {%- for item in items %}
    <li>{{ item }}</li>
    {%- endfor %}
</ul>
```

To show template syntax as it is, such as in documentation or for a JavaScript framework that uses the same braces, wrap it in a `raw` block, like Blade's `@verbatim`:

```html
{% raw %}
    <div>{{ rendered by your JavaScript }}</div>
{% endraw %}
```

<a name="what-isnt-supported"></a>
## What Isn't Supported

MiniJinja implements Jinja's template language, but not everything around it. Coming from Jinja or Blade, these differ:

- **Methods of values.** Templates can't call methods, such as `name.upper()`, or PHP functions, as Blade can. Use [filters](#filters), and add your own for anything missing.
- **Filters beyond the built-in ones,** such as Jinja's `truncate`, `wordcount` or `striptags`. Add them from [`minijinja-contrib`](https://docs.rs/minijinja-contrib), or write your own.
- **Arbitrary code.** There's no equivalent of Blade's `@php`: templates display data, and logic belongs in your handler.
- **Blade-style components,** such as `<x-button>`. Use [macros](#components-with-macros).
- **Stacks,** Blade's `@push` and `@stack`. Use blocks, which a page fills, or pass what a layout needs as data.
- **Translations,** PHP Laravel's `__()` and Jinja's `{% trans %}`.

<a name="debugging-templates"></a>
## Debugging Templates

A template that fails to render, such as one that displays a misspelled variable, is a server error. In [debug mode](errors.md#debug-mode), its page shows the template's file and line, with the source around it.

To see everything a template can see, display `debug()`, like PHP Laravel's `@dump`:

```html
<pre>{{ debug() }}</pre>
```

<a name="coming-from-blade"></a>
## Coming From Blade

| Blade | Laravel Omega |
| --- | --- |
| `{{ $name }}` | `{{ name }}` |
| `{!! $html !!}` | `{{ html\|safe }}` |
| `{{-- comment --}}` | `{# comment #}` |
| `@if` / `@elseif` / `@else` / `@endif` | `{% if %}` / `{% elif %}` / `{% else %}` / `{% endif %}` |
| `@unless` | `{% if not .. %}` |
| `@isset($user)` | `{% if user is defined and user is not none %}` |
| `@foreach` / `@forelse` / `@empty` | `{% for %}`, with `{% else %}` for none |
| `@continue` / `@break` | `{% continue %}` / `{% break %}` |
| `$loop->iteration`, `$loop->index`, `$loop->first` | `loop.index`, `loop.index0`, `loop.first` |
| `@php $x = ...; @endphp` | `{% set x = ... %}` |
| `@extends('layouts.app')` | `{% extends "layouts.app" %}` |
| `@section` / `@yield` | `{% block %}`, in both the page and the layout |
| `@parent` | `{{ super() }}` |
| `@include('partials.nav')` | `{% include "partials.nav" %}` |
| `@include('partials.nav', [...])` | `{% with .. %}{% include "partials.nav" %}{% endwith %}` |
| `@includeIf('partials.promo')` | `{% include "partials.promo" ignore missing %}` |
| `<x-button>` components | Macros, with `{% call %}` for their slot |
| `$attributes->merge([...])` | `attributes(attrs).merge(...)` |
| `@class([...])` | A `class` list given to `attributes(..)` or `merge` |
| `@verbatim` | `{% raw %}` |
| `@vite([...])` | `{{ vite(...) }}` |
| `@viteReactRefresh` | `{{ vite_react_refresh() }}` |
| `@csrf` | `{{ csrf_field() }}` |
| `Js::from($data)` | `{{ data\|js }}` |
| `session('status')` | `{{ session("status") }}` |
| `old('email', $user->email)` | `{{ old("email", user.email) }}` |
| `url('/about')` | `{{ url("/about") }}` |
| `route('posts.show', $post)` | `{{ route("posts::show", post) }}` |
| `asset('vendor/courier/app.css')` | `{{ vendor_asset("courier", "app.css") }}` |
| `@dump($var)` | `{{ debug() }}` |
| `$post->created_at->format('F j, Y')` | `{{ post.created_at\|date("%B %-d, %Y") }}`, or just `\|date` |
| `$post->created_at->diffForHumans()` | `{{ post.created_at\|ago }}` |
