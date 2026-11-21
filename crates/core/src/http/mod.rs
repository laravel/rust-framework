//! The parts of HTTP that the core and the database need: status codes and absolute URLs.

pub mod status;
pub mod url;
pub use ::http::StatusCode;
