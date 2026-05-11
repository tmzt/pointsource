use anyhow::{anyhow, Result};
use clap::{Parser, Subcommand};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

const DEFAULT_PORT: u16 = 3000;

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
    /// Build, then serve ./dist with live reload (default 127.0.0.1:3000)
    Serve {
        #[arg(long, default_value = "src")]
        src: PathBuf,
        #[arg(long, default_value = "dist")]
        out: PathBuf,
        /// Bind address. Accepts a bare host ("127.0.0.1", "0.0.0.0",
        /// "::1") — which defaults to port 3000 — or a host:port literal
        /// ("0.0.0.0:8080", "[::1]:8080").
        #[arg(long, default_value = "127.0.0.1:3000")]
        addr: String,
    },
}

/// Parse `--addr` into a SocketAddr. Accepts a bare host (port falls back
/// to [`DEFAULT_PORT`]) or a `host:port` literal. IPv6 literals must be
/// bracketed when combined with a port (`[::1]:8080`).
pub fn resolve_bind(addr: &str) -> Result<SocketAddr> {
    let trimmed = addr.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("--addr is empty"));
    }

    // Bracketed IPv6: "[::1]" or "[::1]:8080".
    if let Some(rest) = trimmed.strip_prefix('[') {
        let close = rest
            .find(']')
            .ok_or_else(|| anyhow!("unterminated IPv6 bracket in --addr: {trimmed}"))?;
        let host = &rest[..close];
        let after = &rest[close + 1..];
        let ip: IpAddr = host
            .parse()
            .map_err(|e| anyhow!("invalid IPv6 host {host:?}: {e}"))?;
        return if after.is_empty() {
            Ok(SocketAddr::new(ip, DEFAULT_PORT))
        } else if let Some(p) = after.strip_prefix(':') {
            let parsed: u16 = p
                .parse()
                .map_err(|e| anyhow!("invalid port {p:?} in --addr: {e}"))?;
            Ok(SocketAddr::new(ip, parsed))
        } else {
            Err(anyhow!("unexpected trailing characters in --addr: {after:?}"))
        };
    }

    // Unbracketed: only treat the colon as a port separator when there's
    // exactly one — anything more is a bare IPv6 literal (e.g. "::1").
    let colon_count = trimmed.matches(':').count();
    if colon_count == 1 {
        let (host, p) = trimmed.split_once(':').unwrap();
        let ip: IpAddr = host
            .parse()
            .map_err(|e| anyhow!("invalid host {host:?} in --addr: {e}"))?;
        let parsed: u16 = p
            .parse()
            .map_err(|e| anyhow!("invalid port {p:?} in --addr: {e}"))?;
        Ok(SocketAddr::new(ip, parsed))
    } else {
        let ip: IpAddr = trimmed
            .parse()
            .map_err(|e| anyhow!("invalid host {trimmed:?} in --addr: {e}"))?;
        Ok(SocketAddr::new(ip, DEFAULT_PORT))
    }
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
        Cmd::Serve { src, out, addr } => {
            let bind = resolve_bind(&addr)?;
            crate::server::serve(src, out, bind).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{resolve_bind, DEFAULT_PORT};

    #[test]
    fn bare_host_uses_default_port() {
        let a = resolve_bind("0.0.0.0").unwrap();
        assert_eq!(a.to_string(), format!("0.0.0.0:{DEFAULT_PORT}"));
    }

    #[test]
    fn host_with_port() {
        let a = resolve_bind("0.0.0.0:8080").unwrap();
        assert_eq!(a.to_string(), "0.0.0.0:8080");
    }

    #[test]
    fn bare_ipv6_uses_default_port() {
        let a = resolve_bind("::1").unwrap();
        assert_eq!(a.to_string(), format!("[::1]:{DEFAULT_PORT}"));
    }

    #[test]
    fn bracketed_ipv6_with_port() {
        let a = resolve_bind("[::1]:8080").unwrap();
        assert_eq!(a.to_string(), "[::1]:8080");
    }

    #[test]
    fn bracketed_ipv6_without_port_uses_default() {
        let a = resolve_bind("[::1]").unwrap();
        assert_eq!(a.to_string(), format!("[::1]:{DEFAULT_PORT}"));
    }

    #[test]
    fn invalid_host_errors() {
        assert!(resolve_bind("not-an-ip").is_err());
    }
}
