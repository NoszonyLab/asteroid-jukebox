//! Asks `jukebox-powerd` to keep the watch awake and fast enough while music
//! plays. It lets go by itself when this process ends.

use std::{sync::Arc, time::Duration};

use futures_util::StreamExt as _;
use tokio::time::{Instant, sleep, sleep_until};
use zbus::{Connection, proxy};

use crate::hub::Hub;

/// Between two songs the player is briefly not playing.
const LINGER: Duration = Duration::from_secs(5);
/// A song that stays stuck without a network must not keep the watch awake.
const STUCK_LIMIT: Duration = Duration::from_secs(90);
const RETRY: Duration = Duration::from_secs(5);
const RECONNECT: Duration = Duration::from_secs(10);

#[proxy(
    interface = "org.asteroidos.JukeboxPower1",
    default_service = "org.asteroidos.JukeboxPower",
    default_path = "/org/asteroidos/JukeboxPower"
)]
trait Power {
    fn hold(&self) -> zbus::Result<()>;
    fn release(&self) -> zbus::Result<()>;
}

pub async fn run(hub: Arc<Hub>) {
    loop {
        // Ends only with the connection: the next one starts over.
        if let Err(error) = keep(&hub).await {
            log::warn!("no power control, music stops when the watch sleeps: {error}");
        }
        sleep(RECONNECT).await;
    }
}

/// When to let go, given whether the player is busy and since when it loads.
fn deadline(now: Instant, busy: bool, loading_since: Option<Instant>) -> Option<Instant> {
    match (busy, loading_since) {
        (true, Some(since)) => Some(since + STUCK_LIMIT),
        (true, None) => None,
        (false, _) => Some(now + LINGER),
    }
}

async fn keep(hub: &Hub) -> zbus::Result<()> {
    let power = PowerProxy::new(&Connection::system().await?).await?;
    let mut owners = power.inner().receive_owner_changed().await?;
    let mut shown = hub.watch();
    let mut held = false;
    let mut gave_up = false;
    let mut loading_since: Option<Instant> = None;
    loop {
        let now = Instant::now();
        let state = shown.borrow_and_update().clone();
        let busy = hub.busy();
        if !state.loading {
            loading_since = None;
            gave_up = false;
        } else if loading_since.is_none() {
            loading_since = Some(now);
        }
        let mut until = None;
        if busy && !held && !gave_up {
            match power.hold().await {
                Ok(()) => held = true,
                Err(error) => {
                    log::warn!("power: {error}");
                    until = Some(now + RETRY);
                }
            }
        }
        if held {
            until = deadline(now, busy, loading_since);
        }
        tokio::select! {
            changed = shown.changed() => if changed.is_err() { return Ok(()); },
            owner = owners.next() => match owner {
                // Whoever held for us is gone, and with it what it held.
                Some(None) => {
                    held = false;
                    // The news may be older than a hold that came after it.
                    if !hub.busy()
                        && let Err(error) = power.release().await
                    {
                        log::warn!("power: {error}");
                    }
                }
                Some(Some(_)) => {}
                None => return Err(zbus::Error::Failure("the bus is gone".into())),
            },
            () = async { sleep_until(until.unwrap_or(now)).await }, if until.is_some() => {
                if held {
                    gave_up = busy;
                    held = false;
                    if let Err(error) = power.release().await {
                        log::warn!("power: {error}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn music_holds_silence_lingers_and_a_stuck_song_ends() {
        let now = Instant::now();
        assert_eq!(deadline(now, true, None), None);
        assert_eq!(deadline(now, false, None), Some(now + LINGER));
        assert_eq!(deadline(now, true, Some(now)), Some(now + STUCK_LIMIT));
    }
}
