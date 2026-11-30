//! One volume: the watch's media level in PulseAudio and the one Spotify shows.
//!
//! Soloist's volume is the volume of its stream, which PulseAudio keeps as the
//! level of all media. So Spotify's slider changes the watch's by itself; the
//! other way round Soloist has to be told, or it shows, and steps from, an old
//! value.

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context as _, Result};
use futures_util::StreamExt as _;
use serde_json::json;
use tokio::{
    net::UnixStream,
    sync::mpsc,
    task::JoinSet,
    time::{MissedTickBehavior, interval, sleep, timeout},
};
use zbus::{
    Connection, MessageStream,
    message::Type,
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value},
};

use crate::{clock, hub::Hub};

const ENTRY_NAME: &str = "sink-input-by-media-role:x-maemo";
const RESTORE: &str = "org.PulseAudio.Ext.StreamRestore1";
const RESTORE_PATH: &str = "/org/pulseaudio/stream_restore1";
const ENTRY: &str = "org.PulseAudio.Ext.StreamRestore1.RestoreEntry";
const UPDATED: &str = "VolumeUpdated";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const NORM: u32 = 0x10000;
const MONO: u32 = 0;
const RECONNECT: Duration = Duration::from_secs(5);
const ANSWER: Duration = Duration::from_secs(3);
const TICK: Duration = Duration::from_millis(100);

/// No slider has been moved for that long.
const SETTLED: Duration = Duration::from_millis(300);
/// How long after Soloist took a command its effects may still come.
const ECHO: Duration = Duration::from_secs(1);
/// The same, once it has said what it did.
const ECHO_REPORTED: Duration = Duration::from_millis(200);
/// A player that just began may report, or set, a level nobody chose.
const FRESH: Duration = Duration::from_secs(2);
/// Until a command that was not taken is tried again, and how often.
const AGAIN: Duration = Duration::from_secs(2);
const TRIES: u8 = 3;
/// What Soloist is told without a slider of the watch having moved, until it
/// has been quiet that long: an answer may be later than anything expected.
const UNASKED: u8 = 4;
const QUIET: Duration = Duration::from_secs(10);
/// PulseAudio comes back soon, if it comes back.
const QUICK: Duration = Duration::from_millis(250);
const QUICK_TRIES: u32 = 40;

/// What the rest of the daemon has to say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The user chose a level in the app.
    Wanted(u8),
    /// Soloist reports its level.
    Soloist(u8),
    /// Whether the music is on this watch.
    Active(bool),
    /// Soloist begins to play.
    Began,
    /// Whether Soloist took the level it was told.
    Told(u8, bool),
}

pub type Events = mpsc::UnboundedReceiver<Event>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    /// Tell Soloist.
    Send(u8),
    /// Set the media level.
    Write(u8),
}

/// Something Soloist was told, until its effects cannot come any more.
#[derive(Clone, Copy, Debug)]
struct Sent {
    level: u8,
    /// When its effects end, once it was taken.
    until: Option<Duration>,
    reported: bool,
    /// The media level has followed, or was put back.
    followed: bool,
}

/// The start of a piece of music.
#[derive(Clone, Copy, Debug)]
struct Start {
    at: Duration,
    /// The level there was.
    level: u8,
    /// Another one, which Soloist came with.
    other: Option<u8>,
}

/// Rounding is no difference.
fn same(one: u8, other: u8) -> bool {
    one.abs_diff(other) <= 1
}

/// Keeps the two levels the same, in percent. Soloist is told one thing at a
/// time: its answers may be late, and an old one must not count as new.
#[derive(Debug)]
struct Sync {
    media: u8,
    /// Not known until Soloist says it, or was told.
    soloist: Option<u8>,
    active: bool,
    /// When either of them changed last, and whether that was Soloist.
    changed: Duration,
    by_soloist: bool,
    sent: Option<Sent>,
    start: Option<Start>,
    failed: u8,
    again: Duration,
    unasked: u8,
    last_send: Duration,
    /// What was written here comes back as a change.
    wrote: Option<(u8, Duration)>,
}

