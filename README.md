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

## Usage

```sh
k9s-rs                        # current kubeconfig context
k9s-rs --context kind-dev -n shop
k9s-rs --readonly             # no action can change the cluster
```

| Flag | |
|---|---|
| `--context NAME` | kubeconfig context (default: the current one) |
| `-n, --namespace NS` | namespace to start in |
| `--kubeconfig PATH` | kubeconfig file (default: `$KUBECONFIG`, then `~/.kube/config`) |
| `--readonly` | disable every action that changes the cluster |
| `--log-file PATH` | default: `$XDG_STATE_HOME/k9s-rs/k9s-rs.log` (`~/.local/state/k9s-rs/`) |
| `--log-level FILTER` | `info` by default; also `K9SRS_LOG` |

Logs never go to the terminal.

| Key | |
|---|---|
| `:` | command: a resource (`:po`, `:deploy kube-system`, `:svc all`, any CRD by name or short name), or `:q`. `tab` completes |
| `/` | filter rows as you type: a case-insensitive regex over name, namespace and columns; `/!x` inverts |
| `0`…`9` | namespace: `0` all, `1`–`9` the ones shown in the hint bar |
| `N` `A` `S` `P` (shift) | sort by name, age, status, namespace; again to reverse |
| `j`/`k`, `↑`/`↓`, `pgup`/`pgdn`, `g`/`G` | move |
| `esc` | clear the filter, then back |
| `q`, `ctrl-c` | quit |

Tables update live (Kubernetes watches, no polling) and show the columns
`kubectl get` does; CRDs show their printer columns. Rows are colored by
health: amber for progressing, red for failing, grey for finished. Secrets
show only their type and key count. Tables stay fast with 5,000+ pods. Discovery is cached in
`$XDG_CACHE_HOME/k9s-rs/<context>/`, so CRDs complete from the first keypress.

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings

# A throwaway KinD cluster with its own kubeconfig (~/.kube/config is untouched)
scripts/dev-cluster.sh up && scripts/dev-cluster.sh seed
cargo run -- --kubeconfig .dev/kubeconfig
scripts/dev-cluster.sh down

# Drive the TUI headless and print the screen (needs uv)
uv run --with pyte scripts/tui_drive.py -s 'wait:k8s v1' -s screen -s 'keys:q' -s exit \
  -- target/debug/k9s-rs --kubeconfig .dev/kubeconfig
```

The plan and milestone status are in [docs/PLAN.md](docs/PLAN.md).

## Built with

[ratatui](https://ratatui.rs), [kube-rs](https://kube.rs), [tokio](https://tokio.rs)

## License

[MIT](LICENSE)
