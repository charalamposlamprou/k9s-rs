mod logging;

use anyhow::Result;

fn main() -> Result<()> {
    let _guard = match logging::default_path() {
        Some(path) => Some(logging::init(&path)?),
        None => None,
    };
    logging::log_panics();
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting");
    Ok(())
}
