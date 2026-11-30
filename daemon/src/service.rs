//! The D-Bus services: `org.asteroidos.Jukebox1` for the app, and MPRIS for
//! whatever else controls music.

use std::{collections::HashMap, sync::Arc};

use serde::Serialize;
use serde_json::{Value, json};
use zbus::{
    Connection, fdo, interface,
    object_server::SignalEmitter,
    zvariant::{self, ObjectPath, OwnedValue},
};

use crate::{
    hub::{Hub, Login, Shown},
    library::Row,
    reads,
    soloist::Repeat,
};

pub const NAME: &str = "org.asteroidos.Jukebox";
const MPRIS_NAME: &str = "org.mpris.MediaPlayer2.jukebox";
const PATH: &str = "/org/asteroidos/Jukebox";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const PAGE_MAX: u32 = 100;
const QUEUE_ROWS: usize = 30;

fn failed(error: anyhow::Error) -> fdo::Error {
    log::info!("{error:#}");
    fdo::Error::Failed(format!("{error:#}"))
}

fn rows(value: anyhow::Result<impl Serialize>) -> fdo::Result<String> {
    let value = value.map_err(failed)?;
    serde_json::to_string(&value).map_err(|error| fdo::Error::Failed(error.to_string()))
}

pub struct Jukebox(Arc<Hub>);

/// Answers are JSON: the QML side reads them with one call.
#[interface(name = "org.asteroidos.Jukebox1")]
impl Jukebox {
    /// Asked now and then, also keeps the daemon from leaving while the app is
    /// open.
    fn get_state(&self) -> String {
        self.0.touch();
        self.0.state_json()
    }

    async fn library(&self) -> fdo::Result<String> {
        self.0.touch();
        let answer = self.0.library.playlists().await;
        self.0.refresh();
        rows(answer)
    }

    /// Announces the watch until somebody chooses it in a Spotify app. The music
    /// stops for that.
    fn sign_in(&self) {
        self.0.start_sign_in();
    }

    /// The sign-in ends soon after this is no longer called.
    fn keep_sign_in(&self) {
        self.0.keep_sign_in();
    }

    fn cancel_sign_in(&self) {
        self.0.end_sign_in();
    }

    /// Announces the library for pairing in a Spotify app.
    fn connect_library(&self) {
        self.0.connect_library();
    }

    fn keep_library(&self) {
        self.0.touch();
        self.0.library.keep_announced();
    }

    fn cancel_library(&self) {
        self.0.library.cancel();
    }

    async fn forget_library(&self) {
        self.0.forget_library().await;
    }

    async fn tracks(&self, list: &str, offset: u32, limit: u32) -> fdo::Result<String> {
        self.0.touch();
        let limit = limit.clamp(1, PAGE_MAX);
        let answer = if list == "liked" {
            self.0.library.liked_page(offset, limit).await
        } else if reads::is_playlist(list) {
            self.0.library.playlist(list, offset, limit).await
        } else {
            return Err(fdo::Error::InvalidArgs(format!("not a list: {list}")));
        };
        self.0.refresh();
        rows(answer)
    }

    async fn queue(&self) -> fdo::Result<String> {
        rows(self.0.queue(QUEUE_ROWS).await)
    }

    /// Plays a list from one of its rows; an empty track with index -1 plays
    /// it from the start.
    async fn play(&self, list: &str, track: &str, index: i32) -> fdo::Result<()> {
        let row = if list == "liked" {
            // Spotify may keep these in another order than the rows shown, so
            // the song is named instead of counted.
            reads::playable(track).map(|_| Row::Track(track.to_string()))
        } else if reads::is_playlist(list) {
            u32::try_from(index).ok().map(Row::Index)
        } else {
            return Err(fdo::Error::InvalidArgs(format!("not a list: {list}")));
        };
        self.0.play(list, track, row).await.map_err(failed)
    }

    async fn toggle(&self) -> fdo::Result<()> {
        self.0.toggle().await.map_err(failed)
    }

    async fn next(&self) -> fdo::Result<()> {
        send(&self.0, json!({"command": "skip_next"})).await
    }

    async fn previous(&self) -> fdo::Result<()> {
        send(&self.0, json!({"command": "skip_prev"})).await
    }

    async fn seek(&self, position_ms: u32) -> fdo::Result<()> {
        send(&self.0, seek(position_ms)).await
    }

    async fn set_volume(&self, percent: u32) -> fdo::Result<()> {
        send(&self.0, volume(percent)).await
    }

    async fn toggle_shuffle(&self) -> fdo::Result<()> {
        self.0.toggle_shuffle().await.map_err(failed)
    }

