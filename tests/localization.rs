use std::path::Path;
use std::sync::Mutex;

use laravel::Application;
use laravel::config::Env;
use laravel::container::Inject;
use laravel::foundation::StartupError;
use laravel::http::Request;
use laravel::lang;
use laravel::queue::{Queueable, job};
use laravel::routing::Router;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use laravel::validation::{Field, RuleError, Validate, ValidationRule};
use serde::Deserialize;
use serde_json::json;

use crate::support::TempDir;

const SPANISH: (&str, &str) = (
    "lang/es.json",
    r#"{
        "Welcome back, :name!": "¡Bienvenido de nuevo, :name!",
        ":name is here.": ":Name está aquí.",
        "The :attribute field is required.": "El campo :attribute es obligatorio.",
        "The :attribute field must be a valid email address.": "El campo :attribute debe ser un correo válido.",
        "The :attribute field is required when :other is :value.": "El campo :attribute es obligatorio cuando :other es :value.",
        "Please choose a :attribute.": "Elige un :attribute.",
        "The :attribute field must be a slug.": "El campo :attribute debe ser un slug.",
        "email address": "correo electrónico",
        "delivery method": "método de entrega",
        "shipping address": "dirección de envío",
        "Previous": "Anterior"
    }"#,
);

const PORTUGUESE: (&str, &str) = ("lang/pt_BR.json", r#"{"Dashboard": "Painel"}"#);

const FRENCH: (&str, &str) = (
    "lang/fr.json",
    r#"{"Settings": "Paramètres", "Dashboard": "Tableau de bord"}"#,
);

fn root(name: &str, files: &[(&str, &str)]) -> TempDir {
    TempDir::with_files(&format!("localization-{name}"), files)
}

fn configure(root: &Path) -> laravel::foundation::ApplicationBuilder {
    Application::configure().replace_env(Env::from_iter([
        ("APP_BASE_PATH", root.to_str().unwrap()),
        ("APP_FALLBACK_LOCALE", "fr"),
    ]))
}

#[tokio::test]
async fn text_is_translated_into_the_chosen_locale_then_its_language_then_the_fallback() {
    let root = root("lookups", &[SPANISH, PORTUGUESE, FRENCH]);

    configure(&root)
        .create()
        .scope(async || {
            assert_eq!(lang::locale(), "en");
            assert_eq!(
                lang::get!("Welcome back, :name!", name = "Taylor"),
                "Welcome back, Taylor!"
            );
            assert_eq!(lang::get!("Settings"), "Paramètres", "English falls back to French");

            lang::set_locale("es");
            assert_eq!(lang::locale(), "es");
            assert_eq!(
                lang::get!("Welcome back, :name!", name = "Taylor"),
                "¡Bienvenido de nuevo, Taylor!"
            );
            assert_eq!(lang::get!(":name is here.", name = "abigail"), "Abigail está aquí.");
            assert_eq!(lang::get!("Settings"), "Paramètres");
            assert_eq!(lang::get!("Not translated anywhere"), "Not translated anywhere");

            lang::set_locale("pt-br");
            assert_eq!(lang::get!("Dashboard"), "Painel");
            lang::set_locale("pt_PT");
            assert_eq!(
                lang::get!("Dashboard"),
                "Tableau de bord",
                "pt_BR is another variant of pt"
            );
        })
        .await;
}

#[derive(Debug, Deserialize, Validate)]
#[validate(anyone)]
#[expect(dead_code, reason = "only validation is exercised")]
struct Order {
    #[validate(required, email, label = "email address")]
    email: String,
    #[validate(required, messages(required = "Please choose a :attribute."))]
    size: String,
    #[validate(label = "delivery method")]
    delivery: Option<String>,
    #[validate(required_if("delivery", "ship"), label = "shipping address")]
    address: Option<String>,
    #[validate(slug = Slug)]
    handle: Option<String>,
}

struct Slug;

impl ValidationRule for Slug {
    async fn validate(&self, field: &Field<'_>) -> Result<(), RuleError> {
        Err(field.reject("The :attribute field must be a slug."))
    }
}

fn shop(root: &Path) -> Application {
    configure(root)
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/orders", async |request: Request| -> laravel::Result<&'static str> {
                    lang::set_locale(request.preferred_locale());
                    request.validate::<Order>().await?;

                    Ok("ordered")
                });
            });
        })
        .create()
}

#[tokio::test]
async fn validation_messages_and_labels_are_translated() {
    let root = root("validation", &[SPANISH]);
    let input = json!({"email": "taylor", "delivery": "ship", "handle": "Not a slug"});

    let response = shop(&root)
        .post("/api/orders")
        .header("accept-language", "es-MX,es;q=0.9,en;q=0.5")
        .json(input.clone())
        .await;

    response.assert_status(422);
    assert_eq!(
        response.json()["errors"],
        json!({
            "email": ["El campo correo electrónico debe ser un correo válido."],
            "size": ["Elige un size."],
            "address": ["El campo dirección de envío es obligatorio cuando método de entrega es ship."],
            "handle": ["El campo handle debe ser un slug."]
        })
    );

    let response = shop(&root).post("/api/orders").json(input).await;

    assert_eq!(
        response.json()["errors"]["email"],
        json!(["The email address field must be a valid email address."])
    );
}

#[tokio::test]
async fn the_preferred_locale_is_the_best_match_among_the_applications_languages() {
    let root = root("negotiation", &[SPANISH, PORTUGUESE]);
    let app = configure(&root)
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/locale", async |request: Request| request.preferred_locale());
            });
        })
        .create();

    for (header, expected) in [
        (Some("fr, es-MX;q=0.8"), "es"),
        (Some("de;q=0.9, pt;q=0.8"), "pt_BR"),
        (Some("pt-BR"), "pt_BR"),
        (Some("es;q=0, en;q=0.5"), "en"),
        (Some("*"), "en"),
        (Some("de"), "en"),
        (None, "en"),
    ] {
        let request = app.get("/locale");
        let request = match header {
            Some(header) => request.header("accept-language", header),
            None => request,
        };

        assert_eq!(request.await.text(), expected, "{header:?}");
    }
}

