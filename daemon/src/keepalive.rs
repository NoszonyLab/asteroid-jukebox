//! Keeps the watch from suspending while music plays, through mce.

use std::{sync::Arc, time::Duration};

use zbus::{Connection, proxy};

use crate::hub::Hub;

/// Not known until mce says; its own timeout is longer than this.
const FALLBACK_PERIOD: Duration = Duration::from_secs(30);
const CLIENT: &str = "jukeboxd";

#[proxy(
    interface = "com.nokia.mce.request",
    default_service = "com.nokia.mce",
    default_path = "/com/nokia/mce/request"
)]
trait Mce {
    #[zbus(name = "req_cpu_keepalive_period")]
    fn period(&self, context: &str) -> zbus::Result<i32>;
    #[zbus(name = "req_cpu_keepalive_start")]
    fn start(&self, context: &str) -> zbus::Result<bool>;
    #[zbus(name = "req_cpu_keepalive_stop")]
    fn stop(&self, context: &str) -> zbus::Result<bool>;
}

pub async fn run(hub: Arc<Hub>) {
    if let Err(error) = keep(hub).await {
        log::warn!("no keepalive, music may stop when the watch sleeps: {error}");
    }
}

async fn keep(hub: Arc<Hub>) -> zbus::Result<()> {
    let mce = MceProxy::new(&Connection::system().await?).await?;
    let mut shown = hub.watch();
    let mut held = false;
    let mut period = FALLBACK_PERIOD;
    loop {
        let audible = hub.audible();
        if audible {
            if !held {
                period = match mce.period(CLIENT).await {
                    Ok(seconds) if seconds > 0 => Duration::from_secs(seconds as u64),
                    _ => FALLBACK_PERIOD,
                };
            }
            match mce.start(CLIENT).await {
                Ok(_) => held = true,
                Err(error) => log::warn!("keepalive: {error}"),
            }
        } else if held {
            let _ = mce.stop(CLIENT).await;
            held = false;
        }
        tokio::select! {
            changed = shown.changed() => if changed.is_err() { return Ok(()); },
            () = tokio::time::sleep(period), if audible => {}
        }
    }
}
