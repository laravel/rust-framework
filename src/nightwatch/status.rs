//! `nightwatch:status`: whether the agent is reachable.

use super::transport::Agent;
use crate::Application;
use crate::console::{Console, clap};

/// Check that the Nightwatch agent is running and accepting connections.
#[derive(clap::Parser)]
#[command(name = "nightwatch:status")]
pub(crate) struct NightwatchStatus;

#[crate::console::command]
impl NightwatchStatus {
    async fn handle(self, app: &Application, console: &mut Console) -> crate::Result<u8> {
        let config = &app.config().nightwatch;
        let Some(token) = &config.token else {
            console.error("Nightwatch isn't enabled: set `NIGHTWATCH_TOKEN`.");
            return Ok(1);
        };

        let agent = Agent::new(&config.ingest_uri, token);
        let address = &config.ingest_uri;
        match tokio::task::spawn_blocking(move || agent.ping()).await? {
            Ok(()) => {
                console.success(format!("The Nightwatch agent at `{address}` is accepting connections."));
                Ok(0)
            }
            Err(error) => {
                console.error(format!("The Nightwatch agent at `{address}` can't be reached: {error}"));
                Ok(1)
            }
        }
    }
}
