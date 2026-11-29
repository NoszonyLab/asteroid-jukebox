//! Signs in, connects, and connects again after the session drops.

use std::{sync::Arc, time::Duration};

use anyhow::{Context as _, Result};
use futures_util::StreamExt as _;
use librespot_core::{
    Error, SessionConfig, authentication::Credentials, config::DeviceType, error::ErrorKind,
};
use librespot_discovery::Discovery;
use tokio::{
    sync::{mpsc::UnboundedReceiver, watch},
    time::sleep,
};

use crate::{
    engine::{Engine, EngineConfig, KeptPlayer, Notify, PlaybackResume},
    hub::{Hub, Login, Order},
};

const FIRST_RETRY: Duration = Duration::from_secs(2);
const LAST_RETRY: Duration = Duration::from_secs(60);
/// Cheap for the radio, and the watch is heard over Bluetooth anyway.
const BITRATE_KBPS: u16 = 160;
/// The home directory shares a 1 GB root file system with everything else.
const AUDIO_CACHE_BYTES: u64 = 96 * 1024 * 1024;
const BUFFER_MS: u32 = 400;

fn config(hub: &Hub) -> EngineConfig {
    EngineConfig {
        device_name: hub.device.clone(),
        bitrate_kbps: BITRATE_KBPS,
        normalisation: false,
        autoplay: true,
        gapless: true,
        initial_volume: u16::MAX / 2,
        volume_dir: hub.paths.state.clone(),
        audio_cache_dir: Some(hub.paths.audio()),
        audio_cache_limit: Some(AUDIO_CACHE_BYTES),
        buffer_ms: BUFFER_MS,
    }
}

enum Ended {
    Dropped,
    LoggedOut,
}

/// Ends by itself only when asked to `quit`, at once while pairing and after
/// the sign-out of a running engine otherwise.
pub async fn run(
    hub: Arc<Hub>,
    mut orders: UnboundedReceiver<Order>,
    mut quit: watch::Receiver<bool>,
) {
    let config = config(&hub);
    let mut kept: Option<KeptPlayer> = None;
    let mut resume: Option<PlaybackResume> = None;
    let mut wait = FIRST_RETRY;
    loop {
        let credentials = match hub.paths.load_credentials() {
            Some(credentials) => credentials,
            None => {
                hub.set_login(Login::Pairing, "");
                match pair(&hub, &config, &mut quit).await {
                    Ok(Some(credentials)) => credentials,
                    Ok(None) => return,
                    Err(error) => {
                        log::warn!("pairing: {error:#}");
                        hub.set_login(Login::Pairing, format!("{error:#}"));
                        sleep(LAST_RETRY / 6).await;
                        continue;
                    }
                }
            }
        };
        if wait == FIRST_RETRY {
            hub.set_login(Login::Connecting, "");
        }
        while orders.try_recv().is_ok() {}
        let engine = match connect(&hub, &config, credentials, kept.clone()).await {
            Ok(engine) => engine,
            Err(error) if rejected(&error) => {
                log::warn!("Spotify refused the sign-in: {error:#}");
                hub.paths.forget_credentials();
                if let Some(kept) = kept.take() {
                    kept.stop();
                }
                hub.keep(None);
                resume = None;
                hub.forget_account();
                continue;
            }
            Err(error) => {
                log::warn!("{error:#}, trying again in {} s", wait.as_secs());
                hub.set_login(Login::Offline, "");
                tokio::select! {
                    () = sleep(wait) => {}
                    Some(Order::Logout) = orders.recv() => {
                        sign_out(&hub, kept.take());
                        resume = None;
                    }
                }
                wait = (wait * 2).min(LAST_RETRY);
                continue;
            }
        };
        wait = FIRST_RETRY;
        kept = None;
        if let Some(credentials) = engine.credentials()
            && let Err(error) = hub.paths.save_credentials(&credentials)
        {
            log::error!("the sign-in could not be saved: {error}");
        }
        let engine = Arc::new(engine);
        hub.set_engine(Some(Arc::clone(&engine)));
        hub.set_login(Login::Online, "");
        if let Some(resume) = resume.take()
            && let Err(error) = engine.resume(resume)
        {
            log::warn!("the song could not be picked up: {error:#}");
            engine.abandon_reload();
        }
        match online(&engine, &mut orders).await {
            Ended::Dropped => {
                log::info!("the session dropped");
                resume = engine.resume_point();
                kept = Some(engine.keep_player()).filter(KeptPlayer::has_song);
                hub.set_engine(None);
                hub.keep(kept.clone());
                engine.close_session();
                hub.set_login(Login::Connecting, "");
            }
            Ended::LoggedOut => {
                engine.shutdown();
                hub.set_engine(None);
                sign_out(&hub, None);
            }
        }
    }
}

fn sign_out(hub: &Hub, kept: Option<KeptPlayer>) {
    if let Some(kept) = kept {
        kept.stop();
    }
    hub.keep(None);
    hub.paths.forget_credentials();
    hub.forget_account();
}

async fn online(engine: &Engine, orders: &mut UnboundedReceiver<Order>) -> Ended {
    loop {
        match orders.recv().await {
            Some(Order::Stalled) if engine.stalled() => engine.end_stalled_session(),
            Some(Order::Stalled) => {}
            Some(Order::SessionEnded) | None => return Ended::Dropped,
            Some(Order::Logout) => return Ended::LoggedOut,
        }
    }
}

async fn connect(
    hub: &Arc<Hub>,
    config: &EngineConfig,
    credentials: Credentials,
    kept: Option<KeptPlayer>,
) -> Result<Engine> {
    let cache = config.open_cache()?;
    let weak = Arc::downgrade(hub);
    let notify: Notify = Arc::new(move |event| {
        if let Some(hub) = weak.upgrade() {
            hub.engine_event(event);
        }
    });
    Engine::connect(config, credentials, cache, notify, kept).await
}

/// Whether the stored sign-in itself is bad, so that trying again is useless.
fn rejected(error: &anyhow::Error) -> bool {
    error.downcast_ref::<Error>().is_some_and(|error| {
        matches!(
            error.kind,
            ErrorKind::PermissionDenied | ErrorKind::Unauthenticated
        )
    })
}

/// Announces the watch on the local network until a Spotify app picks it.
/// `None` when the daemon quits first.
async fn pair(
    hub: &Hub,
    config: &EngineConfig,
    quit: &mut watch::Receiver<bool>,
) -> Result<Option<Credentials>> {
    let mut discovery = Discovery::builder(config.device_id(), SessionConfig::default().client_id)
        .name(hub.device.clone())
        .device_type(DeviceType::Smartwatch)
        .launch()
        .context("the watch cannot be announced")?;
    let found = tokio::select! {
        credentials = discovery.next() => Some(credentials.context("the announcement ended")),
        _ = quit.wait_for(|quit| *quit) => None,
    };
    // Dropped without this, the announcer panics as the runtime ends.
    discovery.shutdown().await;
    found.transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_refused_sign_in_is_thrown_away() {
        let refused = anyhow::Error::from(Error::permission_denied("bad"))
            .context("unable to connect to Spotify");
        assert!(rejected(&refused));
        let offline = anyhow::Error::from(Error::unavailable("no route")).context("x");
        assert!(!rejected(&offline));
    }
}
