//! Syntactic code index for Rust, derived from content-addressed objects.
//!
//! An [`outline::Outline`] is a pure function of a file's bytes and is stored by blob id.
//! A [`symtree`] node is a pure function of a directory tree and is stored by tree id, so an
//! unchanged subtree is reused as-is. Queries walk the symbol tree and read outlines.

pub mod api;
pub mod budget;
pub mod cli;
pub mod codec;
pub mod commitgraph;
pub mod context;
pub mod coverage;
pub mod edges;
pub mod expand;
pub mod facts;
pub mod history;
pub mod impact;
pub mod json;
pub mod layout;
pub mod macros;
pub mod marks;
pub mod mcp;
pub mod nesting;
pub mod outline;
pub mod query;
pub mod resolve;
pub mod source;
pub mod store;
pub mod swarm;
pub mod symtree;
pub mod worker;

/// Version of the derived data. Bump it when the outline or node encoding, the token hashing
/// rules, the parser, or the parse edition changes; the store keys include it, so old entries
/// stop matching.
pub const INDEX_VERSION: &str = "38-ra_ap_syntax-0.0.370-e2021";
