//! What the player, the library and the D-Bus services share.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use http::Request;
use librespot_core::http_client::HttpClient;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::{
    clock,
    library::{Library, PAIR_LIMIT, Row},
    media::{self, Event},
    paths::{self, Paths},
    reads,
    soloist::{Client, Install, Item, Playback, Repeat, Status, repeat_commands},
};

/// How long the watch may be announced for a sign-in.
pub const SIGN_IN_LIMIT: Duration = Duration::from_secs(300);
/// The app says this often, at least, that its sign-in page is still shown.
const SIGN_IN_KEPT: Duration = Duration::from_secs(15);
const COVERS_KEPT: usize = 100;
const COVER_HOST: &str = "https://i.scdn.co/image/";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Login {
    /// Soloist is not on the watch.
    Setup,
    /// Nobody is signed in.
    SignedOut,
    /// The watch is announced, and waits to be chosen in a Spotify app.
    Pairing,
    /// Soloist cannot be kept out of the local network, so it does not run.
    Unprotected,
    #[default]
    Connecting,
    Online,
    /// The player does not run; it is started again.
    Offline,
    /// This build of Soloist is too old to play.
    Expired,
}

/// A sign-in the user asked for, on the clock that counts sleep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SignIn {
    since: Duration,
    kept: Duration,
}

impl SignIn {
    fn left(&self, now: Duration) -> Duration {
        let whole = SIGN_IN_LIMIT.saturating_sub(now.saturating_sub(self.since));
        let kept = SIGN_IN_KEPT.saturating_sub(now.saturating_sub(self.kept));
        if kept.is_zero() { kept } else { whole }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LibraryState {
    #[default]
    None,
    Pairing,
    Ready,
}

/// What the interface shows, without the position: that one moves by itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Shown {
    pub login: Login,
    pub library: LibraryState,
    pub device: String,
    pub library_device: String,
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
    pub volume: u8,
    pub shuffle: bool,
    pub repeat: &'static str,
    pub error: String,
    pub seeks: u64,
}

pub struct Hub {
    pub device: String,
    pub install: Install,
    paths: Paths,
    client: Client,
    pub library: Library,
    login: Mutex<(Login, String)>,
    /// Since when the library is announced, on the clock that counts sleep.
    pairing: Mutex<Option<Duration>>,
    sign_in: watch::Sender<Option<SignIn>>,
    /// Why the last one failed.
    sign_in_error: Mutex<String>,
    /// A song is being brought back after the player was started again.
    resuming: Mutex<bool>,
    playback: Mutex<Playback>,
    /// The media level of the watch, if it is known.
    media: watch::Sender<Option<u8>>,
    levels: mpsc::UnboundedSender<Event>,
    art: Mutex<(String, String)>,
    /// On the clock that counts sleep.
    touched: Mutex<Duration>,
    shown: watch::Sender<Shown>,
    this: std::sync::Weak<Self>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Hub {
    pub fn new(
        device: String,
        paths: Paths,
        install: Install,
        client: Client,
        levels: mpsc::UnboundedSender<Event>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            library: Library::new(paths.clone(), &device),
            device,
            install,
            paths,
            client,
            login: Mutex::default(),
            pairing: Mutex::default(),
            sign_in: watch::Sender::default(),
            sign_in_error: Mutex::default(),
            resuming: Mutex::default(),
            playback: Mutex::default(),
            media: watch::Sender::default(),
            levels,
            art: Mutex::default(),
            touched: Mutex::new(clock::now()),
            shown: watch::Sender::default(),
            this: this.clone(),
        })
    }

    pub fn watch(&self) -> watch::Receiver<Shown> {
        self.shown.subscribe()
    }

    /// Something asked for the daemon, so it is not idle.
    pub fn touch(&self) {
        *lock(&self.touched) = clock::now();
    }

    pub fn idle_for(&self) -> Duration {
        let pairing = lock(&self.pairing)
            .is_some_and(|since| clock::now().saturating_sub(since) < PAIR_LIMIT);
        if self.status() == Status::Playing || pairing || self.signing_in() {
            self.touch();
        }
        clock::now().saturating_sub(*lock(&self.touched))
    }

    fn status(&self) -> Status {
        let playback = lock(&self.playback);
        if playback.active {
            playback.status
        } else {
            Status::Idle
        }
    }