impl Sync {
    fn new(media: u8) -> Self {
        Self {
            media,
            soloist: None,
            active: false,
            changed: Duration::ZERO,
            by_soloist: false,
            sent: None,
            start: None,
            failed: 0,
            again: Duration::ZERO,
            unasked: 0,
            last_send: Duration::ZERO,
            wrote: None,
        }
    }

    fn end_old(&mut self, now: Duration) {
        if self
            .sent
            .is_some_and(|sent| sent.until.is_some_and(|until| now >= until))
        {
            self.sent = None;
        }
        if self
            .start
            .is_some_and(|start| now.saturating_sub(start.at) >= FRESH)
        {
            self.start = None;
        }
    }

    fn set(&mut self, level: u8, now: Duration) {
        self.media = level;
        self.changed = now;
        self.by_soloist = false;
        self.failed = 0;
        self.again = Duration::ZERO;
    }

    fn write(&mut self, level: u8, now: Duration) -> Action {
        self.wrote = Some((level, now));
        Action::Write(level)
    }

    /// The media level changed. A slider of the watch sets one volume, a
    /// stream one for each of its channels.
    fn entry(&mut self, level: u8, by_slider: bool, now: Duration) -> Option<Action> {
        self.end_old(now);
        if level == self.media {
            if let Some(sent) = &mut self.sent
                && sent.level == level
                && !by_slider
            {
                sent.followed = true;
            }
            return None;
        }
        if by_slider {
            let own = self
                .wrote
                .is_some_and(|(wrote, at)| wrote == level && now.saturating_sub(at) < ECHO);
            if !own {
                self.by_user(level);
            }
            self.set(level, now);
            return None;
        }
        // Soloist came with it, and has been told better.
        if let Some(start) = self.start
            && start.other.is_some_and(|other| same(other, level))
        {
            self.soloist = None;
            return Some(self.write(self.media, now));
        }
        // Soloist did what it was told a moment ago, but the slider has moved
        // on. Once, so that it cannot go on for ever.
        if let Some(sent) = &mut self.sent
            && same(sent.level, level)
            && !same(sent.level, self.media)
            && !sent.followed
        {
            sent.followed = true;
            self.changed = now;
            self.by_soloist = false;
            return Some(self.write(self.media, now));
        }
        // The first one at a start is Soloist's.
        if let Some(start) = &mut self.start
            && start.other.is_none()
            && !same(level, start.level)
        {
            start.other = Some(level);
            self.media = start.level;
            self.soloist = None;
            self.by_soloist = false;
            self.changed = now.saturating_sub(SETTLED);
            return Some(self.write(self.media, now));
        }
        self.set(level, now);
        None
    }

    /// The user's own level is no accident of a start.
    fn by_user(&mut self, level: u8) {
        self.unasked = 0;
        if let Some(start) = &mut self.start {
            start.level = level;
            start.other = start.other.filter(|other| !same(*other, level));
        }
    }

    fn wanted(&mut self, level: u8, now: Duration) -> Action {
        self.end_old(now);
        self.by_user(level);
        if level != self.media {
            self.set(level, now);
        }
        self.write(level, now)
    }

    fn soloist(&mut self, level: u8, now: Duration) -> Vec<Action> {
        self.end_old(now);
        if !self.active {
            return Vec::new();
        }
        if let Some(sent) = &mut self.sent
            && same(sent.level, level)
        {
            sent.reported = true;
            if let Some(until) = &mut sent.until {
                *until = (*until).min(now + ECHO_REPORTED);
            }
            // Only what it was told last says where it is now.
            self.soloist = Some(sent.level);
            self.by_soloist = false;
            return Vec::new();
        }
        if let Some(start) = &mut self.start {
            if start.other.is_some_and(|other| same(other, level)) {
                // Still the one it came with.
                return Vec::new();
            }
            if start.other.is_none() && !same(level, start.level) {
                start.other = Some(level);
                let kept = start.level;
                self.soloist = Some(level);
                self.by_soloist = false;
                self.changed = now.saturating_sub(SETTLED);
                // Its stream may have passed it on already.
                if self.media != kept {
                    self.media = kept;
                    return vec![self.write(kept, now)];
                }
                return Vec::new();
            }
            // Not the first: the user is at Spotify's slider.
            start.level = level;
        }
        if self.soloist != Some(level) {
            self.soloist = Some(level);
            self.changed = now;
            self.by_soloist = !same(level, self.media);
        }
        Vec::new()
    }

