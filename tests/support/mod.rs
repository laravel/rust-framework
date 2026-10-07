//! Fixtures the integration tests share.

#![allow(dead_code, reason = "each test file uses what it needs")]

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;

/// A temporary directory of a test's own, removed when it's dropped.
///
/// Tests run in parallel, so each directory is unique to the call, not
/// just to the process or the test's name.
#[derive(Debug)]
pub struct TempDir(PathBuf);

impl TempDir {
    /// An empty directory, named for what it's for.
    pub fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);

        let path = std::env::temp_dir().join(format!(
            "laravel-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("the directory should be created");

        Self(path)
    }

    /// A directory holding the given files, by path and contents.
    pub fn with_files(name: &str, files: &[(&str, &str)]) -> Self {
        let directory = Self::new(name);
        for (path, contents) in files {
            directory.write(path, contents);
        }
        directory
    }

    /// Write a file in the directory, creating its parents.
    pub fn write(&self, path: &str, contents: &str) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().expect("a file's directory")).expect("the directory should be created");
        std::fs::write(path, contents).expect("the file should be written");
    }
}

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An application with a temporary directory that lives as long as it does,
/// such as its base path.
pub struct WithDir {
    app: Application,
    _directory: TempDir,
}

impl WithDir {
    pub fn new(app: Application, directory: TempDir) -> Self {
        Self {
            app,
            _directory: directory,
        }
    }
}

impl Deref for WithDir {
    type Target = Application;

    fn deref(&self) -> &Application {
        &self.app
    }
}

/// Whether Node.js runs, to execute generated TypeScript. Tests that need it
/// skip without it.
pub fn node() -> bool {
    let found = Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if !found {
        eprintln!("Skipped: Node.js isn't installed, so the generated TypeScript can't run.");
    }
    found
}

/// The TypeScript compiler the sibling skeleton installs, to type-check
/// generated TypeScript. Tests that need it skip without it.
pub fn tsc() -> Option<PathBuf> {
    let tsc = Path::new(env!("CARGO_MANIFEST_DIR")).join("../laravel-omega-skeleton/node_modules/typescript/bin/tsc");
    if !tsc.exists() {
        eprintln!("Skipped: run `npm install` in laravel-omega-skeleton to type-check the generated TypeScript.");
        return None;
    }
    node().then_some(tsc)
}

/// Type-check `source` as `file` in `dir`, beside the generated TypeScript,
/// in strict mode. `@inertiajs/core` resolves to the skeleton's.
pub fn assert_type_checks(tsc: &Path, dir: &Path, file: &str, source: &str) {
    let inertia = tsc.join("../../../@inertiajs/core");
    let config = serde_json::json!({
        "compilerOptions": {
            "target": "ESNext",
            "module": "ESNext",
            "moduleResolution": "bundler",
            "strict": true,
            "noEmit": true,
            "skipLibCheck": true,
            "paths": { "@inertiajs/core": [inertia] },
        },
        "include": ["**/*.ts"],
    });
    std::fs::write(dir.join("tsconfig.json"), config.to_string()).expect("the config should be written");
    std::fs::write(dir.join(file), source).expect("the source should be written");

    let output = Command::new("node")
        .arg(tsc)
        .args(["--project", &dir.join("tsconfig.json").to_string_lossy()])
        .output()
        .expect("tsc should run");
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