    async fn next_repeat(&self) -> fdo::Result<()> {
        self.0.next_repeat().await.map_err(failed)
    }

    async fn add_to_queue(&self, uri: &str) -> fdo::Result<()> {
        if reads::playable(uri).is_none() {
            return Err(fdo::Error::InvalidArgs(format!("not a song: {uri}")));
        }
        send(&self.0, json!({"command": "add_to_queue", "uri": uri})).await
    }

    /// Takes the music over from the device that plays it.
    async fn transfer_here(&self) -> fdo::Result<()> {
        send(&self.0, json!({"command": "activate"})).await
    }

    #[zbus(signal)]
    async fn state_changed(emitter: &SignalEmitter<'_>, state: &str) -> zbus::Result<()>;
}

async fn send(hub: &Hub, body: Value) -> fdo::Result<()> {
    hub.send(body).await.map(drop).map_err(failed)
}

fn seek(position_ms: u32) -> Value {
    json!({"command": "seek", "position_ms": position_ms})
}

fn volume(percent: u32) -> Value {
    json!({"command": "set_volume", "volume": percent.min(100)})
}

struct Root;

#[interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {}
    fn quit(&self) {}

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn can_raise(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn identity(&self) -> &str {
        "Jukebox"
    }
    #[zbus(property)]
    fn desktop_entry(&self) -> &str {
        "asteroid-jukebox"
    }
    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }
    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Player(Arc<Hub>);

impl Player {
    fn shown(&self) -> Shown {
        self.0.watch().borrow().clone()
    }
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    async fn next(&self) -> fdo::Result<()> {
        send(&self.0, json!({"command": "skip_next"})).await
    }
    async fn previous(&self) -> fdo::Result<()> {
        send(&self.0, json!({"command": "skip_prev"})).await
    }
    async fn pause(&self) -> fdo::Result<()> {
        self.0.set_playing(false).await.map_err(failed)
    }
    async fn play(&self) -> fdo::Result<()> {
        self.0.set_playing(true).await.map_err(failed)
    }
    async fn play_pause(&self) -> fdo::Result<()> {
        self.0.toggle().await.map_err(failed)
    }
    async fn stop(&self) -> fdo::Result<()> {
        self.0.set_playing(false).await.map_err(failed)
    }
    async fn seek(&self, offset_us: i64) -> fdo::Result<()> {
        let target = i64::from(self.0.position_ms()) + offset_us / 1000;
        send(&self.0, seek(target.clamp(0, u32::MAX.into()) as u32)).await
    }
    async fn set_position(&self, track: ObjectPath<'_>, position_us: i64) -> fdo::Result<()> {
        let position = position_us / 1000;
        if track.as_str() != track_path(&self.shown().uri) || position < 0 {
            return Ok(());
        }
        send(&self.0, seek(position.min(u32::MAX.into()) as u32)).await
    }
    fn open_uri(&self, _uri: &str) -> fdo::Result<()> {
        Err(fdo::Error::NotSupported("OpenUri".into()))
    }

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position_us: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> &str {
        status(&self.shown())
    }
    #[zbus(property)]
    fn loop_status(&self) -> &str {
        match self.shown().repeat {
            "track" => "Track",
            "context" => "Playlist",
            _ => "None",
        }
    }
    #[zbus(property)]
    async fn set_loop_status(&self, value: &str) -> zbus::Result<()> {
        let mode = match value {
            "Track" => Repeat::Track,
            "Playlist" => Repeat::Context,
            _ => Repeat::Off,
        };
        Ok(self.0.set_repeat(mode).await.map_err(failed)?)
    }
    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn shuffle(&self) -> bool {
        self.shown().shuffle
    }
    #[zbus(property)]
    async fn set_shuffle(&self, value: bool) -> zbus::Result<()> {
        Ok(self.0.set_shuffle(value).await.map_err(failed)?)
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        metadata(&self.shown())
    }
    #[zbus(property)]
    fn volume(&self) -> f64 {
        f64::from(self.shown().volume) / 100.0
    }
    #[zbus(property)]
    async fn set_volume(&self, value: f64) -> zbus::Result<()> {
        let percent = (value.clamp(0.0, 1.0) * 100.0).round() as u32;
        Ok(send(&self.0, volume(percent)).await?)
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        i64::from(self.0.position_ms()) * 1000
    }
    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.shown().active
    }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.shown().active
    }
    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.shown().active
    }
    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.shown().active
    }
    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.shown().active
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn can_control(&self) -> bool {
        true
    }
}

