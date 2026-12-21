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
use laravel::workflow::{Run, workflow};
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
        "(and :count more errors)": "(y :count errores más)",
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
            assert_eq!(lang::get!("Settings"), "Paramètres");
            assert_eq!(lang::get!("Not translated anywhere"), "Not translated anywhere");

            lang::set_locale("es_MX");
            assert_eq!(lang::get!(":name is here.", name = "abigail"), "Abigail está aquí.");
            lang::set_locale("pt-br");
            assert_eq!(lang::get!("Dashboard"), "Painel");
        })
        .await;
}

#[derive(Debug, Deserialize, Validate)]
#[validate(anyone)]
struct Order {
    #[validate(required, email, label = "email address")]
    email: String,
    #[validate(required.message("Please choose a :attribute."))]
    size: String,
    #[validate(label = "delivery method")]
    delivery: Option<String>,
    #[validate(required_if(delivery, "ship"), label = "shipping address")]
    address: Option<String>,
    #[validate(Slug)]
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
        response.json()["message"],
        "El campo correo electrónico debe ser un correo válido. (y 3 errores más)"
    );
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

#[derive(Queueable)]
struct Onboard;

#[workflow]
impl Onboard {
    async fn handle(self, run: &Run, locales: Inject<Locales>) -> laravel::Result<()> {
        run.step("greet", async {
            locales.0.lock().unwrap().push(lang::get!("Dashboard"));
            Ok(())
        })
        .await
    }
}

#[tokio::test]
async fn jobs_and_workflows_run_in_the_locale_they_were_started_in() {
    let root = root("jobs", &[SPANISH, PORTUGUESE]);
    let app = configure(&root)
        .with_config(|config, _| {
            config.queue.default = "sync".into();
            config.workflow.default = "memory".into();
        })
        .with_services(|services| {
            services.instance(Locales::default());
        })
        .create();

    app.scope(async || {
        SendReceipt.dispatch().await.unwrap();
        lang::set_locale("es");
        laravel::queue::chain((SendReceipt, SendReceipt)).await.unwrap();
        lang::set_locale("pt_BR");
        Onboard.start().await.unwrap();
    })
    .await;

    assert_eq!(
        *app.resolve::<Locales>().await.0.lock().unwrap(),
        [
            "en: Welcome back, Taylor!",
            "es: ¡Bienvenido de nuevo, Taylor!",
            "es: ¡Bienvenido de nuevo, Taylor!",
            "Painel"
        ]
    );
}

#[tokio::test]
async fn the_applications_translations_replace_a_packages() {
    let root = root("packages", &[("lang/es.json", r#"{"Dashboard": "Tablero"}"#)]);
    let app = configure(&root)
        .with_services(|services| {
            services.translations(laravel::embed!("tests/fixtures/package/lang"));
        })
        .create();

    app.scope(async || {
        lang::set_locale("es");

        assert_eq!(lang::get!("Dashboard"), "Tablero");
        assert_eq!(lang::get!("Greetings"), "Saludos");
    })
    .await;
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
