//! Local Spotify Connect playback through librespot.
//!
//! Derived from `src/player.rs` of Spotifast (https://github.com/crmne/spotifast,
//! commit c842fc7, MIT, see LICENSE.spotifast), without its desktop parts.
//!
//! The engine owns one librespot session, player, mixer, and Spirc (the
//! Connect state machine). Player events are folded into a [`LocalState`]
//! snapshot that is pushed to the interface whenever something changed;
//! commands from the interface go straight to Spirc, which keeps Spotify's
//! cluster state in sync so phones and other clients see what this device
//! is doing.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use librespot_connect::{
    ConnectConfig, LoadContextOptions, LoadRequest, LoadRequestOptions, Options, PlayingTrack,
    Spirc,
};
use librespot_core::{
    SpotifyUri,
    authentication::Credentials,
    cache::Cache,
    config::{DeviceType, SessionConfig},
    session::Session,
};
use librespot_metadata::audio::{AudioItem, UniqueFields};
use librespot_playback::{
    audio_backend::Sink,
    config::{Bitrate, NormalisationType, PlayerConfig, VolumeCtrl},
    mixer::{self, Mixer, MixerConfig, VolumeGetter},
    player::{Player, PlayerEvent},
};
use sha1::{Digest, Sha1};

use crate::sink::{AudioControl, ErrorHook, PulseSink};

#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub device_name: String,
    pub bitrate_kbps: u16,
    pub normalisation: bool,
    pub autoplay: bool,
    pub gapless: bool,
    pub initial_volume: u16,
    pub volume_dir: PathBuf,
    pub audio_cache_dir: Option<PathBuf>,
    pub audio_cache_limit: Option<u64>,
    /// Output buffer length in milliseconds.
    pub buffer_ms: u32,
}

impl EngineConfig {
    /// A stable Connect device id derived from the name, so Spotify keeps
    /// recognising this computer across restarts.
    pub fn device_id(&self) -> String {
        hex(&Sha1::digest(self.device_name.as_bytes()))
    }

    pub fn open_cache(&self) -> Result<Cache> {
        Cache::new(
            None,
            Some(self.volume_dir.as_path()),
            self.audio_cache_dir.as_deref(),
            self.audio_cache_limit,
        )
        .map(Cache::with_memory_credentials)
        .context("unable to open the playback cache")
    }

