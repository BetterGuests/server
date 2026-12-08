use axum::Router;
use tokio::signal::unix::{SignalKind, signal};

mod adapters;
mod cors;
mod limits;
mod listener;
pub(crate) mod mux;
mod panics;
mod routes;
mod stack;
mod status;
mod supervise;
mod wiring;

pub use panics::record_panic_stacks;
pub use routes::{AgentAccess, RouteDeps, Wrapper, routes, tables};
pub use supervise::supervise;
pub use wiring::{
    Lookup, RouteJobs, document_retention, document_scan, redaction, route_deps,
    verification_pauses,
};

const DEFAULT_PORT: &str = "8080";

pub async fn run_server(handler: Router) -> anyhow::Result<()> {
    let mut port = std::env::var("PORT").unwrap_or_default();
    if port.is_empty() {
        port = DEFAULT_PORT.to_owned();
    }
    let address = format!(":{port}");
    tracing::info!(address, "Starting server");

    let mut interrupted = signal(SignalKind::interrupt())?;
    let mut terminated = signal(SignalKind::terminate())?;
    let stop = async move {
        tokio::select! {
            _ = interrupted.recv() => {}
            _ = terminated.recv() => {}
        }
        tracing::info!("Shutting down...");
    };

    let listener = listener::listen(&port).await?;
    listener::serve(listener, handler, listener::LIMITS, stop).await?;
    tracing::info!("Server stopped gracefully");
    Ok(())
}

#[cfg(test)]
mod tests;
