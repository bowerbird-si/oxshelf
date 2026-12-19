//! BookStack configuration and database foundation for OxShelf.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod access;
pub mod activity;
pub mod api_admin;
pub mod api_content;
pub mod api_tokens;
pub mod config;
pub mod db;
pub mod doc;
pub mod jobs;
pub mod knowledge_graph;
pub mod listing;
pub mod media;
pub mod models;
pub mod notifications;
pub mod repository;
pub mod schema;

pub mod attachments;
pub mod auth;
pub mod collaboration;
pub mod editors;
pub mod entities;
pub mod exports;
pub mod fuzzing;
pub mod hooks;
pub mod markdown;
pub mod mcp;
pub mod mirror;
pub mod permissions;
pub mod references;
pub mod revisions;
pub mod roles;
pub mod search;
pub mod settings;
pub mod sorting;
pub mod ssr;
pub mod theming;
pub mod trash;
pub mod users;
pub mod webhooks;

mod domain;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "The mirror engine is wired separately.")
)]
pub(crate) mod mirror_store;
pub use domain::{DomainError, DomainResult};
