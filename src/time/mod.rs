//! Dates and times: [Jiff](https://docs.rs/jiff), re-exported, so applications
//! use the same version as Laravel Omega without depending on it, with
//! [`Dates`] for everyday checks and arithmetic. See [`now`](crate::now).

pub use jiff::*;

mod dates;

pub use self::dates::{Dates, today};
