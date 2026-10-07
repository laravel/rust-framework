//! The `cloud` channel's writer: one line per write to Laravel Cloud's log
//! socket, or to standard output when the socket can't take it.
//!
//! Every process in a container shares one standard output, where large
//! concurrent lines interleave. The socket's proxy writes each line whole.

use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long a write may wait for the proxy: it blocks its clients under
/// backpressure, and a timeout is the only place a line is lost.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// How long lines go to standard output after a failure, before the socket
/// is tried again.
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// Where the socket is: `unix:///tmp/cloud-init.sock`, `tcp://host:port` or
/// `host:port`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Address {
    Unix(String),
    Tcp(String),
}

impl Address {
    fn parse(address: &str) -> Option<Self> {
        if let Some(path) = address.strip_prefix("unix://") {
            return (!path.is_empty()).then(|| Self::Unix(path.to_owned()));
        }

        let target = address.strip_prefix("tcp://").unwrap_or(address);
        let (host, port) = target.rsplit_once(':')?;
        (!host.is_empty() && port.parse::<u16>().is_ok()).then(|| Self::Tcp(target.to_owned()))
    }

    fn connect(&self) -> io::Result<Box<dyn Write + Send>> {
        match self {
            #[cfg(unix)]
            Self::Unix(path) => {
                let stream = std::os::unix::net::UnixStream::connect(path)?;
                stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
                Ok(Box::new(stream))
            }
            #[cfg(not(unix))]
            Self::Unix(_) => Err(io::ErrorKind::Unsupported.into()),
            Self::Tcp(target) => {
                use std::net::ToSocketAddrs;

                let address = target.to_socket_addrs()?.next().ok_or(io::ErrorKind::NotFound)?;
                let stream = std::net::TcpStream::connect_timeout(&address, WRITE_TIMEOUT)?;
                stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
                Ok(Box::new(stream))
            }
        }
    }
}

/// Writes log lines to the Cloud log socket, which it connects to when the
/// first line is written. Clones share the connection.
///
/// ponytail: writes are synchronous, so under proxy backpressure a Tokio
/// worker blocks for up to the 2 second write timeout, as PHP Laravel's
/// does. If that shows up in a measurement, hand lines to a bounded channel
/// and write them from a background thread, as the other channels do.
#[derive(Debug, Clone)]
pub(crate) struct CloudWriter(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    /// `None` for an address that isn't one: every line goes to standard output.
    address: Option<Address>,
    connection: Mutex<Connection>,
}

#[derive(Default)]
struct Connection {
    stream: Option<Box<dyn Write + Send>>,
    /// Until when lines go to standard output, after a failure.
    retry_at: Option<Instant>,
    /// The process that connected: a fork must not share its parent's stream.
    pid: u32,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("connected", &self.stream.is_some())
            .field("retry_at", &self.retry_at)
            .finish_non_exhaustive()
    }
}

impl CloudWriter {
    /// A writer to the socket at this address. An address that isn't one is
    /// a writer to standard output, since logging must never stop the application.
    pub(crate) fn new(address: &str) -> Self {
        Self(Arc::new(Shared {
            address: Address::parse(address),
            connection: Mutex::new(Connection::default()),
        }))
    }

    /// Write one whole line.
    pub(crate) fn write_line(&self, line: &[u8]) {
        let now = Instant::now();
        let delivered = {
            // A panic while holding the lock must not stop logging.
            let mut connection = self.0.connection.lock().unwrap_or_else(PoisonError::into_inner);
            connection.deliver(self.0.address.as_ref(), line, now, std::process::id())
        };

        if !delivered {
            // The same line, in one write, after the lock: standard output is
            // slow when its pipe is full.
            let mut stdout = io::stdout().lock();
            // Standard output may be closed, and there's nowhere left to report that.
            let _ = stdout.write_all(line);
            let _ = stdout.flush();
        }
    }
}

impl Connection {
    /// Write the line to the socket, connecting first if there's no stream
    /// and it's time to try. Whether it was written.
    fn deliver(&mut self, address: Option<&Address>, line: &[u8], now: Instant, pid: u32) -> bool {
        if self.pid != pid {
            self.stream = None;
            self.pid = pid;
        }
        let Some(address) = address else { return false };

        let stream = match self.stream.as_mut() {
            Some(stream) => stream,
            None if self.retry_at.is_some_and(|retry_at| now < retry_at) => return false,
            None => match address.connect() {
                Ok(stream) => self.stream.insert(stream),
                Err(_) => {
                    self.retry_at = Some(now + RETRY_AFTER);
                    return false;
                }
            },
        };

        match stream.write_all(line) {
            Ok(()) => true,
            Err(_) => {
                // A line cut short is flushed by the proxy as a record of its
                // own, so the stream isn't reused.
                self.stream = None;
                self.retry_at = Some(now + RETRY_AFTER);
                false
            }
        }
    }
}