    fn active(&mut self, active: bool, now: Duration) {
        if active != self.active {
            self.active = active;
            self.soloist = None;
            self.by_soloist = false;
            self.sent = None;
            self.start = None;
            self.failed = 0;
            self.again = Duration::ZERO;
            self.unasked = 0;
            if active {
                self.began(now);
            }
        }
    }

    /// A start is often told twice: the second goes on with the first.
    fn began(&mut self, now: Duration) {
        self.end_old(now);
        let start = self.start.unwrap_or(Start {
            at: now,
            level: self.media,
            other: None,
        });
        self.start = Some(Start { at: now, ..start });
    }

    fn told(&mut self, level: u8, taken: bool, now: Duration) {
        let Some(sent) = self.sent.as_mut().filter(|sent| sent.level == level) else {
            return;
        };
        if taken {
            self.failed = 0;
            sent.until = Some(now + if sent.reported { ECHO_REPORTED } else { ECHO });
        } else {
            self.sent = None;
            self.soloist = None;
            self.failed += 1;
            self.again = now + AGAIN;
        }
    }

    fn differs(&self) -> bool {
        self.soloist.is_none_or(|level| !same(level, self.media))
    }

    /// Whether `tick` may have something to do soon.
    fn waiting(&self) -> bool {
        self.active
            && (self.sent.is_some_and(|sent| sent.until.is_some())
                || (self.differs() && self.sent.is_none() && self.failed < TRIES))
    }

    fn tick(&mut self, now: Duration) -> Option<Action> {
        self.end_old(now);
        if !self.active
            || self.sent.is_some()
            || !self.differs()
            || self.failed >= TRIES
            || now < self.again
            || now.saturating_sub(self.changed) < SETTLED
        {
            return None;
        }
        match self.soloist {
            // From Spotify, without a stream that could have passed it on.
            Some(level) if self.by_soloist => {
                self.set(level, now);
                Some(self.write(level, now))
            }
            _ => {
                if now.saturating_sub(self.last_send) >= QUIET {
                    self.unasked = 0;
                }
                self.soloist = Some(self.media);
                if self.unasked >= UNASKED {
                    // Better an old number in Spotify than going on for ever.
                    return None;
                }
                self.unasked += 1;
                self.last_send = now;
                if let Some(start) = &mut self.start {
                    start.level = self.media;
                }
                self.sent = Some(Sent {
                    level: self.media,
                    until: None,
                    reported: false,
                    followed: false,
                });
                Some(Action::Send(self.media))
            }
        }
    }
}

/// The level of the loudest channel. `None` without one.
fn percent(channels: &[(u32, u32)]) -> Option<u8> {
    let loudest = channels.iter().map(|(_, volume)| *volume).max()?;
    let percent = (u64::from(loudest) * 100 + u64::from(NORM) / 2) / u64::from(NORM);
    Some(percent.min(100) as u8)
}

fn socket() -> Option<PathBuf> {
    std::env::var_os("PULSE_RUNTIME_PATH")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("pulse")))
        .map(|dir| dir.join("dbus-socket"))
}

/// The stored media level, on PulseAudio's own bus.
struct Entry {
    connection: Connection,
    path: OwnedObjectPath,
}

impl Entry {
    async fn open(socket: &PathBuf) -> Result<(Self, MessageStream)> {
        let stream = UnixStream::connect(socket).await?;
        let connection = zbus::connection::Builder::unix_stream(stream)
            .p2p()
            .build()
            .await?;
        let path: OwnedObjectPath = connection
            .call_method(
                None::<&str>,
                RESTORE_PATH,
                Some(RESTORE),
                "GetEntryByName",
                &ENTRY_NAME,
            )
            .await?
            .body()
            .deserialize()?;
        let messages = MessageStream::from(&connection);
        connection
            .call_method(
                None::<&str>,
                "/org/pulseaudio/core1",
                Some("org.PulseAudio.Core1"),
                "ListenForSignal",
                &(format!("{ENTRY}.{UPDATED}"), vec![ObjectPath::from(&path)]),
            )
            .await?;
        Ok((Self { connection, path }, messages))
    }

