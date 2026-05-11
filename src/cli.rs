use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "pointsource", about = "Zero-dep Rust SSG and dev server", version)]
pub struct Cli {
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Compile the project to ./dist
    Build {
        #[arg(long, default_value = "src")]
        src: PathBuf,
        #[arg(long, default_value = "dist")]
        out: PathBuf,
    },
    /// Build, then serve ./dist with live reload (default port 3000)
    Serve {
        #[arg(long, default_value = "src")]
        src: PathBuf,
        #[arg(long, default_value = "dist")]
        out: PathBuf,
        #[arg(long, default_value_t = 3000)]
        port: u16,
    },
}

pub async fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Build { src, out } => {
            let result = crate::pipeline::build(&crate::pipeline::BuildOptions {
                src: src.clone(),
                out: out.clone(),
                inject_live_reload: false,
            })?;
            tracing::info!(
                routes = result.routes.len(),
                inputs = result.inputs.len(),
                out = %out.display(),
                "build complete"
            );
            Ok(())
        }
        Cmd::Serve { src, out, port } => crate::server::serve(src, out, port).await,
    }
}