    /// Sound is coming out, or is about to.
    pub fn busy(&self) -> bool {
        *lock(&self.resuming) || lock(&self.playback).busy()
    }

    pub fn set_resuming(&self, resuming: bool) {
        *lock(&self.resuming) = resuming;
        self.publish();
    }

    pub fn set_login(&self, login: Login, error: impl Into<String>) {
        *lock(&self.login) = (login, error.into());
        self.publish();
    }

    /// The player is gone, and with it what it played.
    pub fn stopped(&self, login: Login, error: impl Into<String>) {
        *lock(&self.playback) = Playback::default();
        self.level(Event::Active(false));
        self.set_login(login, error);
    }

    pub fn soloist_event(&self, event: &Value) {
        if event["type"] == "auth_state" {
            let was = lock(&self.login).0;
            let login = if event["logged_in"] == true {
                self.paths.set_signed_in(true);
                Login::Online
            } else {
                *lock(&self.playback) = Playback::default();
                self.level(Event::Active(false));
                // A stored sign-in that does not come back, as without a
                // network, is not a missing one; one that ends is.
                if was != Login::Online && self.paths.signed_in() {
                    Login::Offline
                } else {
                    self.paths.set_signed_in(false);
                    Login::SignedOut
                }
            };
            if let Some(active) = event["is_active"].as_bool() {
                lock(&self.playback).active = active;
                self.level(Event::Active(active));
            }
            self.set_login(login, "");
        } else if self.apply(event) {
            self.publish();
            self.fetch_art();
        }
    }

    /// Asks for the watch to be announced, until somebody chooses it.
    pub fn start_sign_in(&self) {
        self.touch();
        // Without a player there is nothing to announce.
        if matches!(
            lock(&self.login).0,
            Login::Setup | Login::Expired | Login::Unprotected
        ) {
            return;
        }
        lock(&self.sign_in_error).clear();
        let now = clock::now();
        self.sign_in.send_if_modified(|sign_in| {
            let new = sign_in.is_none();
            if new {
                *sign_in = Some(SignIn {
                    since: now,
                    kept: now,
                });
            }
            new
        });
        self.publish();
    }

    /// The page with the announcement is still shown. Starts none.
    pub fn keep_sign_in(&self) {
        self.touch();
        self.sign_in.send_if_modified(|sign_in| {
            if let Some(sign_in) = sign_in
                && !sign_in.left(clock::now()).is_zero()
            {
                sign_in.kept = clock::now();
            }
            false
        });
    }

    pub fn end_sign_in(&self) {
        self.sign_in
            .send_if_modified(|sign_in| sign_in.take().is_some());
        self.publish();
    }

    pub fn signing_in(&self) -> bool {
        self.sign_in.borrow().is_some()
    }

    /// It was asked for, and not taken back since.
    pub fn may_sign_in(&self) -> bool {
        !self.sign_in_left().is_zero()
    }

    pub fn sign_in_failed(&self, error: String) {
        log::warn!("sign-in: {error}");
        *lock(&self.sign_in_error) = error;
    }

    fn sign_in_left(&self) -> Duration {
        self.sign_in
            .borrow()
            .map_or(Duration::ZERO, |sign_in| sign_in.left(clock::now()))
    }

    /// Ends when a sign-in was asked for.
    pub async fn sign_in_wanted(&self) {
        let mut sign_in = self.sign_in.subscribe();
        // Fails only without a sender, which is here.
        let _ = sign_in.wait_for(Option::is_some).await;
    }

    /// Ends when the sign-in is cancelled, or its time is over.
    pub async fn sign_in_over(&self) {
        let mut sign_in = self.sign_in.subscribe();
        let mut ticks = clock::ticks(Duration::from_secs(1));
        loop {
            if self.sign_in_left().is_zero() {
                return;
            }
            tokio::select! {
                _ = sign_in.wait_for(Option::is_none) => return,
                tick = ticks.recv() => if tick.is_none() { return },
            }
        }
    }

    pub fn signed_in(&self) {
        self.paths.set_signed_in(true);
    }

