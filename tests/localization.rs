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
use laravel::testing::MakesHttpRequests;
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

const FRENCH_PLURALS: (&str, &str) = (
    "lang/fr.json",
    r#"{
        "apple|apples": "pomme|pommes",
        "{0} Your cart is empty|{1} :count item|[2,*] :count items": "{0} Votre panier est vide|{1} :count article|[2,*] :count articles",
        ":name has one apple|:name has :count apples": ":name a une pomme|:name a :count pommes"
    }"#,
);

const RUSSIAN_PLURALS: (&str, &str) = ("lang/ru.json", r#"{"apple|apples": "яблоко|яблока|яблок"}"#);

#[tokio::test]
async fn choice_picks_the_form_by_the_rule_of_the_language_that_translated_the_text() {
    let root = root("choice", &[FRENCH_PLURALS, RUSSIAN_PLURALS]);

    configure(&root)
        .create()
        .scope(async || {
            assert_eq!(
                lang::choice!("apple|apples", 0),
                "pomme",
                "English falls back to French, and French's rule counts zero as one"
            );

            for locale in ["fr", "fr-CA", "fr_CA"] {
                lang::set_locale(locale);
                assert_eq!(lang::choice!("apple|apples", 0), "pomme", "{locale}");
                assert_eq!(lang::choice!("apple|apples", 1), "pomme", "{locale}");
                assert_eq!(lang::choice!("apple|apples", 2), "pommes", "{locale}");
            }

            lang::set_locale("ru");
            assert_eq!(
                [1, 3, 5, 21, 22, 25].map(|count| lang::choice!("apple|apples", count)),
                ["яблоко", "яблока", "яблок", "яблоко", "яблока", "яблок"]
            );
        })
        .await;
}

#[tokio::test]
async fn choice_uses_english_rules_for_text_no_file_translates() {
    let root = root("choice-source", &[FRENCH_PLURALS]);

    configure(&root)
        .create()
        .scope(async || {
            lang::set_locale("fr");

            assert_eq!(
                lang::choice!("pear|pears", 0),
                "pears",
                "French's rule would pick `pear`, but the English text is shown"
            );
        })
        .await;
}

#[tokio::test]
async fn choice_fills_in_the_count_and_other_placeholders() {
    let root = root("choice-placeholders", &[FRENCH_PLURALS]);
    let cart = "{0} Your cart is empty|{1} :count item|[2,*] :count items";

    configure(&root)
        .create()
        .scope(async || {
            lang::set_locale("en");
            assert_eq!(lang::choice!(cart, 0_usize), "Votre panier est vide");

            lang::set_locale("fr-CA");
            assert_eq!(lang::choice!(cart, 1), "1 article");
            assert_eq!(lang::choice!(cart, vec!["mug", "shirt", "hat"]), "3 articles");
            assert_eq!(lang::choice!(cart, ["mug", "shirt"]), "2 articles");
            assert_eq!(lang::choice!(cart, 2.1_f32), "2.1 articles");
            assert_eq!(lang::choice!(cart, 2.5), "2.5 articles");
            assert_eq!(lang::choice!(cart, 7, count = "seven"), "seven articles");
            assert_eq!(
                lang::choice!(":name has one apple|:name has :count apples", 4, name = "Taylor"),
                "Taylor a 4 pommes"
            );
        })
        .await;
}

#[cfg(feature = "minijinja")]
#[tokio::test]
async fn templates_choose_the_form_for_a_count_or_a_list() {
    let root = root(
        "views-choice",
        &[
            FRENCH_PLURALS,
            (
                "resources/views/cart.html",
                r#"{{ trans_choice("{0} Your cart is empty|{1} :count item|[2,*] :count items", items) }} / {{ trans_choice(":name has one apple|:name has :count apples", "1", name=name) }}"#,
            ),
        ],
    );

    let html = configure(&root)
        .create()
        .scope(async || {
            lang::set_locale("fr");

            laravel::view::view(
                "cart",
                laravel::view::data! { items => vec!["mug", "hat"], name => "<b>Taylor</b>" },
            )
            .render()
        })
        .await
        .unwrap();

    assert_eq!(html.into_string(), "2 articles / &lt;b&gt;Taylor&lt;/b&gt; a une pomme");
}

#[tokio::test]
async fn translations_merge_a_locale_over_the_locales_it_falls_back_to() {
    let root = root("translations", &[SPANISH, FRENCH]);

    configure(&root)
        .create()
        .scope(async || {
            let mexican = lang::translations("es-MX");
            assert_eq!(mexican.get("Previous").map(String::as_str), Some("Anterior"));
            assert_eq!(
                mexican.get("Settings").map(String::as_str),
                Some("Paramètres"),
                "Spanish has no translation, so French's is shared"
            );
            assert_eq!(mexican.len(), 13);

            let spanish = lang::translations("es");
            assert_eq!(*spanish, *mexican);
            assert!(
                std::ptr::eq(&*spanish, &*mexican),
                "every locale that reaches `es` first shares its lines"
            );

            assert_eq!(*lang::translations("de"), *lang::translations("fr"));
            assert_eq!(
                serde_json::to_string(&lang::translations("fr")).unwrap(),
                r#"{"Dashboard":"Tableau de bord","Settings":"Paramètres"}"#,
                "sorted by English text, so every server sends the same JSON"
            );
        })
        .await;
}

#[tokio::test]
async fn translations_are_empty_without_translation_files() {
    let root = root("translations-none", &[]);

    configure(&root)
        .create()
        .scope(async || assert!(lang::translations("fr").is_empty()))
        .await;
}

#[cfg(feature = "inertia")]
struct ShareTranslations;

#[cfg(feature = "inertia")]
impl laravel::inertia::Middleware for ShareTranslations {
    async fn share(&self, _request: &Request) -> laravel::Result<laravel::inertia::Props> {
        Ok(laravel::inertia::props! {
            "locale" => lang::locale(),
            "translations" => lang::translations(&lang::locale()),
        })
    }
}

#[cfg(feature = "inertia")]
#[tokio::test]
async fn inertia_middleware_can_share_the_translations_of_the_request_locale() {
    use laravel::crypt::{Cipher, Encrypter};
    use laravel::inertia::{self, Inertia, props};

    let root = root("translations-inertia", &[FRENCH]);
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_BASE_PATH", root.to_str().unwrap()),
            ("APP_LOCALE", "fr-CA"),
        ]))
        .with_config(|config, _| {
            config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc));
            config.session.driver = laravel::config::session::Driver::Memory;
        })
        .with_middleware(|middleware, _| {
            middleware.web(|web| {
                web.append(inertia::middleware(ShareTranslations));
            });
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/", |inertia: Inertia| async move { inertia.render("Home", props! {}) });
            });
        })
        .create();

    app.get("/")
        .header("x-inertia", "true")
        .await
        .assert_ok()
        .assert_inertia()
        .component("Home")
        .equals("locale", "fr-CA")
        .equals(
            "translations",
            json!({ "Settings": "Paramètres", "Dashboard": "Tableau de bord" }),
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
