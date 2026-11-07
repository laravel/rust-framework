//! Authenticating with Nightwatch, for a short-lived ingest token: refreshed when Nightwatch
//! says to, retried with backoff when it fails, and delayed when the organization is over
//! its quota.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;
use tokio::sync::{Notify, mpsc, watch};

use super::{Answer, OVER_QUOTA_RETRY, REQUEST_TIMEOUT, Settings};

/// What authenticating gives: where to send records, and with what token.
#[derive(Debug, Clone)]
pub(super) struct IngestDetails {
    pub(super) token: String,
    pub(super) ingest_url: String,
    pub(super) expires_at: SystemTime,
}

#[derive(Deserialize)]
struct Response {
    token: String,
    expires_in: u64,
    refresh_in: u64,
    ingest_url: String,
}

/// The latest ingest details, and whether authenticating has been tried.
#[derive(Debug, Clone, Default)]
pub(super) struct State {
    pub(super) details: Option<IngestDetails>,
    pub(super) attempts: u64,
}

/// The ingest details, kept fresh by a task of their own.
#[derive(Debug, Clone)]
pub(super) struct Auth {
    state: watch::Receiver<State>,
    refresh_now: Arc<Notify>,
    over_quota: mpsc::UnboundedSender<Option<Duration>>,
    pub(super) paused: Arc<AtomicBool>,
}

impl Auth {
    /// Authenticate now, then whenever Nightwatch says to.
    pub(super) fn start(settings: Arc<Settings>, client: reqwest::Client) -> Self {
        let (publish, state) = watch::channel(State::default());
        let refresh_now = Arc::new(Notify::new());
        let (over_quota, mut quota) = mpsc::unbounded_channel::<Option<Duration>>();
        let paused = Arc::new(AtomicBool::new(false));

        let refresh = Arc::clone(&refresh_now);
        let resume = Arc::clone(&paused);
        tokio::spawn(async move {
            let mut failures = 0_usize;
            let mut authenticated = false;

            loop {
                let started = Instant::now();
                let wait = match authenticate(&settings, &client).await {
                    Ok((details, refresh_in)) => {
                        failures = 0;
                        authenticated = true;
                        tracing::info!(
                            target: crate::nightwatch::TARGET,
                            "Authentication successful [{:.3}s]",
                            started.elapsed().as_secs_f64()
                        );
                        publish.send_modify(|state| {
                            state.details = Some(details);
                            state.attempts += 1;
                        });
                        resume.store(false, Ordering::SeqCst);
                        refresh_in
                    }
                    Err(answer) => {
                        failures += 1;
                        tracing::error!(
                            target: crate::nightwatch::TARGET,
                            "Authentication failed [{:.3}s]: {}",
                            started.elapsed().as_secs_f64(),
                            answer.message
                        );
                        publish.send_modify(|state| {
                            if answer.stop {
                                state.details = None;
                            }
                            state.attempts += 1;
                        });
                        answer
                            .refresh_in
                            .unwrap_or_else(|| settings.retry_after(failures, authenticated))
                    }
                };

                // Wait to refresh, unless an expired token or the quota says otherwise...
                let wait = tokio::time::sleep(wait);
                tokio::pin!(wait);
                loop {
                    tokio::select! {
                        () = &mut wait => break,
                        () = refresh.notified() => break,
                        delay = quota.recv() => match delay {
                            Some(delay) => {
                                resume.store(true, Ordering::SeqCst);
                                let until = tokio::time::Instant::now() + delay.unwrap_or(OVER_QUOTA_RETRY);
                                wait.as_mut().reset(until);
                            }
                            None => return,
                        },
                    }
                }
            }
        });

        Self {
            state,
            refresh_now,
            over_quota,
            paused,
        }
    }

    /// Current ingest details: waiting for the first attempt, and for a
    /// fresh token when this one has expired.
    pub(super) async fn details(&self) -> Result<IngestDetails, &'static str> {
        let mut state = self.state.clone();
        let attempts = match state.wait_for(|state| state.attempts > 0).await {
            Ok(current) => {
                match &current.details {
                    Some(details) if details.expires_at > SystemTime::now() => return Ok(details.clone()),
                    Some(_) => {}
                    None => return Err("No authentication details"),
                }
                current.attempts
            }
            Err(_) => return Err("No authentication details"),
        };

        self.refresh_now.notify_one();
        match state.wait_for(|state| state.attempts > attempts).await {
            Ok(current) => match &current.details {
                Some(details) if details.expires_at > SystemTime::now() => Ok(details.clone()),
                Some(_) => Err("Authentication token expired"),
                None => Err("No authentication details"),
            },
            Err(_) => Err("No authentication details"),
        }
    }

    /// Stop ingesting until authenticating succeeds again, after Nightwatch's
    /// delay, or fifteen minutes.
    pub(super) fn over_quota(&self, refresh_in: Option<Duration>) {
        self.paused.store(true, Ordering::SeqCst);
        let _ = self.over_quota.send(refresh_in);
    }

    /// Whether ingesting is paused, over the quota.
    pub(super) fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }
}

async fn authenticate(settings: &Settings, client: &reqwest::Client) -> Result<(IngestDetails, Duration), Answer> {
    let response = client
        .post(format!("{}/api/agent-auth", settings.base_url.trim_end_matches('/')))
        .timeout(REQUEST_TIMEOUT)
        .header("accept", "application/json")
        .header("authorization", format!("Bearer {}", settings.token))
        .header("content-type", "application/json")
        .header("nightwatch-server", &settings.server)
        .header("user-agent", super::user_agent())
        .body("{}")
        .send()
        .await
        .map_err(|error| Answer::failed(&error))?;

    let status = response.status();
    let body = response.text().await.map_err(|error| Answer::failed(&error))?;
    if !status.is_success() {
        return Err(Answer::parse(status, &body));
    }

    let parsed: Response = serde_json::from_str(&body).map_err(|_| Answer {
        message: "Invalid authentication response".to_owned(),
        succeeded: false,
        stop: false,
        refresh_in: None,
    })?;
    Ok((
        IngestDetails {
            token: parsed.token,
            ingest_url: parsed.ingest_url,
            expires_at: SystemTime::now() + Duration::from_secs(parsed.expires_in),
        },
        Duration::from_secs(parsed.refresh_in),
    ))
}
