//! The account's library, over a librespot session that only reads: Soloist
//! plays, but has no calls to list anything.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow};
use futures_util::StreamExt as _;
use http::Method;
use librespot_core::{
    Error, Session, SessionConfig, SpotifyUri, authentication::Credentials, cache::Cache,
    config::DeviceType, error::ErrorKind,
};
use librespot_discovery::Discovery;
use serde_json::{Value, json};
use sha1::{Digest as _, Sha1};
use tokio::sync::{Notify, watch};

use crate::{clock, paths::Paths, reads};

/// A session keeps the radio busy, so an unused one is closed.
const UNUSED_LIMIT: Duration = Duration::from_secs(120);
pub const PAIR_LIMIT: Duration = Duration::from_secs(300);
/// The app says this often, at least, that it is still there.
const PAIR_KEPT: Duration = Duration::from_secs(15);
const CONNECT_LIMIT: Duration = Duration::from_secs(20);
const QUIT_LIMIT: Duration = Duration::from_secs(3);
const LIKED_FRESH: Duration = Duration::from_secs(300);

type Liked = Option<(Instant, Arc<Vec<SpotifyUri>>)>;

struct Open {
    session: Session,
    /// On the clock that counts sleep.
    used: Duration,
}

pub struct Library {
    paths: Paths,
    name: String,
    open: tokio::sync::Mutex<Option<Open>>,
    liked: Mutex<Liked>,
    /// On the clock that counts sleep.
    kept: Mutex<Duration>,
    /// Ends the announcement.
    cancelled: Notify,
    /// Set when the daemon leaves.
    quit: watch::Sender<bool>,
    /// Held while the library is announced.
    announced: tokio::sync::Mutex<()>,
}

