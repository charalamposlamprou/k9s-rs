# k9s-rs

A fast, keyboard-driven terminal UI for Kubernetes, written in Rust.

Inspired by [k9s](https://github.com/derailed/k9s). This is an independent rewrite of the idea, not a port of its code.

> **Status:** early development. Nothing to install yet.

## Goals

- Browse any resource kind, including CRDs, with live updates
- Familiar k9s-style workflow: `:` commands, `/` filter, single-key actions
- Logs, shell, describe, YAML, edit, delete, scale, restart
- Snappy with thousands of pods
- Safe by default: confirmations for destructive actions and a `--readonly` mode

## Built with

[ratatui](https://ratatui.rs), [kube-rs](https://kube.rs), [tokio](https://tokio.rs)

## License

[MIT](LICENSE)
