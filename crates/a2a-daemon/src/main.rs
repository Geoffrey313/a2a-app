//! `a2ad` daemon entry point: resolve configuration, restore state from the
//! durable journal, then serve the loopback API.

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = a2a_daemon::DaemonConfig::resolve_from_env()?;
    let state = a2a_daemon::startup(&config)?;
    eprintln!(
        "a2ad listening on http://{} (data dir: {})",
        config.addr,
        config.data_dir.display()
    );
    a2a_daemon::serve(state, config.addr).await?;
    Ok(())
}
