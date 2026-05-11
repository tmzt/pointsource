//! Axum dev server with file watching and SSE-based live reload.

use anyhow::{Context, Result};
use axum::{
    response::sse::{Event, KeepAlive, Sse},
    routing::get,
    Router,
};
use futures::stream::Stream;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, RwLock};
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use tower_http::services::ServeDir;

use crate::dag::DagNode;
use crate::pipeline::{self, BuildOptions, BuildOutput};

#[derive(Clone)]
struct AppState {
    /// Pre-compiled DAG nodes keyed by URL path. Held under an RwLock so
    /// the watcher task can swap them in atomically.
    routes: Arc<RwLock<std::collections::HashMap<String, DagNode>>>,
    reload_tx: broadcast::Sender<()>,
}

pub async fn serve(
    src: PathBuf,
    out: PathBuf,
    addr: std::net::SocketAddr,
    meta: Vec<(String, String)>,
) -> Result<()> {
    let opts = BuildOptions {
        src: src.clone(),
        out: out.clone(),
        inject_live_reload: true,
        meta,
    };

    let initial = pipeline::build(&opts).context("initial build")?;
    let routes = Arc::new(RwLock::new(initial.routes.clone()));

    let (reload_tx, _) = broadcast::channel::<()>(16);
    let state = AppState { routes: routes.clone(), reload_tx: reload_tx.clone() };

    spawn_watcher(opts.clone(), state.clone())
        .context("spawn watcher")?;

    let app = Router::new()
        .route("/__live_reload", get(sse_handler))
        .fallback_service(ServeDir::new(out.clone()))
        .with_state(state);

    tracing::info!(%addr, src = %src.display(), out = %out.display(), "dev server listening");

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind {addr}"))?;
    axum::serve(listener, app).await.context("axum serve")?;
    Ok(())
}

async fn sse_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.reload_tx.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|res| match res {
        Ok(()) => Some(Ok(Event::default().data("reload"))),
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

fn spawn_watcher(opts: BuildOptions, state: AppState) -> Result<()> {
    let (raw_tx, mut raw_rx) =
        tokio::sync::mpsc::unbounded_channel::<notify::Result<notify::Event>>();

    // notify's recommended watcher runs on its own thread and pushes events
    // synchronously. We forward them into an async channel.
    let raw_tx_for_watcher = raw_tx.clone();
    let mut watcher: RecommendedWatcher = notify::recommended_watcher(
        move |res: notify::Result<notify::Event>| {
            let _ = raw_tx_for_watcher.send(res);
        },
    )
    .context("create watcher")?;
    watcher
        .watch(&opts.src, RecursiveMode::Recursive)
        .with_context(|| format!("watch {}", opts.src.display()))?;

    // Move the watcher into the spawned task to keep it alive for the
    // lifetime of the server.
    tokio::spawn(async move {
        let _watcher = watcher;
        // Coalesce bursts of events into a single rebuild.
        loop {
            let Some(_first) = raw_rx.recv().await else {
                break;
            };
            // Drain any events that arrive in a short window.
            let debounce = tokio::time::sleep(Duration::from_millis(80));
            tokio::pin!(debounce);
            loop {
                tokio::select! {
                    _ = &mut debounce => break,
                    next = raw_rx.recv() => {
                        if next.is_none() { break }
                    }
                }
            }

            match pipeline::build(&opts) {
                Ok(BuildOutput { routes, .. }) => {
                    let mut guard = state.routes.write().await;
                    *guard = routes;
                    drop(guard);
                    let _ = state.reload_tx.send(());
                    tracing::info!("rebuild complete; reload signal sent");
                }
                Err(err) => {
                    tracing::error!(error = %err, "rebuild failed");
                }
            }
        }
    });

    Ok(())
}
