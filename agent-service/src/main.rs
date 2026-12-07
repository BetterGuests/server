use std::{env, error::Error, net::Ipv6Addr};

use agent_service::{Config, router};
use tokio::{net::TcpListener, signal};

const DEFAULT_PORT: u16 = 8080;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let config = Config::from_lookup(|name| env::var(name).ok())?;
    let port = match env::var("PORT") {
        Ok(port) => port.parse()?,
        Err(_) => DEFAULT_PORT,
    };
    let listener = TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)).await?;
    println!("agent service listening on port {port}");
    axum::serve(listener, router(config)?)
        .with_graceful_shutdown(stop_requested())
        .await?;
    Ok(())
}

async fn stop_requested() {
    let mut terminate = signal::unix::signal(signal::unix::SignalKind::terminate())
        .expect("a SIGTERM handler can be installed");
    tokio::select! {
        _ = terminate.recv() => {}
        _ = signal::ctrl_c() => {}
    }
}
