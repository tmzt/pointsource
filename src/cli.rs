use anyhow::{anyhow, Result};
use clap::{Parser, Subcommand};
use std::net::{IpAddr, SocketAddr};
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
    /// Build, then serve ./dist with live reload (default 127.0.0.1:3000)
    Serve {
        #[arg(long, default_value = "src")]
        src: PathBuf,
        #[arg(long, default_value = "dist")]
        out: PathBuf,
        /// Bind address. Accepts a bare host ("127.0.0.1", "0.0.0.0",
        /// "::1") combined with --port, or a host:port literal
        /// ("0.0.0.0:8080") which overrides --port.
        #[arg(long, default_value = "127.0.0.1")]
        addr: String,
        /// HTTP port. Ignored when --addr contains an explicit `:port`.
        #[arg(long, default_value_t = 3000)]
        port: u16,
    },
}

/// Resolve `--addr` (optionally `host:port`) + `--port` into a SocketAddr.
///
/// If `addr` contains a port, that port wins and `port` is ignored.
/// IPv6 literals in `host:port` form must be bracketed (`[::1]:8080`).
pub fn resolve_bind(addr: &str, port: u16) -> Result<SocketAddr> {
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
            Ok(SocketAddr::new(ip, port))
        } else if let Some(p) = after.strip_prefix(':') {
            let parsed: u16 = p
                .parse()
                .map_err(|e| anyhow!("invalid port {p:?} in --addr: {e}"))?;
            Ok(SocketAddr::new(ip, parsed))
        } else {
            Err(anyhow!("unexpected trailing characters in --addr: {after:?}"))
        };
    }

    // Unbracketed: only treat the LAST colon as a port separator, and only
    // when there's exactly one colon — anything more is treated as a bare
    // IPv6 literal (e.g. "::1").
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
        Ok(SocketAddr::new(ip, port))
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
        Cmd::Serve { src, out, addr, port } => {
            let bind = resolve_bind(&addr, port)?;
            crate::server::serve(src, out, bind).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_bind;

    #[test]
    fn bare_host_uses_port_flag() {
        let a = resolve_bind("0.0.0.0", 4000).unwrap();
        assert_eq!(a.to_string(), "0.0.0.0:4000");
    }

    #[test]
    fn host_with_port_overrides_port_flag() {
        let a = resolve_bind("0.0.0.0:8080", 4000).unwrap();
        assert_eq!(a.to_string(), "0.0.0.0:8080");
    }

    #[test]
    fn bare_ipv6_uses_port_flag() {
        let a = resolve_bind("::1", 4000).unwrap();
        assert_eq!(a.to_string(), "[::1]:4000");
    }

    #[test]
    fn bracketed_ipv6_with_port_overrides() {
        let a = resolve_bind("[::1]:8080", 4000).unwrap();
        assert_eq!(a.to_string(), "[::1]:8080");
    }

    #[test]
    fn bracketed_ipv6_without_port_uses_port_flag() {
        let a = resolve_bind("[::1]", 4000).unwrap();
        assert_eq!(a.to_string(), "[::1]:4000");
    }

    #[test]
    fn invalid_host_errors() {
        assert!(resolve_bind("not-an-ip", 4000).is_err());
    }
}
