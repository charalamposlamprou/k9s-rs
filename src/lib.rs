//! k9s-rs: a keyboard-driven terminal UI for Kubernetes.
//!
//! The binary is a thin shell around this library, so integration tests can
//! drive [`app::App`] against a [`cluster::fake::FakeCluster`] without a
//! terminal or a cluster.

pub mod app;
pub mod cli;
pub mod cluster;
pub mod logging;
pub mod tui;
pub mod ui;
