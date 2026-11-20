//! The `workflow` configuration section: named stores that keep workflow runs.

use std::collections::BTreeMap;
use std::fmt;

use super::{DriverSettings, Env};

/// Workflows: any number of named stores, each using a built-in or registered driver.
///
/// | Field | Variable | Default |
/// | --- | --- | --- |
/// | `default` | `WORKFLOW_STORE` | `database` |
/// | `stores` | | `database` and `memory` |
///
/// The `database` store reads `DB_WORKFLOW_CONNECTION`. Reading configuration opens no store.
///
/// When `default` names no store, the application doesn't start.
///
/// ```
/// use laravel::config::workflow::{DatabaseStore, Workflow};
/// use laravel::config::{self, Env};
///
/// #[config::section]
/// fn workflow(env: &Env) -> Workflow {
///     let mut workflow = Workflow::from_env(env);
///
///     workflow.add_store("database", DatabaseStore::new().connection("workflows"));
///
///     workflow
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workflow {
    /// The name of the store that keeps every run.
    pub default: String,
    /// The stores, by name.
    pub stores: BTreeMap<String, StoreConfig>,
}

impl Default for Workflow {
    fn default() -> Self {
        let mut workflow = Self {
            default: "database".into(),
            stores: BTreeMap::new(),
        };
        workflow
            .add_store("database", DatabaseStore::new())
            .add_store("memory", StoreConfig::Memory);

        workflow
    }
}

impl Workflow {
    /// Reads the section from the environment, over its defaults.
    pub fn from_env(env: &Env) -> Self {
        let mut workflow = Self::default();
        workflow.default = env.get("WORKFLOW_STORE").unwrap_or(workflow.default);
        workflow.add_store("database", DatabaseStore::from_env(env));

        workflow
    }

    /// Adds a named store, replacing any store with the same name.
    ///
    /// ```
    /// use laravel::config::workflow::{DatabaseStore, Workflow};
    ///
    /// let mut workflow = Workflow::default();
    /// workflow.add_store("reporting", DatabaseStore::new().connection("reporting"));
    /// ```
    pub fn add_store(&mut self, name: impl Into<String>, store: impl Into<StoreConfig>) -> &mut Self {
        self.stores.insert(name.into(), store.into());

        self
    }
}

/// How a named store keeps workflow runs.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StoreConfig {
    /// In the application's memory, for as long as the application runs. Runs don't survive a
    /// restart, so use it in tests and local experiments.
    Memory,
    /// In database tables, which the application creates with the workflow tables' schema.
    Database(DatabaseStore),
    /// With a driver an application or package registered by name. See [`StoreConfig::custom`].
    Custom(CustomStore),
}

impl StoreConfig {
    /// A store using a driver registered with [`Drivers::extend`](crate::workflow::Drivers::extend).
    ///
    /// ```
    /// use laravel::config::workflow::{StoreConfig, Workflow};
    ///
    /// let mut workflow = Workflow::default();
    /// workflow.add_store("dynamodb", StoreConfig::custom("dynamodb"));
    /// ```
    pub fn custom(driver: impl Into<String>) -> CustomStore {
        CustomStore {
            driver: driver.into(),
            settings: None,
        }
    }

    /// The name of the driver that keeps the store's runs.
    #[must_use]
    pub fn driver(&self) -> &str {
        match self {
            Self::Memory => "memory",
            Self::Database(_) => "database",
            Self::Custom(store) => &store.driver,
        }
    }
}

/// A store using a driver that an application or package registered by name.
/// [`StoreConfig::custom`] returns one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomStore {
    /// The driver's name, matched case-insensitively.
    pub driver: String,
    /// The store's own settings, which the driver's factory reads with
    /// [`StoreDefinition::settings`](crate::workflow::StoreDefinition::settings).
    pub settings: Option<DriverSettings>,
}

