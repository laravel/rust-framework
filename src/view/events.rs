//! Typed observations of view creation and composition.
//!
//! Views are synchronous, so listeners run in the background and receive snapshots. They cannot
//! change the view or prevent rendering. Events require an application context and a Tokio runtime;
//! applications drain admitted listeners during normal shutdown. Template includes and layouts
//! loaded directly by an engine do not create separate view events.

use super::View;

/// A view was constructed, before caller-supplied builder changes.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ViewCreating {
    /// The newly constructed view and its own data.
    pub view: View,
}

/// A view is about to render, including its final builder changes.
///
/// Dispatched for each render attempt, including attempts that subsequently fail.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ViewComposing {
    /// The view being rendered. Its data excludes application- and request-shared values.
    pub view: View,
}