/// `tracing_subscriber` writes a formatted event with one `write_all`, which
/// is one line here.
impl Write for &CloudWriter {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        self.write_line(line);
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeSet;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::Mutex as StdMutex;
    use std::thread;

    use super::*;

    /// A socket in a temporary directory, collecting the lines written to it.
    struct Collector {
        _dir: tempfile::TempDir,
        path: PathBuf,
        lines: Arc<StdMutex<Vec<String>>>,
        connections: Arc<StdMutex<usize>>,
    }

    impl Collector {
        fn start() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("cloud-init.sock");
            let listener = UnixListener::bind(&path).unwrap();
            let lines = Arc::new(StdMutex::new(Vec::new()));
            let connections = Arc::new(StdMutex::new(0));

            let (accepted, collected) = (Arc::clone(&connections), Arc::clone(&lines));
            thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    *accepted.lock().unwrap() += 1;
                    let collected = Arc::clone(&collected);
                    thread::spawn(move || {
                        for line in BufReader::new(stream).lines().map_while(Result::ok) {
                            collected.lock().unwrap().push(line);
                        }
                    });
                }
            });

            Self {
                _dir: dir,
                path,
                lines,
                connections,
            }
        }

        fn address(&self) -> String {
            format!("unix://{}", self.path.display())
        }

        /// The lines, once there are this many.
        fn lines(&self, count: usize) -> Vec<String> {
            for _ in 0..500 {
                let lines = self.lines.lock().unwrap();
                if lines.len() >= count {
                    return lines.clone();
                }
                drop(lines);
                thread::sleep(Duration::from_millis(10));
            }
            panic!(
                "fewer than {count} lines arrived: {:?}",
                self.lines.lock().unwrap().len()
            );
        }

        /// The connections accepted, once there are this many.
        fn connections(&self, count: usize) -> usize {
            for _ in 0..500 {
                let connections = *self.connections.lock().unwrap();
                if connections >= count {
                    return connections;
                }
                thread::sleep(Duration::from_millis(10));
            }
            *self.connections.lock().unwrap()
        }
    }

    #[test]
    fn lines_arrive_whole_at_the_socket() {
        let collector = Collector::start();
        let writer = CloudWriter::new(&collector.address());

        writer.write_line(b"{\"message\":\"one\"}\n");
        writer.write_line(b"{\"message\":\"two\"}\n");

        assert_eq!(collector.lines(2), [r#"{"message":"one"}"#, r#"{"message":"two"}"#]);
        assert_eq!(collector.connections(1), 1, "the connection is kept");
    }

    #[test]
    fn each_event_a_subscriber_formats_is_one_line() {
        let collector = Collector::start();
        let writer = Arc::new(CloudWriter::new(&collector.address()));
        let subscriber = tracing_subscriber::fmt().json().with_writer(writer).finish();

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("first");
            tracing::info!("second");
        });

        let lines = collector.lines(2);
        assert!(lines[0].contains(r#""message":"first""#), "{lines:?}");
        assert!(lines[1].contains(r#""message":"second""#), "{lines:?}");
    }

    #[test]
    fn concurrent_large_lines_arrive_whole() {
        let collector = Collector::start();
        let writer = CloudWriter::new(&collector.address());

        let threads: Vec<_> = (0..8)
            .map(|worker| {
                let writer = writer.clone();
                thread::spawn(move || {
                    for number in 0..5 {
                        let filler = char::from(b'a' + worker).to_string().repeat(20 * 1024);
                        writer.write_line(format!("{worker}-{number}-{filler}\n").as_bytes());
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }

        let lines = collector.lines(40);
        assert_eq!(lines.len(), 40);
        let seen: BTreeSet<_> = lines
            .iter()
            .map(|line| {
                let (head, filler) = line.rsplit_once('-').unwrap();
                assert_eq!(filler.len(), 20 * 1024, "a line was cut");
                assert!(
                    filler.bytes().all(|byte| byte == filler.as_bytes()[0]),
                    "lines interleaved"
                );
                head.to_owned()
            })
            .collect();
        assert_eq!(seen.len(), 40);
    }

    #[test]
    fn a_failed_write_drops_the_stream_and_waits_before_trying_again() {
        let collector = Collector::start();
        let address = Address::parse(&collector.address());
        let mut connection = Connection::default();
        let (start, pid) = (Instant::now(), 1);

        assert!(connection.deliver(address.as_ref(), b"first\n", start, pid));

        // The proxy goes away: the next write fails, and is the caller's to write elsewhere.
        connection.stream = Some(Box::new(Broken));
        assert!(!connection.deliver(address.as_ref(), b"second\n", start, pid));
        assert!(connection.stream.is_none());

        // Still within the retry delay: no connection is tried.
        let within = start + RETRY_AFTER - Duration::from_millis(1);
        assert!(!connection.deliver(address.as_ref(), b"third\n", within, pid));
        assert_eq!(collector.connections(1), 1);

        // After it, the socket is connected again.
        let after = start + RETRY_AFTER;
        assert!(connection.deliver(address.as_ref(), b"fourth\n", after, pid));
        assert_eq!(collector.connections(2), 2);
        // Each connection has its own reader, so their lines may arrive in either order.
        let mut lines = collector.lines(2);
        lines.sort();
        assert_eq!(lines, ["first", "fourth"]);
    }

    #[test]
    fn a_socket_that_cant_be_connected_to_waits_before_trying_again() {
        let dir = tempfile::tempdir().unwrap();
        let address = Address::parse(&format!("unix://{}/missing.sock", dir.path().display()));
        let mut connection = Connection::default();
        let start = Instant::now();

        assert!(!connection.deliver(address.as_ref(), b"line\n", start, 1));
        assert_eq!(connection.retry_at, Some(start + RETRY_AFTER));
    }

    #[test]
    fn a_new_process_connects_for_itself() {
        let collector = Collector::start();
        let address = Address::parse(&collector.address());
        let mut connection = Connection::default();
        let now = Instant::now();

        assert!(connection.deliver(address.as_ref(), b"parent\n", now, 1));
        assert!(connection.deliver(address.as_ref(), b"child\n", now, 2));

        assert_eq!(collector.connections(2), 2);
        // Each connection has its own reader, so their lines may arrive in either order.
        let mut lines = collector.lines(2);
        lines.sort();
        assert_eq!(lines, ["child", "parent"]);
    }

    #[test]
    fn a_poisoned_lock_doesnt_stop_logging() {
        let collector = Collector::start();
        let writer = CloudWriter::new(&collector.address());

        let poisoner = writer.clone();
        let _ = thread::spawn(move || {
            let _held = poisoner.0.connection.lock().unwrap();
            panic!("while holding the lock");
        })
        .join();
        assert!(writer.0.connection.is_poisoned());

        writer.write_line(b"still logging\n");

        assert_eq!(collector.lines(1), ["still logging"]);
    }

    #[test]
    fn addresses_are_parsed() {
        for (address, expected) in [
            (
                "unix:///tmp/cloud-init.sock",
                Some(Address::Unix("/tmp/cloud-init.sock".into())),
            ),
            ("tcp://127.0.0.1:9000", Some(Address::Tcp("127.0.0.1:9000".into()))),
            ("localhost:9000", Some(Address::Tcp("localhost:9000".into()))),
            ("[::1]:9000", Some(Address::Tcp("[::1]:9000".into()))),
            ("unix://", None),
            ("tcp://localhost", None),
            ("localhost:port", None),
            ("localhost:99999", None),
            (":9000", None),
            ("", None),
        ] {
            assert_eq!(Address::parse(address), expected, "{address}");
        }
    }

    #[test]
    fn a_bad_address_is_always_standard_output() {
        let mut connection = Connection::default();

        assert!(!connection.deliver(Address::parse("nonsense").as_ref(), b"line\n", Instant::now(), 1));
        assert!(connection.retry_at.is_none(), "there's nothing to retry");
    }

    #[test]
    fn lines_reach_a_tcp_socket() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let writer = CloudWriter::new(&format!("tcp://{}", listener.local_addr().unwrap()));

        writer.write_line(b"over tcp\n");

        let (stream, _) = listener.accept().unwrap();
        let line = BufReader::new(stream).lines().next().unwrap().unwrap();
        assert_eq!(line, "over tcp");
    }

    /// A stream whose other end is gone.
    struct Broken;

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
}
