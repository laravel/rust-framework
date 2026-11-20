//! The [prelude](crate::prelude) plus the traits that give an [`Application`] its test methods,
//! and `serde_json`'s [`json!`], so one import lets a test send requests, run commands and jobs,
//! and check the database:
//!
//! ```
//! use laravel::testing::prelude::*;
//!
//! # laravel::testing::__run(async {
//! let app = Application::configure().replace_env(laravel::config::Env::default()).create();
//!
//! app.get("/missing").await.assert_not_found();
//! app.post("/missing").json(json!({ "name": "Taylor" })).await.assert_not_found();
//! app.command("list").await.assert_successful();
//! # });
//! ```

pub use crate::prelude::*;
pub use crate::queue::Job as _;
#[cfg(feature = "database")]
pub use crate::testing::InteractsWithDatabase;
pub use crate::testing::{MakesConsoleRequests, MakesHttpRequests, RunsJobs, RunsWorkflows};
pub use serde_json::json;
