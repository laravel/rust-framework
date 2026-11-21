//! The framework's crates stay in step with each other. Each feature reaches every crate that has
//! it, and each crate re-exports the modules of the crates it depends on, so `crate::queue::…` and
//! the macros' `::laravel::queue::…` resolve in every crate.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

#[test]
fn a_feature_enables_itself_in_every_internal_crate_that_has_it() {
    let workspace = Workspace::read();
    let mut missing = Vec::new();
    for package in workspace.packages.values() {
        for (feature, enables) in &package.features {
            for (rename, dependency) in &package.internal {
                let forwarded = format!("{rename}/{feature}");
                if workspace.packages[dependency].features.contains_key(feature) && !enables.contains(&forwarded) {
                    missing.push(format!(
                        "add \"{forwarded}\" to `{feature} = [..]` in {}",
                        package.manifest.display()
                    ));
                }
            }
        }
    }

    assert!(missing.is_empty(), "{}", missing.join("\n"));
}

#[test]
fn a_crate_re_exports_each_module_of_the_crates_it_depends_on() {
    let workspace = Workspace::read();
    let mut problems = Vec::new();
    for package in workspace.internal() {
        let dependencies: BTreeSet<&str> = package.internal.values().map(String::as_str).collect();
        if package.name == CORE {
            continue;
        }
        if !package.globs.contains(CORE) {
            problems.push(format!("add `pub use laravel_core::*;` to {}", package.root.display()));
        }

        let below: BTreeSet<&String> = dependencies
            .iter()
            .filter(|dependency| **dependency != CORE)
            .flat_map(|dependency| &workspace.packages[*dependency].modules)
            .collect();
        for module in below {
            if package.modules.contains(module) {
                continue;
            }
            let holder = workspace.highest(module, &dependencies);
            let line = format!("pub use {}::{module};", holder.replace("laravel-rust-", "laravel_"));
            match package.re_exports.get(module) {
                Some(from) if from == holder => {}
                Some(from) => problems.push(format!(
                    "{} re-exports `{module}` from `{from}`, but `{holder}` is the highest crate that defines it: write `{line}`",
                    package.root.display()
                )),
                None => problems.push(format!("add `{line}` to {}", package.root.display())),
            }
        }
    }

    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn crates_that_define_the_same_module_depend_on_each_other() {
    let workspace = Workspace::read();
    let mut holders: BTreeMap<&String, Vec<&Package>> = BTreeMap::new();
    for package in workspace.internal() {
        for module in &package.modules {
            holders.entry(module).or_default().push(package);
        }
    }

    let mut unordered = Vec::new();
    for (module, mut packages) in holders {
        packages.sort_by_key(|package| workspace.below(&package.name).len());
        for pair in packages.windows(2) {
            if !workspace.below(&pair[1].name).contains(pair[0].name.as_str()) {
                unordered.push(format!(
                    "`{}` and `{}` both define the module `{module}`, so one must depend on the other and re-export its items",
                    pair[0].name, pair[1].name
                ));
            }
        }
    }

    assert!(unordered.is_empty(), "{}", unordered.join("\n"));
}

const CORE: &str = "laravel-rust-core";

/// The root package and the crates in `crates/`, as `cargo metadata` and their `lib.rs` describe
/// them.
struct Workspace {
    packages: BTreeMap<String, Package>,
}

struct Package {
    name: String,
    /// The crate's `Cargo.toml`, from the repository's root.
    manifest: PathBuf,
    /// The crate's `src/lib.rs`, from the repository's root.
    root: PathBuf,
    features: BTreeMap<String, Vec<String>>,
    /// The internal crates this one depends on: the name its code uses, such as `laravel_core`,
    /// and the package's name, such as `laravel-rust-core`.
    internal: BTreeMap<String, String>,
    /// The modules the crate defines with `pub mod`.
    modules: BTreeSet<String>,
    /// The modules the crate re-exports with `pub use laravel_<crate>::<module>;`, and the
    /// package each comes from.
    re_exports: BTreeMap<String, String>,
    /// The packages the crate re-exports whole, with `pub use laravel_<crate>::*;`.
    globs: BTreeSet<String>,
}

impl Workspace {
    fn read() -> Self {
        let repository = Path::new(env!("CARGO_MANIFEST_DIR"));
        let output = Command::new(env!("CARGO"))
            .args(["metadata", "--no-deps", "--offline", "--format-version", "1"])
            .current_dir(repository)
            .output()
            .expect("`cargo metadata` runs");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let metadata: Value = serde_json::from_slice(&output.stdout).expect("`cargo metadata` prints JSON");

        let crates = repository.join("crates");
        let packages = metadata["packages"]
            .as_array()
            .expect("`cargo metadata` lists the packages")
            .iter()
            .filter(|package| {
                let manifest = Path::new(package["manifest_path"].as_str().expect("a manifest's path"));
                manifest.starts_with(&crates) || manifest.parent() == Some(repository)
            })
            .map(|package| Package::read(package, repository))
            .map(|package| (package.name.clone(), package))
            .collect();

        Self { packages }
    }

    /// The crates in `crates/`, without the root package.
    fn internal(&self) -> impl Iterator<Item = &Package> {
        self.packages
            .values()
            .filter(|package| package.name != env!("CARGO_PKG_NAME"))
    }

    /// Every internal crate that `package` depends on, directly or through another crate.
    fn below(&self, package: &str) -> BTreeSet<&str> {
        let mut below = BTreeSet::new();
        for dependency in self.packages[package].internal.values() {
            below.insert(dependency.as_str());
            below.extend(self.below(dependency));
        }

        below
    }

    /// The crate among `dependencies` that defines `module` and depends on the others that do.
    fn highest<'a>(&self, module: &str, dependencies: &BTreeSet<&'a str>) -> &'a str {
        dependencies
            .iter()
            .filter(|dependency| self.packages[**dependency].modules.contains(module))
            .max_by_key(|dependency| self.below(dependency).len())
            .expect("a dependency defines the module")
    }
}

