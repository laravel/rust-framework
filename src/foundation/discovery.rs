//! The discoverable items that nothing discovered.
//!
//! An attribute like `#[listener]` registers its item for discovery when the crate compiles, but
//! the item runs only once something discovers its crate: the application discovers `app`, and a
//! package's provider calls [`Registrar::discover`]. A crate that's never discovered keeps its items
//! without a sound, so the application warns about them when it boots.

use std::collections::BTreeMap;

use crate::console::CommandsInternals as _;
use crate::container::Registrar;
use crate::event::DispatcherInternals as _;
use crate::schedule::ScheduleInternals as _;

/// The discoverable items in each crate that nothing discovered, by crate name.
#[derive(Debug, Default)]
pub(crate) struct Undiscovered(BTreeMap<&'static str, Vec<Item>>);

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Item {
    kind: &'static str,
    path: &'static str,
}

impl Undiscovered {
    /// Find the items whose crates the registrar's services, listeners, commands, or schedule never
    /// discovered.
    pub(crate) fn find(registrar: &Registrar) -> Self {
        let kinds = [
            ("service", registrar.undiscovered_services()),
            ("listener", registrar.events.undiscovered()),
            ("command", registrar.commands.undiscovered()),
            ("scheduled tasks", registrar.schedule.undiscovered()),
        ];

        let mut crates: BTreeMap<_, Vec<Item>> = BTreeMap::new();
        for (kind, items) in kinds {
            for (crate_name, path) in items {
                crates.entry(crate_name).or_default().push(Item { kind, path });
            }
        }
        for items in crates.values_mut() {
            items.sort_unstable();
        }

        Self(crates)
    }

    /// One message for each crate with undiscovered items.
    pub(crate) fn messages(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|(crate_name, items)| {
                let items = items
                    .iter()
                    .map(|item| format!("{} `{}`", item.kind, item.path))
                    .collect::<Vec<_>>()
                    .join(", ");

                format!(
                    "nothing discovered the `{crate_name}` crate, so these items never run: {items}; \
                     discover it, usually with `app.discover(env!(\"CARGO_CRATE_NAME\"))` in its service \
                     provider"
                )
            })
            .collect()
    }

    /// Log a warning for each crate with undiscovered items.
    pub(crate) fn warn(&self) {
        for message in self.messages() {
            tracing::warn!("{message}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Item, Undiscovered};

    #[test]
    fn each_crate_gets_one_message_that_names_its_items() {
        let undiscovered = Undiscovered(
            [
                (
                    "billing",
                    vec![
                        Item {
                            kind: "command",
                            path: "billing::console::sync",
                        },
                        Item {
                            kind: "listener",
                            path: "billing::send_receipt",
                        },
                    ],
                ),
                (
                    "reports",
                    vec![Item {
                        kind: "service",
                        path: "reports::exporter",
                    }],
                ),
            ]
            .into(),
        );

        assert_eq!(
            undiscovered.messages(),
            [
                "nothing discovered the `billing` crate, so these items never run: command \
                 `billing::console::sync`, listener `billing::send_receipt`; discover it, usually with \
                 `app.discover(env!(\"CARGO_CRATE_NAME\"))` in its service provider",
                "nothing discovered the `reports` crate, so these items never run: service \
                 `reports::exporter`; discover it, usually with `app.discover(env!(\"CARGO_CRATE_NAME\"))` \
                 in its service provider",
            ]
        );
    }

    #[test]
    fn nothing_to_say_when_every_crate_was_discovered() {
        assert!(Undiscovered::default().messages().is_empty());
    }
}
