use clap::Parser;
use matchbox_server::{Args, run_server};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let runtime = matchbox_utility::bootstrap::bootstrap(None, None)?;
    // The services (caches, scheduler) read their settings from the layered configuration.
    matchbox_vm::services::configure(&matchbox_vm::services::ServiceConfig { raw: &runtime.config.raw, home: &runtime.home })
        .map_err(anyhow::Error::msg)?;
    run_server(args).await
}
