//! Spotify Soloist: the process, and its WebSocket API
//! (https://developer.spotify.com/documentation/soloist).

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow, bail};
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::{
    net::TcpStream,
    process::{Child, Command},
    sync::{mpsc, oneshot},
    time::{sleep, timeout},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

use crate::{
    clock,
    guard_exit::Exit,
    hub::{Hub, Login},
};

const START_LIMIT: Duration = Duration::from_secs(20);
/// The media level is there at once, or not at all.
const LEVEL_LIMIT: Duration = Duration::from_secs(1);
const ANSWER_LIMIT: Duration = Duration::from_secs(5);
/// After this a command counts as never answered.
const FORGET_LIMIT: Duration = Duration::from_secs(15);
/// A song that did not come back by then must not start by itself.
const RESUME_LIMIT: Duration = Duration::from_secs(45);
const FIRST_RETRY: Duration = Duration::from_secs(2);
const LAST_RETRY: Duration = Duration::from_secs(60);
const CACHE_MB: &str = "100";
/// How long a stored sign-in may take to come back before it counts as none.
const RESTORE_LIMIT: Duration = Duration::from_secs(10);
/// Somebody may have taken the rules away meanwhile.
const GUARD_CHECK: Duration = Duration::from_secs(30);
const GUARD_LIMIT: Duration = Duration::from_secs(10);
const OUTPUT_CHECK: Duration = Duration::from_secs(5);
/// The exit code of a build older than 90 days.
const EXPIRED: i32 = 10;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Where Soloist is. Spotify's program is not part of this package.
#[derive(Clone, Debug)]
pub struct Install {
    pub program: PathBuf,
    /// What starts it, see `guard.rs`.
    pub guard: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Idle,
    Playing,
    Paused,
    Buffering,
}

impl Status {
    fn of(text: &str) -> Self {
        match text {
            "playing" => Self::Playing,
            "paused" => Self::Paused,
            "buffering" => Self::Buffering,
            _ => Self::Idle,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Repeat {
    #[default]
    Off,
    Context,
    Track,
}

impl Repeat {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Context => "context",
            Self::Track => "track",
        }
    }

    fn of(text: &str) -> Self {
        match text {
            "context" => Self::Context,
            "track" => Self::Track,
            _ => Self::Off,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Context,
            Self::Context => Self::Track,
            Self::Track => Self::Off,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Item {
    pub uri: String,
    pub title: String,
    pub artists: String,
    pub album: String,
    pub art_url: Option<String>,
    pub duration_ms: u32,
}

impl Item {
    pub fn of(entity: &Value) -> Option<Self> {
        let uri = entity["uri"].as_str().filter(|uri| !uri.is_empty())?;
        let decorations = &entity["decorations"];
        let creators: Vec<&str> = decorations["creators"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|creator| name(&creator["entity"]))
            .collect();
        Some(Self {
            uri: uri.to_string(),
            title: name(entity).unwrap_or_default().to_string(),
            artists: creators.join(", "),
            album: name(&decorations["parent"]["entity"])
                .unwrap_or_default()
                .to_string(),
            art_url: cover(&decorations["visual_identity"]["cover"]),
            duration_ms: decorations["playback"]["duration_ms"]
                .as_u64()
                .and_then(|ms| u32::try_from(ms).ok())
                .unwrap_or_default(),
        })
    }
}

fn name(entity: &Value) -> Option<&str> {
    entity["decorations"]["identity"]["name"].as_str()
}

/// The smallest cover that fills the watch's screen, or the largest there is.
fn cover(covers: &Value) -> Option<String> {
    let find = |size: &str| {
        covers
            .as_array()?
            .iter()
            .find(|cover| cover["size"] == size)?["url"]
            .as_str()
            .map(str::to_string)
    };
    ["large", "xlarge", "default", "small"]
        .into_iter()
        .find_map(find)
}

/// What Soloist plays, put together from its events.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Playback {
    pub active: bool,
    pub status: Status,
    pub item: Option<Item>,
    pub volume: u8,
    pub shuffle: bool,
    pub repeat: Repeat,
    /// Counts the jumps of the position, which clients cannot foresee.
    pub jumps: u64,
    position_ms: u32,
    position_at: Option<Instant>,
}

impl Playback {
    pub fn position_ms(&self) -> u32 {
        let moved = self
            .position_at
            .map_or(0, |at| at.elapsed().as_millis() as u64);
        let position = u64::from(self.position_ms) + moved;
        let end = self
            .item
            .as_ref()
            .map_or(u32::MAX, |item| item.duration_ms.max(self.position_ms));
        position.min(u64::from(end)) as u32
    }

    /// Sound is coming out, or is about to.
    pub fn busy(&self) -> bool {
        self.active && matches!(self.status, Status::Playing | Status::Buffering)
    }

    /// Takes over an event; false when it is not about playback.
    pub fn apply(&mut self, event: &Value) -> bool {
        match event["type"].as_str().unwrap_or_default() {
            "playback_state" => {
                self.active = event["is_active"].as_bool().unwrap_or(self.active);
                self.status = Status::of(event["status"].as_str().unwrap_or_default());
                self.item = Item::of(&event["item"]);
                self.volume = percent(&event["volume"]).unwrap_or(self.volume);
                self.options(&event["options"]);
                self.position(&event["position"]);
            }
            "track_changed" => {
                self.item = Item::of(&event["item"]);
                self.position_ms = 0;
                self.position_at = self.position_at.map(|_| Instant::now());
            }
            "playback_changed" => {
                self.status = Status::of(event["status"].as_str().unwrap_or_default());
                if self.status != Status::Playing {
                    self.position_ms = self.position_ms();
                    self.position_at = None;
                }
            }
            "volume_changed" => self.volume = percent(&event["volume"]).unwrap_or(self.volume),
            "device_changed" => self.active = event["is_active"].as_bool().unwrap_or(self.active),
            "options_changed" => self.options(&event["options"]),
            "position_sync" => self.position(&event["position"]),
            "context_changed" | "queue_changed" => {}
            _ => return false,
        }
        true
    }

    fn options(&mut self, options: &Value) {
        if let Some(shuffle) = options["shuffle"].as_bool() {
            self.shuffle = shuffle;
        }
        if let Some(repeat) = options["repeat"].as_str() {
            self.repeat = Repeat::of(repeat);
        }
    }

    fn position(&mut self, position: &Value) {
        let Some(at) = position["position_ms"].as_u64() else {
            return;
        };
        // The event is a moment old. A clock that jumped, as a watch's does,
        // must not move the song.
        let late = position["timestamp_ms"]
            .as_u64()
            .map_or(0, |sent| now_ms().saturating_sub(sent));
        let moving = position["speed"].as_f64().unwrap_or_default() > 0.0;
        let late = if moving && late < 5_000 { late } else { 0 };
        let before = self.position_ms();
        self.position_ms = u32::try_from(at + late).unwrap_or(u32::MAX);
        self.position_at = moving.then(Instant::now);
        if before.abs_diff(self.position_ms) > 2_000 {
            self.jumps = self.jumps.wrapping_add(1);
        }
    }
}

fn percent(value: &Value) -> Option<u8> {
    value.as_u64().map(|volume| volume.min(100) as u8)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// The commands that bring about a repeat mode, in the documented order.
pub fn repeat_commands(mode: Repeat) -> [Value; 2] {
    let track = json!({"command": "set_repeat_track", "enabled": mode == Repeat::Track});
    let context = json!({"command": "set_repeat_context", "enabled": mode == Repeat::Context});
    match mode {
        Repeat::Track => [context, track],
        _ => [track, context],
    }
}

struct Request {
    body: Value,
    reply: oneshot::Sender<Result<Value>>,
}

/// A command that was sent, until it is answered.
struct Sent {
    body: Value,
    reply: Option<oneshot::Sender<Result<Value>>>,
    at: Instant,
}

/// Sends commands to whichever Soloist is running.
#[derive(Clone)]
pub struct Client(mpsc::UnboundedSender<Request>);

pub struct Requests(mpsc::UnboundedReceiver<Request>);

pub fn channel() -> (Client, Requests) {
    let (sender, receiver) = mpsc::unbounded_channel();
    (Client(sender), Requests(receiver))
}

impl Client {
    /// The answer of a query, or the acceptance of a command.
    pub async fn ask(&self, body: Value) -> Result<Value> {
        let (reply, answer) = oneshot::channel();
        self.0
            .send(Request { body, reply })
            .map_err(|_| anyhow!("The player is gone"))?;
        timeout(ANSWER_LIMIT, answer)
            .await
            .context("The player did not answer")?
            .context("The player is not running")?
    }
}

/// Whether `event` answers `body`.
fn answers(body: &Value, event: &Value) -> bool {
    let kind = event["type"].as_str().unwrap_or_default();
    match body["command"].as_str().unwrap_or_default() {
        "get_auth_state" => kind == "auth_state",
        "get_state" => kind == "playback_state",
        "get_queue" => kind == "queue_changed",
        command => kind == "command_result" && event["command"] == command,
    }
}

enum Ended {
    Expired,
    OutputReplaced,
    SignIn,
    Unprotected(String),
    Failed(anyhow::Error),
}

/// Runs Soloist for as long as the daemon runs.
pub async fn run(hub: Arc<Hub>, mut requests: Requests) {
    let mut wait = FIRST_RETRY;
    let mut resume: Option<Duration> = None;
    loop {
        if !hub.install.program.exists() {
            hub.set_login(Login::Setup, "");
            hub.end_sign_in();
            idle(&hub, &mut requests, LAST_RETRY / 4).await;
            continue;
        }
        let started = Instant::now();
        let ended = run_once(&hub, &mut requests, resume.take()).await;
        hub.set_resuming(false);
        match ended {
            Ended::SignIn => {
                hub.stopped(Login::Pairing, "");
                match sign_in(&hub, &mut requests).await {
                    Ok(None | Some(0)) => {}
                    Ok(Some(code)) => hub.sign_in_failed(format!("Soloist: {code}")),
                    Err(error) => hub.sign_in_failed(format!("{error:#}")),
                }
                hub.end_sign_in();
                continue;
            }
            Ended::Unprotected(reason) => {
                log::error!("Soloist must not run: {reason}");
                hub.stopped(Login::Unprotected, reason);
                // After the state, which lets no new one start.
                hub.end_sign_in();
                idle(&hub, &mut requests, LAST_RETRY / 4).await;
                continue;
            }
            Ended::OutputReplaced => {
                log::warn!("PulseAudio was restarted, and Soloist is too");
                resume = hub.busy().then(clock::now);
                hub.set_resuming(resume.is_some());
                hub.stopped(Login::Connecting, "");
                continue;
            }
            Ended::Expired => {
                log::warn!("this build of Soloist has expired");
                hub.stopped(Login::Expired, "");
                hub.end_sign_in();
                let old = modified(&hub.install.program);
                while modified(&hub.install.program) == old {
                    idle(&hub, &mut requests, LAST_RETRY).await;
                    hub.end_sign_in();
                }
                continue;
            }
            Ended::Failed(error) => {
                log::warn!("{error:#}");
                hub.stopped(Login::Offline, format!("{error:#}"));
            }
        }
        if started.elapsed() > LAST_RETRY {
            wait = FIRST_RETRY;
        }
        idle(&hub, &mut requests, wait).await;
        wait = (wait * 2).min(LAST_RETRY);
    }
}

fn modified(program: &Path) -> Option<SystemTime> {
    std::fs::metadata(program).ok()?.modified().ok()
}

/// Announces the watch on the local network: `--pair` ends by itself once
/// somebody is signed in, and is ended when the user's time for it is over.
async fn sign_in(hub: &Hub, requests: &mut Requests) -> Result<Option<i32>> {
    if !hub.may_sign_in() {
        return Ok(None);
    }
    let mut command = Command::new(&hub.install.program);
    command
        .args(["--pair", "--device-name", &hub.device, "--data-dir"])
        .arg(&hub.install.data)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let parent = std::process::id() as i32;
    // SAFETY: system calls only, as between fork and exec there must be.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().context("Soloist did not start")?;
    let over = hub.sign_in_over();
    tokio::pin!(over);
    loop {
        tokio::select! {
            exit = child.wait() => {
                let exit = exit?;
                if exit.success() {
                    hub.signed_in();
                }
                return Ok(exit.code());
            }
            () = &mut over => {
                stop(&mut child).await;
                return Ok(None);
            }
            Some(request) = requests.0.recv() => refuse(request),
        }
    }
}

fn refuse(request: Request) {
    let _ = request
        .reply
        .send(Err(anyhow!("The player is not running")));
}

/// Waits, refusing what is asked meanwhile.
async fn idle(hub: &Hub, requests: &mut Requests, wait: Duration) {
    let over = sleep(wait);
    tokio::pin!(over);
    loop {
        tokio::select! {
            () = &mut over => return,
            () = hub.sign_in_wanted() => return,
            Some(request) = requests.0.recv() => {
                refuse(request);
            }
        }
    }
}

/// Ends when the guard no longer holds, with the reason.
async fn guard_lost(guard: &Path) -> String {
    let mut ticks = clock::ticks(GUARD_CHECK);
    while ticks.recv().await.is_some() {
        let test = Command::new(guard)
            .arg("--test")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .status();
        match timeout(GUARD_LIMIT, test).await {
            Ok(Ok(status)) if status.success() => {}
            Ok(Ok(status)) => return reason(status.code()),
            Ok(Err(error)) => return error.to_string(),
            Err(_) => return "timeout".into(),
        }
    }
    "timer".into()
}

fn reason(code: Option<i32>) -> String {
    match code.and_then(Exit::of) {
        Some(exit) => exit.name().into(),
        None => "guard".into(),
    }
}

async fn run_once(hub: &Hub, requests: &mut Requests, resume: Option<Duration>) -> Ended {
    if hub.signing_in() {
        return Ended::SignIn;
    }
    hub.set_login(Login::Connecting, "");
    if !hub.install.guard.exists() {
        return Ended::Unprotected("guard".into());
    }
    let level = hub.media_level(LEVEL_LIMIT).await;
    let mut child = match start(&hub.install, &hub.device, level).await {
        Ok(child) => child,
        Err(error) => {
            log::warn!("{error:#}");
            return Ended::Unprotected("guard".into());
        }
    };
    let work = async {
        let port = port(&hub.install.data).await?;
        let (socket, _) = connect_async(format!("ws://127.0.0.1:{port}")).await?;
        serve(hub, socket, requests, resume).await
    };
    let error = tokio::select! {
        result = work => result.err().unwrap_or_else(|| anyhow!("The player closed its connection")),
        exit = child.wait() => return exited(exit),
        () = hub.sign_in_wanted() => {
            stop(&mut child).await;
            return Ended::SignIn;
        }
        reason = guard_lost(&hub.install.guard) => {
            stop(&mut child).await;
            return Ended::Unprotected(reason);
        }
        () = output_replaced(pulse_pid()) => {
            stop(&mut child).await;
            return Ended::OutputReplaced;
        }
    };
    // A crash drops the connection first: give the exit a moment to say so.
    match timeout(Duration::from_secs(1), child.wait()).await {
        Ok(exit) => exited(exit),
        Err(_) => {
            stop(&mut child).await;
            Ended::Failed(error)
        }
    }
}

fn exited(exit: std::io::Result<ExitStatus>) -> Ended {
    match exit {
        Ok(status) if status.code() == Some(EXPIRED) => Ended::Expired,
        Ok(status) if status.code().and_then(Exit::of).is_some() => {
            Ended::Unprotected(reason(status.code()))
        }
        Ok(status) => Ended::Failed(anyhow!("The player ended: {status}")),
        Err(error) => Ended::Failed(error.into()),
    }
}

async fn stop(child: &mut Child) {
    let _ = child.kill().await;
}

async fn start(install: &Install, device: &str, level: Option<u8>) -> Result<Child> {
    // Made by `Paths`, for its owner only.
    tokio::fs::create_dir_all(&install.cache).await?;
    for file in ["ws.addr", "ws.port"] {
        let _ = tokio::fs::remove_file(install.data.join(file)).await;
    }
    // The API key is in the data directory (`soloist setup-api-key`), never
    // among the arguments.
    let mut command = Command::new(&install.guard);
    command.arg(std::process::id().to_string());
    if let Some(level) = level {
        command.args(["--initial-volume", &level.to_string()]);
    }
    command
        .args(["--device-name", device, "--ws", "127.0.0.1:0"])
        .args(["--cache-size", CACHE_MB])
        .arg("--data-dir")
        .arg(&install.data)
        .arg("--cache-dir")
        .arg(&install.cache)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("Soloist did not start")
}

async fn port(data: &Path) -> Result<u16> {
    let found = async {
        loop {
            if let Ok(text) = tokio::fs::read_to_string(data.join("ws.port")).await
                && let Ok(port) = text.trim().parse::<u16>()
                && port != 0
            {
                return port;
            }
            sleep(Duration::from_millis(200)).await;
        }
    };
    timeout(START_LIMIT, found)
        .await
        .context("Soloist did not open its API")
}

fn pulse_pid() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default();
    Path::new(&runtime).join("pulse/pid")
}

/// Ends when another PulseAudio server takes the place of the one there was.
/// Soloist does not notice: it plays on, into nothing.
async fn output_replaced(pid_file: PathBuf) {
    let mut known: Option<String> = None;
    loop {
        // No file while no server runs, which is no news yet.
        if let Ok(now) = tokio::fs::read_to_string(&pid_file).await
            && !now.trim().is_empty()
        {
            match &known {
                Some(known) if *known != now => return,
                Some(_) => {}
                None => known = Some(now),
            }
        }
        sleep(OUTPUT_CHECK).await;
    }
}

async fn serve(
    hub: &Hub,
    mut socket: Socket,
    requests: &mut Requests,
    mut resume: Option<Duration>,
) -> Result<()> {
    let mut waiting: VecDeque<Sent> = VecDeque::new();
    let restored = sleep(RESTORE_LIMIT);
    tokio::pin!(restored);
    let mut restoring = true;
    loop {
        tokio::select! {
            () = &mut restored, if restoring => {
                restoring = false;
                resume = None;
                hub.set_resuming(false);
                own(&mut socket, &mut waiting, "get_auth_state").await?;
            }
            message = socket.next() => {
                let text = match message.context("The player closed its connection")?? {
                    Message::Text(text) => text,
                    Message::Close(_) => bail!("The player closed its connection"),
                    Message::Ping(_) => {
                        socket.flush().await?;
                        continue;
                    }
                    _ => continue,
                };
                let event: Value = match serde_json::from_str(&text) {
                    Ok(event) => event,
                    Err(error) => {
                        log::warn!("Soloist sent no JSON: {error}");
                        continue;
                    }
                };
                waiting.retain(|sent| sent.at.elapsed() < FORGET_LIMIT);
                if event["type"] == "error" {
                    let text = event["message"].as_str().unwrap_or("refused").to_string();
                    log::info!("Soloist: {text}");
                    if let Some(reply) = waiting.pop_front().and_then(|sent| sent.reply) {
                        let _ = reply.send(Err(anyhow!(text)));
                    }
                    continue;
                }
                if event["type"] == "auth_state" && event["logged_in"] == false && restoring {
                    continue;
                }
                hub.soloist_event(&event);
                if event["type"] == "auth_state" && event["logged_in"] == true {
                    restoring = false;
                    own(&mut socket, &mut waiting, "get_state").await?;
                    if resume.take().is_some_and(|since| clock::now().saturating_sub(since) < RESUME_LIMIT) {
                        own(&mut socket, &mut waiting, "play").await?;
                    }
                    hub.set_resuming(false);
                }
                if let Some(at) = waiting.iter().position(|sent| answers(&sent.body, &event))
                    && let Some(reply) = waiting.remove(at).and_then(|sent| sent.reply)
                {
                    let _ = reply.send(Ok(event));
                }
            }
            Some(request) = requests.0.recv() => {
                // Its sender gave up while nobody read it: too late to act.
                if request.reply.is_closed() {
                    continue;
                }
                send(&mut socket, &request.body).await?;
                waiting.push_back(Sent {
                    body: request.body,
                    reply: Some(request.reply),
                    at: Instant::now(),
                });
            }
        }
    }
}

/// Sends a command of the daemon's own, whose answer nobody waits for.
async fn own(socket: &mut Socket, waiting: &mut VecDeque<Sent>, command: &str) -> Result<()> {
    let body = json!({ "command": command });
    send(socket, &body).await?;
    waiting.push_back(Sent {
        body,
        reply: None,
        at: Instant::now(),
    });
    Ok(())
}

async fn send(socket: &mut Socket, body: &Value) -> Result<()> {
    let mut message = body.clone();
    message["type"] = json!("command");
    socket
        .send(Message::Text(message.to_string().into()))
        .await?;
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn state(status: &str, position_ms: u64) -> Value {
        json!({
            "type": "playback_state", "status": status, "is_active": true, "volume": 52,
            "item": {
                "uri": "spotify:track:t", "entity_type": "track",
                "decorations": {
                    "identity": {"name": "Song"},
                    "visual_identity": {"cover": [
                        {"url": "https://i.scdn.co/image/s", "size": "small"},
                        {"url": "https://i.scdn.co/image/l", "size": "large"},
                    ]},
                    "parent": {"entity": {"decorations": {"identity": {"name": "Album"}}}},
                    "creators": [
                        {"entity": {"decorations": {"identity": {"name": "One"}}}},
                        {"entity": {"decorations": {"identity": {"name": "Two"}}}},
                    ],
                    "playback": {"duration_ms": 123_000},
                },
            },
            "position": {"position_ms": position_ms, "timestamp_ms": 0, "speed": 0.0},
            "options": {"shuffle": true, "repeat": "track"},
        })
    }

    #[test]
    fn a_snapshot_is_read_whole() {
        let mut playback = Playback::default();
        assert!(playback.apply(&state("paused", 2300)));
        let item = playback.item.clone().unwrap();
        assert_eq!(
            (item.title.as_str(), item.artists.as_str()),
            ("Song", "One, Two")
        );
        assert_eq!(item.album, "Album");
        assert_eq!(item.art_url.as_deref(), Some("https://i.scdn.co/image/l"));
        assert_eq!(playback.position_ms(), 2300);
        assert_eq!((playback.volume, playback.repeat), (52, Repeat::Track));
        assert!(playback.shuffle && !playback.busy());
    }

    #[test]
    fn events_change_what_they_name() {
        let mut playback = Playback::default();
        playback.apply(&state("playing", 0));
        assert!(playback.busy());
        playback.apply(&json!({"type": "volume_changed", "volume": 7}));
        playback.apply(&json!({"type": "playback_changed", "status": "buffering"}));
        assert!(playback.busy());
        playback.apply(&json!({"type": "device_changed", "is_active": false}));
        assert!(!playback.busy());
        assert_eq!(playback.volume, 7);
        assert!(!playback.apply(&json!({"type": "command_result", "command": "pause"})));
    }

    #[test]
    fn a_watch_whose_clock_jumped_does_not_move_the_song() {
        let mut playback = Playback::default();
        playback.apply(&state("playing", 0));
        playback.apply(&json!({"type": "position_sync",
            "position": {"position_ms": 1000, "timestamp_ms": 1, "speed": 1.0}}));
        assert!(playback.position_ms() < 1_500);
        assert_eq!(playback.jumps, 0);
        playback.apply(&json!({"type": "position_sync",
            "position": {"position_ms": 60_000, "timestamp_ms": 1, "speed": 1.0}}));
        assert_eq!(playback.jumps, 1);
    }

    #[test]
    fn repeat_is_set_in_the_documented_order() {
        let [first, second] = repeat_commands(Repeat::Track);
        assert_eq!(
            (&first["command"], &first["enabled"]),
            (&json!("set_repeat_context"), &json!(false))
        );
        assert_eq!(
            (&second["command"], &second["enabled"]),
            (&json!("set_repeat_track"), &json!(true))
        );
        let [first, second] = repeat_commands(Repeat::Off);
        assert!(first["enabled"] == false && second["enabled"] == false);
    }

    #[test]
    fn answers_belong_to_their_command() {
        assert!(answers(
            &json!({"command": "get_queue"}),
            &json!({"type": "queue_changed"})
        ));
        let pause = json!({"command": "pause"});
        assert!(answers(
            &pause,
            &json!({"type": "command_result", "command": "pause"})
        ));
        assert!(!answers(
            &pause,
            &json!({"type": "command_result", "command": "play"})
        ));
    }

    /// Pages of the app must not close for a sign-in that is coming back.
    #[tokio::test(start_paused = true)]
    async fn a_sign_in_being_restored_is_not_a_missing_one() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let auth = json!({"type": "auth_state", "logged_in": false, "is_active": false});
            let message = Message::Text(auth.to_string().into());
            socket.send(message.clone()).await.unwrap();
            while let Some(Ok(_)) = socket.next().await {
                socket.send(message.clone()).await.unwrap();
            }
        });
        let hub = crate::hub::tests::hub();
        hub.set_login(Login::Connecting, "");
        let (_client, mut requests) = channel();
        let (socket, _) = connect_async(format!("ws://127.0.0.1:{port}"))
            .await
            .unwrap();
        let server = async { serve(&hub, socket, &mut requests, None).await };
        tokio::pin!(server);
        assert!(timeout(RESTORE_LIMIT / 2, &mut server).await.is_err());
        assert_eq!(hub.watch().borrow().login, Login::Connecting);
        assert!(timeout(RESTORE_LIMIT, &mut server).await.is_err());
        assert_eq!(hub.watch().borrow().login, Login::SignedOut);
    }

    #[tokio::test(start_paused = true)]
    async fn only_another_server_is_a_replacement() {
        let file = std::env::temp_dir().join(format!("pulse-pid-{}", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let watch = output_replaced(file.clone());
        tokio::pin!(watch);
        let moment = OUTPUT_CHECK * 3;
        assert!(timeout(moment, &mut watch).await.is_err());
        std::fs::write(&file, "10\n").unwrap();
        assert!(timeout(moment, &mut watch).await.is_err());
        std::fs::remove_file(&file).unwrap();
        assert!(timeout(moment, &mut watch).await.is_err());
        std::fs::write(&file, "11\n").unwrap();
        assert!(timeout(moment, &mut watch).await.is_ok());
        std::fs::remove_file(&file).unwrap();
    }

    /// The whole exchange, against a server that speaks the documented API.
    #[tokio::test]
    async fn commands_are_answered_and_errors_reach_their_sender() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let say = async |socket: &mut WebSocketStream<TcpStream>, value: Value| {
                let message = Message::Text(value.to_string().into());
                socket.send(message).await.unwrap();
            };
            let auth = json!({"type": "auth_state", "logged_in": true, "is_active": true});
            say(&mut socket, auth).await;
            while let Some(Ok(Message::Text(text))) = socket.next().await {
                let asked: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(asked["type"], "command");
                let answer = match asked["command"].as_str().unwrap() {
                    "get_state" => state("playing", 5),
                    "seek" => json!({"type": "error", "message": "no"}),
                    command => json!({"type": "command_result", "command": command}),
                };
                say(&mut socket, answer).await;
            }
        });
        let hub = crate::hub::tests::hub();
        let (client, mut requests) = channel();
        let (socket, _) = connect_async(format!("ws://127.0.0.1:{port}"))
            .await
            .unwrap();
        let server = async { serve(&hub, socket, &mut requests, None).await };
        let calls = async {
            client.ask(json!({"command": "skip_next"})).await.unwrap();
            let error = client
                .ask(json!({"command": "seek", "position_ms": 1}))
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "no");
            client.ask(json!({"command": "get_state"})).await.unwrap();
        };
        tokio::select! { _ = server => panic!("server ended"), () = calls => {} }
        assert!(hub.watch().borrow().playing);
    }

    /// The player's build has expired while a sign-in was asked for.
    #[tokio::test]
    async fn an_expired_player_ends_the_sign_in() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("jukebox-expired-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = |name: &str, text: &str| {
            let file = dir.join(name);
            std::fs::write(&file, text).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            file
        };
        let install = Install {
            program: script("soloist", "#!/bin/sh\nexit 10\n"),
            guard: script(
                "guard",
                &format!(
                    "#!/bin/sh\necho 1 > {}/ws.port\nsleep 0.8\nexit 10\n",
                    dir.display()
                ),
            ),
            data: dir.clone(),
            cache: dir.clone(),
        };
        let (client, requests) = channel();
        let hub = crate::hub::tests::hub_of(install, client);
        let player = tokio::spawn(run(Arc::clone(&hub), requests));
        sleep(Duration::from_millis(600)).await;
        hub.start_sign_in();
        sleep(Duration::from_millis(2500)).await;
        assert_eq!(hub.watch().borrow().login, Login::Expired);
        assert!(!hub.signing_in());
        player.abort();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
