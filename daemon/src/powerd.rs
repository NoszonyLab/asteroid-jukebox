//! `jukebox-powerd`: while music plays, no suspend and a floor under the CPU
//! frequency. Runs as root, started over the system bus, and does nothing
//! else: the caller says only when.
//!
//! With the display off the governor stays near 270 MHz, at which Soloist
//! plays at 39 % of its pace; 533 MHz is enough (measured on an Exynos W920).

use std::{
    collections::BTreeSet,
    fs, io,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use futures_util::StreamExt as _;
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::Notify,
};
use zbus::{Connection, fdo, interface, message::Header};

const NAME: &str = "org.asteroidos.JukeboxPower";
const PATH: &str = "/org/asteroidos/JukeboxPower";
const WAKE_LOCK: &str = "jukebox";
const FLOOR_KHZ: u32 = 533_000;
const POLICY: &str = "/sys/devices/system/cpu/cpu0/cpufreq";
const POWER: &str = "/sys/power";
const UNUSED_LIMIT: Duration = Duration::from_secs(30);

fn read_khz(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// The lowest frequency the CPU has that is at least the floor.
fn floor(available: &str) -> Option<u32> {
    available
        .split_whitespace()
        .filter_map(|khz| khz.parse().ok())
        .filter(|khz| *khz >= FLOOR_KHZ)
        .min()
}

fn apply(on: bool, policy: &Path, power: &Path) -> io::Result<()> {
    let lock = if on { "wake_lock" } else { "wake_unlock" };
    // Suspend matters more than speed: one failing must not skip the other.
    let wake = fs::write(power.join(lock), WAKE_LOCK);
    let minimum = if on {
        fs::read_to_string(policy.join("scaling_available_frequencies"))
            .ok()
            .and_then(|list| floor(&list))
            .unwrap_or(FLOOR_KHZ)
    } else {
        read_khz(&policy.join("cpuinfo_min_freq")).unwrap_or(0)
    };
    let speed = fs::write(policy.join("scaling_min_freq"), minimum.to_string());
    if let Err(error) = speed {
        log::warn!("the CPU frequency stays as it is: {error}");
    }
    match wake {
        // Nothing was locked, as after a start that only cleans up.
        Err(error) if !on && error.kind() == io::ErrorKind::InvalidInput => Ok(()),
        wake => wake,
    }
}

#[derive(Default)]
struct Holders {
    names: Mutex<BTreeSet<String>>,
    changed: Notify,
}

impl Holders {
    fn set(&self, name: &str, on: bool) -> io::Result<()> {
        let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        let was = !names.is_empty();
        if on {
            names.insert(name.to_string());
        } else {
            names.remove(name);
        }
        let is = !names.is_empty();
        self.changed.notify_one();
        if was == is {
            return Ok(());
        }
        let applied = apply(is, Path::new(POLICY), Path::new(POWER));
        if is && applied.is_err() {
            // The caller is told it failed, so it will not release either.
            names.remove(name);
            let _ = apply(false, Path::new(POLICY), Path::new(POWER));
        }
        applied
    }

    fn used(&self) -> bool {
        !self
            .names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    }
}

struct Power(Arc<Holders>);

impl Power {
    fn set(&self, header: &Header<'_>, on: bool) -> fdo::Result<()> {
        let sender = header
            .sender()
            .ok_or_else(|| fdo::Error::AccessDenied("no sender".into()))?;
        self.0
            .set(sender.as_str(), on)
            .map_err(|error| fdo::Error::IOError(error.to_string()))
    }
}

#[interface(name = "org.asteroidos.JukeboxPower1")]
impl Power {
    /// Until it is released, or the caller leaves the bus.
    async fn hold(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> fdo::Result<()> {
        self.set(&header, true)?;
        // A caller that died meanwhile may have been released before it held.
        if let Some(sender) = header.sender() {
            let bus = fdo::DBusProxy::new(connection).await?;
            if !bus.name_has_owner(sender.clone().into()).await? {
                self.set(&header, false)?;
            }
        }
        Ok(())
    }

    fn release(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<()> {
        self.set(&header, false)
    }
}

async fn serve() -> anyhow::Result<()> {
    let holders = Arc::new(Holders::default());
    let connection = zbus::connection::Builder::system()?
        .serve_at(PATH, Power(Arc::clone(&holders)))?
        .build()
        .await?;
    let bus = fdo::DBusProxy::new(&connection).await?;
    // Before the name: the call that started this service waits for it, and its
    // caller may leave right after.
    let mut owners = bus.receive_name_owner_changed().await?;
    connection.request_name(NAME).await?;
    let mut terminate = signal(SignalKind::terminate())?;
    loop {
        let unused = !holders.used();
        tokio::select! {
            // A hold that just came wins over leaving unused.
            biased;
            _ = terminate.recv() => return Ok(()),
            () = holders.changed.notified() => {}
            () = tokio::time::sleep(UNUSED_LIMIT), if unused => return Ok(()),
            change = owners.next() => {
                let Some(change) = change else { anyhow::bail!("the bus is gone") };
                let args = change.args()?;
                if args.new_owner().is_none()
                    && let Err(error) = holders.set(args.name().as_str(), false)
                {
                    log::error!("release: {error}");
                }
            }
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    // `--release` is for the unit: whatever way the service ended, nothing
    // stays held.
    if std::env::args().nth(1).as_deref() == Some("--release") {
        apply(false, Path::new(POLICY), Path::new(POWER))?;
        return Ok(());
    }
    serve().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_floor_is_a_frequency_the_cpu_has() {
        assert_eq!(floor("200000 300000 533000 667000"), Some(533_000));
        assert_eq!(floor("1000000 600000 200000"), Some(600_000));
        assert_eq!(floor("200000"), None);
    }

    #[test]
    fn no_frequency_to_set_is_no_reason_to_sleep() {
        let dir = std::env::temp_dir().join(format!("powerd-none-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        apply(true, &dir.join("none"), &dir).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("wake_lock")).unwrap(),
            WAKE_LOCK
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn holding_writes_both_and_releasing_puts_them_back() {
        let dir = std::env::temp_dir().join(format!("powerd-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("scaling_available_frequencies"),
            "200000 533000 800000\n",
        )
        .unwrap();
        fs::write(dir.join("cpuinfo_min_freq"), "200000\n").unwrap();
        apply(true, &dir, &dir).unwrap();
        assert_eq!(read_khz(&dir.join("scaling_min_freq")), Some(533_000));
        assert_eq!(
            fs::read_to_string(dir.join("wake_lock")).unwrap(),
            WAKE_LOCK
        );
        apply(false, &dir, &dir).unwrap();
        assert_eq!(read_khz(&dir.join("scaling_min_freq")), Some(200_000));
        assert_eq!(
            fs::read_to_string(dir.join("wake_unlock")).unwrap(),
            WAKE_LOCK
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
