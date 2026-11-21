//! The `slack` configuration section: the bot token that notifications post with, and the
//! signing secret that verifies button clicks.

use std::fmt;
use std::time::Duration;

use super::Env;
use crate::time::ExactDuration;

/// Slack: the application's bot token and signing secret.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `bot_token` | `SLACK_BOT_TOKEN`, or `SLACK_BOT_USER_OAUTH_TOKEN` when it isn't set | None |
/// | `signing_secret` | `SLACK_SIGNING_SECRET` | None |
///
/// A [route](crate::slack::Route) with its own token, such as one from a workspace that
/// installed your app, uses that token instead of `bot_token`. Debug output never includes
/// either secret.
///
/// ```
/// use laravel::config::Env;
/// use laravel::config::slack::Slack;
///
/// let slack = Slack::from_env(&Env::from_iter([("SLACK_BOT_TOKEN", "xoxb-1")]));
///
/// assert_eq!(slack.bot_token.as_deref(), Some("xoxb-1"));
/// ```
#[derive(Clone)]
pub struct Slack {
    /// The bot token that posts messages to channel routes without a token of their own.
    pub bot_token: Option<String>,
    /// The secret that [`slack::interactions`](crate::slack::interactions) checks each
    /// request's signature with.
    pub signing_secret: Option<String>,
    /// How long one request to Slack may take, ten seconds by default.
    pub timeout: ExactDuration,
}

impl Default for Slack {
    fn default() -> Self {
        Self {
            bot_token: None,
            signing_secret: None,
            timeout: ExactDuration::new(Duration::from_secs(10)),
        }
    }
}

impl Slack {
    /// Reads the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        Self {
            bot_token: env
                .get("SLACK_BOT_TOKEN")
                .or_else(|| env.get("SLACK_BOT_USER_OAUTH_TOKEN")),
            signing_secret: env.get("SLACK_SIGNING_SECRET"),
            ..Self::default()
        }
    }
}

impl fmt::Debug for Slack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted = |secret: &Option<String>| secret.as_ref().map(|_| "[redacted]");
        f.debug_struct("Slack")
            .field("bot_token", &redacted(&self.bot_token))
            .field("signing_secret", &redacted(&self.signing_secret))
            .field("timeout", &self.timeout)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bot_token_falls_back_to_the_classic_variable() {
        let classic = Slack::from_env(&Env::from_iter([("SLACK_BOT_USER_OAUTH_TOKEN", "xoxb-classic")]));
        let both = Slack::from_env(&Env::from_iter([
            ("SLACK_BOT_TOKEN", "xoxb-new"),
            ("SLACK_BOT_USER_OAUTH_TOKEN", "xoxb-classic"),
            ("SLACK_SIGNING_SECRET", "shh"),
        ]));

        assert_eq!(classic.bot_token.as_deref(), Some("xoxb-classic"));
        assert_eq!(both.bot_token.as_deref(), Some("xoxb-new"));
        assert!(!format!("{both:?}").contains("xoxb") && !format!("{both:?}").contains("shh"));
    }
}
