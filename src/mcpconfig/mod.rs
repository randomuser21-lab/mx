//! Per-session MCP wiring. Each harness gets the mx server natively, without
//! requiring writes to the user's global config directories.
//!
//! The per-harness bodies now live with their harness (see
//! `crate::harness::builtins`): a driver's `setup_mcp` and `install` are the
//! wiring. This module keeps the shared pieces every harness reuses: the
//! canonical capability text ([`capabilities`]), the locked read-merge-write
//! helpers ([`common`]), the [`setup`] dispatch point and the [`install`]
//! entry point.

pub(crate) mod capabilities;
pub(crate) mod common;
pub(crate) mod install;
pub(crate) mod setup;

pub(crate) use capabilities::{
    capability_lines_for, capability_rule_paragraph, FEEDBACK_TOOL, TOOL_NAMES,
    WAIT_WORKERS_MAX_SEC,
};
pub(crate) use common::{mx_binary, session_key};
pub(crate) use install::install_into_harness;
pub(crate) use setup::{setup_in, McpSetup};