    /// Takes over an event about playback, and passes on what it says about the
    /// volume.
    fn apply(&self, event: &Value) -> bool {
        let (known, before, after) = {
            let mut playback = lock(&self.playback);
            let before = playback.clone();
            (playback.apply(event), before, playback.clone())
        };
        // First whether it is this watch's at all.
        self.level(Event::Active(after.active));
        let plays = |playback: &Playback| playback.busy();
        if event["type"] == "track_changed" || (plays(&after) && !plays(&before)) {
            self.level(Event::Began);
        }
        if event["volume"].is_u64()
            && matches!(
                event["type"].as_str(),
                Some("playback_state" | "volume_changed")
            )
        {
            self.level(Event::Soloist(after.volume));
        }
        known
    }

    fn level(&self, event: Event) {
        // Fails only when the daemon leaves.
        let _ = self.levels.send(event);
    }

    /// Whether that is news.
    pub fn set_media(&self, level: Option<u8>) -> bool {
        let news = self.media.send_if_modified(|last| {
            let news = *last != level;
            *last = level;
            news
        });
        if news {
            self.publish();
        }
        news
    }

    /// The media level, or nothing after a moment without it.
    pub async fn media_level(&self, wait: Duration) -> Option<u8> {
        let mut media = self.media.subscribe();
        match tokio::time::timeout(wait, media.wait_for(Option::is_some)).await {
            Ok(Ok(level)) => *level,
            _ => None,
        }
    }

    /// Changes the volume of the watch's music.
    pub fn set_volume(&self, level: u8) {
        self.touch();
        let level = level.min(100);
        // Shown at once, as whoever asks next expects.
        if self.media.borrow().is_some() {
            self.set_media(Some(level));
        }
        self.level(Event::Wanted(level));
    }

    /// Changes Soloist's, without waiting for its answer.
    pub fn tell_volume(&self, level: u8) {
        let client = self.client.clone();
        let levels = self.levels.clone();
        tokio::spawn(async move {
            let told = client.ask(media::command(level)).await;
            if let Err(error) = &told {
                log::info!("volume: {error:#}");
            }
            let _ = levels.send(Event::Told(level, told.is_ok()));
        });
    }

    fn publish(&self) {
        // Composed inside, or an older state could replace a newer one.
        self.shown.send_if_modified(|last| {
            let shown = self.compose();
            let changed = *last != shown;
            *last = shown;
            changed
        });
    }

    fn compose(&self) -> Shown {
        let (login, mut error) = lock(&self.login).clone();
        if login == Login::SignedOut && error.is_empty() {
            error.clone_from(&lock(&self.sign_in_error));
        }
        let playback = lock(&self.playback).clone();
        let art = lock(&self.art).clone();
        let library = if lock(&self.pairing).is_some() {
            LibraryState::Pairing
        } else if self.library.connected() {
            LibraryState::Ready
        } else {
            LibraryState::None
        };
        let item = playback.item.unwrap_or_default();
        Shown {
            login,
            library,
            device: self.device.clone(),
            library_device: self.library.name().to_string(),
            playing: playback.active
                && matches!(playback.status, Status::Playing | Status::Buffering),
            loading: *lock(&self.resuming)
                || (playback.active && playback.status == Status::Buffering),
            active: playback.active && !item.uri.is_empty(),
            art: if art.0 == item.uri {
                art.1
            } else {
                String::new()
            },
            uri: item.uri,
            title: item.title,
            artists: item.artists,
            album: item.album,
            duration_ms: item.duration_ms,
            volume: self.media.borrow().unwrap_or(playback.volume),
            shuffle: playback.shuffle,
            repeat: playback.repeat.name(),
            error,
            seeks: playback.jumps,
        }
    }

    pub fn position_ms(&self) -> u32 {
        lock(&self.playback).position_ms()
    }

    /// The state with the position, for a client that just arrived.
    pub fn state_json(&self) -> String {
        let mut value = serde_json::to_value(self.compose()).unwrap_or_default();
        value["position_ms"] = self.position_ms().into();
        value["sign_in_s"] = self.sign_in_left().as_secs().into();
        value.to_string()
    }

    pub async fn send(&self, body: Value) -> Result<Value> {
        self.touch();
        self.client.ask(body).await
    }

    pub async fn set_playing(&self, play: bool) -> Result<()> {
        let command = if play { "play" } else { "pause" };
        self.send(json!({ "command": command })).await.map(drop)
    }

    pub async fn toggle(&self) -> Result<()> {
        let playing = self.compose().playing;
        self.set_playing(!playing).await
    }