impl CustomStore {
    /// Gives the store settings of the driver's own type.
    ///
    /// ```
    /// use laravel::config::workflow::{StoreConfig, Workflow};
    ///
    /// #[derive(Debug)]
    /// struct DynamoDbSettings { table: String }
    ///
    /// let mut workflow = Workflow::default();
    /// workflow.add_store(
    ///     "dynamodb",
    ///     StoreConfig::custom("dynamodb").settings(DynamoDbSettings { table: "workflows".into() }),
    /// );
    /// ```
    #[must_use]
    pub fn settings<T: fmt::Debug + Send + Sync + 'static>(mut self, settings: T) -> Self {
        self.settings = Some(DriverSettings::new(settings));
        self
    }
}

impl From<CustomStore> for StoreConfig {
    fn from(store: CustomStore) -> Self {
        Self::Custom(store)
    }
}

/// A store keeping runs in the `workflow_runs`, `workflow_steps`, `workflow_waits`,
/// `workflow_resumes` and `workflow_attributes` tables, with the `database` driver.
///
/// Table names may contain only letters, digits, and underscores, optionally qualified by a
/// schema. A store without a `connection` uses the default connection.
///
/// ```
/// use laravel::config::workflow::DatabaseStore;
///
/// let store = DatabaseStore::new().connection("workflows");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseStore {
    /// The database connection's name, or `None` for the default connection.
    pub connection: Option<String>,
    /// The table of runs, optionally qualified by its schema.
    pub runs_table: String,
    /// The table of each run's recorded steps, sleeps and waits.
    pub steps_table: String,
    /// The table of the tokens that runs are waiting for.
    pub waits_table: String,
    /// The table of the values resumes gave each token.
    pub resumes_table: String,
    /// The table of each run's attributes.
    pub attributes_table: String,
}

impl DatabaseStore {
    /// A store using the default database connection and the `workflow_runs`, `workflow_steps`,
    /// `workflow_waits`, `workflow_resumes` and `workflow_attributes` tables.
    #[must_use]
    pub fn new() -> Self {
        Self {
            connection: None,
            runs_table: "workflow_runs".into(),
            steps_table: "workflow_steps".into(),
            waits_table: "workflow_waits".into(),
            resumes_table: "workflow_resumes".into(),
            attributes_table: "workflow_attributes".into(),
        }
    }

    /// A store using `DB_WORKFLOW_CONNECTION`, when it's set.
    pub fn from_env(env: &Env) -> Self {
        let store = Self::new();

        Self {
            connection: env.get("DB_WORKFLOW_CONNECTION").or(store.connection),
            ..store
        }
    }

    /// Uses a named database connection rather than the default one.
    #[must_use]
    pub fn connection(mut self, name: impl Into<String>) -> Self {
        self.connection = Some(name.into());
        self
    }

    /// Uses other tables, each optionally qualified by its schema.
    #[must_use]
    pub fn tables(
        mut self,
        runs: impl Into<String>,
        steps: impl Into<String>,
        waits: impl Into<String>,
        resumes: impl Into<String>,
        attributes: impl Into<String>,
    ) -> Self {
        self.runs_table = runs.into();
        self.steps_table = steps.into();
        self.waits_table = waits.into();
        self.resumes_table = resumes.into();
        self.attributes_table = attributes.into();
        self
    }
}

impl Default for DatabaseStore {
    fn default() -> Self {
        Self::new()
    }
}

impl From<DatabaseStore> for StoreConfig {
    fn from(store: DatabaseStore) -> Self {
        Self::Database(store)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_define_every_built_in_store() {
        let workflow = Workflow::default();

        assert_eq!(workflow.default, "database");
        assert_eq!(workflow.stores.keys().collect::<Vec<_>>(), ["database", "memory"]);
        assert_eq!(workflow.stores["database"], DatabaseStore::new().into());
    }

    #[test]
    fn the_environment_selects_the_store_and_its_connection() {
        let env = Env::from_iter([("WORKFLOW_STORE", "memory"), ("DB_WORKFLOW_CONNECTION", "workflows")]);
        let workflow = Workflow::from_env(&env);

        assert_eq!(workflow.default, "memory");
        assert_eq!(
            workflow.stores["database"],
            DatabaseStore::new().connection("workflows").into()
        );
    }
}
