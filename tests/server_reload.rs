//! Reloading a real server process while clients keep sending requests.

use std::convert::Infallible;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::StreamExt as _;
use http_body_util::BodyExt as _;
use laravel::Application;
use laravel::axum::body::Body;
use laravel::config::Env;
use laravel::container::Container;
use laravel::foundation::ServiceProvider;
use laravel::routing::Router;
use laravel::testing::MakesConsoleRequests;

use crate::support::TempDir;

/// The variable that makes [`server`] serve the application in the given directory.
const SERVER: &str = "LARAVEL_TEST_RELOAD_SERVER";

/// How long a server may take to log what the test waits for.
const PATIENCE: Duration = Duration::from_secs(30);

/// A provider that fails to boot while the application's directory has a `fail` file, as a new
/// release with a bad configuration would.
struct FailsToBoot(PathBuf);

impl ServiceProvider for FailsToBoot {
    async fn boot(&self, _app: &Container) -> laravel::Result<()> {
        if self.0.join("fail").exists() {
            return Err(std::io::Error::other("the new release can't boot").into());
        }
        Ok(())
    }
}

/// The application, which answers with the `version` file's contents at boot, as different builds
/// of a binary would.
fn app(base: &Path) -> Application {
    let version = std::fs::read_to_string(base.join("version")).unwrap_or_default();
    let (base, failing) = (base.to_owned(), base.to_owned());

    Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "local")]))
        .with_config(move |config, _| config.app.base_path = base)
        .with_providers(move |providers| {
            providers.add(FailsToBoot(failing));
        })
        .with_routing(move |routing, _| {
            routing.api(move |route: &mut Router| {
                let current = version.clone();
                route.get("/version", move || async move { current });

                // The response starts at once and finishes once the client finishes the request body...
                route.post("/slow", move |body: Body| async move {
                    let head = futures_util::stream::once(async move {
                        Ok::<_, Infallible>(Bytes::from(format!("served by {version}\n")))
                    });
                    let rest = futures_util::stream::once(async move {
                        let _ = body.collect().await;
                        Ok::<_, Infallible>(Bytes::from("done\n"))
                    });
                    Body::from_stream(head.chain(rest))
                });
            });
        })
        .create()
}

