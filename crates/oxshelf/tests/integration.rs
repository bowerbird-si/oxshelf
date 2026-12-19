//! Consolidated integration test binary for `oxshelf`.
//!
//! Sharing a single integration test harness avoids linking 28 copies of the
//! application crate during `cargo test` and CI.

#![forbid(unsafe_code)]

#[path = "../../oxshelf-core/tests/common/mod.rs"]
mod common;
#[path = "support/inertia.rs"]
mod inertia_test;

#[path = "astra_audit_http.rs"]
mod astra_audit_http;
#[path = "m2_base_http.rs"]
mod m2_base_http;
#[path = "m2a_http.rs"]
mod m2a_http;
#[path = "m2b_http.rs"]
mod m2b_http;
#[path = "m2c_http.rs"]
mod m2c_http;
#[path = "m2d_http.rs"]
mod m2d_http;
#[path = "m3_base_http.rs"]
mod m3_base_http;
#[path = "m3a_api_content_http.rs"]
mod m3a_api_content_http;
#[path = "m3b_api_admin_http.rs"]
mod m3b_api_admin_http;
#[path = "m3c_http.rs"]
mod m3c_http;
#[path = "m4a_exports_http.rs"]
mod m4a_exports_http;
#[path = "m4b_import_htmldiff_http.rs"]
mod m4b_import_htmldiff_http;
#[path = "m4c_locales_themes_http.rs"]
mod m4c_locales_themes_http;
#[path = "m5a_mfa_http.rs"]
mod m5a_mfa_http;
#[path = "m5b_oidc_social_http.rs"]
mod m5b_oidc_social_http;
#[path = "m5c_ldap_saml2_http.rs"]
mod m5c_ldap_saml2_http;
#[path = "m6_mcp_http.rs"]
mod m6_mcp_http;
#[path = "m7_upgrade_rehearsal_mysql.rs"]
mod m7_upgrade_rehearsal_mysql;
#[path = "m7a_cli_and_meta_http.rs"]
mod m7a_cli_and_meta_http;
#[path = "migrate_db_cli.rs"]
mod migrate_db_cli;
#[path = "mirror_cli.rs"]
mod mirror_cli;
#[path = "operations.rs"]
mod operations;
#[path = "parity_audit_mysql.rs"]
mod parity_audit_mysql;
#[path = "runtime_assets.rs"]
mod runtime_assets;
#[path = "theme_migrate_cli.rs"]
mod theme_migrate_cli;
#[path = "v2_wave0_wire.rs"]
mod v2_wave0_wire;
#[path = "v2_wave1a_shell.rs"]
mod v2_wave1a_shell;
#[path = "v2_wave2_knowledge_graph.rs"]
mod v2_wave2_knowledge_graph;
#[path = "v2_wave3_block_editor.rs"]
mod v2_wave3_block_editor;
#[path = "v2_wave4_hybrid_search.rs"]
mod v2_wave4_hybrid_search;
#[path = "v2_wave5_platform.rs"]
mod v2_wave5_platform;
#[path = "v2_wave6_rehearsal.rs"]
mod v2_wave6_rehearsal;
#[path = "web_crud_mysql.rs"]
mod web_crud_mysql;
