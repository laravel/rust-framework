//! One browser for every test process of a nextest run.
//!
//! nextest runs each test in a process of its own, which would each launch a
//! browser. Instead, the first launches a browser server that outlives it, and
//! records its endpoint in `target/browser-tests/`, under a file lock, for the
//! others to connect to. The server exits with the run, which it watches for
//! by nextest's process: on Unix, its tests' parent.

use std::fs::OpenOptions;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

use super::driver::{Failure, HELPER};

/// How long the browser server may take to start.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);

/// The endpoint of the run's shared browser, starting it if this is the
/// run's first test to need it. `None` outside nextest, or when the target
/// directory can't keep its record.
pub(super) fn endpoint(base_path: &Path, engine: &str, headless: bool) -> Option<Result<String, Failure>> {
    let run = std::env::var("NEXTEST_RUN_ID").ok()?;
    let nextest = std::os::unix::process::parent_id();
    let directory = directory()?;
    std::fs::create_dir_all(&directory).ok()?;

    // A browser per application, engine and window mode.
    let mut hasher = DefaultHasher::new();
    (base_path, engine, headless).hash(&mut hasher);
    let name = format!("{engine}-{:016x}", hasher.finish());

    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory.join(format!("{name}.lock")))
        .ok()?;
    lock.lock().ok()?;

    let record = directory.join(format!("{name}.json"));
    if let Some(endpoint) = current(&record, &run) {
        return Some(Ok(endpoint));
    }

    let started = start(base_path, engine, headless, nextest);
    if let Ok(endpoint) = &started {
        let _ = std::fs::write(&record, json!({ "run": run, "endpoint": endpoint }).to_string());
    }
    drop(lock);
    Some(started)
}

/// Where the test binary's target directory keeps browser test files:
/// binaries are in `target/<profile>/deps`.
fn directory() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let profile = executable.parent()?.parent()?;
    Some(profile.parent()?.join("browser-tests"))
}

/// The recorded endpoint, when it's this run's and still answers. Another
/// run's server exits with it, and one that crashed is replaced.
fn current(record: &Path, run: &str) -> Option<String> {
    let record: Value = serde_json::from_slice(&std::fs::read(record).ok()?).ok()?;
    if record.get("run")?.as_str()? != run {
        return None;
    }
    let endpoint = record.get("endpoint")?.as_str()?;
    let address = url::Url::parse(endpoint).ok()?.socket_addrs(|| None).ok()?;
    let answers = address
        .iter()
        .any(|address| TcpStream::connect_timeout(address, Duration::from_millis(500)).is_ok());
    answers.then(|| endpoint.to_owned())
}

/// Start a browser server that lives as long as the nextest run does.
fn start(base_path: &Path, engine: &str, headless: bool, nextest: u32) -> Result<String, Failure> {
    let mut command = Command::new("node");
    command
        .args(["--input-type=module", "--eval", HELPER, "serve"])
        .arg(base_path)
        .args([engine, if headless { "true" } else { "false" }, &nextest.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // Its own process group, so stopping a test's group, as nextest does
    // when one times out, leaves the server to the other tests.
    std::os::unix::process::CommandExt::process_group(&mut command, 0);

    let mut child = command.spawn().map_err(|error| Failure::node(&error))?;
    let stdout = child.stdout.take().expect("the server's output is piped");

    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = sender.send(line);
    });
    let line = receiver
        .recv_timeout(STARTUP_TIMEOUT)
        .map_err(|_| Failure::Failed(format!("The shared browser didn't start within {STARTUP_TIMEOUT:?}.")))?;

    let reply: Value = serde_json::from_str(&line)
        .map_err(|_| Failure::Failed("The shared browser exited before it started.".to_owned()))?;
    match Failure::from_reply(reply) {
        Ok(Value::String(endpoint)) => Ok(endpoint),
        Ok(_) => Err(Failure::Failed(
            "The shared browser didn't say where it's listening.".to_owned(),
        )),
        Err(failure) => Err(failure),
    }
}
