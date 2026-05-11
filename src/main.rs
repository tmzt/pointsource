use anyhow::Result;
use clap::Parser;

mod assets;
mod bundler;
mod cli;
mod dag;
mod pipeline;
mod server;
mod tsx_parser;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = cli::Cli::parse();
    cli::run(args).await
}
