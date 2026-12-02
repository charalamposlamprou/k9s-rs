use clap::Parser;

/// A fast, keyboard-driven terminal UI for Kubernetes.
#[derive(Parser)]
#[command(version)]
struct Args {}

fn main() -> anyhow::Result<()> {
    let _args = Args::parse();
    Ok(())
}
