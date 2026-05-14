//! Orchestrates the full build:
//! - `<src>/pages/*.tsx` → rendered HTML in `<out>/`
//! - `<src>/client/main.ts` → `<out>/bundle.js`
//! - `<src>/styles/*.css` → minified CSS copies in `<out>/`
//! - `<src>/static/**`    → copied verbatim into `<out>/` (passthrough
//!                          for ads.txt, robots.txt, favicon.ico, etc.)

use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::{assets, bundler, dag::DagNode, tsx_parser};

#[derive(Clone)]
pub struct BuildOptions {
    pub src: PathBuf,
    pub out: PathBuf,
    /// When true, inject a tiny `EventSource('/__live_reload')` snippet
    /// into every emitted HTML page so the dev server can refresh the
    /// browser on rebuild.
    pub inject_live_reload: bool,
    /// `<meta name=KEY content=VALUE>` pairs injected into every page,
    /// in order, just before `</head>`. Pages with no `</head>` get the
    /// snippet prepended.
    pub meta: Vec<(String, String)>,
}

pub struct BuildOutput {
    /// Path → compiled DagNode for each page (keyed by URL path).
    pub routes: HashMap<String, DagNode>,
    /// Set of source files the build read, useful for the watcher.
    pub inputs: Vec<PathBuf>,
}

pub fn build(opts: &BuildOptions) -> Result<BuildOutput> {
    let mut output = BuildOutput { routes: HashMap::new(), inputs: Vec::new() };

    if !opts.out.exists() {
        std::fs::create_dir_all(&opts.out)
            .with_context(|| format!("create out dir {}", opts.out.display()))?;
    }

    build_pages(opts, &mut output)?;
    build_client_bundle(opts, &mut output)?;
    build_styles(opts, &mut output)?;
    build_static(opts, &mut output)?;

    Ok(output)
}

fn build_pages(opts: &BuildOptions, output: &mut BuildOutput) -> Result<()> {
    let pages = opts.src.join("pages");
    if !pages.is_dir() {
        return Ok(());
    }
    for entry in walkdir::WalkDir::new(&pages).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("tsx") {
            continue;
        }
        output.inputs.push(path.to_path_buf());
        let source = std::fs::read_to_string(path)
            .with_context(|| format!("read page {}", path.display()))?;
        let dag = tsx_parser::parse_tsx(&source)
            .with_context(|| format!("parse {}", path.display()))?;

        let ctx_path = path.with_extension("json");
        let ctx: Value = if ctx_path.exists() {
            output.inputs.push(ctx_path.clone());
            let s = std::fs::read_to_string(&ctx_path)
                .with_context(|| format!("read ctx {}", ctx_path.display()))?;
            serde_json::from_str(&s)
                .with_context(|| format!("parse ctx {}", ctx_path.display()))?
        } else {
            Value::Object(Default::default())
        };

        let mut html = dag.render_to_html(&ctx);
        if !opts.meta.is_empty() {
            inject_meta_tags(&mut html, &opts.meta);
        }
        if opts.inject_live_reload {
            html.push_str(LIVE_RELOAD_SNIPPET);
        }

        let rel = path
            .strip_prefix(&pages)
            .unwrap()
            .with_extension("html");
        let dest = opts.out.join(&rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, &html)
            .with_context(|| format!("write {}", dest.display()))?;

        let route = format!(
            "/{}",
            rel.with_extension("")
                .to_string_lossy()
                .trim_end_matches("index")
                .trim_end_matches('/')
        );
        let route = if route.is_empty() { "/".to_string() } else { route };
        output.routes.insert(route, dag);
    }
    Ok(())
}

fn build_client_bundle(opts: &BuildOptions, output: &mut BuildOutput) -> Result<()> {
    let entry = opts.src.join("client").join("main.ts");
    if !entry.exists() {
        return Ok(());
    }
    let bundle = bundler::bundle_client(&entry)
        .with_context(|| format!("bundle {}", entry.display()))?;
    output.inputs.extend(bundle.modules.iter().cloned());
    let dest = opts.out.join("bundle.js");
    std::fs::write(&dest, &bundle.code)
        .with_context(|| format!("write {}", dest.display()))?;
    Ok(())
}