    pub async fn set_shuffle(&self, enabled: bool) -> Result<()> {
        self.send(json!({"command": "set_shuffle", "enabled": enabled}))
            .await
            .map(drop)
    }

    pub async fn toggle_shuffle(&self) -> Result<()> {
        let shuffle = lock(&self.playback).shuffle;
        self.set_shuffle(!shuffle).await
    }

    pub async fn set_repeat(&self, mode: Repeat) -> Result<()> {
        for command in repeat_commands(mode) {
            self.send(command).await?;
        }
        Ok(())
    }

    pub async fn next_repeat(&self) -> Result<()> {
        let mode = lock(&self.playback).repeat.next();
        self.set_repeat(mode).await
    }

    /// Plays a list, from one of its rows when Spotify takes that; `track` is
    /// the song of that row.
    pub async fn play(&self, list: &str, track: &str, row: Option<Row>) -> Result<()> {
        self.touch();
        let context = if list == "liked" {
            self.library.liked_context().await?
        } else {
            list.to_string()
        };
        if let Some(row) = row {
            match self.play_row(&context, &row).await {
                Ok(()) => return Ok(()),
                Err(error) => log::warn!("{error:#}; the song is played instead"),
            }
            // Better the song without its list than another song.
            if reads::playable(track).is_some() {
                return self
                    .send(json!({"command": "play", "uri": track}))
                    .await
                    .map(drop);
            }
        }
        self.send(json!({"command": "play", "uri": context}))
            .await
            .map(drop)
    }

