//! Time that goes on while the watch sleeps. `Instant` stops then, and a
//! limit of minutes would last for hours on a watch that sleeps most of them.

use std::{mem::MaybeUninit, thread, time::Duration};

use tokio::sync::mpsc;

/// Since the boot, sleep included.
pub fn now() -> Duration {
    let mut time = MaybeUninit::<libc::timespec>::zeroed();
    // SAFETY: the pointer is valid, and all zeroes is a valid `timespec`
    // should the call fail.
    let time = unsafe {
        libc::clock_gettime(libc::CLOCK_BOOTTIME, time.as_mut_ptr());
        time.assume_init()
    };
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

fn pause(length: Duration) {
    let request = libc::timespec {
        tv_sec: length.as_secs() as libc::time_t,
        tv_nsec: length.subsec_nanos() as _,
    };
    // SAFETY: a valid request, and no remainder is asked for.
    let result =
        unsafe { libc::clock_nanosleep(libc::CLOCK_BOOTTIME, 0, &request, std::ptr::null_mut()) };
    if result != 0 && result != libc::EINTR {
        // Without this a clock that is refused would spin.
        thread::sleep(length);
    }
}

/// Ticks every `period`, sleep included. It does not wake the watch: a tick
/// that came due meanwhile comes when the watch wakes.
pub fn ticks(period: Duration) -> mpsc::Receiver<()> {
    let (sender, receiver) = mpsc::channel(1);
    thread::spawn(move || {
        loop {
            pause(period);
            if sender.blocking_send(()).is_err() {
                return;
            }
        }
    });
    receiver
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_clock_moves_and_ticks() {
        let start = now();
        let mut ticks = ticks(Duration::from_millis(20));
        ticks.recv().await.unwrap();
        ticks.recv().await.unwrap();
        assert!(now() - start >= Duration::from_millis(40));
    }
}
