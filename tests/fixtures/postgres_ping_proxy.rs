//! Counts PostgreSQL frontend Sync messages with no preceding query messages. SQLx's ping
//! uses this exchange, rather than SQL, so pg_stat_statements cannot count it.
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

pub struct PingProxy {
    pub url: String,
    pub pings: Arc<AtomicUsize>,
    pub hold_ping: Arc<AtomicBool>,
    pub ping_started: Arc<tokio::sync::Notify>,
    pub release_ping: Arc<tokio::sync::Notify>,
    task: JoinHandle<()>,
}
impl PingProxy {
    pub async fn new(url: &str) -> laravel::Result<Self> {
        let mut url = url::Url::parse(url)?;
        let host = url.host_str().unwrap_or("localhost").to_owned();
        let port = url.port().unwrap_or(5432);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        url.set_host(Some("127.0.0.1"))?;
        url.set_port(Some(listener.local_addr()?.port())).unwrap();
        url.query_pairs_mut().append_pair("sslmode", "disable");
        let pings = Arc::new(AtomicUsize::new(0));
        let hold_ping = Arc::new(AtomicBool::new(false));
        let ping_started = Arc::new(tokio::sync::Notify::new());
        let release_ping = Arc::new(tokio::sync::Notify::new());
        let task = tokio::spawn({
            let hold_ping = hold_ping.clone();
            let ping_started = ping_started.clone();
            let release_ping = release_ping.clone();
            let pings = Arc::clone(&pings);
            async move {
                let mut tasks = JoinSet::new();
                loop {
                    tokio::select! {
                        accept = listener.accept() => {
                            let Ok((client, _)) = accept else { break };
                            let host = host.clone();
                            let pings = Arc::clone(&pings);
                            let hold_ping = hold_ping.clone();
                            let ping_started = ping_started.clone();
                            let release_ping = release_ping.clone();
                            tasks.spawn(async move {
                                let server = TcpStream::connect((host.as_str(), port)).await?;
                                server.set_nodelay(true)?;
                                client.set_nodelay(true)?;
                                let (mut reader, mut writer) = client.into_split();
                                let (mut upstream, mut downstream) = server.into_split();
                                tokio::select! {
                                    result = tokio::io::copy(&mut upstream, &mut writer) => result.map(|_| ()),
                                    result = async {
                                        let length = reader.read_u32().await?;
                                        let mut startup = vec![0; length as usize - 4];
                                        reader.read_exact(&mut startup).await?;
                                        downstream.write_u32(length).await?;
                                        downstream.write_all(&startup).await?;
                                        let mut dirty = false;
                                        loop {
                                            let tag = reader.read_u8().await?;
                                            let length = reader.read_u32().await?;
                                            let mut body = vec![0; length as usize - 4];
                                            reader.read_exact(&mut body).await?;
                                            if tag == b'S' {
                                                if !dirty {
                                                    pings.fetch_add(1, Ordering::Relaxed);
                                                    if hold_ping.swap(false, Ordering::AcqRel) {
                                                        ping_started.notify_one();
                                                        release_ping.notified().await;
                                                    }
                                                }
                                                dirty = false;
                                            } else if matches!(tag, b'Q' | b'P' | b'B' | b'E' | b'D' | b'C') {
                                                dirty = true;
                                            }
                                            downstream.write_u8(tag).await?;
                                            downstream.write_u32(length).await?;
                                            downstream.write_all(&body).await?;
                                        }
                                        #[allow(unreachable_code)]
                                        Ok::<_, std::io::Error>(())
                                    } => result,
                                }
                            });
                        }
                        _ = tasks.join_next(), if !tasks.is_empty() => {}
                    }
                }
            }
        });
        Ok(Self {
            url: url.into(),
            pings,
            hold_ping,
            ping_started,
            release_ping,
            task,
        })
    }
    pub fn count(&self) -> usize {
        self.pings.load(Ordering::Relaxed)
    }
}
impl Drop for PingProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}