fn status(shown: &Shown) -> &'static str {
    match (shown.active, shown.playing) {
        (true, true) => "Playing",
        (true, false) => "Paused",
        _ => "Stopped",
    }
}

fn track_path(uri: &str) -> String {
    if uri.is_empty() {
        return "/org/mpris/MediaPlayer2/TrackList/NoTrack".into();
    }
    let id: String = uri
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("/org/asteroidos/Jukebox/track/{id}")
}

fn metadata(shown: &Shown) -> HashMap<String, OwnedValue> {
    let mut map = HashMap::new();
    let mut put = |key: &str, value: zvariant::Value<'_>| {
        if let Ok(value) = value.try_to_owned() {
            map.insert(key.to_string(), value);
        }
    };
    if let Ok(path) = ObjectPath::try_from(track_path(&shown.uri)) {
        put("mpris:trackid", path.into());
    }
    if shown.uri.is_empty() {
        return map;
    }
    put("mpris:length", (i64::from(shown.duration_ms) * 1000).into());
    put("xesam:title", shown.title.as_str().into());
    put("xesam:album", shown.album.as_str().into());
    put("xesam:artist", vec![shown.artists.clone()].into());
    if !shown.art.is_empty() {
        put("mpris:artUrl", shown.art.as_str().into());
    }
    map
}

pub async fn serve(hub: &Arc<Hub>) -> zbus::Result<Connection> {
    zbus::connection::Builder::session()?
        .serve_at(PATH, Jukebox(Arc::clone(hub)))?
        .serve_at(MPRIS_PATH, Root)?
        .serve_at(MPRIS_PATH, Player(Arc::clone(hub)))?
        .name(NAME)?
        .name(MPRIS_NAME)?
        .build()
        .await
}

/// Tells the bus what changed, for as long as the daemon runs.
pub async fn announce(hub: Arc<Hub>, connection: Connection) -> zbus::Result<()> {
    let jukebox = connection
        .object_server()
        .interface::<_, Jukebox>(PATH)
        .await?;
    let player = connection
        .object_server()
        .interface::<_, Player>(MPRIS_PATH)
        .await?;
    let mut shown = hub.watch();
    let mut last = shown.borrow_and_update().clone();
    while shown.changed().await.is_ok() {
        let now = shown.borrow_and_update().clone();
        Jukebox::state_changed(jukebox.signal_emitter(), &hub.state_json()).await?;
        let emitter = player.signal_emitter();
        let iface = player.get().await;
        if status(&now) != status(&last) {
            iface.playback_status_changed(emitter).await?;
        }
        if metadata(&now) != metadata(&last) {
            iface.metadata_changed(emitter).await?;
        }
        if now.volume != last.volume {
            iface.volume_changed(emitter).await?;
        }
        if now.shuffle != last.shuffle {
            iface.shuffle_changed(emitter).await?;
        }
        if now.repeat != last.repeat {
            iface.loop_status_changed(emitter).await?;
        }
        if now.active != last.active {
            iface.can_play_changed(emitter).await?;
            iface.can_pause_changed(emitter).await?;
            iface.can_seek_changed(emitter).await?;
            iface.can_go_next_changed(emitter).await?;
            iface.can_go_previous_changed(emitter).await?;
        }
        if now.seeks != last.seeks {
            Player::seeked(emitter, i64::from(hub.position_ms()) * 1000).await?;
        }
        if now.login != last.login {
            log::info!("{}", describe(now.login));
        }
        last = now;
    }
    Ok(())
}

fn describe(login: Login) -> &'static str {
    match login {
        Login::Setup => "Soloist is not installed",
        Login::Expired => "Soloist has expired",
        Login::SignedOut => "signed out",
        Login::Pairing => "announced, waiting to be chosen in a Spotify app",
        Login::Unprotected => "cannot be kept out of the local network",
        Login::Connecting => "connecting",
        Login::Online => "online",
        Login::Offline => "offline",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_track_path_is_a_valid_object_path() {
        for uri in [
            "",
            "spotify:track:4uLU6hMCjMI75M1A2tKUQC",
            "spotify:local:a+b:c%20:d:1",
        ] {
            assert!(ObjectPath::try_from(track_path(uri)).is_ok(), "{uri}");
        }
    }

    #[test]
    fn metadata_names_the_song() {
        let shown = Shown {
            uri: "spotify:track:x".into(),
            title: "Song".into(),
            artists: "Someone".into(),
            duration_ms: 1500,
            ..Shown::default()
        };
        let map = metadata(&shown);
        assert_eq!(i64::try_from(&map["mpris:length"]).unwrap(), 1_500_000);
        assert!(!map.contains_key("mpris:artUrl"));
    }
}
