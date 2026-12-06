//! Per-session MCP wiring. Each harness gets the mx server natively, without
//! requiring writes to the user's global config directories.
//!
//! The module is split by concern: [`capabilities`] holds the canonical text
//! every surface renders, [`common`] the shared locked read-merge-write and
//! serialization helpers, [`setup`] the dispatch point, [`install`] the
//! `mx install` wiring, [`wiring`] the doctor probe, and one module per
//! harness ([`claude`], [`codex`], [`pi`], [`omp`], [`opencode`],
//! [`freepi`], [`unharnessed`]).
mod capabilities;
mod claude;
mod codex;
mod common;
mod freepi;
mod install;
mod omp;
mod opencode;
mod pi;
mod setup;
mod unharnessed;
mod wiring;

pub(crate) use capabilities::{
    capability_lines_for, capability_rule_paragraph, FEEDBACK_TOOL, TOOL_NAMES,
    WAIT_WORKERS_MAX_SEC,
};
pub(crate) use claude::claude_setup;
pub(crate) use codex::{codex_setup, write_codex_profile};
pub(crate) use common::mx_binary;
pub(crate) use freepi::{freepi_agent_dir, freepi_setup};
pub(crate) use install::{install_for_kind, install_into_harness};
pub(crate) use omp::omp_setup;
pub(crate) use opencode::{opencode_config_home, opencode_setup};
pub(crate) use pi::pi_setup;
pub(crate) use setup::{setup_in, McpSetup};
pub(crate) use unharnessed::{unharnessed_agent_dir, unharnessed_setup};
pub(crate) use wiring::mcp_wiring_path;
