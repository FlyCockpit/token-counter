//! `token-counter serve` - run saved alias proxies without the TUI.

use anyhow::{Context, Result};

use crate::config::Config;
use crate::output;
use crate::proxy::{MetricsStore, start_servers};

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Saved setup name to serve. Defaults to `default_setup` from config.
    #[arg(long)]
    setup: Option<String>,
}

pub async fn run(args: &Args) -> Result<()> {
    let config = Config::load()?;
    let (name, setup) = if let Some(name) = &args.setup {
        let setup = config
            .setups
            .get(name)
            .with_context(|| format!("no setup named `{name}`"))?;
        (name.as_str(), setup)
    } else {
        config.active_setup()?
    };

    let metrics = MetricsStore::new();
    let servers = start_servers(setup, &config.openrouter, metrics).await?;
    output::line(format!(
        "serving setup `{name}` -> OpenRouter model `{}`",
        setup.model
    ))?;
    output::line(format!("base url: http://{}/v1", setup.listen))?;
    output::line(format!(
        "models: {}",
        setup
            .aliases
            .iter()
            .map(|alias| alias.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    ))?;
    output::line("press Ctrl-C to stop")?;
    output::flush_stdout()?;

    tokio::signal::ctrl_c()
        .await
        .context("waiting for Ctrl-C")?;
    servers.shutdown().await;
    Ok(())
}
