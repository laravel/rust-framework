use std::io;
use std::net::TcpListener as StdTcpListener;
use std::os::fd::{AsRawFd as _, FromRawFd as _, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::net::TcpListener;

/// The descriptor of the first socket systemd passes, after standard input, output, and error.
const FIRST_SOCKET: RawFd = 3;

/// The socket that systemd passed this process when a socket unit started the application, or
/// `None` when the server binds its own address.
///
/// systemd keeps a socket unit's socket open while its service restarts, so connections that
/// arrive in between wait in the socket's queue until the new process accepts them, instead of
/// being refused.
pub(super) fn listener() -> Option<io::Result<TcpListener>> {
    static TAKEN: AtomicBool = AtomicBool::new(false);

    let pid = std::env::var("LISTEN_PID").ok();
    let fds = std::env::var("LISTEN_FDS").ok();
    let count = passed(pid.as_deref(), fds.as_deref(), std::process::id())?;
    if TAKEN.swap(true, Ordering::Relaxed) {
        return None;
    }

    if count > 1 {
        return Some(Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "systemd passed {count} sockets, but the server listens on one; give the socket unit a single `ListenStream=`"
            ),
        )));
    }

    // SAFETY: systemd passes the socket for this process to own, and only the first call takes it.
    Some(adopt(unsafe { StdTcpListener::from_raw_fd(FIRST_SOCKET) }))
}

/// How many sockets systemd passed: `LISTEN_FDS`, when `LISTEN_PID` names this process.
fn passed(pid: Option<&str>, count: Option<&str>, this_process: u32) -> Option<u32> {
    if pid?.parse::<u32>().ok()? != this_process {
        return None;
    }

    count?.parse().ok().filter(|&count| count > 0)
}

/// Serve on a socket from systemd, once it's known to listen for TCP connections.
fn adopt(socket: StdTcpListener) -> io::Result<TcpListener> {
    if socket.local_addr().is_err() || !listens(&socket) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "systemd passed a socket that doesn't listen for TCP connections; set the socket unit's `ListenStream=` to a port or an address and port, without `Accept=yes`",
        ));
    }

    close_on_exec(&socket)?;
    socket.set_nonblocking(true)?;
    TcpListener::from_std(socket)
}

/// Whether the socket accepts connections, which `SO_ACCEPTCONN` reports.
fn listens(socket: &StdTcpListener) -> bool {
    let mut listening: libc::c_int = 0;
    let mut length = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: the value and length pointers point at a live `c_int` and at its size.
    let result = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_ACCEPTCONN,
            (&raw mut listening).cast(),
            &raw mut length,
        )
    };

    result == 0 && listening != 0
}

/// Keep the processes the application starts from inheriting the socket, which systemd passes
/// without close-on-exec.
fn close_on_exec(socket: &StdTcpListener) -> io::Result<()> {
    // SAFETY: `F_SETFD` only sets the descriptor's flags.
    if unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::fd::IntoRawFd as _;

    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::one_socket(Some("42"), Some("1"), Some(1))]
    #[case::several_sockets(Some("42"), Some("2"), Some(2))]
    #[case::another_process(Some("41"), Some("1"), None)]
    #[case::no_sockets(Some("42"), Some("0"), None)]
    #[case::no_pid(None, Some("1"), None)]
    #[case::no_count(Some("42"), None, None)]
    #[case::invalid_pid(Some("forty-two"), Some("1"), None)]
    #[case::invalid_count(Some("42"), Some("one"), None)]
    fn systemd_passes_sockets_to_the_process_it_names(
        #[case] pid: Option<&str>,
        #[case] count: Option<&str>,
        #[case] sockets: Option<u32>,
    ) {
        assert_eq!(passed(pid, count, 42), sockets);
    }

    #[tokio::test]
    async fn a_socket_from_systemd_accepts_connections_and_closes_on_exec() {
        let socket = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        // SAFETY: `F_SETFD` only clears the descriptor's flags, leaving it as systemd passes it.
        assert_ne!(unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_SETFD, 0) }, -1);

        let listener = adopt(socket).unwrap();

        // SAFETY: `F_GETFD` only reads the descriptor's flags.
        let flags = unsafe { libc::fcntl(listener.as_raw_fd(), libc::F_GETFD) };
        assert_eq!(flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
        let (client, accepted) = tokio::join!(tokio::net::TcpStream::connect(address), listener.accept());
        assert_eq!(accepted.unwrap().1, client.unwrap().local_addr().unwrap());
    }

    #[test]
    fn sockets_that_dont_listen_for_tcp_connections_are_refused() {
        let directory = tempfile::tempdir().unwrap();
        let tcp = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let descriptors = [
            std::net::TcpStream::connect(tcp.local_addr().unwrap())
                .unwrap()
                .into_raw_fd(),
            std::net::UdpSocket::bind("127.0.0.1:0").unwrap().into_raw_fd(),
            std::os::unix::net::UnixListener::bind(directory.path().join("app.sock"))
                .unwrap()
                .into_raw_fd(),
            tempfile::tempfile().unwrap().into_raw_fd(),
        ];

        for descriptor in descriptors {
            // SAFETY: the value that owned the descriptor just released it.
            let socket = unsafe { StdTcpListener::from_raw_fd(descriptor) };

            let error = adopt(socket).unwrap_err();

            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        }
    }
}