#[cfg(feature = "minijinja")]
#[tokio::test]
async fn templates_translate_text_and_escape_the_replacements() {
    let root = root(
        "views",
        &[
            SPANISH,
            (
                "resources/views/welcome.html",
                r#"<h1>{{ __("Welcome back, :name!", name=name) }}</h1>"#,
            ),
        ],
    );

    let html = configure(&root)
        .create()
        .scope(async || {
            lang::set_locale("es");

            laravel::view::view("welcome", laravel::view::data! { name => "<b>Taylor</b>" }).render()
        })
        .await
        .unwrap();

    assert_eq!(
        html.into_string(),
        "<h1>¡Bienvenido de nuevo, &lt;b&gt;Taylor&lt;/b&gt;!</h1>"
    );
}

#[derive(Default)]
struct Locales(Mutex<Vec<String>>);

#[derive(Queueable)]
struct SendReceipt;

#[job]
impl SendReceipt {
    async fn handle(self, locales: Inject<Locales>) -> laravel::Result<()> {
        locales.0.lock().unwrap().push(format!(
            "{}: {}",
            lang::locale(),
            lang::get!("Welcome back, :name!", name = "Taylor")
        ));

        Ok(())
    }
}

#[tokio::test]
async fn queued_jobs_run_in_the_locale_they_were_dispatched_in() {
    let root = root("jobs", &[SPANISH]);
    let app = configure(&root)
        .with_config(|config, _| config.queue.default = "sync".into())
        .with_services(|services| {
            services.instance(Locales::default());
        })
        .create();

    app.scope(async || {
        SendReceipt.dispatch().await.unwrap();
        lang::set_locale("es");
        SendReceipt.dispatch().await.unwrap();
    })
    .await;

    assert_eq!(
        *app.resolve::<Locales>().await.0.lock().unwrap(),
        ["en: Welcome back, Taylor!", "es: ¡Bienvenido de nuevo, Taylor!"]
    );
}