    async fn level(&self) -> Result<u8> {
        let value: OwnedValue = self
            .connection
            .call_method(
                None::<&str>,
                &self.path,
                Some(PROPERTIES),
                "Get",
                &(ENTRY, "Volume"),
            )
            .await?
            .body()
            .deserialize()?;
        percent(&Vec::<(u32, u32)>::try_from(value)?).context("no level is kept")
    }

    async fn set(&self, level: u8) -> Result<()> {
        // Rounded down, as the watch's other sliders do it.
        let channels = vec![(MONO, u32::from(level) * NORM / 100)];
        self.connection
            .call_method(
                None::<&str>,
                &self.path,
                Some(PROPERTIES),
                "Set",
                &(ENTRY, "Volume", Value::from(channels)),
            )
            .await?;
        Ok(())
    }
}

/// A change of the entry: the level, and whether a slider of the watch set it.
type Change = (u8, bool);

/// Reads the changes while the rest of the task waits for an answer, which
/// otherwise could not come past them.
async fn read(
    mut messages: MessageStream,
    path: OwnedObjectPath,
    changes: mpsc::UnboundedSender<Change>,
) {
    while let Some(Ok(message)) = messages.next().await {
        let header = message.header();
        if header.message_type() != Type::Signal
            || header
                .member()
                .is_none_or(|member| member.as_str() != UPDATED)
            || header
                .path()
                .is_none_or(|from| from.as_str() != path.as_str())
        {
            continue;
        }
        let Ok(channels) = message.body().deserialize::<Vec<(u32, u32)>>() else {
            continue;
        };
        if let Some(level) = percent(&channels)
            && changes
                .send((level, matches!(channels[..], [(MONO, _)])))
                .is_err()
        {
            return;
        }
    }
}

/// What is known of Soloist while the bus is not there.
#[derive(Clone, Copy, Debug, Default)]
struct Meanwhile {
    active: bool,
    soloist: Option<u8>,
    /// The media level before.
    level: Option<u8>,
}

/// Follows the levels for as long as the daemon runs. Without PulseAudio's bus
/// the volume is Soloist's alone.
pub async fn run(hub: Arc<Hub>, mut events: Events) {
    let mut meanwhile = Meanwhile::default();
    let mut tries = 0;
    loop {
        let error = match follow(&hub, &mut events, &mut meanwhile).await {
            Ok(()) => return,
            Err(error) => error,
        };
        if hub.set_media(None) {
            tries = 0;
        }
        if tries == 0 {
            log::info!("the media level of the watch is not known: {error:#}");
        }
        tries += 1;
        if tries > QUICK_TRIES {
            meanwhile.level = None;
        }
        let over = sleep(if tries > QUICK_TRIES {
            RECONNECT
        } else {
            QUICK
        });
        tokio::pin!(over);
        loop {
            tokio::select! {
                () = &mut over => break,
                event = events.recv() => match event {
                    Some(Event::Active(active)) => {
                        meanwhile.active = active;
                        if !active {
                            meanwhile.soloist = None;
                        }
                    }
                    Some(Event::Soloist(level)) => meanwhile.soloist = Some(level),
                    Some(Event::Wanted(level)) => {
                        meanwhile.level = None;
                        hub.tell_volume(level);
                    }
                    Some(Event::Began | Event::Told(..)) => {}
                    None => return,
                },
            }
        }
    }
}

