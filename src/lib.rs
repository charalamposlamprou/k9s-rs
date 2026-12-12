//! k9s-rs: a keyboard-driven terminal UI for Kubernetes.
//!
//! The binary is a thin shell around this library, so integration tests can
//! drive [`app::App`] against a [`cluster::fake::FakeCluster`] without a
//! terminal or a cluster.

pub mod app;
pub mod cli;
pub mod cluster;
pub mod config;
pub mod explain_cli;
pub mod explain_gather;
pub mod feed;
pub mod logging;
pub mod model;
pub mod render;
pub mod state;
pub mod tui;
pub mod ui;
pub mod update;
pub mod xray_gather;
