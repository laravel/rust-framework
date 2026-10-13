use std::fs;
use std::path::Path;
use std::process::Command;

fn write(root: &Path, path: &str, source: impl AsRef<[u8]>) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, source).unwrap();
}

fn cargo(root: &Path, arguments: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO"))
        .args(arguments)
        .arg("--offline")
        .current_dir(root)
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .unwrap()
}

fn run(root: &Path, arguments: &[&str], expected: &str) {
    let output = cargo(root, arguments);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
}

fn package(root: &Path, name: &str, metadata: &str, library: &str, extra: &str) {
    let helper = env!("CARGO_MANIFEST_DIR");
    write(
        root,
        &format!("{name}/Cargo.toml"),
        format!(
            r#"
[package]
name = "{name}"
version = "0.1.0"
edition = "2024"
links = "{name}"
{metadata}
[lib]
name = "{library}"
[build-dependencies]
laravel-omega-build = {{ path = {helper:?} }}
[dependencies]
omega = {{ package = "framework", path = "../framework" }}
{extra}
[features]
special = []
"#
        ),
    );
    write(
        root,
        &format!("{name}/build.rs"),
        "fn main() { laravel_omega_build::package().unwrap(); }",
    );
    write(
        root,
        &format!("{name}/src/lib.rs"),
        format!(
            r#"
omega::foundation::package!(Provider);
struct Provider;
impl omega::foundation::ServiceProvider for Provider {{
    fn name(&self) -> &'static str {{ {name:?} }}
}}
"#
        ),
    );
}

fn app_manifest(excluded: &str) -> String {
    let helper = env!("CARGO_MANIFEST_DIR");
    format!(
        r#"
[package]
name = "app"
version = "0.1.0"
edition = "2024"
[package.metadata.laravel]
dont-discover = {excluded}
[build-dependencies]
laravel-omega-build = {{ path = {helper:?} }}
build-only = {{ path = "../build-only" }}
[dev-dependencies]
dev-only = {{ path = "../dev-only" }}
optional = {{ path = "../optional" }}
[dependencies]
omega = {{ package = "framework", path = "../framework" }}
renamed = {{ package = "z-last", path = "../z-last" }}
a-first.workspace = true
optional = {{ path = "../optional", optional = true }}
unmarked = {{ path = "../unmarked" }}
disabled = {{ path = "../disabled" }}
[target.'cfg(unix)'.dependencies]
type = {{ package = "targeted", path = "../targeted" }}
[target.'cfg(windows)'.dependencies]
type = {{ package = "targeted", path = "../targeted" }}
[target.'cfg(any())'.dependencies]
never = {{ path = "../never" }}
[features]
with_optional = ["dep:optional"]
"#
    )
}

#[test]
fn cargo_discovers_only_active_direct_packages_and_replaces_cached_registrations() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"*\"]\nexclude = [\"target\"]\nresolver = \"3\"\n[workspace.dependencies]\na-first = { path = \"a-first\" }\n",
    );
    write(
        root,
        "framework/Cargo.toml",
        "[package]\nname = \"framework\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    let macros = include_str!("../../src/foundation/packages.rs");
    write(
        root,
        "framework/src/lib.rs",
        format!(
            r#"
{macros}
pub mod foundation {{
    pub use crate::{{package, register_packages}};
    pub trait ServiceProvider {{ fn name(&self) -> &'static str; }}
    #[derive(Default)]
    pub struct Providers(pub Vec<&'static str>);
    impl Providers {{
        pub fn add(&mut self, provider: impl ServiceProvider) {{ self.0.push(provider.name()); }}
    }}
}}
"#
        ),
    );

    let enabled = "[package.metadata.laravel]\npackage = true";
    package(
        root,
        "a-first",
        enabled,
        "custom_library",
        "transitive = { path = \"../transitive\" }",
    );
    for name in [
        "z-last",
        "optional",
        "targeted",
        "never",
        "transitive",
        "dev-only",
        "build-only",
    ] {
        package(root, name, enabled, &name.replace('-', "_"), "");
    }
    package(root, "unmarked", "", "unmarked", "");
    package(
        root,
        "disabled",
        "[package.metadata.laravel]\npackage = false",
        "disabled",
        "",
    );
    write(root, "app/Cargo.toml", app_manifest("[]"));
    write(
        root,
        "app/build.rs",
        "fn main() { laravel_omega_build::discover().unwrap(); }",
    );
    write(
        root,
        "app/src/main.rs",
        r#"
use omega::foundation::{Providers, register_packages};
fn main() {
    let mut first = Providers::default();
    register_packages!()(&mut first);
    let mut second = Providers::default();
    omega::foundation::register_packages!()(&mut second);
    assert_eq!(first.0, second.0);
    println!("{}", first.0.join(","));
}
#[test]
fn dev_dependencies_are_not_discovered() {
    let mut providers = Providers::default();
    register_packages!()(&mut providers);
    assert_eq!(providers.0, ["a-first", "targeted", "z-last"]);
}
"#,
    );

    run(root, &["run", "-q", "-p", "app"], "a-first,targeted,z-last");
    run(root, &["run", "-q", "-p", "app"], "a-first,targeted,z-last");
    run(
        root,
        &["run", "-q", "-p", "app", "--features", "optional/special"],
        "a-first,optional,targeted,z-last",
    );
    run(root, &["run", "-q", "-p", "app"], "a-first,targeted,z-last");
    let tested = cargo(root, &["test", "-q", "-p", "app"]);
    assert!(tested.status.success(), "{}", String::from_utf8_lossy(&tested.stderr));

    write(root, "app/Cargo.toml", app_manifest("[\"a-first\"]"));
    run(root, &["run", "-q", "-p", "app"], "targeted,z-last");
    write(root, "app/Cargo.toml", app_manifest("[\"*\"]"));
    run(root, &["run", "-q", "-p", "app"], "");
    write(root, "app/Cargo.toml", app_manifest("[]"));
    run(root, &["run", "-q", "-p", "app"], "a-first,targeted,z-last");

    let manifest = root.join("a-first/Cargo.toml");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest)
            .unwrap()
            .replace("package = true", "package = false"),
    )
    .unwrap();
    run(root, &["run", "-q", "-p", "app"], "targeted,z-last");

    write(
        root,
        "z-last/build.rs",
        r#"
fn main() {
    println!("cargo::metadata=LARAVEL_PACKAGE={{\"schema\":2,\"name\":\"z-last\",\"version\":\"0.1.0\",\"library\":\"z_last\"}}");
}
"#,
    );
    let invalid = cargo(root, &["check", "-q", "-p", "app"]);
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("unsupported package discovery schema 2"));

    write(
        root,
        "z-last/build.rs",
        "fn main() { laravel_omega_build::package().unwrap(); }",
    );
    let source = root.join("z-last/src/lib.rs");
    fs::write(
        &source,
        fs::read_to_string(&source)
            .unwrap()
            .replace("package!(Provider)", "package!(provider())")
            + "\nfn provider() -> Provider { Provider }\n",
    )
    .unwrap();
    let non_const = cargo(root, &["check", "-q", "-p", "app"]);
    assert!(!non_const.status.success());
    assert!(String::from_utf8_lossy(&non_const.stderr).contains("cannot call non-const function"));
}
