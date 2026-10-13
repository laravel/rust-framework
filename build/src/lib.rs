//! Build support for package discovery in Laravel Omega.
//!
//! Packages call [`package`] from `build.rs`. Applications call [`discover`].
//! Both functions use Cargo metadata and write only to Cargo's output directory.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt::Write;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use cargo_metadata::{DependencyKind, MetadataCommand, Package};
use cargo_platform::{Cfg, Ident};
use serde::{Deserialize, Serialize};

const METADATA_KEY: &str = "LARAVEL_PACKAGE";

#[derive(Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Laravel {
    #[serde(default)]
    package: bool,
    #[serde(default)]
    dont_discover: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct Descriptor {
    schema: u32,
    name: String,
    version: String,
    library: String,
}

/// Publish this package's provider to its direct dependents.
///
/// Set `package.metadata.laravel.package = true` and a unique `package.links`
/// value in `Cargo.toml`. Declare the provider with `laravel::foundation::package!`
/// at the library root. If the metadata flag is missing or false, this function
/// emits a Cargo warning and publishes no provider.
///
/// ```no_run
/// fn main() -> anyhow::Result<()> {
///     laravel_omega_build::package()
/// }
/// ```
///
/// # Errors
///
/// Returns an error if Cargo metadata cannot be read, the metadata is invalid,
/// or an opted-in package has no `links` value or Rust library.
pub fn package() -> Result<()> {
    let package = manifest()?;
    if !settings(&package)?.package {
        println!(
            "cargo::warning={} will not be discovered. Set package.metadata.laravel.package = true in Cargo.toml.",
            package.name
        );
        return Ok(());
    }

    ensure!(
        package.links.is_some(),
        "{}: package discovery requires package.links",
        package.name
    );
    let library = package
        .targets
        .iter()
        .find(|target| target.is_lib() || target.is_rlib() || target.is_dylib())
        .with_context(|| format!("{}: package discovery requires a Rust library", package.name))?;
    let descriptor = Descriptor {
        schema: 1,
        name: package.name.to_string(),
        version: package.version.to_string(),
        library: library.name.clone(),
    };
    println!("cargo::metadata={METADATA_KEY}={}", serde_json::to_string(&descriptor)?);

    Ok(())
}

/// Generate registration code for active, direct package dependencies.
///
/// Call this function from the application's `build.rs`. In the application,
/// pass `laravel::foundation::register_packages!()` to `with_discovered_providers`.
/// Exclude package names with `package.metadata.laravel.dont-discover` in
/// `Cargo.toml`, or use `["*"]` to disable discovery.
///
/// ```no_run
/// fn main() -> anyhow::Result<()> {
///     laravel_omega_build::discover()
/// }
/// ```
///
/// # Errors
///
/// Returns an error if Cargo metadata or a package descriptor is invalid, a
/// dependency cannot be mapped to a Rust crate, or the output cannot be written.
pub fn discover() -> Result<()> {
    let package = manifest()?;
    let settings = settings(&package)?;
    let target = env::var("TARGET").context("discovery must run in a Cargo build script")?;
    let cfg = target_cfg(env::vars());
    let markers = env::vars().filter(|(key, _)| key.starts_with("DEP_") && key.ends_with("_LARAVEL_PACKAGE"));
    let source = registrations(&package, &settings, &target, &cfg, markers)?;
    let output = PathBuf::from(env::var_os("OUT_DIR").context("Cargo did not set OUT_DIR")?);
    fs::write(output.join("laravel_providers.rs"), source).context("could not write package registrations")?;

    Ok(())
}

fn manifest() -> Result<Package> {
    let manifest =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").context("run this helper from a Cargo build script")?)
            .join("Cargo.toml");
    let metadata = MetadataCommand::new()
        .manifest_path(&manifest)
        .no_deps()
        .other_options(vec!["--offline".into()])
        .exec()
        .context("could not read Cargo metadata for package discovery")?;
    println!("cargo::rerun-if-changed={}", manifest.display());
    println!("cargo::rerun-if-changed={}", metadata.workspace_root.join("Cargo.toml"));

    metadata
        .packages
        .into_iter()
        .find(|package| package.manifest_path.as_std_path() == manifest)
        .context("Cargo metadata did not contain the current package")
}