impl Package {
    fn read(package: &Value, repository: &Path) -> Self {
        let text = |value: &Value| value.as_str().expect("a string").to_owned();
        let manifest = PathBuf::from(text(&package["manifest_path"]));
        let source = std::fs::read_to_string(manifest.with_file_name("src/lib.rs")).unwrap_or_default();
        let manifest = manifest
            .strip_prefix(repository)
            .expect("a manifest in the repository")
            .to_owned();
        let root = manifest.with_file_name("src/lib.rs");
        let crates = repository.join("crates");

        let features = package["features"]
            .as_object()
            .expect("a package's features")
            .iter()
            .map(|(feature, enables)| {
                let enables = enables.as_array().expect("what a feature enables");
                (feature.clone(), enables.iter().map(text).collect())
            })
            .collect();
        let internal = package["dependencies"]
            .as_array()
            .expect("a package's dependencies")
            .iter()
            .filter(|dependency| dependency["kind"].is_null())
            .filter(|dependency| {
                dependency["path"]
                    .as_str()
                    .is_some_and(|path| Path::new(path).starts_with(&crates))
            })
            .map(|dependency| (text(&dependency["rename"]), text(&dependency["name"])))
            .collect();

        let (mut modules, mut re_exports, mut globs) = (BTreeSet::new(), BTreeMap::new(), BTreeSet::new());
        for line in source.lines() {
            if let Some(module) = line.strip_prefix("pub mod ").and_then(|rest| rest.strip_suffix(';')) {
                modules.insert(module.to_owned());
            }
            let re_export = line
                .strip_prefix("pub use laravel_")
                .and_then(|rest| rest.strip_suffix(';'));
            if let Some((from, item)) = re_export.and_then(|path| path.split_once("::")) {
                let from = format!("laravel-rust-{from}");
                match item {
                    "*" => globs.insert(from),
                    module => re_exports.insert(module.to_owned(), from).is_some(),
                };
            }
        }

        Self {
            name: text(&package["name"]),
            manifest,
            root,
            features,
            internal,
            modules,
            re_exports,
            globs,
        }
    }
}
