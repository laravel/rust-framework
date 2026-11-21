//! `laravel::slack`, which the `laravel-rust` package documents.

mod blocks;
#[doc(hidden)]
pub mod channel;
mod check;
mod interaction;
mod message;
mod text;

pub use self::blocks::{
    Block, Button, Confirm, ContextElement, ConversationsSelect, Element, Elements, Image, Overflow, Section, Select,
    UsersSelect,
};
pub use self::channel::Route;
#[doc(hidden)]
pub use self::interaction::{__Handle, __Registration};
pub use self::interaction::{Action, Interaction, interactions};
pub use self::message::Message;
pub use self::text::{IntoMarkdown, Markdown, date, link, mention};

/// Format Slack markdown like [`format!`], escaping each argument unless it's [`Markdown`].
///
/// ```
/// use laravel::slack;
///
/// let name = "<!channel>";
/// let text = slack::markdown!("*{name}* replied to {}", slack::mention("U0123ABC"));
///
/// assert_eq!(text.as_str(), "*&lt;!channel&gt;* replied to <@U0123ABC>");
/// ```
///
/// The format string is markdown you write, so it isn't escaped. Arguments, including those
/// named inside the braces, are escaped after their format spec applies, so `{name:>8}` pads
/// `<b>` to eight characters and then escapes it.
pub use laravel_rust_queue_macros::slack_markdown as markdown;

/// Make a serializable struct a Slack [`Action`], from the impl holding its async `handle`
/// method: `#[slack::action]`, or `#[slack::action(name = "..", queue = "slack")]` with
/// [`#[job]`](macro@crate::queue::job)'s options.
///
/// `handle` takes `self`, and optionally an `&`[`Interaction`], `Inject<T>` services, and
/// [`config::Section<T>`](struct@crate::config::Section) config sections. It returns `()` or a
/// `laravel::Result<()>`:
///
/// ```
/// use laravel::slack::{self, Interaction};
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Serialize, Deserialize)]
/// pub struct Acknowledge {
///     pub incident: u64,
/// }
///
/// #[slack::action]
/// impl Acknowledge {
///     async fn handle(self, interaction: &Interaction) -> laravel::Result<()> {
///         let text = slack::markdown!("{} acknowledged incident #{}", slack::mention(interaction.user_id()), self.incident);
///
///         interaction.update(text).await
///     }
/// }
/// ```
///
/// The attribute registers the action and the queued job that runs it. The job retries an error
/// as its options allow.
pub use laravel_rust_queue_macros::slack_action as action;