fn build_styles(opts: &BuildOptions, output: &mut BuildOutput) -> Result<()> {
    let styles = opts.src.join("styles");
    if !styles.is_dir() {
        return Ok(());
    }
    for entry in walkdir::WalkDir::new(&styles).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("css") {
            continue;
        }
        output.inputs.push(path.to_path_buf());
        let processed = assets::process_css(path)?;
        let rel = path.strip_prefix(&styles).unwrap();
        let dest = opts.out.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, processed.as_bytes())?;
    }
    Ok(())
}

/// Copies every file under `<src>/static/` verbatim into `<out>/`,
/// preserving relative paths. Intended for well-known root files like
/// ads.txt, robots.txt, favicon.ico, security.txt, etc., plus any
/// arbitrary static asset the page references by absolute URL.
fn build_static(opts: &BuildOptions, output: &mut BuildOutput) -> Result<()> {
    let static_dir = opts.src.join("static");
    if !static_dir.is_dir() {
        return Ok(());
    }
    for entry in walkdir::WalkDir::new(&static_dir).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        output.inputs.push(path.to_path_buf());
        let rel = path.strip_prefix(&static_dir).unwrap();
        let dest = opts.out.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(path, &dest)
            .with_context(|| format!("copy {} → {}", path.display(), dest.display()))?;
    }
    Ok(())
}

const LIVE_RELOAD_SNIPPET: &str = r#"
<script>(function(){var es=new EventSource("/__live_reload");es.onmessage=function(e){if(e.data==="reload"){location.reload();}};})();</script>
"#;

fn inject_meta_tags(html: &mut String, meta: &[(String, String)]) {
    let mut snippet = String::new();
    for (k, v) in meta {
        snippet.push_str(r#"<meta name=""#);
        push_attr_escaped(&mut snippet, k);
        snippet.push_str(r#"" content=""#);
        push_attr_escaped(&mut snippet, v);
        snippet.push_str("\" />");
    }
    if let Some(idx) = html.find("</head>") {
        html.insert_str(idx, &snippet);
    } else {
        html.insert_str(0, &snippet);
    }
}

fn push_attr_escaped(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::inject_meta_tags;

    #[test]
    fn injects_before_close_head() {
        let mut html = String::from("<html><head><title>x</title></head><body></body></html>");
        inject_meta_tags(&mut html, &[("ws-addr".into(), "127.0.0.1:3001".into())]);
        assert!(html.contains(
            r#"<meta name="ws-addr" content="127.0.0.1:3001" /></head>"#
        ));
    }

    #[test]
    fn injects_multiple_in_order() {
        let mut html = String::from("<html><head></head></html>");
        inject_meta_tags(
            &mut html,
            &[("a".into(), "1".into()), ("b".into(), "2".into())],
        );
        let head_open = html.find("<head>").unwrap();
        let head_close = html.find("</head>").unwrap();
        let inner = &html[head_open + "<head>".len()..head_close];
        assert_eq!(
            inner,
            r#"<meta name="a" content="1" /><meta name="b" content="2" />"#
        );
    }

    #[test]
    fn escapes_attribute_values() {
        let mut html = String::from("<html><head></head></html>");
        inject_meta_tags(
            &mut html,
            &[("k".into(), r#"x"&<>"#.into())],
        );
        assert!(html.contains(r#"<meta name="k" content="x&quot;&amp;&lt;&gt;" />"#));
    }

    #[test]
    fn prepends_when_no_head() {
        let mut html = String::from("just text");
        inject_meta_tags(&mut html, &[("k".into(), "v".into())]);
        assert!(html.starts_with(r#"<meta name="k" content="v" />"#));
        assert!(html.ends_with("just text"));
    }
}