/// Ends without an error when the daemon leaves.
async fn follow(hub: &Arc<Hub>, events: &mut Events, meanwhile: &mut Meanwhile) -> Result<()> {
    let socket = socket().context("no runtime directory")?;
    let (entry, messages) = timeout(ANSWER, Entry::open(&socket)).await??;
    let mut sync = Sync::new(timeout(ANSWER, entry.level()).await??);
    let (sender, mut changes) = mpsc::unbounded_channel();
    let mut reading = JoinSet::new();
    reading.spawn(read(messages, entry.path.clone(), sender));
    let mut actions = Vec::new();
    sync.active(meanwhile.active, clock::now());
    if let Some(level) = meanwhile.level
        && let Some(start) = &mut sync.start
    {
        start.level = level;
    }
    if let Some(level) = meanwhile.soloist.take() {
        actions = sync.soloist(level, clock::now());
    }
    let mut ticks = interval(TICK);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        hub.set_media(Some(sync.media));
        meanwhile.level = Some(sync.media);
        for action in actions.drain(..) {
            match action {
                Action::Send(level) => hub.tell_volume(level),
                Action::Write(level) => write(&entry, level).await?,
            }
        }
        let now = clock::now;
        tokio::select! {
            change = changes.recv() => {
                let (level, by_slider) = change.context("PulseAudio is gone")?;
                actions.extend(sync.entry(level, by_slider, now()));
            }
            event = events.recv() => match event {
                None => return Ok(()),
                Some(Event::Wanted(level)) => {
                    if let Action::Write(level) = sync.wanted(level, now())
                        && let Err(error) = write(&entry, level).await
                    {
                        // The user's press must not be lost with the bus.
                        hub.tell_volume(level);
                        meanwhile.level = None;
                        return Err(error);
                    }
                }
                Some(Event::Soloist(level)) => actions = sync.soloist(level, now()),
                Some(Event::Active(active)) => {
                    meanwhile.active = active;
                    sync.active(active, now());
                }
                Some(Event::Began) => sync.began(now()),
                Some(Event::Told(level, taken)) => sync.told(level, taken, now()),
            },
            _ = ticks.tick(), if sync.waiting() => actions.extend(sync.tick(now())),
        }
    }
}

async fn write(entry: &Entry, level: u8) -> Result<()> {
    timeout(ANSWER, entry.set(level)).await?
}

