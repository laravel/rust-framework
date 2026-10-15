# Templates

- [Introduction](#introduction)
- [Displaying data](#displaying-data)
    - [Escaping](#escaping)
    - [Missing data](#missing-data)
    - [Comments](#comments)
- [Expressions](#expressions)
    - [Values, attributes, and items](#values-attributes-and-items)
    - [Operators](#operators)
- [Control structures](#control-structures)
    - [If statements](#if-statements)
    - [Loops](#loops)
    - [The loop variable](#the-loop-variable)
    - [Setting variables](#setting-variables)
- [Filters](#filters)
    - [Available filters](#available-filters)
    - [Custom filters and functions](#custom-filters-and-functions)
- [Tests](#tests)
- [Functions](#functions)
- [Layouts](#layouts)
    - [Including views](#including-views)
- [Components with macros](#components-with-macros)
    - [Component attributes](#component-attributes)
- [Laravel Omega's helpers](#laravels-helpers)
    - [Assets with Vite](#assets-with-vite)
    - [URLs](#urls)
    - [Forms and CSRF](#forms-and-csrf)
    - [Session data](#session-data)
    - [Passing data to scripts](#passing-data-to-scripts)
- [Whitespace and raw blocks](#whitespace-and-raw-blocks)
- [What isn't supported](#what-isnt-supported)
- [Debugging templates](#debugging-templates)
- [Coming from Blade](#coming-from-blade)

<a name="introduction"></a>
## Introduction

Laravel Omega's [views](views.md) are templates that [MiniJinja](https://docs.rs/minijinja) renders. MiniJinja is a Rust implementation of the [Jinja](https://jinja.palletsprojects.com) template language. If you know Blade, you'll find most of what you use every day. `{{ }}` displays data, `{% %}` holds control structures, pages extend layouts and fill their blocks, and every value is escaped:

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

This page covers what you'll need day to day. For the full details, see MiniJinja's [syntax documentation](https://docs.rs/minijinja/latest/minijinja/syntax/index.html) and its lists of [filters](https://docs.rs/minijinja/latest/minijinja/filters/index.html), [tests](https://docs.rs/minijinja/latest/minijinja/tests/index.html), and [functions](https://docs.rs/minijinja/latest/minijinja/functions/index.html). Jinja's [template designer documentation](https://jinja.palletsprojects.com/en/stable/templates/) is also a friendly tour, though MiniJinja doesn't support [everything it describes](#what-isnt-supported).

<a name="displaying-data"></a>
## Displaying data

To display the data given to a view, wrap it in curly braces:

```html
<h1>Hello, {{ name }}</h1>
```

Any [expression](#expressions) works between the braces, such as a value transformed by a [filter](#filters):

```html
Hello, {{ name|upper }}. You have {{ orders|length }} orders.
```

<a name="escaping"></a>
### Escaping

Everything you display is escaped for HTML, as with Blade's `{{ }}`, so data can't inject markup into your page. A value of `None` displays nothing. Booleans display as `true` and `false`, where Blade displays `1` and nothing. That's handy for attributes such as `aria-expanded="{{ open }}"`.

To display a value without escaping it, like Blade's `{!! !!}`, use the `safe` filter:

```html
<article>{{ post.body_html|safe }}</article>
```

> [!WARNING]
> Display only data you trust this way, since anything a user typed could inject scripts into your page. For markup your handler builds, such as HTML rendered from Markdown, prefer passing it with [`with_html`](views.md#passing-markup), which keeps the decision in Rust.

Lists and maps display in a debugging form, such as `["a", "b"]`. To display one as readable text, join it: `{{ tags|join(", ") }}`.

<a name="missing-data"></a>
### Missing data

Displaying or looping over a variable the view wasn't given is an error, not an empty string. That way, a misspelled name shows up the first time the view renders, with its file and line on the [debug page](errors.md#debug-mode). To check for data that may be missing, use `is defined`, like Blade's `@isset`. Unlike `@isset`, `is defined` counts a value of `None` as defined, so add `and user is not none` to rule it out too:

```html
{% if user is defined %}
    Hello, {{ user.name }}
{% else %}
    Hello, guest
{% endif %}
```

A bare `{% if user %}` works too, though it's also false for an empty string, zero, or an empty list or map. Reaching into a missing variable, as in `{% if user.name %}`, is an error. To fall back to a value instead, use the `default` filter:

```html
<title>{{ title|default("Laravel") }}</title>
```

<a name="comments"></a>
### Comments

Comments stay out of the rendered HTML:

```html
{# This comment won't be in the page. #}
```

<a name="expressions"></a>
## Expressions

<a name="values-attributes-and-items"></a>
### Values, attributes, and items

Expressions look much like Rust or JavaScript. Strings take either kind of quote, and you write lists and maps as in JSON:

```html
{{ "Hello" }} {{ 'world' }} {{ 42 }} {{ 3.14 }} {{ true }} {{ none }}

{% set colors = ["red", "green"] %}
{% set sizes = {"small": 12, "large": 18} %}
```

Reach a field with a dot, or with brackets when its name isn't a valid identifier. Reach a list item by its index, where negative indexes count from the end, and a slice by a range:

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
| `in` | Membership in a list, string, or map: `"admin" in roles`. |
| `~` | Joins values as strings: `"Order #" ~ order.id`. |
| `x if condition else y` | A conditional value, like PHP's `? :` ternary: `{{ "Active" if user.active else "Inactive" }}`. |
| `x is test` | A [test](#tests), such as `count is odd`. |
| `x\|filter` | A [filter](#filters), such as `name\|upper`. |

<a name="control-structures"></a>
## Control structures

<a name="if-statements"></a>
### If statements

`if`, `elif`, and `else` work like Blade's `@if`, `@elseif`, and `@else`:

```html
{% if orders|length == 1 %}
    You have one order.
{% elif orders %}
    You have {{ orders|length }} orders.
{% else %}
    You haven't ordered anything yet.
{% endif %}
```

For Blade's `@unless`, use `not`, as in `{% if not user.verified %}`.

<a name="loops"></a>
### Loops

`for` loops over a list, like Blade's `@foreach`. Its `else` branch renders when there's nothing to loop over, like `@forelse`:

```html
<ul>
    {% for user in users %}
        <li>{{ user.name }}</li>
    {% else %}
        <li>No users.</li>
    {% endfor %}
</ul>
```

To loop over a map, use the `items` filter to get its keys and values together:

```html
{% for name, score in scores|items %}
    {{ name }}: {{ score }}
{% endfor %}
```

A loop can skip items with a condition, and `{% continue %}` and `{% break %}` work as they do in Blade:

```html
{% for user in users if user.active %}
    {% if loop.index > 10 %}{% break %}{% endif %}
    <li>{{ user.name }}</li>
{% endfor %}
```

For nested data, such as a tree of categories, a `recursive` loop can call itself with `loop(..)`:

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
### The loop variable

Inside a loop, the `loop` variable describes the current iteration, like Blade's `$loop`:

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
### Setting variables

`set` assigns a variable:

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

A variable set inside a loop is forgotten when the iteration ends. To keep a running total, set it on a `namespace`:

```html
{% set totals = namespace(paid=0) %}
{% for order in orders if order.paid %}
    {% set totals.paid = totals.paid + order.total %}
{% endfor %}
Paid: {{ totals.paid }}
```

<a name="filters"></a>
## Filters

Filters transform a value, and you write them after it with `|`. They can take arguments, and they chain from left to right:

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
### Available filters

| Strings | |
| --- | --- |
| `upper`, `lower` | Changes the case. |
| `title`, `capitalize` | Capitalizes each word, or only the first. |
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
| `map(attribute=..)` | Takes a field of each item: `users\|map(attribute="email")`. `map("upper")` applies a filter to each item instead. |
| `select(test)`, `reject(test)` | Keeps, or drops, items that pass a test: `numbers\|select("odd")`. |
| `selectattr(field)`, `rejectattr(field)` | Keeps, or drops, items whose field is true, or passes a test: `users\|selectattr("role", "eq", "admin")`. |
| `groupby(field)` | Groups items by a field, each group with a `grouper` and its `list`. |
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
| `date(format)` | A date in [strftime's format](https://docs.rs/jiff/latest/jiff/fmt/strtime/), in UTC: `created_at\|date` is `October 5, 2026`, and `created_at\|date("%b %-d, %H:%M")` is `Oct 5, 14:30`. Pass `tz="America/Chicago"` to convert it for local display. Added by Laravel Omega. |
| `ago` | How long ago, or until: `created_at\|ago` is `3 minutes ago`, or `in 2 hours`, measured from [`laravel::now()`](time.md#the-current-time), so tests can move it. Added by Laravel Omega. |

Both filters accept dates in the forms that date libraries serialize them to: a timestamp such as `2026-10-05T14:30:00Z`, a date and time without a zone, a date such as `2026-10-05`, or a Unix timestamp. They read values without an offset as UTC, or in the timezone given to `date(tz=...)`. A missing date displays nothing.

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
| `js` | A value as JavaScript, safe anywhere in the page. See [Passing data to scripts](#passing-data-to-scripts). Added by Laravel Omega. |
| `tojson` | A value as JSON. |
| `bool` | Converts to `true` or `false`. |
| `pprint` | A readable form of any value, for debugging. |

<a name="custom-filters-and-functions"></a>
### Custom filters and functions

To add your own filters and functions, configure MiniJinja with `minijinja` in `with_views`, or through `app.views().minijinja(...)` in a service provider's `register`. Each filter or function is a plain Rust function or closure:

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

Packages and your application can each add filters without replacing each other's. Your application's `with_views` runs after every provider's `register`, so its filters win when names collide.

Laravel Omega re-exports MiniJinja as `laravel::view::minijinja` for types such as `Value`. The [`minijinja-contrib`](https://docs.rs/minijinja-contrib) crate has many more filters you can add, such as `truncate` and `wordcount`.

<a name="tests"></a>
## Tests

Tests check a value. Write them after the value with `is`, or negate them with `is not`:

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
| `eq`, `ne`, `lt`, `le`, `gt`, `ge` | Compares as `==`, `!=`, `<`, `<=`, `>`, and `>=` do, for filters such as `selectattr`. |
| `safe` | Is markup, which won't be escaped. |

<a name="functions"></a>
## Functions

MiniJinja provides these functions:

| Function | |
| --- | --- |
| `range(stop)`, `range(start, stop, step)` | A list of numbers: `{% for i in range(1, 6) %}`. |
| `dict(..)` | A map from its arguments: `dict(size="large", color="red")`. |
| `namespace(..)` | An object that keeps values set inside loops. See [Setting variables](#setting-variables). |
| `debug()` | Everything the template can see. See [Debugging templates](#debugging-templates). |

Laravel Omega adds its [helpers](#laravels-helpers): `vite(..)`, `vite_react_refresh()`, `url(..)`, `route(..)`, `vendor_asset(..)`, `csrf_token()`, `csrf_field()`, `old(..)`, `session(..)`, and `attributes(..)` for [components](#component-attributes).

<a name="layouts"></a>
## Layouts

Most pages share a layout. Define it once, with `block` tags that mark the parts each page fills in:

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

A block can keep the layout's content and add to it with `{{ super() }}`, like Blade's `@parent`. Layouts can extend other layouts, and you can render any block on its own as a [fragment](views.md#rendering-fragments).

<a name="including-views"></a>
### Including views

To include one view in another, use `include`. The included view sees the same data:

```html
{% include "partials.nav" %}
```

To give it data of its own, wrap it in `with`:

```html
{% with heading = "Users" %}
    {% include "partials.header" %}
{% endwith %}
```

To include a view that may not exist, add `ignore missing`, as in `{% include "partials.promo" ignore missing %}`.

<a name="components-with-macros"></a>
## Components with macros

Macros are reusable pieces of markup that take arguments, much like Blade components. Arguments can have defaults, and you can pass them by position or by name. Define your macros in their own view and import them where you need them:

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

`call` passes markup to a macro, which displays it with `caller()`, like a Blade component's `$slot`. To import macros by name, use `from`, as in `{% from "components" import button, card %}`.

<a name="component-attributes"></a>
### Component attributes

Components usually accept extra HTML attributes for their element, such as a class or a data attribute. Take them as a map and display them with `attributes(..)`, like Blade's `$attributes`. Its `merge` method sets the component's defaults. A given `class` or `style` is added to the defaults, while any other attribute replaces its default:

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

You pass attributes as a map because a macro accepts only the arguments it names, and names like `data-order` or `aria-label` can't be arguments anyway. Each value displays as follows:

- Text and numbers are escaped. A value marked `safe` isn't, except for `"`, which would end the attribute.
- `true` displays the bare name, as in `disabled`, while `false`, `none`, or a missing value leaves the attribute out.
- `class` can be a list of classes and maps of classes to conditions, like Blade's `@class`: `["btn", {"active": is_active}]`. Any other list or map value is an error.

To skip escaping, such as for text that already holds entities, mark individual values `safe` in the map. Filters apply before `~`, so wrap a value you build in parentheses. Otherwise, only its last part is safe:

```html
{% call button(attrs={
    "title": "Tom &amp; Jerry"|safe,
    "data-label": ("&times; " ~ label)|safe,
}) %}
    Close
{% endcall %}
```

Don't mark the whole map `safe`, since that turns it into a string, which `attributes(..)` doesn't accept. The output of `attributes(..)`, markup from [`with_html`](views.md#passing-markup), and markup from Laravel Omega's helpers are already safe. Most of the time, plain escaped text is simpler. `"Tom & Jerry"` displays the same as the `safe` value above.

For defaults whose names aren't valid arguments, pass `merge` a map first, as in `.merge({"aria-label": label}, class="icon")`. Duplicate classes are skipped, and each style ends with `;`. The component's defaults come first, followed by the other attributes in the order given.

| Method | |
| --- | --- |
| `merge(..)` | The attributes, with the component's defaults. |
| `only(..)`, `except(..)` | Only the attributes with the given names, or all but them: `attributes(attrs).except("id")`. |
| `has(name)` | Whether there's an attribute with the name. |
| `get(name)` | An attribute's value, or `none`. |

You can pass attributes along, so a component built on another can add to its attributes and hand them over:

```html
{% macro icon_button(icon, attrs={}) -%}
    {% call button(attrs=attributes(attrs).merge({"aria-label": icon}, class="icon-button")) %}
        <i class="icon-{{ icon }}"></i>
    {% endcall %}
{%- endmacro %}
```

Attribute names that aren't valid HTML, such as a name with a space or a quote, are errors. In Rust, attributes are `laravel::view::Attributes`.

<a name="laravels-helpers"></a>
## Laravel Omega's helpers

<a name="assets-with-vite"></a>
### Assets with Vite

The `vite` function renders the tags for your [Vite](https://vite.dev) entry points, like Blade's `@vite` directive. While the dev server runs with `npm run dev`, the tags point at it for hot reloading. Otherwise, they point at your build from `npm run build`:

```html
<head>
    {{ vite("resources/css/app.css", "resources/js/app.ts") }}
</head>
```

`vite` also accepts a list, as in `{{ vite(["resources/css/app.css", "resources/js/app.ts"]) }}`. For React, put `{{ vite_react_refresh() }}` before it.

<a name="urls"></a>
### URLs

The `url` function generates a full URL to a path in your application:

```html
<a href="{{ url("/about") }}">About us</a>
```

`vendor_asset` generates the URL of an asset that a [package](packages.md#assets) serves, versioned with a hash of the file:

```html
<link rel="stylesheet" href="{{ vendor_asset("inspire", "inspire.css") }}">
```

`route` generates the URL of one of your routes. A template can't refer to a Rust handler directly, so it names the handler's path as `route:list` prints it. The last segments are enough, as long as only one handler's path ends with them:

```html
{# route.get("/posts/{post}", posts::show), with app::http::handlers::posts::show #}
<a href="{{ route("posts::show", post) }}">{{ post.title }}</a>
```

Arguments fill the route's `{placeholders}` in order, as with [`laravel::url::route`](urls.md#route-parameters). Strings and numbers are used as they are, and a map such as a post uses its `id`. To use another field, pass it yourself, such as `post.slug`. Keyword arguments fill placeholders by name, or go into the query string:

```html
{{ route("posts::index") }}                       {# http://localhost/posts #}
{{ route("posts::show", post) }}                  {# http://localhost/posts/1 #}
{{ route("comments::show", post, comment) }}      {# http://localhost/posts/1/comments/2 #}
{{ route("posts::index", page=2) }}               {# http://localhost/posts?page=2 #}
```

A package's handlers go by their own paths, such as `route("inspire::show")`. If no handler matches, or more than one does, such as yours and a package's `posts::show`, rendering fails with an error that lists the candidates. Name more of the path to pick one.

> [!WARNING]
> The compiler can't check these names the way it checks `laravel::url::route`, so renaming a handler or its module breaks templates that name it. Tests that render your views catch the broken name.

View data with the same name as a helper, such as a `url` you display, takes the helper's place in that view. Calling `url(..)` in that view then fails with an error that says so.

<a name="forms-and-csrf"></a>
### Forms and CSRF

Forms that post to routes in the `web` group need the session's [CSRF token](csrf.md). `csrf_field()` renders a hidden field for it, like Blade's `@csrf`:

```html
<form method="POST" action="/profile">
    {{ csrf_field() }}
    <!-- ... -->
</form>
```

`csrf_token()` returns the token itself, which JavaScript clients can send in an `X-CSRF-TOKEN` header. Read the current token for each request, since logging in regenerates it. See [CSRF protection](csrf.md#javascript-and-inertia).

When a form fails validation, the re-rendered view receives `errors` with each field's messages. Every view has an `errors` variable, empty by default, so you can check a field without a guard:

```html
<input name="email" value="{{ email }}">
{% if errors.email %}
    <p class="error">{{ errors.email[0] }}</p>
{% endif %}
```

To keep what the user typed, use `old(..)`, like Laravel Classic's `old()` helper. After a failed validation redirects back, `old(..)` returns the value the field was submitted with, or else its second argument. Name a nested field with dots, as in `old("address.city")`. Password fields are never kept:

```html
<input name="email" value="{{ old("email", user.email) }}">
```

To hand a form its errors, see [Validation](validation.md#validating-in-a-handler).

<a name="session-data"></a>
### Session data

The `session` function reads a value from the [session](session.md), such as a flashed status message. A missing value is `none`:

```html
{% if session("status") %}
    <div class="alert">{{ session("status") }}</div>
{% endif %}
```

`csrf_token()`, `csrf_field()`, and `session(..)` need a session, so they work only in views rendered for routes in the `web` group.

<a name="passing-data-to-scripts"></a>
### Passing data to scripts

To hand data to JavaScript, use the `js` filter, like Blade's `Js::from`. It always produces a `` JSON.parse(`…`) `` expression, which is safe anywhere in the page, both in scripts and in attributes such as Alpine's `x-data`:

```html
<div x-data="{ points: {{ points|js }} }"></div>

<script>
    const points = {{ points|js }};
</script>
```

To put raw JSON in an attribute for a script to parse, use the `tojson` filter, and only in a single-quoted attribute:

```html
<div id="chart" data-points='{{ points|tojson }}'></div>
```

> [!WARNING]
> `tojson` doesn't escape double quotes, so in a double-quoted attribute your data could break out and add attributes of its own. Use `js` or single quotes.

<a name="whitespace-and-raw-blocks"></a>
## Whitespace and raw blocks

A `-` inside a tag's delimiter removes the whitespace on that side, including newlines, to keep the rendered HTML tidy:

```html
<ul>
    {%- for item in items %}
    <li>{{ item }}</li>
    {%- endfor %}
</ul>
```

To output template syntax as it is, such as for a JavaScript framework that uses the same braces, wrap it in a `raw` block, like Blade's `@verbatim`:

```html
{% raw %}
    <div>{{ rendered by your JavaScript }}</div>
{% endraw %}
```

<a name="what-isnt-supported"></a>
## What isn't supported

If you're coming from Jinja or Blade, a few things work differently:

- **Methods of values.** Templates can't call methods such as `name.upper()`. Use [filters](#filters), and add your own for anything missing.
- **Filters beyond the built-in ones.** Jinja filters such as `truncate`, `wordcount`, and `striptags` aren't built in. Add them from [`minijinja-contrib`](https://docs.rs/minijinja-contrib), or write your own.
- **Arbitrary code.** Templates have no equivalent of Blade's `@php`. Templates display data, and logic belongs in your handler.
- **Blade-style components.** Tags such as `<x-button>` don't work. Use [macros](#components-with-macros).
- **Stacks.** Blade's `@push` and `@stack` have no equivalent. Use blocks, which a page fills, or pass what a layout needs as data.
- **Translations.** Laravel Classic's `__()` and Jinja's `{% trans %}` aren't available.

<a name="debugging-templates"></a>
## Debugging templates

A template that fails to render, such as one that displays a misspelled variable, causes a server error. In [debug mode](errors.md#debug-mode), the error page shows the template's file and line, with the source around it.

To see everything a template can see, display `debug()`:

```html
<pre>{{ debug() }}</pre>
```

<a name="coming-from-blade"></a>
## Coming from Blade

| Blade | Laravel Omega |
| --- | --- |
| `{{ $name }}` | `{{ name }}` |
| `{!! $html !!}` | `{{ html\|safe }}` |
| `{{-- comment --}}` | `{# comment #}` |
| `@if`, `@elseif`, `@else`, `@endif` | `{% if %}`, `{% elif %}`, `{% else %}`, `{% endif %}` |
| `@unless` | `{% if not .. %}` |
| `@isset($user)` | `{% if user is defined and user is not none %}` |
| `@foreach`, `@forelse`, `@empty` | `{% for %}`, with `{% else %}` for none |
| `@continue`, `@break` | `{% continue %}`, `{% break %}` |
| `$loop->iteration`, `$loop->index`, `$loop->first` | `loop.index`, `loop.index0`, `loop.first` |
| `@php $x = ...; @endphp` | `{% set x = ... %}` |
| `@extends('layouts.app')` | `{% extends "layouts.app" %}` |
| `@section`, `@yield` | `{% block %}`, in both the page and the layout |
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
| `$post->created_at->format('F j, Y')` | `{{ post.created_at\|date("%B %-d, %Y") }}`, or `\|date` alone |
| `$post->created_at->diffForHumans()` | `{{ post.created_at\|ago }}` |