impl Library {
    pub fn new(paths: Paths, device: &str) -> Self {
        Self {
            paths,
            name: format!("{device} Library"),
            open: tokio::sync::Mutex::default(),
            liked: Mutex::default(),
            kept: Mutex::default(),
            cancelled: Notify::new(),
            quit: watch::Sender::default(),
            announced: tokio::sync::Mutex::default(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn connected(&self) -> bool {
        self.paths.has_credentials()
    }

    fn config(&self) -> SessionConfig {
        SessionConfig {
            device_id: device_id(&self.name),
            ..SessionConfig::default()
        }
    }

    /// Announces the library on the local network until a Spotify app picks
    /// it, which is how it gets its sign-in.
    pub async fn pair(&self) -> Result<()> {
        let _announced = self.announced.lock().await;
        let mut quit = self.quit.subscribe();
        let cancelled = self.cancelled.notified();
        tokio::pin!(cancelled);
        // From here on a cancel counts.
        cancelled.as_mut().enable();
        let started = clock::now();
        self.keep_announced();
        let mut ticks = clock::ticks(Duration::from_secs(1));
        let mut discovery =
            Discovery::builder(device_id(&self.name), SessionConfig::default().client_id)
                .name(self.name.clone())
                .device_type(DeviceType::Smartwatch)
                .launch()
                .context("The library cannot be announced")?;
        // The clock that counts sleep: the announcement must not outlast one.
        let over = async {
            while ticks.recv().await.is_some() {
                let now = clock::now();
                if now.saturating_sub(started) >= PAIR_LIMIT
                    || now.saturating_sub(self.kept()) >= PAIR_KEPT
                {
                    break;
                }
            }
        };
        let found = tokio::select! {
            found = discovery.next() => found,
            () = over => None,
            () = cancelled => None,
            _ = quit.wait_for(|quit| *quit) => None,
        };
        // Dropped without this, the announcer panics as the runtime ends.
        discovery.shutdown().await;
        let credentials = found.context("Nobody chose the library")?;
        self.paths.save_credentials(&credentials)?;
        self.session().await.map(drop)
    }

    fn kept(&self) -> Duration {
        *self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The announcement ends soon after this is no longer called.
    pub fn keep_announced(&self) {
        *self.kept.lock().unwrap_or_else(PoisonError::into_inner) = clock::now();
    }

    pub fn cancel(&self) {
        self.cancelled.notify_waiters();
    }

    pub async fn forget(&self) {
        self.close().await;
        self.paths.forget_credentials();
        *self.liked() = None;
    }

    pub async fn close(&self) {
        if let Some(open) = self.open.lock().await.take() {
            open.session.shutdown();
        }
    }

    /// The daemon leaves: ends the announcement, then the session.
    pub async fn quit(&self) {
        self.quit.send_replace(true);
        let _ = tokio::time::timeout(QUIT_LIMIT, self.announced.lock()).await;
        let _ = tokio::time::timeout(QUIT_LIMIT, self.close()).await;
    }

    pub async fn close_unused(&self) {
        // Being connected right now is not unused.
        let Ok(mut open) = self.open.try_lock() else {
            return;
        };
        if open
            .as_ref()
            .is_some_and(|open| clock::now().saturating_sub(open.used) > UNUSED_LIMIT)
            && let Some(open) = open.take()
        {
            open.session.shutdown();
        }
    }

    fn liked(&self) -> std::sync::MutexGuard<'_, Liked> {
        self.liked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn session(&self) -> Result<Session> {
        let mut open = self.open.lock().await;
        if let Some(open) = open.as_mut().filter(|open| !open.session.is_invalid()) {
            open.used = clock::now();
            return Ok(open.session.clone());
        }
        let credentials = self
            .paths
            .load_credentials()
            .context("The library is not connected")?;
        let cache =
            Cache::new(None::<&std::path::Path>, None, None, None)?.with_memory_credentials();
        let session = Session::new(self.config(), Some(cache));
        let connected = tokio::time::timeout(CONNECT_LIMIT, session.connect(credentials, true))
            .await
            .map_err(|_| anyhow!("Spotify did not answer"))?;
        if let Err(error) = connected {
            let error = anyhow::Error::from(error);
            if rejected(&error) {
                log::warn!("Spotify refused the library's sign-in: {error:#}");
                self.paths.forget_credentials();
            }
            return Err(error.context("The library could not be reached"));
        }
        self.keep(&session);
        *open = Some(Open {
            session: session.clone(),
            used: clock::now(),
        });
        Ok(session)
    }

    /// The pairing's sign-in works once; the session's own is kept.
    fn keep(&self, session: &Session) {
        let credentials: Option<Credentials> =
            session.cache().and_then(|cache| cache.credentials());
        if let Some(credentials) = credentials
            && let Err(error) = self.paths.save_credentials(&credentials)
        {
            log::error!("the sign-in could not be saved: {error}");
        }
    }

    pub async fn playlists(&self) -> Result<Vec<reads::PlaylistRow>> {
        reads::library(&self.session().await?).await
    }

    pub async fn playlist(&self, uri: &str, offset: u32, limit: u32) -> Result<reads::TrackPage> {
        reads::playlist_tracks(&self.session().await?, uri, offset, limit).await
    }

    pub async fn liked_page(&self, offset: u32, limit: u32) -> Result<reads::TrackPage> {
        let session = self.session().await?;
        let known = self
            .liked()
            .as_ref()
            .filter(|(at, _)| at.elapsed() < LIKED_FRESH)
            .map(|(_, uris)| Arc::clone(uris));
        let uris = match known {
            Some(uris) => uris,
            None => {
                let uris = Arc::new(reads::liked(&session).await?);
                *self.liked() = Some((Instant::now(), Arc::clone(&uris)));
                uris
            }
        };
        let start = (offset as usize).min(uris.len());
        let end = start.saturating_add(limit as usize).min(uris.len());
        Ok(reads::TrackPage {
            total: u32::try_from(uris.len()).unwrap_or(u32::MAX),
            offset,
            items: reads::track_rows(&session, &uris[start..end], offset).await?,
        })
    }

    pub async fn liked_context(&self) -> Result<String> {
        Ok(reads::liked_context(&self.session().await?.username()))
    }

    /// Details of songs Soloist names by their URI only.
    pub async fn describe(&self, uris: &[SpotifyUri]) -> Result<Vec<reads::TrackRow>> {
        reads::track_rows(&self.session().await?, uris, 0).await
    }

    /// Starts `context` on another device from one of its rows, as Spotify's
    /// own apps do. Soloist itself only starts a context from its beginning.
    pub async fn play_on(&self, device: &str, context: &str, row: &Row) -> Result<()> {
        let session = self.session().await?;
        let path = format!(
            "/connect-state/v1/player/command/from/{}/to/{device}",
            session.device_id()
        );
        let body = play_command(context, row).to_string();
        session
            .spclient()
            .request(&Method::POST, &path, None, Some(body.as_bytes()))
            .await
            .context("Spotify refused to start the list there")?;
        Ok(())
    }
}

/// Where in a list playback starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Index(u32),
    Track(String),
}

/// The Connect command, as in `src/sonos.rs` of Spotifast (MIT, see
/// third_party/spotifast/LICENSE).
fn play_command(context: &str, row: &Row) -> Value {
    let skip_to = match row {
        Row::Index(index) => json!({"track_index": index}),
        Row::Track(uri) => json!({"track_uri": uri}),
    };
    json!({"command": {
        "endpoint": "play",
        "context": {"uri": context, "url": format!("context://{context}"), "metadata": {}},
        "play_origin": {"feature_identifier": "jukebox"},
        "options": {
            "license": "on-demand",
            "skip_to": skip_to,
            "player_options_override": {},
        },
    }})
}

fn device_id(name: &str) -> String {
    Sha1::digest(name.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_refused_sign_in_is_thrown_away() {
        assert!(rejected(&Error::permission_denied("bad").into()));
        assert!(!rejected(&Error::unavailable("no route").into()));
    }

    #[test]
    fn a_list_starts_at_its_row() {
        let body = play_command("spotify:playlist:p", &Row::Index(3));
        assert_eq!(body["command"]["options"]["skip_to"]["track_index"], 3);
        assert_eq!(body["command"]["context"]["uri"], "spotify:playlist:p");
        let body = play_command(
            "spotify:user:u:collection",
            &Row::Track("spotify:track:t".into()),
        );
        assert_eq!(
            body["command"]["options"]["skip_to"]["track_uri"],
            "spotify:track:t"
        );
    }

    #[test]
    fn the_device_id_is_stable_hex() {
        assert_eq!(device_id("AsteroidOS Library").len(), 40);
    }
}
