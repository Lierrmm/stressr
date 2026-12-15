//! Scenario files for stressr.
//!
//! The format (`config`, `phases`, `scenarios`, `flow`, `capture`, `expect`) is
//! **strict**: unknown fields are errors, and options that stressr does not
//! support yet are rejected with a clear message rather than ignored, so a
//! script can never silently run a different test than the one written.

mod duration;
pub mod har;
pub mod jsonpath;
mod model;
mod parse;
pub mod rng;
pub mod template;

pub use model::*;
pub use parse::{parse, parse_with_environment, Parsed, ScriptError};

pub use jsonpath::JsonPath;
pub use rng::Rng;
pub use template::{uuid_v4, Template};
