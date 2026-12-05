//! Search: plain English → chips, and a parallel ranked matcher over the index.

mod matcher;
mod parse;

pub use matcher::{Results, effective_scopes, recents, search, spotlight_tag};
pub use parse::{Chip, DateField, Query, civil_from_days, days_from_civil, parse};
