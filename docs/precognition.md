# Precognition

- [Introduction](#introduction)
- [Live validation](#live-validation)
    - [Using Inertia](#using-inertia)
    - [Validating the fields the user filled in](#validating-the-fields-the-user-filled-in)
- [Validating lists](#validating-lists)
- [Customizing validation rules](#customizing-validation-rules)
- [Managing side effects](#managing-side-effects)
- [Testing](#testing)

<a name="introduction"></a>
## Introduction

Laravel Precognition lets your frontend find out how a request would turn out before it sends it for real. Its main use is live validation: a form shows each field's error as soon as the user fills the field in, using the validation rules your Rust handler already has, so you don't write the rules again in JavaScript.

When Laravel receives a precognitive request, it runs the route's middleware and resolves the handler's arguments, including the [`Valid<T>`](validation.md#handling-the-request) argument that validates the input. It doesn't run the handler itself, so nothing is saved and no email is sent.

<a name="live-validation"></a>
## Live validation

To let a route answer precognitive requests, attach the `HandlePrecognitiveRequests` middleware to it. Then validate the input with a `Valid<T>` or `ValidRequest<T>` argument, as you would for any form:

```rust
use laravel::http::middleware::HandlePrecognitiveRequests;
use laravel::prelude::*;

use crate::http::handlers::users;

pub fn routes(route: &mut Router) {
    route.post("/users", users::store).middleware(HandlePrecognitiveRequests);
}
```

```rust
use laravel::prelude::*;

#[laravel::input]
#[validate(anyone)]
pub struct StoreUser {
    #[validate(required, max_length(255))]
    name: String,
    #[validate(required, email)]
    email: String,
}

pub async fn store(Valid(input): Valid<StoreUser>) -> laravel::Result<Redirect> {
    // Create the user...

    Ok(Redirect::to("/users"))
}
```

A precognitive request carries a `Precognition: true` header. When its input passes validation, Laravel responds with a `204 No Content` and a `Precognition-Success: true` header instead of running your handler. When it doesn't, Laravel responds with the same `422` and [JSON errors](validation.md#validation-responses) that an API request gets, because Precognition's JavaScript libraries ask for JSON. If `authorize` returns `false`, the response is a `403`, as usual.

Because the handler doesn't run for a precognitive request, validation inside the handler's body, such as a call to `request.validate()`, doesn't run either. Validate with a handler argument so that precognitive requests reach your rules.

Responses to precognitive requests carry a `Precognition: true` header, and every response of the route carries `Vary: Precognition`, so caches keep the two kinds of responses apart.

> [!NOTE]
> The middleware that run before `HandlePrecognitiveRequests`, such as the `web` group's, see a precognitive request as an ordinary one. Attach `HandlePrecognitiveRequests` before the route's other middleware, so that they can tell the difference.

<a name="using-inertia"></a>
### Using Inertia

Inertia includes Precognition support. Pass the form's method and URL to `useForm`, then call `validate` with a field's name when the user leaves the field:

```tsx
import { useForm } from "@inertiajs/react";

export default function CreateUser() {
    const form = useForm("post", "/users", {
        name: "",
        email: "",
    });

    function submit(event: React.FormEvent) {
        event.preventDefault();
        form.submit();
    }

    return (
        <form onSubmit={submit}>
            <input
                value={form.data.email}
                onChange={(event) => form.setData("email", event.target.value)}
                onBlur={() => form.validate("email")}
            />
            {form.invalid("email") && <p>{form.errors.email}</p>}

            <button type="submit" disabled={form.processing}>
                Create user
            </button>
        </form>
    );
}
```

As the user fills in the form, Inertia sends precognitive requests to your route and fills `form.errors` with the field errors your rules return. While a request is on its way, `form.validating` is `true`. Submitting the form sends an ordinary Inertia request, which runs your handler. To learn more, check out the [Inertia forms documentation](https://inertiajs.com/docs/v3/the-basics/forms). Applications that don't use Inertia may use Laravel Precognition's own `laravel-precognition-vue` and `laravel-precognition-react` packages, which send the same requests.

<a name="validating-the-fields-the-user-filled-in"></a>
### Validating the fields the user filled in

A form's other fields are often still empty when the user fills in the first one, so Precognition's libraries ask Laravel to validate only the fields the user has changed. They list those fields, separated by commas, in a `Precognition-Validate-Only` header, such as `name,email`. Laravel then responds with the errors of the listed fields only, and with a `204` when the listed fields pass, even if the fields the user hasn't reached yet would fail.

<a name="validating-lists"></a>
## Validating lists

A field in a list or nested object is named by its path, such as `members.0.email`. A `*` in a field's name stands for one segment of the path, so you may validate a field of every item in a list, or every field of an object:

```js
// Validate the email of every member...
form.validate("members.*.email");

// Validate every field of the address...
form.validate("address.*");

// Validate every field of every member...
form.validate("members.*.*");
```

<a name="customizing-validation-rules"></a>
## Customizing validation rules

Sometimes a rule is too slow, or too costly, to run each time the user leaves a field. A [`rules` function](validation.md#adding-rules-from-the-request) may check the request's `is_precognitive` method and leave such a rule out of precognitive requests. For example, if a `NotBreached` [custom rule](validation.md#async-rules) sends an HTTP request to look a password up in a list of breached passwords, you may run it only when the user submits the form:

```rust
use laravel::hash::Password;
use laravel::prelude::*;
use laravel::validation::{Rule, Rules, ValidatesRequest};

#[laravel::input]
pub struct Register {
    #[validate(required, email)]
    email: String,
    #[validate(required, password)]
    password: Password,
}

impl ValidatesRequest for Register {
    async fn authorize(_request: &Request) -> laravel::Result<bool> {
        Ok(true)
    }

    async fn rules(&self, request: &Request, rules: Rules) -> laravel::Result<Rules> {
        if request.is_precognitive() {
            return Ok(rules);
        }

        Ok(rules.field("password", [Rule::custom(NotBreached)]))
    }
}
```

<a name="managing-side-effects"></a>
## Managing side effects

When you attach `HandlePrecognitiveRequests` to a route, think about whether the route's other middleware have side effects that a precognitive request shouldn't cause. For example, a middleware that counts each user's interactions with your application shouldn't count the requests that only validate a form. To skip the count, check the request's `is_precognitive` method:

```rust
use laravel::http::{Next, Request, Response, middleware};

#[middleware]
pub async fn count_interactions(request: Request, next: Next) -> Response {
    if !request.is_precognitive() {
        // Count the interaction...
    }

    next.run(request).await
}
```

Laravel's own middleware already do this. For example, `StartSession` doesn't save the session after a precognitive request, so the request doesn't use up the session's [flash data](session.md#flash-data) or change the previous URL that a redirect back goes to.

<a name="testing"></a>
## Testing

To send a precognitive request in a test, call `with_precognition`, which adds the `Precognition: true` header. To check that the input passed validation, call `assert_successful_precognition` on the response. It asserts a `204` with the `Precognition-Success: true` header:

```rust
use laravel::testing::prelude::*;

#[laravel::test]
async fn the_sign_up_form_validates_with_precognition(app: Application) {
    app.post("/users")
        .with_precognition()
        .header("precognition-validate-only", "name")
        .json(json!({ "name": "Taylor Otwell" }))
        .await
        .assert_successful_precognition();

    app.assert_database_missing("users", json!({ "name": "Taylor Otwell" })).await;
}
```

When the input doesn't pass, the response is a `422`, so the [validation assertions](testing.md#validation-assertions) such as `assert_invalid` work as they do for any JSON request.
