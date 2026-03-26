//! Commit authoring — builds Lory-enriched commit messages and creates git commits.
//!
//! Provides a builder API for constructing commit messages with structured
//! trailers conforming to the Lory trailer protocol, plus JSON/interactive
//! input parsing and git commit creation.
//! See spec Section 4 (Layer A) and Section 8 (CLI: `lory commit`).

pub mod builder;
pub mod commit;
pub mod validator;