/// What Soloist is told. Its answer may be late, and nobody waits for it.
pub fn command(level: u8) -> serde_json::Value {
    json!({"command": "set_volume", "volume": level.min(100)})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(100_000 + ms)
    }

    /// The watch, with a Soloist that takes its time.
    struct World {
        sync: Sync,
        now: u64,
        /// What PulseAudio has.
        entry: u8,
        queue: Vec<(u64, Happens)>,
        /// Until a command is answered, acts, and is reported.
        answer: u64,
        act: u64,
        report: u64,
        /// What Soloist makes of a level.
        round: u8,
        sends: usize,
        writes: usize,
    }

    #[derive(Clone, Copy, Debug)]
    enum Happens {
        /// The watch's slider, the app, Spotify's slider.
        Slider(u8),
        App(u8),
        Phone(u8),
        Stream(u8),
        Report(u8),
        Began,
        Told(u8),
        Changed(u8, bool),
    }
    use Happens::*;

    impl World {
        fn new(answer: u64, act: u64, report: u64) -> Self {
            let mut sync = Sync::new(40);
            sync.active(true, ms(0) - FRESH);
            sync.soloist(40, ms(0) - FRESH);
            Self {
                sync,
                now: 0,
                entry: 40,
                queue: Vec::new(),
                answer,
                act,
                report,
                round: 0,
                sends: 0,
                writes: 0,
            }
        }

        fn at(&mut self, at: u64, what: Happens) -> &mut Self {
            self.queue.push((at, what));
            self
        }

        fn set_entry(&mut self, level: u8, by_slider: bool) {
            if self.entry != level {
                self.entry = level;
                self.at(self.now + 2, Changed(level, by_slider));
            }
        }

        fn act(&mut self, action: Action) {
            match action {
                Action::Write(level) => {
                    self.writes += 1;
                    self.set_entry(level, true);
                }
                Action::Send(level) => {
                    self.sends += 1;
                    let told = level;
                    let level = level - self.round.min(level);
                    let acts = self.now + self.act;
                    let reports = acts + self.report;
                    self.at(self.now + self.answer, Told(told))
                        .at(acts, Stream(level))
                        .at(reports, Report(level));
                }
            }
        }

        fn run(&mut self, until: u64) -> &mut Self {
            while self.now < until {
                self.now += 1;
                let (due, later): (Vec<_>, Vec<_>) =
                    self.queue.drain(..).partition(|(at, _)| *at <= self.now);
                self.queue = later;
                let now = ms(self.now);
                for (_, what) in due {
                    let actions: Vec<_> = match what {
                        Slider(level) => {
                            self.set_entry(level, true);
                            Vec::new()
                        }
                        Stream(level) => {
                            self.set_entry(level, false);
                            Vec::new()
                        }
                        Phone(level) => {
                            self.set_entry(level, false);
                            self.at(self.now + self.report, Report(level));
                            Vec::new()
                        }
                        App(level) => vec![self.sync.wanted(level, now)],
                        Report(level) => self.sync.soloist(level, now),
                        Began => {
                            self.sync.began(now);
                            Vec::new()
                        }
                        Told(level) => {
                            self.sync.told(level, true, now);
                            Vec::new()
                        }
                        Changed(level, by) => self.sync.entry(level, by, now).into_iter().collect(),
                    };
                    for action in actions {
                        self.act(action);
                    }
                }
                if self.now.is_multiple_of(100)
                    && self.sync.waiting()
                    && let Some(action) = self.sync.tick(now)
                {
                    self.act(action);
                }
            }
            self
        }

        /// Everything is at that level, and nothing goes on.
        fn ends_at(&mut self, level: u8, sends: usize) {
            self.run(self.now + 5_000);
            assert!(self.entry.abs_diff(level) <= self.round, "{}", self.entry);
            assert_eq!(self.sync.media, self.entry);
            assert!(!self.sync.differs() && !self.sync.waiting());
            assert!(self.sends <= sends, "told {} times", self.sends);
            let done = (self.sends, self.writes);
            self.run(self.now + 5_000);
            assert_eq!(done, (self.sends, self.writes));
        }
    }

    /// Soloists of all speeds; slower than a second to act they are not.
    fn speeds() -> impl Iterator<Item = (u64, u64, u64)> {
        [1, 20, 400]
            .into_iter()
            .flat_map(|answer| {
                [5, 20, 100, 300, 500, 700, 900]
                    .into_iter()
                    .map(move |act| (answer, act))
            })
            .flat_map(|(answer, act)| [2, 20, 90, 400].map(|report| (answer, act, report)))
            .filter(|(_, act, report)| act + report <= 950)
    }

    #[test]
    fn a_slider_of_the_watch_reaches_soloist_once() {
        for (a, b, c) in speeds() {
            let mut world = World::new(a, b, c);
            world
                .at(10, Slider(50))
                .at(110, Slider(60))
                .at(210, Slider(70));
            world.ends_at(70, 1);
        }
    }

    #[test]
    fn slow_dragging_ends_where_it_was_left() {
        for (a, b, c) in speeds() {
            for step in [320, 450, 700] {
                for app in [false, true] {
                    let mut world = World::new(a, b, c);
                    for (at, level) in [50, 60, 70, 60].into_iter().enumerate() {
                        let what = if app { App(level) } else { Slider(level) };
                        world.at(10 + at as u64 * step, what);
                    }
                    world.ends_at(60, 5);
                }
            }
        }
    }

    #[test]
    fn spotifys_slider_is_not_sent_back() {
        for (a, b, c) in speeds() {
            let mut world = World::new(a, b, c);
            world
                .at(10, Phone(50))
                .at(150, Phone(60))
                .at(400, Phone(30));
            world.ends_at(30, 0);
        }
    }

    #[test]
    fn spotifys_slider_without_a_stream_sets_the_media_level() {
        let mut world = World::new(1, 20, 20);
        world.at(10, Report(30));
        world.ends_at(30, 0);
    }

    #[test]
    fn going_back_to_what_was_sent_is_the_users_wish() {
        for phone in [false, true] {
            let mut world = World::new(5, 20, 5);
            let back = if phone { Phone(50) } else { Slider(50) };
            world.at(10, Slider(50)).at(700, Slider(60)).at(1000, back);
            world.ends_at(50, 3);
        }
    }

    #[test]
    fn rounding_ends() {
        for (a, b, c) in speeds() {
            let mut world = World::new(a, b, c);
            world.round = 1;
            world.at(10, Slider(70)).at(2500, Slider(30));
            world.ends_at(30, 2);
        }
        // Adopted one lower, without being told: no creeping.
        let mut world = World::new(1, 20, 20);
        world.at(10, Report(39));
        world.ends_at(40, 0);
        assert_eq!(world.writes, 0);
    }

    #[test]
    fn a_level_nobody_chose_is_put_back() {
        for (a, b, c) in speeds() {
            // Reported, and set on the stream or not, in any order, and with the
            // start told twice.
            for stream in [None, Some(15), Some(60), Some(160)] {
                for again in [None, Some(30), Some(70), Some(130)] {
                    for repeated in [None, Some(200), Some(700), Some(1200)] {
                        let mut world = World::new(a, b, c);
                        world.at(10, Began).at(50, Report(100));
                        if let Some(at) = stream {
                            world.at(at, Stream(100));
                        }
                        if let Some(at) = again {
                            world.at(at, Began);
                        }
                        if let Some(at) = repeated {
                            world.at(at, Report(100));
                        }
                        world.ends_at(40, 2);
                    }
                }
            }
        }
    }

    #[test]
    fn the_users_own_change_at_a_start_stays() {
        for (a, b, c) in speeds() {
            for what in [App(60), Slider(60)] {
                let mut world = World::new(a, b, c);
                // Soloist may notice by itself.
                world.at(10, Began).at(100, what).at(140, Report(60));
                world.ends_at(60, 1);
                let mut world = World::new(a, b, c);
                world.at(10, Began).at(100, what);
                world.ends_at(60, 1);
            }
        }
        // At Spotify's slider only the first is put back.
        let mut world = World::new(1, 20, 20);
        world.at(10, Began).at(400, Phone(50)).at(1300, Phone(60));
        world.ends_at(60, 2);
    }

    #[test]
    fn music_taken_over_begins_at_the_watchs_level() {
        let mut world = World::new(1, 20, 20);
        world.sync = Sync::new(40);
        world.sync.soloist(90, ms(0));
        world.run(500);
        assert_eq!(world.sends, 0);
        world.sync.active(true, ms(500));
        world.at(510, Report(90));
        world.ends_at(40, 1);
        // One that says nothing is told too.
        let mut world = World::new(1, 20, 20);
        world.sync = Sync::new(40);
        world.sync.active(true, ms(0));
        world.ends_at(40, 1);
        assert_eq!(world.sends, 1);
    }

    #[test]
    fn another_devices_volume_is_not_the_watchs() {
        let mut world = World::new(1, 20, 20);
        world.sync.active(false, ms(0));
        world.at(10, Report(90)).at(20, Slider(50)).run(5000);
        assert_eq!((world.sends, world.entry), (0, 50));
        world.sync.active(true, ms(5000));
        world.ends_at(50, 1);
        assert_eq!(world.sends, 1);
    }

    #[test]
    fn what_soloist_does_not_take_is_tried_again_a_few_times() {
        let mut sync = Sync::new(40);
        sync.active(true, ms(0) - SETTLED);
        let mut sends = 0;
        let mut last = 0;
        for at in 20..600 {
            if sync.waiting() && sync.tick(ms(at * 100)).is_some() {
                sends += 1;
                assert!(at * 100 >= last + AGAIN.as_millis() as u64);
                last = at * 100;
                sync.told(40, false, ms(last));
            }
        }
        assert_eq!(sends, TRIES);
        assert!(!sync.waiting());
        sync.entry(50, true, ms(70_000));
        assert_eq!(sync.tick(ms(70_400)), Some(Action::Send(50)));
        // One that is taken, and another Soloist, start over.
        sync.told(50, false, ms(70_410));
        sync.failed = TRIES;
        sync.active(false, ms(71_000));
        sync.active(true, ms(72_000));
        assert_eq!(sync.tick(ms(72_400)), Some(Action::Send(50)));
        sync.failed = 1;
        sync.told(40, false, ms(72_410));
        assert_eq!(sync.failed, 1, "the answer of another command");
        sync.told(50, true, ms(72_420));
        assert_eq!(sync.failed, 0);
    }

    #[test]
    fn a_stream_that_begins_louder_is_put_back() {
        for (a, b, c) in speeds() {
            for report in [None, Some(60), Some(450), Some(900)] {
                for began in [20, 70, 300] {
                    let mut world = World::new(a, b, c);
                    world.at(10, Began).at(50, Stream(100)).at(began, Began);
                    if let Some(at) = report {
                        world.at(at, Report(100));
                    }
                    world.ends_at(40, 2);
                }
            }
            // Taken over, while it is being told already.
            for at in [30, 80, 130, 180] {
                let mut world = World::new(a, b, c);
                world.sync = Sync::new(40);
                world.sync.active(true, ms(0));
                world.at(at, Stream(100));
                world.ends_at(40, 3);
            }
        }
    }

    #[test]
    fn a_start_lasts_as_long_as_the_last_one_told() {
        let mut world = World::new(1, 20, 20);
        world.at(10, Began).at(1900, Began).at(2500, Stream(100));
        world.ends_at(40, 2);
        let mut world = World::new(1, 20, 20);
        world.at(10, Began).at(2500, Stream(100));
        world.ends_at(100, 1);
    }

    #[test]
    fn however_late_soloist_is_it_ends() {
        for act in [1000, 1300, 1600, 1900, 2200, 2900] {
            for report in [2, 300, 700, 1000, 1500] {
                for answer in [1, 400, 1000] {
                    let mut world = World::new(answer, act, report);
                    world.at(10, Slider(50)).at(460, Slider(60)).run(60_000);
                    let done = (world.sends, world.writes);
                    world.run(90_000);
                    assert_eq!(done, (world.sends, world.writes), "{act} {report}");
                    assert!(!world.sync.waiting());
                }
            }
        }
    }

    #[test]
    fn a_late_effect_is_put_back_once_and_only_soloists_counts() {
        let sent = || {
            let mut sync = Sync::new(40);
            sync.active(true, ms(0) - FRESH);
            sync.soloist(40, ms(0) - FRESH);
            sync.entry(50, true, ms(0));
            assert_eq!(sync.tick(ms(400)), Some(Action::Send(50)));
            sync.told(50, true, ms(410));
            sync
        };
        let mut sync = sent();
        sync.entry(60, true, ms(450));
        assert_eq!(sync.entry(50, false, ms(500)), Some(Action::Write(60)));
        assert_eq!(sync.entry(50, false, ms(510)), None);
        // It followed, so the same level again is somebody's wish.
        let mut sync = sent();
        assert_eq!(sync.entry(50, false, ms(420)), None);
        sync.entry(60, true, ms(450));
        assert_eq!(sync.entry(50, false, ms(500)), None);
        assert_eq!(sync.media, 50);
        // A slider's is not Soloist's.
        let mut sync = sent();
        sync.wanted(50, ms(420));
        assert_eq!(sync.entry(50, true, ms(425)), None);
        sync.entry(60, true, ms(450));
        assert_eq!(sync.entry(50, false, ms(500)), Some(Action::Write(60)));
        // Nothing of a Soloist that is not active any more counts.
        let mut sync = sent();
        sync.active(false, ms(420));
        assert!(sync.sent.is_none() && sync.soloist.is_none());
        assert!(sync.soloist(90, ms(430)).is_empty());
        assert!(sync.soloist.is_none());
    }

    #[test]
    fn percents_are_those_of_the_sliders() {
        for level in 0..=100 {
            assert_eq!(percent(&[(MONO, level * NORM / 100)]), Some(level as u8));
        }
        assert_eq!(percent(&[(1, 22937), (2, 19661)]), Some(35));
        assert_eq!(percent(&[(1, 2 * NORM)]), Some(100));
        assert_eq!(percent(&[]), None);
    }
}
