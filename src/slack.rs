//! Build Slack messages with Block Kit, and handle their buttons and menus.
//!
//! Many teams watch Slack for deploys, payments, and alerts, so a notification can post there
//! through the [`Slack`](crate::notification::Slack) channel. A [`Message`] holds blocks, such as [`Section`]s and [actions](Message::actions),
//! and a button or menu can run an [`Action`] when someone uses it:
//!
//! ```
//! use laravel::slack::{self, Button, Message, Section};
//! # #[derive(serde::Serialize, serde::Deserialize)]
//! # struct Refund { invoice: u64 }
//! # #[laravel::slack::action]
//! # impl Refund { async fn handle(self) {} }
//!
//! let message = Message::new("Invoice #42 was paid")
//!     .section(Section::new(slack::markdown!("{} paid *#42*.", slack::mention("U0123ABC"))).field("Amount", "$1,200"))
//!     .actions([
//!         Button::link("View invoice", "https://forge.test/invoices/42").primary(),
//!         Button::action("Refund", Refund { invoice: 42 }).danger().confirm("Refund $1,200?"),
//!     ]);
//! ```
//!
//! Every string that a message sends as markdown is escaped, so text from your users can't
//! mention a whole channel or add links. [`markdown!`], [`mention`], [`link`], and [`date`] build
//! the [`Markdown`] that's sent as it is. The [Slack guide] covers setting up a Slack app,
//! receiving [`interactions`], posting to other workspaces, and testing.
//!
//! [Slack guide]: https://github.com/laravel/rust-framework/blob/1.x/docs/slack.md

mod blocks;
mod channel;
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
pub use laravel_rust_macros::slack_markdown as markdown;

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
pub use laravel_rust_macros::slack_action as action;
