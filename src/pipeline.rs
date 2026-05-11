//! Orchestrates the full build:
//! - `<src>/pages/*.tsx` → rendered HTML in `<out>/`
//! - `<src>/client/main.ts` → `<out>/bundle.js`
//! - `<src>/styles/*.css` → minified CSS copies in `<out>/`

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

const LIVE_RELOAD_SNIPPET: &str = r#"
<script>(function(){var es=new EventSource("/__live_reload");es.onmessage=function(e){if(e.data==="reload"){location.reload();}};})();</script>
"#;