#[test]
fn a_translation_file_that_is_not_an_object_of_strings_stops_the_application() {
    let root = root("invalid", &[("lang/es.json", r#"{"Dashboard": ["Tablero"]}"#)]);

    let Err(StartupError::Translations(error)) = configure(&root).try_create() else {
        panic!("the application started");
    };

    assert!(error.contains("es.json` isn't a JSON object of strings"), "{error}");
}

#[cfg(feature = "database")]
#[tokio::test]
async fn page_links_are_translated() {
    let root = root("pagination", &[SPANISH]);

    let links = configure(&root)
        .create()
        .scope(async || {
            lang::set_locale("es");

            serde_json::to_value(laravel::pagination::Paginator::new(vec![3, 4], 10, 2, 2)).unwrap()["links"].clone()
        })
        .await;

    assert_eq!(links[0]["label"], "&laquo; Anterior");
    assert_eq!(links[6]["label"], "Next &raquo;", "the files don't translate Next");
}

const PLURALS: &[(&str, &str)] = &[
    (
        "lang/es.json",
        r#"{
            "There is one apple|There are many apples": "Hay una manzana|Hay muchas manzanas",
            "{0} There are none|[1,19] There are some|[20,*] There are many": "{0} No hay|[1,19] Hay algunas|[20,*] Hay muchas",
            "{1} :value minute ago|[2,*] :value minutes ago": "{1} hace :value minuto|[2,*] hace :value minutos",
            "{0} There are none|{1} There is one|[2,*] There are :count": "{0} No hay|{1} Hay una|[2,*] Hay :count"
        }"#,
    ),
    ("lang/ru.json", r#"{"file|files": "файл|файла|файлов"}"#),
];

#[tokio::test]
async fn choices_pick_the_form_for_the_count() {
    let root = root("choices", PLURALS);

    configure(&root)
        .create()
        .scope(async || {
            let apples = "There is one apple|There are many apples";
            assert_eq!(lang::choice!(apples, 1), "There is one apple");
            assert_eq!(lang::choice!(apples, 10), "There are many apples");

            let ranges = "{0} There are none|[1,19] There are some|[20,*] There are many";
            assert_eq!(lang::choice!(ranges, 0), "There are none");
            assert_eq!(lang::choice!(ranges, 19), "There are some");
            assert_eq!(lang::choice!(ranges, 20), "There are many");

            let minutes = "{1} :value minute ago|[2,*] :value minutes ago";
            assert_eq!(lang::choice!(minutes, 5, value = 5), "5 minutes ago");

            let counted = "{0} There are none|{1} There is one|[2,*] There are :count";
            assert_eq!(lang::choice!(counted, 3), "There are 3");
            assert_eq!(lang::choice!(counted, 2.5), "There are 2.5");
            assert_eq!(lang::choice!(counted, vec!["a", "b", "c"]), "There are 3");
            assert_eq!(lang::choice!(counted, &["a"][..]), "There is one");

            lang::set_locale("es");
            assert_eq!(lang::choice!(apples, 1), "Hay una manzana");
            assert_eq!(lang::choice!(apples, 10), "Hay muchas manzanas");
            assert_eq!(lang::choice!(ranges, 25), "Hay muchas");
            assert_eq!(lang::choice!(minutes, 1, value = 1), "hace 1 minuto");
            assert_eq!(lang::choice!(counted, 1234), "Hay 1234");
        })
        .await;
}

#[tokio::test]
async fn choices_use_the_plural_rule_of_the_translations_language() {
    let root = root("plural-rules", PLURALS);

    configure(&root)
        .create()
        .scope(async || {
            lang::set_locale("ru");
            assert_eq!(lang::choice!("file|files", 1), "файл");
            assert_eq!(lang::choice!("file|files", 3), "файла");
            assert_eq!(lang::choice!("file|files", 5), "файлов");
            assert_eq!(lang::choice!("file|files", 21), "файл");

            lang::set_locale("en");
            assert_eq!(
                lang::choice!("one apple|many apples", 0),
                "one apple",
                "untranslated text uses the fallback locale's rule, French, where zero is singular"
            );
        })
        .await;
}

#[tokio::test]
async fn a_count_replacement_replaces_the_count() {
    let root = root("count-replacement", &[]);

    configure(&root)
        .create()
        .scope(async || {
            assert_eq!(
                lang::choice!("{1} :count foos|[2,*] :count foos", 1234, count = "1,234"),
                "1,234 foos"
            );
            assert_eq!(lang::choice!(":Count|:COUNT", 2, count = "many"), "MANY");
        })
        .await;
}

#[cfg(feature = "minijinja")]
#[tokio::test]
async fn templates_choose_forms_for_numbers_and_lists() {
    let root = root(
        "view-choices",
        &[
            PLURALS[0],
            (
                "resources/views/apples.html",
                r#"{{ trans_choice("There is one apple|There are many apples", count) }}, {{ trans_choice("{0} There are none|{1} There is one|[2,*] There are :count", apples) }}, {{ trans_choice("{1} :value minute ago|[2,*] :value minutes ago", 2, value=name) }}"#,
            ),
        ],
    );

    let html = configure(&root)
        .create()
        .scope(async || {
            lang::set_locale("es");

            laravel::view::view(
                "apples",
                laravel::view::data! { count => 1, apples => vec!["a", "b"], name => "<b>2</b>" },
            )
            .render()
        })
        .await
        .unwrap();

    assert_eq!(
        html.into_string(),
        "Hay una manzana, Hay 2, hace &lt;b&gt;2&lt;/b&gt; minutos"
    );
}

#[tokio::test]
async fn translations_can_be_checked_and_read_in_another_locale() {
    let root = root(
        "for-locale",
        &[
            SPANISH,
            FRENCH,
            ("lang/en.json", r#"{"Settings": "Settings"}"#),
            PLURALS[1],
        ],
    );

    configure(&root)
        .create()
        .scope(async || {
            assert!(lang::is_locale("en"));
            assert!(lang::is_locale("EN"));
            assert_eq!(lang::fallback(), "fr");

            assert!(lang::has("Settings"), "the current language's own file has it");
            assert!(lang::has("Dashboard"), "the fallback language has it");
            assert!(!lang::has("Not translated anywhere"));
            assert!(!lang::has_for_locale("en", "Dashboard"));
            assert!(lang::has_for_locale("fr", "Dashboard"));
            assert!(lang::has_for_locale("es", "Previous"));
            assert!(
                !lang::has_for_locale("es", "Settings"),
                "has_for_locale skips the fallback"
            );

            assert_eq!(
                lang::get_for_locale!("es", "Welcome back, :name!", name = "Taylor"),
                "¡Bienvenido de nuevo, Taylor!"
            );
            assert_eq!(lang::get_for_locale!("es", "Settings"), "Paramètres");
            assert_eq!(lang::choice_for_locale!("ru", "file|files", 5), "файлов");
            assert_eq!(lang::locale(), "en", "the current language doesn't change");

            lang::set_fallback("es");
            assert_eq!(lang::fallback(), "es");
            assert_eq!(lang::get!("Previous"), "Anterior");
            assert_eq!(lang::get!("Settings"), "Settings");
        })
        .await;
}

#[tokio::test]
async fn lines_can_be_added_while_the_application_runs() {
    let root = root("add-lines", &[SPANISH]);
    let app = configure(&root).create();

    app.scope(async || {
        lang::set_locale("es");
        lang::add_lines("es", [("Dashboard", "Panel"), ("Previous", "Atrás")]);
        lang::add_lines("de", [("Dashboard", "Übersicht")]);

        assert_eq!(lang::get!("Dashboard"), "Panel");
        assert_eq!(lang::get!("Previous"), "Atrás", "added lines replace the files'");
    })
    .await;

    app.scope(async || {
        lang::set_locale("de");
        assert_eq!(
            lang::get!("Dashboard"),
            "Übersicht",
            "other requests see the added lines"
        );
    })
    .await;
}

#[tokio::test]
async fn missing_translations_go_through_the_handler() {
    let root = root("missing", &[SPANISH]);
    let missing = std::sync::Arc::new(Mutex::new(Vec::new()));
    let recorded = std::sync::Arc::clone(&missing);

    configure(&root)
        .with_services(move |app| {
            app.handle_missing_translations_using(move |text, locale| {
                recorded.lock().unwrap().push(format!("{locale}: {text}"));

                (text == "Hello :name").then(|| lang::get!("Welcome back, :name!"))
            });
        })
        .create()
        .scope(async || {
            lang::set_locale("es");

            assert_eq!(
                lang::get!("Hello :name", name = "Taylor"),
                "¡Bienvenido de nuevo, Taylor!"
            );
            assert_eq!(lang::get!("Untranslated"), "Untranslated");
            assert_eq!(lang::get!("Previous"), "Anterior");
            assert!(!lang::has("Untranslated"), "has doesn't call the handler");
            assert_eq!(lang::choice!("apple|apples", 2), "apples");
        })
        .await;

    assert_eq!(
        *missing.lock().unwrap(),
        ["es: Hello :name", "es: Untranslated", "es: apple|apples"]
    );
}

#[tokio::test]
async fn the_lookup_order_can_be_changed() {
    let root = root("lookup-order", &[SPANISH, FRENCH]);

    configure(&root)
        .with_services(|app| {
            app.determine_translation_locales_using(|mut locales| {
                locales.reverse();
                locales
            });
        })
        .create()
        .scope(async || {
            lang::set_locale("fr");
            lang::set_fallback("es");
            lang::add_lines("es", [("Dashboard", "Tablero")]);

            assert_eq!(lang::get!("Dashboard"), "Tablero", "Spanish comes first");
            assert_eq!(lang::get!("Settings"), "Paramètres");
        })
        .await;
}

#[tokio::test]
async fn replacements_are_atomic_and_match_whole_names() {
    let root = root(
        "replacements",
        &[(
            "lang/en.json",
            r#"{"Hello :foo!": "Hello :foo!", "foo :i:c :u": "bar :i:c :u", "x :foo :foobar": "y :foobar :foo"}"#,
        )],
    );

    configure(&root)
        .create()
        .scope(async || {
            assert_eq!(
                lang::get!("Hello :foo!", foo = "baz:bar", bar = "abcdef"),
                "Hello baz:bar!"
            );
            assert_eq!(
                lang::get!("foo :i:c :u", i = "one", c = "two", u = "three"),
                "bar onetwo three"
            );
            assert_eq!(lang::get!("x :foo :foobar", foo = "a", foobar = "b"), "y b a");
            assert_eq!(lang::get!("<b>:foo</b>", foo = "x"), "<b>x</b>");
        })
        .await;
}

#[tokio::test]
async fn concurrent_requests_and_spawned_tasks_keep_their_own_locale() {
    let root = root("concurrency", &[SPANISH, FRENCH]);
    let app = configure(&root).create();
    let greet = |locale: &'static str| {
        app.scope(async move || {
            lang::set_locale(locale);
            tokio::task::yield_now().await;

            let spawned = laravel::task::spawn(async { lang::get!("Welcome back, :name!", name = "Taylor") })
                .await
                .unwrap();

            (lang::get!("Welcome back, :name!", name = "Taylor"), spawned)
        })
    };

    let (spanish, english) = tokio::join!(greet("es"), greet("en"));

    assert_eq!(spanish.0, "¡Bienvenido de nuevo, Taylor!");
    assert_eq!(
        spanish.1, "¡Bienvenido de nuevo, Taylor!",
        "a spawned task speaks its request's language"
    );
    assert_eq!(english.0, "Welcome back, Taylor!");
    assert_eq!(english.1, "Welcome back, Taylor!");
}

#[tokio::test]
async fn code_can_run_in_another_locale_without_changing_the_request() {
    let root = root("with-locale", &[SPANISH, FRENCH]);

    configure(&root)
        .create()
        .scope(async || {
            let (inside, spawned, changed) = lang::with_locale("es", async {
                let spawned = laravel::task::spawn(async { lang::locale() }).await.unwrap();
                let inside = lang::get!("Previous");
                lang::set_locale("fr");

                (inside, spawned, lang::get!("Settings"))
            })
            .await;

            assert_eq!(inside, "Anterior");
            assert_eq!(spawned, "es");
            assert_eq!(changed, "Paramètres", "set_locale changes the scoped language");
            assert_eq!(lang::locale(), "en", "the request is back in its own language");
            assert_eq!(lang::get!("Previous"), "Previous");
        })
        .await;
}

struct Receipt;

impl laravel::mail::Mailable for Receipt {
    fn build(&self) -> laravel::Result<laravel::mail::Message> {
        Ok(laravel::mail::Message::new()
            .subject(lang::get!("Welcome back, :name!", name = "Taylor"))
            .text(lang::locale()))
    }
}

struct Customer {
    email: &'static str,
    locale: &'static str,
}

impl laravel::notification::ReceivesMail for Customer {
    fn mail_address(&self) -> Option<laravel::mail::Address> {
        Some(laravel::mail::Address::new(self.email))
    }
}

struct Welcome;

impl laravel::notification::Notification<Customer> for Welcome {
    type Channels = laravel::notification::Mail;

    fn locale(&self, customer: &Customer) -> Option<String> {
        Some(customer.locale.to_owned())
    }
}

impl laravel::notification::ToMail<Customer> for Welcome {
    fn mail(&self, _: &Customer) -> laravel::Result<impl laravel::mail::Mailable> {
        Ok(Receipt)
    }
}

#[tokio::test]
async fn emails_and_notifications_are_built_in_their_recipients_locale() {
    let root = root("recipients", &[SPANISH, FRENCH]);

    configure(&root)
        .with_config(|config, _| config.queue.default = "sync".into())
        .create()
        .scope(async || {
            let mail = laravel::mail::fake();
            laravel::mail::to("ana@example.com")
                .locale("es")
                .send(Receipt)
                .await
                .unwrap();
            laravel::mail::to("ana@example.com")
                .locale("es")
                .queue(Receipt)
                .await
                .unwrap();
            laravel::mail::to("taylor@example.com").send(Receipt).await.unwrap();

            let sent = mail.sent::<Receipt>();
            assert_eq!(sent[0].subject(), "¡Bienvenido de nuevo, Taylor!");
            assert_eq!(sent[1].subject(), "Welcome back, Taylor!");
            assert_eq!(mail.queued::<Receipt>()[0].subject(), "¡Bienvenido de nuevo, Taylor!");
            assert_eq!(lang::locale(), "en");

            let notifications = laravel::notification::fake();
            let customers = [
                Customer {
                    email: "ana@example.com",
                    locale: "es",
                },
                Customer {
                    email: "taylor@example.com",
                    locale: "en",
                },
            ];
            laravel::notification::to(&customers[..]).send(Welcome).await.unwrap();
            laravel::notification::to(&customers[1])
                .locale("es")
                .send(Welcome)
                .await
                .unwrap();

            let subjects: Vec<String> = notifications
                .sent::<Welcome>()
                .iter()
                .map(|sent| sent.mail().unwrap().subject().to_owned())
                .collect();
            assert_eq!(
                subjects,
                [
                    "¡Bienvenido de nuevo, Taylor!",
                    "Welcome back, Taylor!",
                    "¡Bienvenido de nuevo, Taylor!"
                ]
            );
        })
        .await;
}

#[tokio::test]
async fn an_empty_translation_shows_the_text() {
    let root = root(
        "empty",
        &[("lang/es.json", r#"{"Settings": "", "file|files": ""}"#), FRENCH],
    );

    configure(&root)
        .create()
        .scope(async || {
            lang::set_locale("es");

            assert_eq!(lang::get!("Settings"), "Settings", "French isn't used either");
            assert!(lang::has("Settings"), "Spanish's own file has the text");
            assert!(!lang::has_for_locale("pt", "Settings"));
            assert_eq!(lang::choice!("file|files", 2), "files");
        })
        .await;
}

#[tokio::test]
async fn packages_translate_their_text_without_adding_languages_to_the_application() {
    let root = root("package-locales", &[("lang/es.json", r#"{"Dashboard": "Tablero"}"#)]);
    let app = configure(&root)
        .with_services(|app| {
            app.translations(laravel::embed!("tests/fixtures/package/lang"));
        })
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/locale", async |request: Request| request.preferred_locale());
            });
        })
        .create();

    assert_eq!(app.get("/locale").header("accept-language", "de").await.text(), "en");
    assert_eq!(
        app.get("/locale")
            .header("accept-language", "de, es;q=0.5")
            .await
            .text(),
        "es"
    );

    app.scope(async || {
        lang::set_locale("es");
        assert_eq!(lang::get!("Dashboard"), "Tablero", "the application's translation wins");
        assert_eq!(
            lang::get!("Settings"),
            "Ajustes",
            "the package's translation fills the gaps"
        );

        lang::set_locale("de");
        assert_eq!(lang::get!("Dashboard"), "Übersicht");
    })
    .await;
}

#[tokio::test]
async fn files_are_read_again_after_an_edit_in_debug_mode() {
    let root = root("reload", &[("lang/es.json", r#"{"Dashboard": "Tablero"}"#)]);
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("APP_DEBUG", "true"),
        ]))
        .create();

    app.scope(async || {
        lang::set_locale("es");
        lang::add_lines("es", [("Settings", "Ajustes")]);
        assert_eq!(lang::get!("Dashboard"), "Tablero");

        std::fs::write(root.join("lang/es.json"), r#"{"Dashboard": "Panel de control"}"#).unwrap();
        assert_eq!(lang::get!("Dashboard"), "Tablero", "a request checks the files once");
    })
    .await;

    app.scope(async || {
        lang::set_locale("es");
        assert_eq!(
            lang::get!("Dashboard"),
            "Panel de control",
            "the next request reads the edit"
        );
        assert_eq!(lang::get!("Settings"), "Ajustes", "added lines survive the reload");
    })
    .await;

    std::fs::write(root.join("lang/fr.json"), r#"{"Dashboard": "Tableau de bord"}"#).unwrap();
    app.scope(async || {
        lang::set_locale("fr");
        assert_eq!(lang::get!("Dashboard"), "Tableau de bord", "new files are read too");
    })
    .await;

    std::fs::write(root.join("lang/fr.json"), r#"{"Dashboard": ["broken"]}"#).unwrap();
    app.scope(async || {
        lang::set_locale("fr");
        assert_eq!(
            lang::get!("Dashboard"),
            "Tableau de bord",
            "a broken file keeps the last translations"
        );
    })
    .await;
}

#[tokio::test]
async fn files_are_read_once_outside_debug_mode() {
    let root = root("no-reload", &[("lang/es.json", r#"{"Dashboard": "Tablero"}"#)]);

    configure(&root)
        .create()
        .scope(async || {
            lang::set_locale("es");
            std::fs::write(root.join("lang/es.json"), r#"{"Dashboard": "Panel de control"}"#).unwrap();

            assert_eq!(lang::get!("Dashboard"), "Tablero");
        })
        .await;
}

#[tokio::test]
async fn lang_publish_writes_the_frameworks_text_to_a_language_file() {
    let root = root(
        "publish",
        &[("lang/es.json", r#"{"Previous": "Anterior", "Dashboard": "Tablero"}"#)],
    );
    let app = configure(&root).create();
    let read = |locale: &str| -> serde_json::Map<String, serde_json::Value> {
        serde_json::from_str(&std::fs::read_to_string(root.join(format!("lang/{locale}.json"))).unwrap()).unwrap()
    };

    app.command("lang:publish es")
        .await
        .assert_successful()
        .assert_error_output_contains("lang/es.json");

    let spanish = read("es");
    assert_eq!(spanish.keys().take(2).collect::<Vec<_>>(), ["Previous", "Dashboard"]);
    assert_eq!(spanish["Previous"], "Anterior", "translations stay");
    assert_eq!(spanish["Next"], "Next");
    assert_eq!(
        spanish["The :attribute field is required."],
        "The :attribute field is required."
    );
    assert_eq!(spanish["Reset your password"], "Reset your password");

    app.command("lang:publish es --force").await.assert_successful();
    assert_eq!(read("es")["Previous"], "Previous");
    assert_eq!(read("es")["Dashboard"], "Tablero", "the application's own text stays");

    app.command("lang:publish").await.assert_successful();
    assert_eq!(
        read("en")["Next"],
        "Next",
        "without a language, APP_LOCALE's file is written"
    );

    app.command("lang:publish ../secrets").await.assert_failed();
    std::fs::write(root.join("lang/fr.json"), "[]").unwrap();
    app.command("lang:publish fr")
        .await
        .assert_failed()
        .assert_error_output_contains("isn't a JSON object of strings");

    let nested = r#"{"Order": {"one": "Bestellung"}}"#;
    std::fs::write(root.join("lang/de.json"), nested).unwrap();
    app.command("lang:publish de")
        .await
        .assert_failed()
        .assert_error_output_contains("de.json` isn't a JSON object of strings");
    assert_eq!(
        std::fs::read_to_string(root.join("lang/de.json")).unwrap(),
        nested,
        "the file is left as it was"
    );
}

/// `resources/lang/en.json` is what `lang:publish` writes, so it holds every text the framework
/// translates: validation's default messages, the text its code translates, and its templates'.
#[test]
fn the_published_text_is_every_text_the_framework_translates() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let published: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(root.join("resources/lang/en.json")).unwrap()).unwrap();
    for (text, english) in &published {
        assert_eq!(english, text, "the published English text is the text itself");
    }

    let literal = r#""((?:[^"\\]|\\.)*)""#;
    let mut translated = std::collections::BTreeSet::new();

    let messages = std::fs::read_to_string(root.join("crates/http/src/validation/messages.rs")).unwrap();
    let defaults = &messages[messages.find("fn default(rule: &str)").unwrap()..];
    let defaults = &defaults[..defaults.find("\n}\n").unwrap()];
    for found in regex::Regex::new(&format!("=> {literal}"))
        .unwrap()
        .captures_iter(defaults)
    {
        translated.insert(found[1].to_owned());
    }

    let calls = regex::Regex::new(&format!(r"lang::(?:get!|translate)\(\s*(?:{literal}|([A-Z_]+)\b)")).unwrap();
    let constant = regex::Regex::new(&format!(r"const ([A-Z_]+): &str = {literal};")).unwrap();
    let sources: Vec<(std::path::PathBuf, String)> = files(&root.join("src"), "rs")
        .into_iter()
        .chain(files(&root.join("crates"), "rs"))
        .filter(|file| {
            let path = file.to_string_lossy();
            !path.contains("/tests") && !path.ends_with("tests.rs")
        })
        .map(|file| {
            let code = std::fs::read_to_string(&file).unwrap();
            (file, code)
        })
        .collect();
    // Constants are looked up across every file, since a call may name one defined elsewhere. A
    // call that translates a variable can't be followed, so the text it translates must also go
    // through a literal or a constant somewhere this test reads.
    let constants: std::collections::HashMap<String, String> = sources
        .iter()
        .flat_map(|(_, code)| constant.captures_iter(code))
        .map(|found| (found[1].to_owned(), found[2].to_owned()))
        .collect();
    let mut unresolved = Vec::new();
    for (file, code) in &sources {
        for line in code.lines().filter(|line| !line.trim_start().starts_with("//")) {
            for found in calls.captures_iter(line) {
                if let Some(text) = found.get(1) {
                    translated.insert(text.as_str().to_owned());
                } else if let Some(name) = found.get(2) {
                    match constants.get(name.as_str()) {
                        Some(text) => {
                            translated.insert(text.clone());
                        }
                        None => unresolved.push(format!("{}: {}", file.display(), name.as_str())),
                    }
                }
            }
        }
    }
    assert!(
        unresolved.is_empty(),
        "these calls translate a constant this test can't find a `const NAME: &str = \"..\";` for: {unresolved:?}"
    );

    let templates = regex::Regex::new(&format!(r"__\(\s*{literal}")).unwrap();
    for file in files(&root.join("resources/views"), "html") {
        for found in templates.captures_iter(&std::fs::read_to_string(file).unwrap()) {
            translated.insert(found[1].to_owned());
        }
    }

    let published: std::collections::BTreeSet<String> = published.keys().cloned().collect();
    assert_eq!(
        published.difference(&translated).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "text in resources/lang/en.json that the framework no longer translates"
    );
    assert_eq!(
        translated.difference(&published).collect::<Vec<_>>(),
        Vec::<&String>::new(),
        "text the framework translates that resources/lang/en.json is missing"
    );
}

fn files(directory: &Path, extension: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path, extension));
        } else if path.extension().is_some_and(|found| found == extension) {
            found.push(path);
        }
    }

    found
}

#[tokio::test]
async fn a_languages_text_may_be_split_across_files() {
    let root = root(
        "directories",
        &[
            ("lang/es.json", r#"{"Dashboard": "Tablero"}"#),
            (
                "lang/es.billing.json",
                r#"{"Invoice": "Factura", "Dashboard": "Panel de facturas", "Total": "Total a pagar"}"#,
            ),
            (
                "lang/es.orders.json",
                r#"{"Order": "Pedido", "Total": "Total del pedido"}"#,
            ),
            ("lang/de.orders.json", r#"{"Order": "Bestellung"}"#),
        ],
    );
    let app = configure(&root)
        .with_services(|app| {
            app.translations(laravel::embed!("tests/fixtures/package/lang"));
        })
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/locale", async |request: Request| request.preferred_locale());
            });
        })
        .create();

    app.scope(async || {
        lang::set_locale("es");
        assert_eq!(lang::get!("Invoice"), "Factura");
        assert_eq!(lang::get!("Order"), "Pedido");
        assert_eq!(
            lang::get!("Dashboard"),
            "Tablero",
            "lang/es.json wins over lang/es.*.json"
        );
        assert_eq!(lang::get!("Total"), "Total del pedido", "the file that sorts last wins");
        assert_eq!(lang::get!("Settings"), "Ajustes", "the package fills the gaps");

        lang::set_locale("de");
        assert_eq!(lang::get!("Order"), "Bestellung");
    })
    .await;

    assert_eq!(
        app.get("/locale").header("accept-language", "de").await.text(),
        "de",
        "a language with only other text files is one the application speaks"
    );
}

#[test]
fn an_invalid_file_in_a_language_directory_stops_the_application() {
    let root = root("invalid-directory", &[("lang/es/orders.json", r#"{"Order": 1}"#)]);

    let Err(StartupError::Translations(error)) = configure(&root).try_create() else {
        panic!("the application started");
    };

    assert!(error.contains("orders.json"), "{error}");
}

const ORDERS: &[(&str, &str)] = &[
    (
        "lang/es/orders.json",
        r#"{
            "welcome": "Hola :name, :Name, :NAME",
            "apples": "{0} Ninguna|{1} Una|[2,*] :count manzanas",
            "status": {"shipped": "Enviado", "draft": {"saved": "Borrador guardado"}},
            "status.cancelled": "Cancelado",
            "empty": "",
            "lines": {"one": "Una"}
        }"#,
    ),
    ("lang/fr/orders.json", r#"{"status": {"lost": "Perdu"}}"#),
    ("lang/es.json", r#"{"orders.welcome": "Bienvenido desde es.json"}"#),
];

#[tokio::test]
async fn short_keys_read_the_files_in_a_languages_directory() {
    let root = root("short-keys", ORDERS);

    configure(&root)
        .with_services(|app| {
            app.translations(laravel::embed!("tests/fixtures/package/lang"));
        })
        .create()
        .scope(async || {
            lang::set_locale("es");

            assert_eq!(
                lang::get!("orders.status.shipped"),
                "Enviado",
                "the application wins over the package"
            );
            assert_eq!(
                lang::get!("orders.status.returned"),
                "Devuelto",
                "the package fills the gaps"
            );
            assert_eq!(lang::get!("orders.status.draft.saved"), "Borrador guardado");
            assert_eq!(
                lang::get!("orders.status.cancelled"),
                "Cancelado",
                "a key with dots wins as written"
            );
            assert_eq!(lang::get!("orders.status.lost"), "Perdu", "short keys fall back too");
            assert_eq!(lang::get!("orders.unknown"), "orders.unknown");
            assert_eq!(lang::get!("orders.lines"), "orders.lines", "an object isn't a line");
            assert_eq!(lang::get!("orders.empty"), "", "an empty short key is an empty line");
            assert_eq!(lang::get!("Your order has shipped."), "Your order has shipped.");
            assert_eq!(
                lang::get!("orders.welcome", name = "taylor"),
                "Bienvenido desde es.json",
                "text keys win over short keys"
            );
            assert_eq!(lang::choice!("orders.apples", 0), "Ninguna");
            assert_eq!(lang::choice!("orders.apples", 3), "3 manzanas");
            assert!(lang::has("orders.status.shipped"));
            assert!(!lang::has("orders.unknown"));
            assert!(lang::has_for_locale("fr", "orders.status.lost"));
            assert!(!lang::has_for_locale("es", "orders.status.lost"));
        })
        .await;
}

#[tokio::test]
async fn short_keys_fill_in_placeholders() {
    let root = root("short-key-placeholders", &[ORDERS[0], ORDERS[1]]);

    configure(&root)
        .create()
        .scope(async || {
            lang::set_locale("es");

            assert_eq!(
                lang::get!("orders.welcome", name = "taylor"),
                "Hola taylor, Taylor, TAYLOR"
            );
        })
        .await;
}

#[test]
fn a_directory_file_with_a_value_that_isnt_text_stops_the_application() {
    let root = root(
        "invalid-short-keys",
        &[("lang/es/orders.json", r#"{"status": {"shipped": ["Enviado"]}}"#)],
    );

    let Err(StartupError::Translations(error)) = configure(&root).try_create() else {
        panic!("the application started");
    };

    assert!(
        error.contains("orders.json") && error.contains("status.shipped"),
        "{error}"
    );
}

#[tokio::test]
async fn validation_values_are_translated_through_short_keys() {
    let root = root(
        "validation-values",
        &[
            SPANISH,
            (
                "lang/es/validation.json",
                r#"{"values": {"delivery": {"ship": "envío a domicilio"}}}"#,
            ),
        ],
    );

    let response = shop(&root)
        .post("/api/orders")
        .header("accept-language", "es")
        .json(json!({"email": "taylor@example.com", "size": "m", "delivery": "ship"}))
        .await;

    assert_eq!(
        response.json()["errors"]["address"],
        json!(["El campo dirección de envío es obligatorio cuando método de entrega es envío a domicilio."])
    );
}

#[tokio::test]
async fn a_lang_path_that_isnt_a_directory_means_no_translations() {
    let root = root("not-a-directory", &[("lang", "")]);

    configure(&root)
        .create()
        .scope(async || {
            lang::set_locale("es");

            assert_eq!(lang::get!("Dashboard"), "Dashboard");
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adding_lines_while_files_reload_finishes() {
    let root = root("reload-race", &[("lang/es.json", r#"{"Dashboard": "Tablero"}"#)]);
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("APP_DEBUG", "true"),
        ]))
        .create();
    let file = root.join("lang/es.json");

    // Each round is its own request, so each one checks the files and may reload them.
    let editor = tokio::spawn({
        let app = app.clone();
        async move {
            for round in 0..300 {
                std::fs::write(&file, format!(r#"{{"Dashboard": "Tablero {round}"}}"#)).unwrap();
                app.scope(async || {
                    lang::set_locale("es");
                    let _ = lang::get!("Dashboard");
                })
                .await;
            }
        }
    });
    let adder = tokio::spawn({
        let app = app.clone();
        async move {
            for round in 0..300 {
                app.scope(async move || {
                    lang::add_lines("es", [(format!("Line {round}"), "Línea".to_owned())]);
                })
                .await;
            }
        }
    });
    let race = async {
        editor.await.unwrap();
        adder.await.unwrap();
    };

    tokio::time::timeout(std::time::Duration::from_secs(60), race)
        .await
        .expect("adding lines while the files reload deadlocked");
}

#[tokio::test]
async fn short_key_files_dont_translate_text() {
    let root = root(
        "short-keys-arent-text",
        &[
            SPANISH,
            ("lang/es/posts.json", r#"{"title": "Publicaciones", "size": "Tamaño"}"#),
        ],
    );

    configure(&root)
        .create()
        .scope(async || {
            lang::set_locale("es");

            assert_eq!(lang::get!("title"), "title");
            assert_eq!(lang::get!("posts.title"), "Publicaciones");
            assert!(!lang::has("title"));
        })
        .await;

    let response = shop(&root)
        .post("/api/orders")
        .header("accept-language", "es")
        .json(json!({"email": "taylor@example.com"}))
        .await;

    assert_eq!(
        response.json()["errors"]["size"],
        json!(["Elige un size."]),
        "a short key file doesn't rename the field"
    );
}

#[tokio::test]
async fn an_empty_short_key_is_an_empty_line() {
    let root = root("empty-short-key", &[("lang/es/orders.json", r#"{"note": ""}"#)]);

    configure(&root)
        .create()
        .scope(async || {
            lang::set_locale("es");

            assert_eq!(lang::get!("orders.note"), "");
        })
        .await;
}

#[tokio::test]
async fn the_missing_translation_handler_doesnt_call_itself() {
    let root = root("missing-recursion", &[]);
    let calls = std::sync::Arc::new(Mutex::new(Vec::new()));
    let recorded = std::sync::Arc::clone(&calls);

    configure(&root)
        .with_services(move |app| {
            app.handle_missing_translations_using(move |text, _| {
                recorded.lock().unwrap().push(text.to_owned());

                Some(format!("[{}]", lang::get!("Also missing")))
            });
        })
        .create()
        .scope(async || {
            assert_eq!(lang::get!("Missing"), "[Also missing]");
        })
        .await;

    assert_eq!(*calls.lock().unwrap(), ["Missing"]);
}

#[tokio::test]
async fn scoped_locales_nest_and_end_with_their_future() {
    let root = root("with-locale-edges", &[SPANISH, FRENCH]);
    let app = configure(&root)
        .with_config(|config, _| config.queue.default = "sync".into())
        .with_services(|services| {
            services.instance(Locales::default());
        })
        .create();

    app.scope(async || {
        let nested = lang::with_locale("es", async {
            let inner = lang::with_locale("fr", async { lang::locale() }).await;

            (inner, lang::locale())
        })
        .await;
        assert_eq!(nested, ("fr".to_owned(), "es".to_owned()));

        let panicked =
            futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(lang::with_locale("es", async {
                panic!("inside")
            })))
            .await;
        assert!(panicked.is_err());
        assert_eq!(lang::locale(), "en", "a panic ends the scoped language");

        lang::with_locale("es", async { SendReceipt.dispatch().await.unwrap() }).await;
        assert_eq!(lang::locale(), "en");
    })
    .await;

    assert_eq!(
        *app.resolve::<Locales>().await.0.lock().unwrap(),
        ["es: ¡Bienvenido de nuevo, Taylor!"],
        "a job queued in a scoped language runs in it"
    );
}

#[tokio::test]
async fn a_spawned_task_shares_its_requests_language() {
    let root = root("spawned-set-locale", &[SPANISH]);

    configure(&root)
        .create()
        .scope(async || {
            laravel::task::spawn(async { lang::set_locale("es") }).await.unwrap();

            assert_eq!(lang::locale(), "es");
        })
        .await;
}

#[derive(Debug, Deserialize, Validate)]
#[validate(anyone)]
#[expect(dead_code, reason = "only validation is exercised")]
struct Gift {
    #[validate(label = "gift")]
    gift: Option<bool>,
    #[validate(required_if("gift", true), label = "message")]
    message: Option<String>,
}

#[tokio::test]
async fn validation_values_of_booleans_use_classics_keys() {
    let root = root(
        "validation-booleans",
        &[
            (
                "lang/es.json",
                r#"{"The :attribute field is required when :other is :value.": ":attribute cuando :other es :value."}"#,
            ),
            ("lang/es/validation.json", r#"{"values": {"gift": {"1": "sí"}}}"#),
        ],
    );
    let app = configure(&root)
        .with_routing(|routing, _| {
            routing.api(|route: &mut Router| {
                route.post("/gifts", async |request: Request| -> laravel::Result<&'static str> {
                    lang::set_locale("es");
                    request.validate::<Gift>().await?;

                    Ok("sent")
                });
            });
        })
        .create();

    let response = app.post("/api/gifts").json(json!({"gift": true})).await;

    assert_eq!(
        response.json()["errors"]["message"],
        json!(["message cuando gift es sí."])
    );
}

#[tokio::test]
async fn background_work_and_streamed_responses_keep_the_scoped_locale() {
    let root = root("inherited-locale", &[SPANISH]);
    let app = configure(&root)
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/streamed", async || {
                    lang::with_locale("es", async {
                        laravel::http::Streamed::channel(
                            |sender| async move { sender.send(lang::get!("Previous")).await },
                        )
                    })
                    .await
                });
            });
        })
        .create();

    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.scope(async move || {
        lang::with_locale("es", async move {
            laravel::task::background(async move {
                let _ = sender.send(lang::locale());

                Ok(())
            })
            .unwrap();
        })
        .await;
    })
    .await;

    assert_eq!(
        receiver.await.unwrap(),
        "es",
        "background work keeps the scoped language"
    );
    assert_eq!(
        app.get("/streamed").await.text(),
        "Anterior",
        "a streamed response keeps the scoped language"
    );
}