fn settings(package: &Package) -> Result<Laravel> {
    package
        .metadata
        .get("laravel")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .with_context(|| format!("{}: invalid package.metadata.laravel", package.name))
        .map(Option::unwrap_or_default)
}

fn target_cfg(variables: impl Iterator<Item = (String, String)>) -> Vec<Cfg> {
    variables
        .filter_map(|(key, value)| key.strip_prefix("CARGO_CFG_").map(|key| (key.to_lowercase(), value)))
        .flat_map(|(key, value)| {
            let identifier = Ident {
                name: key.clone(),
                raw: false,
            };
            if value.is_empty() && !matches!(key.as_str(), "target_env" | "target_abi") {
                vec![Cfg::Name(identifier)]
            } else {
                value
                    .split(',')
                    .map(|value| Cfg::KeyPair(identifier.clone(), value.to_owned()))
                    .collect()
            }
        })
        .collect()
}

fn registrations(
    package: &Package,
    settings: &Laravel,
    target: &str,
    cfg: &[Cfg],
    markers: impl Iterator<Item = (String, String)>,
) -> Result<String> {
    if settings.dont_discover.iter().any(|name| name == "*") {
        return Ok("|_| {}\n".into());
    }

    let mut packages = BTreeMap::new();
    for (key, value) in markers {
        let descriptor: Descriptor = serde_json::from_str(&value).with_context(|| format!("invalid {key} metadata"))?;
        ensure!(
            descriptor.schema == 1,
            "{key}: unsupported package discovery schema {}",
            descriptor.schema
        );
        if settings.dont_discover.contains(&descriptor.name) {
            continue;
        }

        let version = descriptor
            .version
            .parse()
            .with_context(|| format!("{key}: invalid package version"))?;
        let aliases: BTreeSet<_> = package
            .dependencies
            .iter()
            .filter(|dependency| {
                dependency.kind == DependencyKind::Normal
                    && dependency.name == descriptor.name
                    && dependency.req.matches(&version)
                    && dependency
                        .target
                        .as_ref()
                        .is_none_or(|platform| platform.matches(target, cfg))
            })
            .map(|dependency| {
                dependency
                    .rename
                    .as_deref()
                    .unwrap_or(&descriptor.library)
                    .replace('-', "_")
            })
            .collect();
        let alias = match aliases.len() {
            0 => continue,
            1 => aliases.into_iter().next().unwrap(),
            _ => bail!(
                "{}: package discovery found more than one dependency name: {aliases:?}",
                descriptor.name
            ),
        };
        packages.insert((descriptor.name, descriptor.version), alias);
    }

    if packages.is_empty() {
        return Ok("|_| {}\n".into());
    }

    let mut source = String::from("|providers| {\n");
    for alias in packages.values() {
        writeln!(
            source,
            "    providers.add(const {{ ::r#{alias}::__laravel_package_provider() }});"
        )?;
    }
    source.push_str("}\n");

    Ok(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_conditions_support_empty_values_and_multiple_features() {
        let cfg = target_cfg(
            [
                ("CARGO_CFG_UNIX", ""),
                ("CARGO_CFG_TARGET_ENV", ""),
                ("CARGO_CFG_TARGET_FEATURE", "neon,crc"),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned())),
        );
        let platform: cargo_platform::Platform =
            r#"cfg(all(unix, target_env = "", target_feature = "crc"))"#.parse().unwrap();
        assert!(platform.matches("aarch64-apple-darwin", &cfg));
        let platform: cargo_platform::Platform = r#"cfg(target_env = "gnu")"#.parse().unwrap();
        assert!(!platform.matches("aarch64-apple-darwin", &cfg));
    }
}