    async fn play_row(&self, context: &str, row: &Row) -> Result<()> {
        let device = tokio::fs::read_to_string(self.install.data.join(".device_id"))
            .await
            .context("The player's device is not known")?;
        let device = device.trim();
        if device.is_empty() || !device.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            return Err(anyhow!("The player's device is not known"));
        }
        self.library.play_on(device, context, row).await
    }

    /// Announces the library for pairing, once at a time.
    pub fn connect_library(&self) {
        self.touch();
        {
            let mut pairing = lock(&self.pairing);
            if pairing.is_some() {
                return;
            }
            *pairing = Some(clock::now());
        }
        self.publish();
        let Some(hub) = self.this.upgrade() else {
            return;
        };
        tokio::spawn(async move {
            if let Err(error) = hub.library.pair().await {
                log::warn!("library: {error:#}");
            }
            *lock(&hub.pairing) = None;
            hub.publish();
        });
    }

    /// The library's state may have changed under the last answer.
    pub fn refresh(&self) {
        self.publish();
    }

    pub async fn forget_library(&self) {
        self.library.forget().await;
        self.publish();
    }

    /// What plays next. Soloist names only the first songs.
    pub async fn queue(&self, limit: usize) -> Result<Vec<reads::TrackRow>> {
        let answer = self
            .send(json!({"command": "get_queue", "limit": limit}))
            .await?;
        let items: Vec<Item> = answer["upcoming"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| Item::of(&entry["item"]))
            .take(limit)
            .collect();
        let bare: Vec<_> = items
            .iter()
            .filter(|item| item.title.is_empty())
            .filter_map(|item| reads::playable(&item.uri))
            .collect();
        let described = if bare.is_empty() || !self.library.connected() {
            Vec::new()
        } else {
            self.library.describe(&bare).await.unwrap_or_else(|error| {
                log::info!("queue details: {error:#}");
                Vec::new()
            })
        };
        Ok(items
            .into_iter()
            .zip(0..)
            .map(|(item, index)| queue_row(item, index, &described))
            .collect())
    }

    /// Fetches the cover of the song that plays, once.
    fn fetch_art(&self) {
        let Some(item) = lock(&self.playback).item.clone() else {
            return;
        };
        let Some(url) = item.art_url.filter(|url| url.starts_with(COVER_HOST)) else {
            return;
        };
        let Some(id) = reads::image_id(&url) else {
            return;
        };
        {
            let mut art = lock(&self.art);
            if art.0 == item.uri {
                return;
            }
            *art = (item.uri.clone(), String::new());
        }
        let path = self.paths.covers().join(format!("{}.jpg", id.to_base16()));
        let Some(hub) = self.this.upgrade() else {
            return;
        };
        tokio::spawn(async move {
            if !path.exists() {
                if let Err(error) = download(&url, &path).await {
                    log::info!("no cover for {}: {error:#}", item.uri);
                    return;
                }
                paths::prune(&hub.paths.covers(), COVERS_KEPT);
            }
            hub.show_art(&item.uri, path);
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

async fn download(url: &str, path: &std::path::Path) -> Result<()> {
    let request = Request::get(url).body(Default::default())?;
    let bytes = HttpClient::new(None).request_body(request).await?;
    paths::replace(path, &bytes)?;
    Ok(())
}

fn queue_row(item: Item, index: u32, described: &[reads::TrackRow]) -> reads::TrackRow {
    if item.title.is_empty()
        && let Some(row) = described.iter().find(|row| row.uri == item.uri)
    {
        return reads::TrackRow {
            index,
            ..row.clone()
        };
    }
    reads::TrackRow {
        uri: item.uri,
        index,
        title: if item.title.is_empty() {
            "—".into()
        } else {
            item.title
        },
        artists: item.artists,
        duration_ms: item.duration_ms,
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::soloist;

    pub fn hub() -> Arc<Hub> {
        // Tests share no files.
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("jukebox-hub-{}-{next}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = Paths {
            state: dir.clone(),
            cache: dir.clone(),
            soloist: dir.clone(),
        };
        let install = Install {
            program: dir.join("none"),
            guard: dir.join("none"),
            data: dir.clone(),
            cache: dir,
        };
        hub_at(paths, install, soloist::channel().0)
    }

    fn hub_at(paths: Paths, install: Install, client: Client) -> Arc<Hub> {
        let levels = mpsc::unbounded_channel().0;
        Hub::new("Watch".into(), paths, install, client, levels)
    }

    #[test]
    fn the_volume_is_told_after_whose_it_is() {
        let hub = hub();
        let (levels, mut events) = mpsc::unbounded_channel();
        let hub = Hub::new(
            "Watch".into(),
            hub.paths.clone(),
            hub.install.clone(),
            soloist::channel().0,
            levels,
        );
        hub.soloist_event(&soloist::tests::state("playing", 0));
        hub.soloist_event(&json!({"type": "playback_changed", "status": "playing"}));
        hub.soloist_event(&json!({"type": "volume_changed", "volume": 7}));
        hub.soloist_event(&json!({"type": "device_changed", "is_active": false}));
        hub.stopped(Login::Offline, "");
        let mut seen: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
        // Being told it is still active is no news.
        seen.dedup();
        assert_eq!(
            seen,
            [
                Event::Active(true),
                Event::Began,
                Event::Soloist(52),
                Event::Active(true),
                Event::Soloist(7),
                Event::Active(false),
            ]
        );
    }

    #[test]
    fn the_media_level_is_the_volume_once_it_is_known() {
        let hub = hub();
        hub.soloist_event(&soloist::tests::state("playing", 0));
        assert_eq!(hub.watch().borrow().volume, 52);
        hub.set_volume(60);
        assert_eq!(hub.watch().borrow().volume, 52);
        assert!(hub.set_media(Some(30)) && !hub.set_media(Some(30)));
        hub.set_volume(60);
        assert_eq!(hub.watch().borrow().volume, 60);
        hub.set_media(None);
        assert_eq!(hub.watch().borrow().volume, 52);
    }

    pub fn hub_of(install: Install, client: Client) -> Arc<Hub> {
        let paths = Paths {
            state: install.data.clone(),
            cache: install.data.clone(),
            soloist: install.data.clone(),
        };
        hub_at(paths, install, client)
    }

    #[test]
    fn a_moving_position_is_no_news() {
        let hub = hub();
        let mut seen = hub.watch();
        hub.soloist_event(&soloist::tests::state("playing", 0));
        assert!(seen.has_changed().unwrap());
        seen.mark_unchanged();
        hub.soloist_event(&json!({"type": "position_sync",
            "position": {"position_ms": 900, "timestamp_ms": 0, "speed": 1.0}}));
        assert!(!seen.has_changed().unwrap());
        hub.soloist_event(&json!({"type": "position_sync",
            "position": {"position_ms": 90_000, "timestamp_ms": 0, "speed": 1.0}}));
        assert!(seen.has_changed().unwrap());
    }

    #[test]
    fn a_sign_out_leaves_nothing_playing() {
        let hub = hub();
        hub.soloist_event(&json!({"type": "auth_state", "logged_in": true, "is_active": true}));
        hub.soloist_event(&soloist::tests::state("playing", 0));
        assert!(hub.busy());
        hub.soloist_event(&json!({"type": "auth_state", "logged_in": false, "is_active": false}));
        let shown = hub.watch().borrow().clone();
        assert!(!hub.busy() && !shown.active);
        assert_eq!(shown.login, Login::SignedOut);
    }

    #[test]
    fn a_stored_sign_in_that_does_not_come_back_is_offline() {
        let hub = hub();
        let gone = json!({"type": "auth_state", "logged_in": false, "is_active": false});
        let back = json!({"type": "auth_state", "logged_in": true, "is_active": false});
        hub.soloist_event(&gone);
        assert_eq!(hub.watch().borrow().login, Login::SignedOut);
        hub.soloist_event(&back);
        hub.set_login(Login::Connecting, "");
        hub.soloist_event(&gone);
        assert_eq!(hub.watch().borrow().login, Login::Offline);
        hub.soloist_event(&back);
        hub.soloist_event(&gone);
        assert_eq!(hub.watch().borrow().login, Login::SignedOut);
    }

    #[test]
    fn a_sign_in_ends_with_its_page_or_its_time() {
        let second = Duration::from_secs(1);
        let started = Duration::from_secs(1000);
        let mut sign_in = SignIn {
            since: started,
            kept: started,
        };
        assert_eq!(sign_in.left(started + second), SIGN_IN_LIMIT - second);
        assert!(sign_in.left(started + SIGN_IN_KEPT).is_zero());
        sign_in.kept = started + SIGN_IN_LIMIT - second;
        assert_eq!(sign_in.left(sign_in.kept), second);
        assert!(sign_in.left(started + SIGN_IN_LIMIT).is_zero());
    }

    #[tokio::test]
    async fn only_the_user_starts_a_sign_in() {
        let hub = hub();
        hub.soloist_event(&json!({"type": "auth_state", "logged_in": false}));
        hub.keep_sign_in();
        assert!(!hub.signing_in());
        hub.start_sign_in();
        hub.sign_in_wanted().await;
        hub.end_sign_in();
        hub.sign_in_over().await;
        hub.set_login(Login::Setup, "");
        hub.start_sign_in();
        assert!(!hub.signing_in());
    }

    #[test]
    fn a_song_being_brought_back_keeps_the_watch_busy() {
        let hub = hub();
        hub.set_resuming(true);
        hub.stopped(Login::Connecting, "");
        assert!(hub.busy() && hub.watch().borrow().loading);
        hub.set_resuming(false);
        assert!(!hub.busy());
    }

    #[test]
    fn music_and_a_fresh_announcement_are_not_idle() {
        let hub = hub();
        *lock(&hub.touched) = Duration::ZERO;
        let idle = hub.idle_for();
        assert!(idle > Duration::from_secs(1));
        *lock(&hub.pairing) = Some(clock::now());
        assert!(hub.idle_for() < Duration::from_secs(1));
        *lock(&hub.touched) = Duration::ZERO;
        *lock(&hub.pairing) = None;
        hub.soloist_event(&soloist::tests::state("playing", 0));
        assert!(hub.idle_for() < Duration::from_secs(1));
    }

    #[test]
    fn another_devices_music_is_not_this_ones() {
        let hub = hub();
        hub.soloist_event(&soloist::tests::state("playing", 0));
        hub.soloist_event(&json!({"type": "device_changed", "is_active": false}));
        assert!(!hub.watch().borrow().playing);
    }

    #[tokio::test]
    async fn commands_without_a_player_are_refused() {
        assert!(hub().toggle().await.is_err());
    }

    #[test]
    fn bare_queue_rows_take_the_librarys_details() {
        let item = Item {
            uri: "spotify:track:a".into(),
            ..Item::default()
        };
        let known = reads::TrackRow {
            uri: "spotify:track:a".into(),
            title: "Known".into(),
            ..Default::default()
        };
        assert_eq!(queue_row(item.clone(), 4, &[known]).title, "Known");
        assert_eq!(queue_row(item, 4, &[]).title, "—");
    }
}
