//! `jukeboxd`: plays Spotify on the watch, for the Jukebox app.

mod clock;
mod guard_exit;
mod hub;
mod library;
mod media;
mod paths;
mod power;
mod reads;
mod service;
mod soloist;

use std::{path::PathBuf, time::Duration};

use anyhow::{Context as _, Result};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc,
};

use crate::{hub::Hub, paths::Paths, soloist::Install};

/// A Spotify connection costs battery: with no music and no app, it ends.
/// D-Bus starts the daemon again when the app asks for it.
const IDLE_LIMIT: Duration = Duration::from_secs(180);
const IDLE_CHECK: Duration = Duration::from_secs(30);
const SOLOIST: &str = "/opt/soloist/soloist";
const GUARD: &str = "/usr/bin/jukebox-guard";

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let variable = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let device = variable("JUKEBOX_NAME").unwrap_or_else(|| "AsteroidOS".into());
    let paths = Paths::from_env().context("no place for files")?;
    let install = Install {
        program: PathBuf::from(SOLOIST),
        guard: PathBuf::from(GUARD),
        data: paths.soloist.clone(),
        cache: paths.cache.join("soloist"),
    };
    let (client, requests) = soloist::channel();
    let (levels, level_events) = mpsc::unbounded_channel();
    let hub = Hub::new(device, paths, install, client, levels);
    let connection = service::serve(&hub).await.context("D-Bus")?;
    let announcer = tokio::spawn(service::announce(hub.clone(), connection));
    let player = tokio::spawn(soloist::run(hub.clone(), requests));
    tokio::spawn(power::run(hub.clone()));
    let media = tokio::spawn(media::run(hub.clone(), level_events));

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut idle = clock::ticks(IDLE_CHECK);
    loop {
        tokio::select! {
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            Some(()) = idle.recv() => {
                hub.library.close_unused().await;
                if hub.idle_for() > IDLE_LIMIT {
                    log::info!("idle, leaving");
                    break;
                }
            }
        }
        if announcer.is_finished() || player.is_finished() || media.is_finished() {
            anyhow::bail!("a task of the daemon ended");
        }
    }
    // Dropping the task ends Soloist; the runtime must not go before it.
    player.abort();
    let _ = player.await;
    hub.library.quit().await;
    Ok(())
}
