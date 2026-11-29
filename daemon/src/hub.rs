//! What the supervisor, the D-Bus services and the player share.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};
use librespot_core::{Session, SpotifyUri};
use serde::Serialize;
use tokio::sync::{mpsc, watch};

use crate::{
    engine::{Engine, EngineEvent, KeptPlayer, LocalState, Playback, PlayerCommand, RepeatMode},
    paths::{self, Paths},
    reads,
};

const LIKED_FRESH: Duration = Duration::from_secs(300);
const COVERS_KEPT: usize = 100;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Login {
    /// No sign-in: the watch waits to be chosen in a Spotify app.
    Pairing,
    #[default]
    Connecting,
    Online,
    /// Spotify cannot be reached; it is tried again.
    Offline,
}

/// What the interface shows, without the position: that one moves by itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Shown {
    pub login: Login,
    pub device: String,
    pub username: String,
    pub playing: bool,
    pub loading: bool,
    pub active: bool,
    pub uri: String,
    pub title: String,
    pub artists: String,
    pub album: String,
    /// A local file, empty until it is fetched.
    pub art: String,
    pub duration_ms: u32,
    pub volume: u16,
    pub shuffle: bool,
    pub repeat: &'static str,
    pub error: String,
    pub seeks: u64,
}

pub enum Order {
    SessionEnded,
    Stalled,
    Logout,
}

type Liked = Option<(Instant, String, Arc<Vec<SpotifyUri>>)>;

