//! `jukeboxd`: plays Spotify on the watch, for the Jukebox app.

mod engine;
mod hub;
mod keepalive;
mod paths;
mod reads;
mod service;
mod sink;
mod supervisor;

use std::time::Duration;

use anyhow::{Context as _, Result};
use tokio::signal::unix::{SignalKind, signal};

use crate::{hub::Hub, paths::Paths};

/// A Spotify connection costs battery: with no music and no app, it ends.
/// D-Bus starts the daemon again when the app asks for it.
const IDLE_LIMIT: Duration = Duration::from_secs(600);
const IDLE_CHECK: Duration = Duration::from_secs(60);
const QUIT_LIMIT: Duration = Duration::from_secs(3);

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let device = std::env::var("JUKEBOX_NAME")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "AsteroidOS".into());
    let paths = Paths::from_env().context("no place for files")?;
    let (hub, orders) = Hub::new(device, paths);
    let connection = service::serve(&hub).await.context("D-Bus")?;
    let announcer = tokio::spawn(service::announce(hub.clone(), connection));
    tokio::spawn(keepalive::run(hub.clone()));
    let (quit, quitting) = tokio::sync::watch::channel(false);
    let mut supervisor = tokio::spawn(supervisor::run(hub.clone(), orders, quitting));

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut idle = tokio::time::interval(IDLE_CHECK);
    loop {
        tokio::select! {
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            _ = idle.tick() => {
                if hub.idle_for() > IDLE_LIMIT {
                    log::info!("idle, leaving");
                    break;
                }
            }
        }
        if announcer.is_finished() || supervisor.is_finished() {
            anyhow::bail!("a task of the daemon ended");
        }
    }
    if let Some(engine) = hub.engine() {
        engine.shutdown();
        supervisor.abort();
        // Lets Spotify hear that this device left.
        tokio::time::sleep(Duration::from_millis(500)).await;
    } else {
        let _ = quit.send(true);
        if tokio::time::timeout(QUIT_LIMIT, &mut supervisor)
            .await
            .is_err()
        {
            supervisor.abort();
        }
    }
    Ok(())
}