/// Serve the application in a child process, which is how a process manager runs the binary. A
/// reload starts this test binary again with the same arguments, so the new server comes here too.
#[test]
fn server() {
    let Some(base) = std::env::var_os(SERVER) else {
        return;
    };

    let runtime = tokio::runtime::Runtime::new().unwrap();
    if let Err(error) = runtime.block_on(app(Path::new(&base)).serve(("127.0.0.1", 0))) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

/// A server process and the lines it writes.
struct Server {
    process: Child,
    lines: mpsc::Receiver<String>,
    seen: Vec<String>,
    address: SocketAddr,
}

impl Server {
    fn start(base: &Path) -> Self {
        let mut process = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "server_reload::server", "--nocapture"])
            .env(SERVER, base)
            .env("NO_COLOR", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let (sender, lines) = mpsc::channel();
        let stdout = BufReader::new(process.stdout.take().unwrap());
        let stderr = BufReader::new(process.stderr.take().unwrap());
        for output in [Box::new(stdout) as Box<dyn std::io::BufRead + Send>, Box::new(stderr)] {
            let sender = sender.clone();
            std::thread::spawn(move || {
                for line in output.lines().map_while(Result::ok) {
                    let _ = sender.send(line);
                }
            });
        }

        let mut server = Self {
            process,
            lines,
            seen: Vec::new(),
            address: SocketAddr::from(([127, 0, 0, 1], 0)),
        };
        let running = server.wait_for("Server running at");
        let address = running.split('`').nth(1).unwrap().trim_start_matches("http://");
        server.address = address.parse().unwrap();
        server
    }

    /// Wait for the next line that contains `text`, and return it.
    fn wait_for(&mut self, text: &str) -> String {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    self.seen.push(line.clone());
                    if line.contains(text) {
                        return line;
                    }
                }
                Err(_) => panic!("the server didn't log `{text}`:\n{}", self.seen.join("\n")),
            }
        }
    }

    fn signal(&self, signal: i32) {
        let id = i32::try_from(self.process.id()).unwrap();
        // SAFETY: `kill` takes plain integers, and the ID is our unreaped child's...
        assert_eq!(unsafe { libc::kill(id, signal) }, 0);
    }

    /// Stop the server as a process manager does, and wait for every process it started to exit.
    fn stop(mut self) {
        self.signal(libc::SIGTERM);
        let deadline = Instant::now() + PATIENCE;
        let status = loop {
            if let Some(status) = self.process.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "the server didn't stop:\n{}",
                self.seen.join("\n")
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        while let Ok(line) = self.lines.try_recv() {
            self.seen.push(line);
        }
        assert!(status.success(), "{status}:\n{}", self.seen.join("\n"));

        // Every server held the listening socket, so none is left once it refuses connections...
        assert!(
            TcpStream::connect(self.address).is_err(),
            "a server kept the socket open"
        );
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // The servers it started stop on their own once it's gone...
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// Clients that keep requesting the version, on a new connection each time and over kept-alive
/// connections, and count the requests that don't get a response.
struct Load {
    stopping: Arc<AtomicBool>,
    succeeded: Arc<AtomicUsize>,
    failures: Arc<Mutex<Vec<String>>>,
    clients: Vec<JoinHandle<()>>,
}

impl Load {
    fn start(address: SocketAddr) -> Self {
        let mut load = Self {
            stopping: Arc::default(),
            succeeded: Arc::default(),
            failures: Arc::default(),
            clients: Vec::new(),
        };
        for keep_alive in [false, false, true, true] {
            let (stopping, succeeded, failures) = (
                Arc::clone(&load.stopping),
                Arc::clone(&load.succeeded),
                Arc::clone(&load.failures),
            );
            load.clients.push(std::thread::spawn(move || {
                let mut connection = None;
                while !stopping.load(Ordering::SeqCst) {
                    match request(address, keep_alive, &mut connection) {
                        Ok(_) => {
                            succeeded.fetch_add(1, Ordering::SeqCst);
                        }
                        Err(failure) => failures.lock().unwrap().push(failure),
                    }
                    // Pace new connections, which would otherwise use up the local ports...
                    if !keep_alive {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            }));
        }
        load
    }

    /// Wait until the clients have had `more` responses past those they've had so far.
    fn wait_for_responses(&self, more: usize) {
        let target = self.succeeded.load(Ordering::SeqCst) + more;
        wait_until("the clients to get responses", || {
            self.succeeded.load(Ordering::SeqCst) >= target
        });
    }

    /// Stop the clients, and return how many requests succeeded and why the others failed.
    fn stop(mut self) -> (usize, Vec<String>) {
        self.stopping.store(true, Ordering::SeqCst);
        for client in self.clients.drain(..) {
            client.join().unwrap();
        }
        let failures = std::mem::take(&mut *self.failures.lock().unwrap());
        (self.succeeded.load(Ordering::SeqCst), failures)
    }
}

/// Request the version, and return it, or why the request failed. A kept-alive connection closes
/// when the server says so, as HTTP clients do.
fn request(
    address: SocketAddr,
    keep_alive: bool,
    connection: &mut Option<BufReader<TcpStream>>,
) -> Result<String, String> {
    let mut reader = match connection.take() {
        Some(reader) => reader,
        None => {
            let stream = TcpStream::connect(address).map_err(|error| format!("connect: {error}"))?;
            stream.set_read_timeout(Some(PATIENCE)).unwrap();
            BufReader::new(stream)
        }
    };
    let close = if keep_alive { "keep-alive" } else { "close" };
    reader
        .get_mut()
        .write_all(format!("GET /api/version HTTP/1.1\r\nHost: localhost\r\nConnection: {close}\r\n\r\n").as_bytes())
        .map_err(|error| format!("write: {error}"))?;

    let mut status = String::new();
    reader
        .read_line(&mut status)
        .map_err(|error| format!("read: {error}"))?;
    if !status.starts_with("HTTP/1.1 200") {
        return Err(format!("status: {status:?}"));
    }
    let (mut length, mut closing) = (0, !keep_alive);
    loop {
        let mut header = String::new();
        reader
            .read_line(&mut header)
            .map_err(|error| format!("read: {error}"))?;
        let header = header.trim_end().to_ascii_lowercase();
        if header.is_empty() {
            break;
        }
        if let Some(value) = header.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        closing |= header == "connection: close";
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).map_err(|error| format!("body: {error}"))?;
    if !closing {
        *connection = Some(reader);
    }

    Ok(String::from_utf8(body).unwrap())
}

/// Request the version on a new connection until the server answers with `version`.
fn wait_for_version(address: SocketAddr, version: &str) {
    wait_until(&format!("version {version}"), || {
        request(address, false, &mut None).is_ok_and(|served| served == version)
    });
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A request whose body the client sends in two parts, so it's in progress until the test ends it.
struct SlowRequest {
    stream: TcpStream,
    received: Vec<u8>,
}

impl SlowRequest {
    /// Start the request, and wait until the server has answered its first line.
    fn start(address: SocketAddr) -> Self {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        stream
            .write_all(
                b"POST /api/slow HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nfirst\r\n",
            )
            .unwrap();

        let mut request = Self {
            stream,
            received: Vec::new(),
        };
        while !String::from_utf8_lossy(&request.received).contains("served by") {
            let mut chunk = [0; 1024];
            let read = request.stream.read(&mut chunk).unwrap();
            assert!(
                read > 0,
                "the server closed the request: {:?}",
                String::from_utf8_lossy(&request.received)
            );
            request.received.extend_from_slice(&chunk[..read]);
        }
        request
    }

    /// Send the rest of the body, and return the whole response.
    fn finish(mut self) -> String {
        self.stream.write_all(b"4\r\nlast\r\n0\r\n\r\n").unwrap();
        self.stream.read_to_end(&mut self.received).unwrap();
        String::from_utf8(self.received).unwrap()
    }
}

fn directory(name: &str) -> TempDir {
    let directory = TempDir::new(name);
    directory.write("version", "1");
    std::fs::create_dir_all(directory.join("storage/logs")).unwrap();
    directory
}

#[test]
fn reloads_replace_the_server_without_failing_a_request() {
    let base = directory("reload");
    let mut server = Server::start(&base);
    let pid_file = base.join("storage/logs/server.pid");
    assert_eq!(
        std::fs::read_to_string(&pid_file).unwrap().trim(),
        server.process.id().to_string()
    );
    let load = Load::start(server.address);
    load.wait_for_responses(50);

    // A reload by signal, while a request is in progress on the first server...
    let slow = SlowRequest::start(server.address);
    base.write("version", "2");
    server.signal(libc::SIGUSR2);
    server.wait_for("Reloaded.");
    wait_for_version(server.address, "2");
    let response = slow.finish();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("served by 1"), "{response}");
    assert!(response.contains("done"), "{response}");
    load.wait_for_responses(50);

    // A reload by command, which replaces a server that a reload started...
    base.write("version", "3");
    let tool = app(&base);
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        tool.command("reload --except=queue,schedule")
            .await
            .assert_successful()
            .assert_error_output_contains(&format!("Reload signal sent to process {}.", server.process.id()));
    });
    server.wait_for("Reloaded.");
    wait_for_version(server.address, "3");
    load.wait_for_responses(50);

    let (succeeded, failures) = load.stop();
    assert!(
        failures.is_empty(),
        "{} of {} requests failed: {failures:?}",
        failures.len(),
        succeeded + failures.len()
    );

    // The process manager's process keeps its ID and its file through the reloads...
    assert_eq!(server.process.try_wait().unwrap(), None);
    assert_eq!(
        std::fs::read_to_string(&pid_file).unwrap().trim(),
        server.process.id().to_string()
    );
    server.stop();
    assert!(!pid_file.exists());
}

#[test]
fn a_new_server_that_fails_to_boot_leaves_the_previous_one_serving() {
    let base = directory("reload-failure");
    let mut server = Server::start(&base);
    let load = Load::start(server.address);
    load.wait_for_responses(50);

    base.write("version", "2");
    base.write("fail", "");
    server.signal(libc::SIGUSR2);
    let failure = server.wait_for("The reload failed");
    assert!(failure.contains("exited with status 1"), "{failure}");
    assert!(failure.contains("The previous server keeps serving."), "{failure}");
    load.wait_for_responses(50);
    assert_eq!(request(server.address, false, &mut None).as_deref(), Ok("1"));

    // Once the release is fixed, the next reload succeeds...
    std::fs::remove_file(base.join("fail")).unwrap();
    server.signal(libc::SIGUSR2);
    server.wait_for("Reloaded.");
    wait_for_version(server.address, "2");
    load.wait_for_responses(50);

    let (succeeded, failures) = load.stop();
    assert!(
        failures.is_empty(),
        "{} of {} requests failed: {failures:?}",
        failures.len(),
        succeeded + failures.len()
    );
    server.stop();
}

#[tokio::test]
async fn the_reload_command_reloads_the_other_services_without_a_server() {
    let base = directory("reload-command");
    let app = app(&base);

    app.command("reload")
        .await
        .assert_successful()
        .assert_error_output_contains("The server isn't running.")
        .assert_error_output_contains("Restarting the queue workers...")
        .assert_error_output_contains("Interrupting the scheduler...");

    app.command("reload --except=server,schedule")
        .await
        .assert_successful()
        .assert_error_output_missing("The server isn't running.")
        .assert_error_output_contains("Restarting the queue workers...")
        .assert_error_output_missing("Interrupting the scheduler...");

    app.command("reload --except=queue:restart,schedule:interrupt")
        .await
        .assert_successful()
        .assert_error_output_contains("The server isn't running.")
        .assert_error_output_missing("Restarting the queue workers...");

    app.command("reload --except=workers")
        .await
        .assert_exit_code(2)
        .assert_error_output_contains("unknown service `workers`");
}