pub struct Hub {
    pub device: String,
    pub paths: Paths,
    engine: Mutex<Option<Arc<Engine>>>,
    /// The player a dropped session left, until the next one takes it over.
    kept: Mutex<Option<KeptPlayer>>,
    login: Mutex<(Login, String)>,
    state: Mutex<LocalState>,
    art: Mutex<(String, String)>,
    liked: Mutex<Liked>,
    touched: Mutex<Instant>,
    shown: watch::Sender<Shown>,
    orders: mpsc::UnboundedSender<Order>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Hub {
    pub fn new(device: String, paths: Paths) -> (Arc<Self>, mpsc::UnboundedReceiver<Order>) {
        let (orders, received) = mpsc::unbounded_channel();
        let hub = Arc::new(Self {
            device,
            paths,
            engine: Mutex::default(),
            kept: Mutex::default(),
            login: Mutex::default(),
            state: Mutex::default(),
            art: Mutex::default(),
            liked: Mutex::default(),
            touched: Mutex::new(Instant::now()),
            shown: watch::Sender::default(),
            orders,
        });
        (hub, received)
    }

    pub fn watch(&self) -> watch::Receiver<Shown> {
        self.shown.subscribe()
    }

    pub fn order(&self, order: Order) {
        let _ = self.orders.send(order);
    }

    /// Something asked for the daemon, so it is not idle.
    pub fn touch(&self) {
        *lock(&self.touched) = Instant::now();
    }

    pub fn idle_for(&self) -> Duration {
        if self.audible() {
            self.touch();
        }
        lock(&self.touched).elapsed()
    }

    /// Music is coming out, as opposed to waiting for the network.
    pub fn audible(&self) -> bool {
        let state = lock(&self.state);
        state.playback == Playback::Playing && !state.loading
    }

    pub fn set_login(&self, login: Login, error: impl Into<String>) {
        *lock(&self.login) = (login, error.into());
        self.publish();
    }

    pub fn set_engine(&self, engine: Option<Arc<Engine>>) {
        if let Some(engine) = &engine {
            *lock(&self.state) = engine.state();
            lock(&self.kept).take();
        }
        *lock(&self.engine) = engine;
        self.publish();
    }

    pub fn keep(&self, kept: Option<KeptPlayer>) {
        *lock(&self.kept) = kept;
    }

    pub fn engine(&self) -> Option<Arc<Engine>> {
        lock(&self.engine).clone()
    }

    fn online(&self) -> Result<Arc<Engine>> {
        self.engine()
            .ok_or_else(|| anyhow!("Not connected to Spotify"))
    }

    fn session(&self) -> Result<Session> {
        Ok(self.online()?.session().clone())
    }

    pub fn forget_account(&self) {
        *lock(&self.state) = LocalState::default();
        *lock(&self.liked) = None;
        *lock(&self.art) = Default::default();
        self.publish();
    }

    pub fn engine_event(self: &Arc<Self>, event: EngineEvent) {
        match event {
            EngineEvent::State(state) => {
                *lock(&self.state) = state;
                self.publish();
                self.fetch_art();
            }
            EngineEvent::SessionEnded => self.order(Order::SessionEnded),
            EngineEvent::Stalled => self.order(Order::Stalled),
        }
    }

    fn publish(&self) {
        let shown = self.compose();
        self.shown.send_if_modified(|last| {
            let changed = *last != shown;
            *last = shown;
            changed
        });
    }

    fn compose(&self) -> Shown {
        let (login, problem) = lock(&self.login).clone();
        let state = lock(&self.state).clone();
        let art = lock(&self.art).clone();
        let track = state.track.clone().unwrap_or_default();
        Shown {
            login,
            device: self.device.clone(),
            username: state.username.clone(),
            playing: state.playback == Playback::Playing,
            loading: state.loading,
            active: state.is_active(),
            artists: track.artist_names(),
            art: if art.0 == track.uri {
                art.1
            } else {
                String::new()
            },
            uri: track.uri,
            title: track.title,
            album: track.album,
            duration_ms: track.duration_ms,
            volume: percent(state.volume),
            shuffle: state.shuffle,
            repeat: state.repeat.api_name(),
            error: if problem.is_empty() {
                state.error.unwrap_or_default()
            } else {
                problem
            },
            seeks: state.seek_sequence,
        }
    }

    pub fn position_ms(&self) -> u32 {
        lock(&self.state).position_now()
    }

    /// The state with the position, for a client that just arrived.
    pub fn state_json(&self) -> String {
        let mut value = serde_json::to_value(self.compose()).unwrap_or_default();
        value["position_ms"] = self.position_ms().into();
        value.to_string()
    }

    pub fn command(&self, command: PlayerCommand) -> Result<()> {
        self.touch();
        if let Some(engine) = self.engine() {
            return engine.command(command);
        }
        // Pause must work in a tunnel too.
        if command == PlayerCommand::Toggle
            && lock(&self.kept).as_ref().is_some_and(KeptPlayer::toggle)
        {
            let mut state = lock(&self.state);
            state.position_ms = state.position_now();
            state.playback = match state.playback {
                Playback::Playing => Playback::Paused,
                _ => Playback::Playing,
            };
            state.position_at = (state.playback == Playback::Playing).then(Instant::now);
            drop(state);
            self.publish();
            return Ok(());
        }
        Err(anyhow!("Not connected to Spotify"))
    }

    pub fn set_playing(&self, play: bool) -> Result<()> {
        let playing = lock(&self.state).playback == Playback::Playing;
        if playing == play {
            return Ok(());
        }
        self.command(PlayerCommand::Toggle)
    }

    pub fn next_repeat(&self) -> RepeatMode {
        lock(&self.state).repeat.next()
    }

    pub fn shuffled(&self) -> bool {
        lock(&self.state).shuffle
    }

    /// Whose liked songs, for the context they play as.
    pub fn username(&self) -> Result<String> {
        Ok(self.session()?.username())
    }

    pub async fn library(&self) -> Result<Vec<reads::PlaylistRow>> {
        reads::library(&self.session()?).await
    }

    pub async fn playlist(&self, uri: &str, offset: u32, limit: u32) -> Result<reads::TrackPage> {
        reads::playlist_tracks(&self.session()?, uri, offset, limit).await
    }

    pub async fn liked(&self, offset: u32, limit: u32) -> Result<reads::TrackPage> {
        let session = self.session()?;
        let user = session.username();
        let known = lock(&self.liked)
            .as_ref()
            .filter(|(at, whose, _)| at.elapsed() < LIKED_FRESH && *whose == user)
            .map(|(_, _, uris)| Arc::clone(uris));
        let uris = match known {
            Some(uris) => uris,
            None => {
                let uris = Arc::new(reads::liked(&session).await?);
                *lock(&self.liked) = Some((Instant::now(), user, Arc::clone(&uris)));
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

    pub async fn queue(&self, limit: usize) -> Result<Vec<reads::TrackRow>> {
        let engine = self.online()?;
        let uris: Vec<SpotifyUri> = engine
            .next_tracks()
            .iter()
            .filter_map(|uri| reads::playable(uri))
            .take(limit)
            .collect();
        reads::track_rows(engine.session(), &uris, 0).await
    }

    /// Fetches the cover of the song that plays, once.
    fn fetch_art(self: &Arc<Self>) {
        let Some(track) = lock(&self.state).track.clone() else {
            return;
        };
        let Some(id) = track.art_url.as_deref().and_then(reads::image_id) else {
            return;
        };
        {
            let mut art = lock(&self.art);
            if art.0 == track.uri {
                return;
            }
            *art = (track.uri.clone(), String::new());
        }
        let Ok(session) = self.session() else {
            lock(&self.art).0.clear();
            return;
        };
        let path = self.paths.covers().join(format!("{}.jpg", id.to_base16()));
        let hub = Arc::clone(self);
        tokio::spawn(async move {
            if !path.exists() {
                let saved = async {
                    let bytes = session.spclient().get_image(&id).await?;
                    paths::replace(&path, &bytes)?;
                    anyhow::Ok(())
                };
                if let Err(error) = saved.await {
                    log::info!("no cover for {}: {error:#}", track.uri);
                    let mut art = lock(&hub.art);
                    if art.0 == track.uri {
                        art.0.clear();
                    }
                    return;
                }
                paths::prune(&hub.paths.covers(), COVERS_KEPT);
            }
            hub.show_art(&track.uri, path);
        });
    }

    fn show_art(&self, uri: &str, path: PathBuf) {
        {
            let mut art = lock(&self.art);
            if art.0 != uri {
                return;
            }
            art.1 = format!("file://{}", path.display());
        }
        self.publish();
    }
}

pub fn percent(volume: u16) -> u16 {
    ((u32::from(volume) * 100 + 32_767) / 65_535) as u16
}

pub fn from_percent(percent: u32) -> u16 {
    (percent.min(100) * 65_535 / 100) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> Arc<Hub> {
        let dir = std::env::temp_dir();
        Hub::new(
            "Watch".into(),
            Paths {
                state: dir.clone(),
                cache: dir,
            },
        )
        .0
    }

    #[test]
    fn volume_percent_round_trips() {
        for level in 0..=100 {
            assert_eq!(percent(from_percent(level)), level as u16);
        }
        assert_eq!(from_percent(400), u16::MAX);
    }

    #[test]
    fn a_moving_position_is_no_news() {
        let hub = hub();
        let mut seen = hub.watch();
        let mut state = LocalState {
            playback: Playback::Playing,
            ..LocalState::default()
        };
        hub.engine_event(EngineEvent::State(state.clone()));
        assert!(seen.has_changed().unwrap());
        seen.mark_unchanged();
        state.position_ms = 5_000;
        hub.engine_event(EngineEvent::State(state.clone()));
        assert!(!seen.has_changed().unwrap());
        state.seek_sequence += 1;
        hub.engine_event(EngineEvent::State(state));
        assert!(seen.has_changed().unwrap());
    }

    #[test]
    fn waiting_for_the_network_is_not_audible() {
        let hub = hub();
        let mut state = LocalState {
            playback: Playback::Playing,
            ..LocalState::default()
        };
        hub.engine_event(EngineEvent::State(state.clone()));
        assert!(hub.audible());
        state.loading = true;
        hub.engine_event(EngineEvent::State(state));
        assert!(!hub.audible());
    }

    #[test]
    fn commands_without_a_session_are_refused() {
        assert!(hub().command(PlayerCommand::Next).is_err());
    }
}