    fn bitrate(&self) -> Bitrate {
        match self.bitrate_kbps {
            96 => Bitrate::Bitrate96,
            160 => Bitrate::Bitrate160,
            _ => Bitrate::Bitrate320,
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Playback {
    #[default]
    Stopped,
    Loading,
    Playing,
    Paused,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RepeatMode {
    #[default]
    Off,
    Context,
    Track,
}

impl RepeatMode {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Context,
            Self::Context => Self::Track,
            Self::Track => Self::Off,
        }
    }

    pub fn api_name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Context => "context",
            Self::Track => "track",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocalTrack {
    pub uri: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: String,
    pub art_url: Option<String>,
    pub art_small_url: Option<String>,
    pub duration_ms: u32,
    pub is_episode: bool,
}

impl LocalTrack {
    pub fn artist_names(&self) -> String {
        self.artists.join(", ")
    }
}

/// The engine error for a song whose decryption key Spotify refused. The app
/// answers it with a banner explaining what still works, rather than the
/// text itself.
pub const AUDIO_KEY_REFUSED: &str = "Spotify refused the audio key. Try again later";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocalState {
    pub playback: Playback,
    pub track: Option<LocalTrack>,
    pub position_ms: u32,
    /// When `position_ms` was observed; `None` while not advancing.
    pub position_at: Option<Instant>,
    pub volume: u16,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    /// The librespot engine's Spotify session is alive. Connect device
    /// activity is separate: Spotify may make this device inactive while the
    /// session remains ready to be activated by the next load.
    pub connected: bool,
    pub username: String,
    pub active_client: String,
    pub error: Option<String>,
    pub seek_sequence: u64,
    /// The engine is fetching a track right now, even when the previous
    /// track's `playback` still reads `Playing` so its controls stay visible
    /// through the swap.
    pub loading: bool,
    /// The song the engine is loading, which `track` names only once it
    /// starts. A song chosen here stays shown while it loads, however long
    /// Spotify keeps it waiting (#1438).
    pub loading_uri: Option<String>,
    /// A newly loaded track, including another play of the same URI.
    pub track_sequence: u64,
    /// Another play of the same track started, and its start position has
    /// not arrived yet. The track looks unchanged, so the `Playing` or
    /// `Paused` that brings the position counts as a seek for media
    /// controls, which would otherwise count on past the end (#587).
    pub replay_pending: bool,
}

/// What local playback was doing when its session ended, so the engine
/// can pick it up again after reconnecting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interrupted {
    pub uri: String,
    pub position_ms: u32,
    /// Playing or loading, as opposed to paused.
    pub playing: bool,
}

impl LocalState {
    /// The track and position to come back to, if something was on.
    pub fn interrupted(&self) -> Option<Interrupted> {
        let track = self.track.as_ref()?;
        if self.playback == Playback::Stopped {
            return None;
        }
        Some(Interrupted {
            uri: track.uri.clone(),
            position_ms: self.position_now(),
            playing: matches!(self.playback, Playback::Playing | Playback::Loading),
        })
    }

    /// The position now, interpolated from the last report while playing.
    pub fn position_now(&self) -> u32 {
        match (self.playback, self.position_at) {
            (Playback::Playing, Some(at)) => {
                let elapsed = at.elapsed().as_millis() as u32;
                let limit = self
                    .track
                    .as_ref()
                    .map_or(u32::MAX, |track| track.duration_ms.max(self.position_ms));
                self.position_ms.saturating_add(elapsed).min(limit)
            }
            _ => self.position_ms,
        }
    }

    pub fn is_active(&self) -> bool {
        self.track.is_some() && self.playback != Playback::Stopped
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoadSpec {
    pub context_uri: Option<String>,
    pub uris: Vec<String>,
    pub offset_uri: Option<String>,
    pub offset_index: Option<u32>,
    pub position_ms: u32,
    pub play: bool,
    pub shuffle: Option<bool>,
    /// Explicit repeat preference for a new load. Otherwise retain the
    /// engine's current preference instead of librespot's default (off).
    pub repeat: Option<RepeatMode>,
    /// Play what Spotify would follow `context_uri` with, its autoplay
    /// station, rather than the context itself.
    pub autoplay: bool,
}

/// A dropped Connect session retains its complete playback state. Live
/// replacement for an audio-settings change still uses a track pickup.
#[derive(Clone, Debug)]
pub enum PlaybackResume {
    Session(Arc<librespot_connect::PlaybackSnapshot>),
    Track(LoadSpec),
}

impl LoadSpec {
    fn context_options(&self, current_repeat: RepeatMode) -> LoadContextOptions {
        if self.autoplay {
            LoadContextOptions::Autoplay
        } else {
            let repeat = self.repeat.unwrap_or(current_repeat);
            LoadContextOptions::Options(Options {
                shuffle: self.shuffle.unwrap_or(false),
                repeat: repeat == RepeatMode::Context,
                repeat_track: repeat == RepeatMode::Track,
            })
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PlayerCommand {
    Toggle,
    Next,
    Previous,
    /// Queue a track, episode or local file after the ones already queued.
    AddToQueue(String),
    Seek(u32),
    /// The volume to keep: applied at once and told to Spotify Connect.
    Volume(u16),
    Shuffle(bool),
    Repeat(RepeatMode),
    Load(LoadSpec),
    /// Take over the active Connect session, including its queue and position.
    Transfer,
}

#[allow(clippy::large_enum_variant)]
pub enum EngineEvent {
    State(LocalState),
    SessionEnded,
    /// The song stopped arriving: the player went quiet while it played or
    /// loaded (#999, #763). The session's connection is taken for dead and
    /// replaced, and the song is loaded again where it got to.
    Stalled,
}

pub type Notify = Arc<dyn Fn(EngineEvent) + Send + Sync>;

/// The parts of an engine that outlive its session (#268). librespot's
/// player keeps playing what it has already fetched when the session drops;
/// handed to the next engine, the song carries on through the reconnect
/// instead of stopping until the new session has loaded it again.
#[derive(Clone)]
pub struct KeptPlayer {
    player: Arc<Player>,
    mixer: Arc<dyn Mixer>,
    state: Arc<Mutex<LocalState>>,
    audio: Arc<AudioControl>,
    watch: Arc<Mutex<Watch>>,
}

impl KeptPlayer {
    /// Stops the song, when nothing is going to pick it up.
    pub fn stop(&self) {
        self.player.stop();
    }

    /// Pauses the song or plays it again, while there is no session to ask.
    /// False when it has no song left to pause or play.
    pub fn toggle(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.track.is_none() {
            return false;
        }
        // Shown at once, and a second toggle before the player answers
        // undoes the first instead of repeating it.
        match state.playback {
            Playback::Playing => {
                state.position_ms = state.position_now();
                state.position_at = None;
                state.playback = Playback::Paused;
                self.player.pause();
            }
            Playback::Paused => {
                // A song held for the next session stays where it is.
                state.position_at = (!lock(&self.watch).stalled).then(Instant::now);
                state.playback = Playback::Playing;
                self.player.play();
            }
            Playback::Stopped | Playback::Loading => return false,
        }
        true
    }

    /// Whether the player still has a song, playing or paused.
    pub fn has_song(&self) -> bool {
        self.now().is_some()
    }

    /// Where the song is now and whether it plays, or `None` once the
    /// player has nothing left.
    fn now(&self) -> Option<Interrupted> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        lock(&self.watch).pickup(&state)
    }
}

pub struct Engine {
    player: Arc<Player>,
    spirc: Arc<Spirc>,
    session: Session,
    mixer: Arc<dyn Mixer>,
    state: Arc<Mutex<LocalState>>,
    /// What was playing when the session ended on its own.
    interrupted: Arc<Mutex<Option<Interrupted>>>,
    shutting_down: Arc<std::sync::atomic::AtomicBool>,
    /// The session is being ended while its player plays on.
    closing: Arc<std::sync::atomic::AtomicBool>,
    audio: Arc<AudioControl>,
    /// The player came from a dropped session and still plays what that
    /// session left it, until something is loaded through this one.
    carrying: std::sync::atomic::AtomicBool,
    watch: Arc<Mutex<Watch>>,
    notify: Notify,
}

impl Engine {
    pub(crate) fn credentials(&self) -> Option<Credentials> {
        self.session.cache().and_then(|cache| cache.credentials())
    }
    /// Connects to Spotify and announces this device on Spotify Connect.
    /// A player `kept` from an engine whose session dropped plays on, and
    /// this engine takes it over, instead of starting a player of its own.
    pub async fn connect(
        config: &EngineConfig,
        credentials: Credentials,
        cache: Cache,
        notify: Notify,
        kept: Option<KeptPlayer>,
    ) -> Result<Self> {
        let session_config = SessionConfig {
            device_id: config.device_id(),
            autoplay: Some(config.autoplay),
            ..SessionConfig::default()
        };
        let session = Session::new(session_config, Some(cache));
        let carrying = kept.is_some();
        let KeptPlayer {
            player,
            mixer,
            state,
            audio,
            watch,
        } = match kept {
            Some(kept) => kept,
            None => Self::start_player(config, &session, &notify)?,
        };

        let connect_config = ConnectConfig {
            name: config.device_name.clone(),
            device_type: DeviceType::Smartwatch,
            initial_volume: config.initial_volume,
            disable_volume: false,
            volume_steps: 64,
            ..ConnectConfig::default()
        };
        let (spirc, spirc_task) = Spirc::new(
            connect_config,
            session.clone(),
            credentials,
            Arc::clone(&player),
            Arc::clone(&mixer),
        )
        .await
        .context("unable to connect to Spotify")?;
        if carrying {
            // Before Spirc's task runs, so everything it loads comes through
            // the new session. The song already playing keeps fetching the
            // rest of its file as it did.
            player.set_session(session.clone());
        }

        {
            let mut current = state.lock().unwrap_or_else(|p| p.into_inner());
            current.connected = true;
            current.username = session.username();
            notify(EngineEvent::State(current.clone()));
        }

        // The back-off of this session's audio keys is a wait, not a stall.
        lock(&watch).session = Some(session.clone());

        let shutting_down = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let closing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let interrupted: Arc<Mutex<Option<Interrupted>>> = Arc::default();
        let ended_flag = Arc::clone(&shutting_down);
        let ended_closing = Arc::clone(&closing);
        let ended_notify = Arc::clone(&notify);
        let held_notify = Arc::clone(&notify);
        let ended_state = Arc::clone(&state);
        let ended_interrupted = Arc::clone(&interrupted);
        let ended_watch = Arc::clone(&watch);
        tokio::spawn(async move {
            spirc_task.await;
            let shut_down = ended_flag.load(std::sync::atomic::Ordering::SeqCst);
            if ended_closing.load(std::sync::atomic::Ordering::SeqCst) {
                // The player and its state went on to another engine, which
                // owns them now: this session's end is no news to them.
                return;
            }
            {
                let mut current = ended_state.lock().unwrap_or_else(|p| p.into_inner());
                // Kept before the state is marked stopped, so a reconnect
                // knows what to pick up.
                let watch = lock(&ended_watch);
                *ended_interrupted.lock().unwrap_or_else(|p| p.into_inner()) =
                    watch.pickup(&current);
                session_ended(&mut current, shut_down, watch.loading.is_some());
                drop(watch);
                ended_notify(EngineEvent::State(current.clone()));
            }
            if !shut_down {
                ended_notify(EngineEvent::SessionEnded);
            }
        });

        Ok(Self {
            player,
            spirc: Arc::new(spirc),
            session,
            mixer,
            state,
            interrupted,
            shutting_down,
            closing,
            audio,
            carrying: std::sync::atomic::AtomicBool::new(carrying),
            watch,
            notify: held_notify,
        })
    }

    /// A new player, with the mixer, output and state it plays through.
    fn start_player(
        config: &EngineConfig,
        session: &Session,
        notify: &Notify,
    ) -> Result<KeptPlayer> {
        let player_config = PlayerConfig {
            bitrate: config.bitrate(),
            gapless: config.gapless,
            normalisation: config.normalisation,
            normalisation_type: NormalisationType::Auto,
            position_update_interval: Some(Duration::from_secs(1)),
            ..PlayerConfig::default()
        };

        let mixer_builder =
            mixer::find(Some("softvol")).ok_or_else(|| anyhow!("soft volume mixer missing"))?;
        // librespot's default curve spans 60 dB logarithmically, which puts
        // half the slider below -30 dB and every level anyone wants in its
        // top quarter. The cubic curve reaches -16 dB at the middle and -7 dB
        // at three quarters, spreading the useful range across the slider.
        let mixer = mixer_builder(MixerConfig {
            volume_ctrl: VolumeCtrl::Cubic(VolumeCtrl::DEFAULT_DB_RANGE),
            ..MixerConfig::default()
        })
        .context("unable to create the mixer")?;

        let state = Arc::new(Mutex::new(LocalState {
            volume: config.initial_volume,
            ..LocalState::default()
        }));
        let audio = AudioControl::new();
        let (sink_builder, volume) = sink_builder(
            config,
            Arc::clone(&state),
            Arc::clone(notify),
            &mixer,
            Arc::clone(&audio),
        );
        let player = Player::new(player_config, session.clone(), volume, sink_builder);
        let events = player.get_player_event_channel();
        let watch = Arc::default();
        tokio::spawn(run_events(
            events,
            Arc::clone(&state),
            Arc::clone(notify),
            Arc::clone(&audio),
            Arc::clone(&watch),
        ));
        Ok(KeptPlayer {
            player,
            mixer,
            state,
            audio,
            watch,
        })
    }

    /// The player and what it plays through, for the engine that replaces
    /// this one after its session dropped. Nothing stops it: the song plays
    /// on until the next engine takes it over or [`KeptPlayer::stop`].
    pub fn keep_player(&self) -> KeptPlayer {
        KeptPlayer {
            player: Arc::clone(&self.player),
            mixer: Arc::clone(&self.mixer),
            state: Arc::clone(&self.state),
            audio: Arc::clone(&self.audio),
            watch: Arc::clone(&self.watch),
        }
    }

    /// Whether the song stopped arriving and waits to be loaded again
    /// through a new session.
    pub fn stalled(&self) -> bool {
        lock(&self.watch).stalled
    }

    /// The stalled song could not be picked up again: it is stopped, and
    /// shown so, and the player's events count as news again.
    pub fn abandon_reload(&self) {
        let snapshot = {
            let mut state = lock(&self.state);
            let mut watch = lock(&self.watch);
            if watch.reloading.take().is_none() {
                return;
            }
            watch.stalled = false;
            watch.loading = None;
            state.playback = Playback::Stopped;
            state.loading = false;
            state.loading_uri = None;
            state.position_at = None;
            state.clone()
        };
        (self.notify)(EngineEvent::State(snapshot));
    }

    /// Ends the session as a dropped connection would, so the reconnect
    /// that follows keeps the queue and the player (#999). Spirc notices an
    /// ended session only when something wakes it, and a stalled player
    /// sends nothing: an activation, ignored while this device is active,
    /// wakes it.
    pub fn end_stalled_session(&self) {
        self.session.shutdown();
        let _ = self.spirc.activate();
    }

    /// Whether the player still plays only what a dropped session left it:
    /// nothing has been loaded or picked up through this engine yet.
    pub fn carrying(&self) -> bool {
        self.carrying.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn stop_carrying(&self) {
        self.carrying
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Playback state to resume after replacing this engine.
    pub fn interrupted(&self) -> Option<Interrupted> {
        let ended = self
            .interrupted
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        ended.or_else(|| {
            let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            lock(&self.watch).pickup(&state)
        })
    }

    /// Applies a level set here to the mixer and the state at once, so the
    /// engine is heard at it from now on.
    fn note_volume(&self, volume: u16) -> Result<()> {
        self.mixer.set_volume(volume);
        lock(&self.state).volume = volume;
        self.spirc.set_volume(volume)?;
        Ok(())
    }

    pub fn state(&self) -> LocalState {
        lock(&self.state).clone()
    }

    /// The upcoming tracks, as URIs.
    pub fn next_tracks(&self) -> Vec<String> {
        self.spirc.watch_queue_list().borrow().next_tracks.clone()
    }

    /// The streaming session, for reads that need no Web API quota.
    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn shutdown(&self) {
        self.shutting_down
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = self.spirc.shutdown();
        self.player.stop();
    }

    /// Ends the session but leaves the player playing, for an engine that
    /// is not kept while the song it carries is (#268).
    pub fn close_session(&self) {
        self.closing
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = self.spirc.shutdown();
    }

    pub fn resume_point(&self) -> Option<PlaybackResume> {
        if let Some(snapshot) = self.spirc.disconnected_playback() {
            return Some(PlaybackResume::Session(snapshot));
        }
        self.interrupted().map(|interrupted| {
            PlaybackResume::Track(LoadSpec {
                uris: vec![interrupted.uri],
                position_ms: interrupted.position_ms,
                play: interrupted.playing,
                ..LoadSpec::default()
            })
        })
    }

    pub fn resume(&self, resume: PlaybackResume) -> Result<()> {
        // A carried song is picked up where it has got to, playing or
        // paused as it is now, not where the session dropped: the player
        // already has it, so the restore only lines its decoder up.
        let now = self.carrying().then(|| self.keep_player().now()).flatten();
        self.stop_carrying();
        if lock(&self.watch).begin_reload(std::time::Instant::now()) {
            // The song stopped arriving through the old session's
            // connection, and what it fetched stays tied to it: stopped,
            // the pickup loads it again through this session, from where it
            // got to (#999).
            self.player.stop();
        }
        match resume_from(resume, now.as_ref()) {
            PlaybackResume::Session(snapshot) => {
                self.spirc.restore_playback(snapshot).map_err(Into::into)
            }
            PlaybackResume::Track(spec) => self.send_command(PlayerCommand::Load(spec)),
        }
    }

    pub fn command(&self, command: PlayerCommand) -> Result<()> {
        if matches!(command, PlayerCommand::Load(_) | PlayerCommand::Transfer) {
            // Something else chosen replaces the song a dropped session left.
            self.stop_carrying();
        }
        if command == PlayerCommand::Toggle {
            let held = {
                let mut state = lock(&self.state);
                let watch = lock(&self.watch);
                (watch.stalled || watch.reloading.is_some()).then(|| {
                    toggle_held(&mut state);
                    state.clone()
                })
            };
            if let Some(snapshot) = held {
                (self.notify)(EngineEvent::State(snapshot));
            }
        }
        let interrupts_audio = command_interrupts_audio(
            &self.state.lock().unwrap_or_else(|p| p.into_inner()),
            &command,
        );
        if interrupts_audio {
            self.audio.interrupt();
        }
        let result = self.send_command(command);
        if interrupts_audio && result.is_err() {
            self.audio.stopped();
        }
        result
    }

    fn send_command(&self, command: PlayerCommand) -> Result<()> {
        let spirc = &self.spirc;
        match command {
            PlayerCommand::Toggle => spirc.play_pause()?,
            PlayerCommand::Next => spirc.next()?,
            PlayerCommand::Previous => spirc.prev()?,
            PlayerCommand::AddToQueue(uri) => spirc.add_to_queue(SpotifyUri::from_uri(&uri)?)?,
            PlayerCommand::Seek(position_ms) => spirc.set_position_ms(position_ms)?,
            PlayerCommand::Volume(volume) => self.note_volume(volume)?,
            PlayerCommand::Shuffle(enabled) => spirc.shuffle(enabled)?,
            PlayerCommand::Repeat(mode) => match mode {
                RepeatMode::Off => {
                    spirc.repeat_track(false)?;
                    spirc.repeat(false)?;
                }
                RepeatMode::Context => {
                    spirc.repeat_track(false)?;
                    spirc.repeat(true)?;
                }
                RepeatMode::Track => {
                    spirc.repeat(false)?;
                    spirc.repeat_track(true)?;
                }
            },
            PlayerCommand::Transfer => spirc.transfer(None)?,
            PlayerCommand::Load(spec) => {
                let playing_track = spec
                    .offset_uri
                    .clone()
                    .map(PlayingTrack::Uri)
                    .or_else(|| spec.offset_index.map(PlayingTrack::Index));
                // A load resets librespot's options, including repeat. Pass
                // the user's preference even when shuffle is off.
                let repeat = self.state.lock().unwrap_or_else(|p| p.into_inner()).repeat;
                let context_options = Some(spec.context_options(repeat));
                let options = LoadRequestOptions {
                    start_playing: spec.play,
                    seek_to: spec.position_ms,
                    playing_track,
                    context_options,
                };
                let request = if let Some(context) = spec.context_uri {
                    LoadRequest::from_context_uri(context, options)
                } else if !spec.uris.is_empty() {
                    LoadRequest::from_tracks(spec.uris, options)
                } else {
                    anyhow::bail!("nothing to play");
                };
                spirc.activate()?;
                spirc.load(request)?;
            }
        }
        Ok(())
    }
}

/// What to pick up: `resume` as it was when the session dropped, or where a
/// song the player carried through the reconnect is `now`.
fn resume_from(resume: PlaybackResume, now: Option<&Interrupted>) -> PlaybackResume {
    let Some(now) = now else {
        return resume;
    };
    match resume {
        PlaybackResume::Session(snapshot) => {
            PlaybackResume::Session(Arc::new(snapshot.at_position(now.position_ms, now.playing)))
        }
        PlaybackResume::Track(mut spec) => {
            if spec.uris.first() == Some(&now.uri) {
                spec.position_ms = now.position_ms;
                spec.play = now.playing;
            }
            PlaybackResume::Track(spec)
        }
    }
}

/// The session is gone. librespot's player does not stop with it, so a
/// song playing or paused stays as it is until the next session takes it
/// over or the player is stopped (#268); a shutdown asked for stops it. A
/// song loading whose track is `load_known` stays loading too: the next
/// session loads it, and showing it stopped in between would flicker.
fn session_ended(state: &mut LocalState, shut_down: bool, load_known: bool) {
    state.connected = false;
    let kept = match state.playback {
        Playback::Playing | Playback::Paused => true,
        Playback::Loading => load_known,
        Playback::Stopped => false,
    };
    if shut_down || !kept {
        state.playback = Playback::Stopped;
        state.loading = false;
        state.loading_uri = None;
        state.position_at = None;
    }
}

fn command_interrupts_audio(state: &LocalState, command: &PlayerCommand) -> bool {
    state.playback == Playback::Playing
        && matches!(
            command,
            PlayerCommand::Next | PlayerCommand::Previous | PlayerCommand::Load(_)
        )
}

type SinkAndVolume = (
    Box<dyn FnOnce() -> Box<dyn Sink> + Send>,
    Box<dyn VolumeGetter + Send>,
);

/// Builds the PulseAudio sink. librespot applies the soft volume itself.
fn sink_builder(
    config: &EngineConfig,
    state: Arc<Mutex<LocalState>>,
    notify: Notify,
    mixer: &Arc<dyn Mixer>,
    audio: Arc<AudioControl>,
) -> SinkAndVolume {
    let buffer_ms = config.buffer_ms;
    let report: ErrorHook = Arc::new(move |message: String| {
        let snapshot = {
            let mut current = lock(&state);
            current.error = Some(message);
            current.clone()
        };
        notify(EngineEvent::State(snapshot));
    });
    (
        Box::new(move || Box::new(PulseSink::new(report, buffer_ms, audio)) as Box<dyn Sink>),
        mixer.get_soft_volume(),
    )
}

async fn run_events(
    mut events: tokio::sync::mpsc::UnboundedReceiver<PlayerEvent>,
    state: Arc<Mutex<LocalState>>,
    notify: Notify,
    audio: Arc<AudioControl>,
    watch: Arc<Mutex<Watch>>,
) {
    let mut play_request_id = None;
    loop {
        // Only a player that plays or loads is watched: an idle one costs
        // no timer.
        let armed = watched(&lock(&state));
        let event = tokio::select! {
            event = events.recv() => match event {
                Some(event) => event,
                None => break,
            },
            _ = tokio::time::sleep(WATCH_EVERY), if armed => {
                let excused = {
                    let watch = lock(&watch);
                    audio.output_busy()
                        || watch
                            .session
                            .as_ref()
                            .is_some_and(|session| session.audio_key().is_backing_off())
                };
                let stalled = {
                    let mut current = lock(&state);
                    lock(&watch)
                        .check(&mut current, tokio::time::Instant::now().into_std(), excused)
                        .then(|| current.clone())
                };
                if let Some(snapshot) = stalled {
                    log::warn!(
                        "local playback stalled: nothing from the player for {} s",
                        STALL_AFTER.as_secs()
                    );
                    notify(EngineEvent::State(snapshot));
                    notify(EngineEvent::Stalled);
                }
                continue;
            }
        };
        if let PlayerEvent::PlayRequestIdChanged {
            play_request_id: next,
        } = &event
        {
            play_request_id = Some(*next);
            lock(&watch).request = Some(*next);
            continue;
        }
        if let (Some(current), Some(incoming)) = (play_request_id, event.get_play_request_id())
            && current != incoming
        {
            continue;
        }
        audio.handle_player_event(&event);
        let (snapshot, stalled) = {
            let mut current = lock(&state);
            let seen =
                lock(&watch).observe(&event, &mut current, tokio::time::Instant::now().into_std());
            match seen {
                Seen::Apply => (
                    apply_event(&mut current, event).then(|| current.clone()),
                    false,
                ),
                Seen::Ignore => (None, false),
                Seen::Stalled => (Some(current.clone()), true),
            }
        };
        if let Some(snapshot) = snapshot {
            notify(EngineEvent::State(snapshot));
        }
        if stalled {
            log::warn!(
                "local playback stalled: the song failed to load while the session was down"
            );
            notify(EngineEvent::Stalled);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

/// How often a playing or loading player is looked at for silence.
const WATCH_EVERY: Duration = Duration::from_millis(250);

/// How long a playing song or a load may go without a word from the player
/// before its connection is taken for stalled (#999, #763). A playing song
/// reports where it is every second. When its audio stops arriving, the
/// player plays out what it has, then waits for more, and librespot gives
/// up after 8 seconds without any data and skips the song, marking it
/// unavailable. This comes just before, while the song is still the one
/// Spotify's playback state names, so the reconnect picks that song up. A
/// rebuffer, a seek or a first load on a slow network that is quiet for
/// less is left alone. librespot does not say when data arrives, so that
/// cannot be asked directly.
const STALL_AFTER: Duration = Duration::from_secs(7);

/// Whether the player plays or loads, so that its silence means something.
fn watched(state: &LocalState) -> bool {
    matches!(state.playback, Playback::Playing | Playback::Loading) || state.loading
}

/// Follows the player's events for signs that its audio stopped arriving,
/// and for a stalled song being loaded again through a new session.
#[derive(Default)]
struct Watch {
    /// When the player last said anything while it played or loaded.
    heard_at: Option<Instant>,
    /// The play request the player's events belong to now.
    request: Option<u64>,
    /// The track being loaded and where it starts, until it plays. The
    /// interface still shows the song before it.
    loading: Option<(String, u32)>,
    /// The audio stopped arriving: the next session loads the song again.
    stalled: bool,
    /// The stalled song was stopped to be loaded again. What its own play
    /// request says on the way out (unavailable, ended, and the one stop
    /// asked for) is not news; anything from another request is.
    reloading: Option<Reload>,
    /// The play request the last reload replaced, until audio has played
    /// through a later one.
    reloaded_from: Option<u64>,
    /// Audio played after the last reload: that recovery worked.
    recovered: bool,
    /// The session the player loads through, whose audio-key back-off is
    /// a wait of its own, not a stall.
    session: Option<Session>,
}

#[derive(Debug, PartialEq, Eq)]
struct Reload {
    request: Option<u64>,
    stop_pending: bool,
}

/// What to do with a player event.
#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Apply,
    Ignore,
    /// The song failed to load because the session was gone: shown as
    /// waiting for it, not as unavailable.
    Stalled,
}

impl Watch {
    fn observe(&mut self, event: &PlayerEvent, state: &mut LocalState, now: Instant) -> Seen {
        self.heard_at = Some(now);
        if let Some(reload) = &mut self.reloading
            && event.get_play_request_id() == reload.request
        {
            match event {
                PlayerEvent::Stopped { .. } if std::mem::take(&mut reload.stop_pending) => {
                    return Seen::Ignore;
                }
                PlayerEvent::Unavailable { .. } | PlayerEvent::EndOfTrack { .. } => {
                    return Seen::Ignore;
                }
                _ => {}
            }
        }
        match event {
            PlayerEvent::Loading {
                track_id,
                position_ms,
                ..
            } => {
                self.loading = Some((track_id.to_uri(), *position_ms));
                self.stalled = false;
                self.reloading = None;
            }
            PlayerEvent::Playing { .. } | PlayerEvent::Paused { .. } => {
                self.loading = None;
                self.stalled = false;
                self.reloading = None;
            }
            PlayerEvent::PositionChanged {
                play_request_id, ..
            } if self.reloaded_from.is_some() && self.reloaded_from != Some(*play_request_id) => {
                // Sound came through the reload, not just its start.
                self.reloaded_from = None;
                self.recovered = true;
                self.stalled = false;
            }
            PlayerEvent::PositionChanged { .. }
            | PlayerEvent::PositionCorrection { .. }
            | PlayerEvent::Seeked { .. } => {
                // The audio came after all.
                if std::mem::take(&mut self.stalled) && self.loading.is_none() {
                    state.loading = false;
                }
            }
            PlayerEvent::Stopped { .. } => {
                self.loading = None;
                self.stalled = false;
                self.reloading = None;
            }
            // Already held for the next session: what the load says now is
            // the dead connection talking.
            PlayerEvent::Unavailable { .. } if self.stalled => return Seen::Ignore,
            PlayerEvent::Unavailable { track_id, .. } if !state.connected => {
                // The session dropped under the load: what failed is the
                // connection, and the next session loads the song again.
                // A song after it, prepared ahead, is prepared again.
                let uri = track_id.to_uri();
                if self
                    .loading
                    .as_ref()
                    .is_some_and(|(loading, _)| *loading == uri)
                {
                    self.stalled = true;
                    freeze(state);
                    return Seen::Stalled;
                }
                return Seen::Ignore;
            }
            _ => {}
        }
        Seen::Apply
    }

    /// Whether the player has been quiet for so long while it played or
    /// loaded that its audio has stopped arriving. Then the song holds
    /// where it got to, shown loading, until the next session picks it up.
    /// A quiet player is `excused` while it waits on something other than
    /// the network: the audio output opening or full, or an audio key
    /// held back after Spotify refused one.
    fn check(&mut self, state: &mut LocalState, now: Instant, excused: bool) -> bool {
        if !watched(state) {
            self.heard_at = None;
            return false;
        }
        if excused {
            self.heard_at = Some(now);
            return false;
        }
        let heard_at = *self.heard_at.get_or_insert(now);
        if self.stalled || now.duration_since(heard_at) < STALL_AFTER {
            return false;
        }
        self.stalled = true;
        freeze(state);
        true
    }

    /// The pickup of a stalled song is about to load it again: true when
    /// the player must stop it first. Its timer starts over.
    fn begin_reload(&mut self, now: Instant) -> bool {
        if !std::mem::take(&mut self.stalled) {
            return false;
        }
        self.reloading = Some(Reload {
            request: self.request,
            stop_pending: true,
        });
        self.reloaded_from = self.request;
        self.recovered = false;
        self.heard_at = Some(now);
        true
    }

    /// The song to pick up after a reconnect: the one being loaded, even
    /// though the interface still shows the one before it, or the one
    /// playing or paused.
    fn pickup(&self, state: &LocalState) -> Option<Interrupted> {
        match &self.loading {
            Some((uri, position_ms)) if state.playback != Playback::Stopped => Some(Interrupted {
                uri: uri.clone(),
                position_ms: *position_ms,
                playing: matches!(state.playback, Playback::Playing | Playback::Loading),
            }),
            _ => state.interrupted(),
        }
    }
}

/// Holds a stalled song where its audio got to: the position stops at the
/// last one the player reported, and the song shows as loading.
fn freeze(state: &mut LocalState) {
    state.position_at = None;
    state.loading = true;
}

/// Pause or play pressed while the song is held for the next session: shown
/// at once, as the pause Spirc takes is, since the player is stuck and says
/// nothing. The pickup then keeps it (#999).
fn toggle_held(state: &mut LocalState) {
    state.playback = match state.playback {
        Playback::Playing | Playback::Loading => Playback::Paused,
        Playback::Paused => Playback::Playing,
        Playback::Stopped => return,
    };
    state.position_at = None;
}

fn set<T: PartialEq>(target: &mut T, value: T) -> bool {
    if *target == value {
        false
    } else {
        *target = value;
        true
    }
}

/// Reports a replay's start position as a seek, once.
fn start_replay(state: &mut LocalState) -> bool {
    if std::mem::take(&mut state.replay_pending) {
        state.seek_sequence = state.seek_sequence.wrapping_add(1);
        true
    } else {
        false
    }
}

fn apply_event(state: &mut LocalState, event: PlayerEvent) -> bool {
    match event {
        PlayerEvent::Stopped { .. } => {
            let mut changed = set(&mut state.playback, Playback::Stopped);
            changed |= set(&mut state.loading, false);
            changed |= set(&mut state.loading_uri, None);
            changed |= set(&mut state.position_ms, 0);
            changed |= set(&mut state.position_at, None);
            changed
        }
        PlayerEvent::Loading {
            track_id,
            position_ms,
            ..
        } => {
            let mut changed = if state.playback == Playback::Stopped {
                set(&mut state.playback, Playback::Loading)
            } else {
                false
            };
            changed |= set(&mut state.loading, true);
            changed |= set(&mut state.loading_uri, Some(track_id.to_uri()));
            changed |= set(&mut state.position_ms, position_ms);
            changed |= set(&mut state.position_at, None);
            changed |= set(&mut state.error, None);
            changed
        }
        PlayerEvent::Playing { position_ms, .. } => {
            set(&mut state.playback, Playback::Playing);
            set(&mut state.position_ms, position_ms);
            state.position_at = Some(Instant::now());
            state.loading = false;
            state.loading_uri = None;
            start_replay(state);
            true
        }
        PlayerEvent::Paused { position_ms, .. } => {
            let mut changed = set(&mut state.playback, Playback::Paused);
            changed |= set(&mut state.loading, false);
            changed |= set(&mut state.loading_uri, None);
            changed |= set(&mut state.position_ms, position_ms);
            changed |= set(&mut state.position_at, None);
            changed | start_replay(state)
        }
        PlayerEvent::PositionCorrection { position_ms, .. }
        | PlayerEvent::PositionChanged { position_ms, .. } => {
            state.position_ms = position_ms;
            if state.playback == Playback::Playing {
                state.position_at = Some(Instant::now());
            }
            true
        }
        PlayerEvent::Seeked { position_ms, .. } => {
            state.position_ms = position_ms;
            if state.playback == Playback::Playing {
                state.position_at = Some(Instant::now());
            }
            state.seek_sequence = state.seek_sequence.wrapping_add(1);
            true
        }
        PlayerEvent::TrackChanged { audio_item } => {
            let track = local_track(&audio_item);
            state.replay_pending = state
                .track
                .as_ref()
                .is_some_and(|previous| previous.uri == track.uri);
            state.track = Some(track);
            state.error = None;
            // librespot emits this when a loaded track starts, including a
            // repeat whose URI and metadata are identical to the previous play.
            state.track_sequence = state.track_sequence.wrapping_add(1);
            true
        }
        PlayerEvent::Unavailable { track_id, .. } => {
            // A failed load never reaches Playing, so nothing else would
            // turn the spinner off.
            let mut changed = set(
                &mut state.error,
                Some(format!(
                    "This item isn't available: {}",
                    track_id.to_uri()
                )),
            );
            changed |= set(&mut state.loading, false);
            changed |= set(&mut state.loading_uri, None);
            changed
        }
        PlayerEvent::AudioKeyUnavailable { .. } => {
            let mut changed = set(&mut state.error, Some(AUDIO_KEY_REFUSED.into()));
            changed |= set(&mut state.loading, false);
            changed |= set(&mut state.loading_uri, None);
            changed
        }
        PlayerEvent::VolumeChanged { volume } => set(&mut state.volume, volume),
        PlayerEvent::SessionConnected { user_name, .. } => {
            let mut changed = set(&mut state.connected, true);
            changed |= set(&mut state.username, user_name);
            changed
        }
        // In librespot this event means the Connect device became inactive,
        // usually because another device took over. The engine session is
        // still alive, and `Load` activates it again before starting a track.
        PlayerEvent::SessionDisconnected { .. } => set(&mut state.active_client, String::new()),
        PlayerEvent::SessionClientChanged { client_name, .. } => {
            set(&mut state.active_client, client_name)
        }
        PlayerEvent::ShuffleChanged { shuffle } => set(&mut state.shuffle, shuffle),
        PlayerEvent::RepeatChanged { context, track } => {
            let mode = if track {
                RepeatMode::Track
            } else if context {
                RepeatMode::Context
            } else {
                RepeatMode::Off
            };
            set(&mut state.repeat, mode)
        }
        PlayerEvent::Preloading { .. }
        | PlayerEvent::TimeToPreloadNextTrack { .. }
        | PlayerEvent::EndOfTrack { .. }
        | PlayerEvent::PlayRequestIdChanged { .. }
        | PlayerEvent::AutoPlayChanged { .. }
        | PlayerEvent::FilterExplicitContentChanged { .. }
        // Only sent when `ConnectConfig::emit_set_queue_events` asks for it.
        | PlayerEvent::SetQueue { .. } => false,
    }
}

fn local_track(item: &AudioItem) -> LocalTrack {
    let (artists, album, is_episode) = match &item.unique_fields {
        UniqueFields::Track { artists, album, .. } => (
            artists.iter().map(|artist| artist.name.clone()).collect(),
            album.clone(),
            false,
        ),
        UniqueFields::Episode { show_name, .. } => {
            (vec![show_name.clone()], show_name.clone(), true)
        }
        UniqueFields::Local { artists, album, .. } => (
            artists.iter().cloned().collect(),
            album.clone().unwrap_or_default(),
            false,
        ),
    };
    let mut covers: Vec<_> = item.covers.iter().collect();
    covers.sort_by_key(|cover| std::cmp::Reverse(cover.width));
    let art_url = covers.first().map(|cover| cover.url.clone());
    let art_small_url = covers
        .iter()
        .rev()
        .find(|cover| cover.width >= 64)
        .or(covers.last())
        .map(|cover| cover.url.clone());
    LocalTrack {
        uri: item.uri.clone(),
        title: item.name.clone(),
        artists,
        album,
        art_url,
        art_small_url,
        duration_ms: item.duration_ms,
        is_episode,
    }
}
