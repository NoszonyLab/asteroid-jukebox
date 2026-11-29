//! PulseAudio output.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use libpulse_binding::{
    def::BufferAttr,
    sample::{Format, Spec},
    stream::Direction,
};
use libpulse_simple_binding::Simple;
use librespot_playback::{
    NUM_CHANNELS, SAMPLE_RATE,
    audio_backend::{Sink, SinkError, SinkResult},
    convert::Converter,
    decoder::AudioPacket,
    player::PlayerEvent,
};

pub type ErrorHook = Arc<dyn Fn(String) + Send + Sync>;

/// Lets a skip or a seek drop the sound that is already queued, instead of
/// playing it out before the new song.
#[derive(Default)]
pub struct AudioControl {
    stream: Mutex<Weak<Simple>>,
    waiting_for_track: AtomicBool,
    busy: AtomicBool,
}

impl AudioControl {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    pub fn handle_player_event(&self, event: &PlayerEvent) {
        match event {
            PlayerEvent::TrackChanged { .. } => self.open_gate(),
            PlayerEvent::Seeked { .. } => {
                self.flush();
                self.open_gate();
            }
            PlayerEvent::Stopped { .. } => self.stopped(),
            _ => {}
        }
    }

    /// The user chose another song: what is queued is dropped, and so is what
    /// the old decoder still sends until the new song arrives.
    pub fn interrupt(&self) {
        if !self.waiting_for_track.swap(true, Ordering::SeqCst) {
            self.flush();
        }
    }

    pub fn stopped(&self) {
        self.open_gate();
    }

    /// The player thread waits on the output, not on the network.
    pub fn output_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    fn open_gate(&self) {
        self.waiting_for_track.store(false, Ordering::SeqCst);
    }

    fn flush(&self) {
        let stream = self.lock().upgrade();
        if let Some(stream) = stream
            && let Err(error) = stream.flush()
        {
            log::debug!("flush: {error}");
        }
    }

    fn register(&self, stream: &Arc<Simple>) {
        *self.lock() = Arc::downgrade(stream);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Weak<Simple>> {
        self.stream.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn while_busy<T>(&self, work: impl FnOnce() -> T) -> T {
        self.busy.store(true, Ordering::SeqCst);
        let result = work();
        self.busy.store(false, Ordering::SeqCst);
        result
    }
}

pub struct PulseSink {
    stream: Option<Arc<Simple>>,
    report: ErrorHook,
    buffer_ms: u32,
    control: Arc<AudioControl>,
}

impl PulseSink {
    pub fn new(report: ErrorHook, buffer_ms: u32, control: Arc<AudioControl>) -> Self {
        Self {
            stream: None,
            report,
            buffer_ms,
            control,
        }
    }

    fn open(&self) -> Result<Simple, String> {
        let spec = Spec {
            format: Format::S16NE,
            channels: NUM_CHANNELS,
            rate: SAMPLE_RATE,
        };
        let attributes = BufferAttr {
            tlength: buffer_bytes(self.buffer_ms),
            ..BufferAttr::default()
        };
        Simple::new(
            None,
            "Jukebox",
            Direction::Playback,
            None,
            "Music",
            &spec,
            None,
            Some(&attributes),
        )
        .map_err(|error| format!("No sound output: {error}"))
    }

    fn fail(&mut self, message: String) -> SinkError {
        // The next start opens a new stream: the old one ends with the
        // headphones that left or the server that restarted.
        self.stream = None;
        (self.report)(message.clone());
        SinkError::OnWrite(message)
    }
}

fn buffer_bytes(buffer_ms: u32) -> u32 {
    let frame = u32::from(NUM_CHANNELS) * 2;
    SAMPLE_RATE * buffer_ms / 1000 * frame
}

fn bytes_of(samples: &[i16]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| sample.to_ne_bytes())
        .collect()
}

impl Sink for PulseSink {
    fn start(&mut self) -> SinkResult<()> {
        if self.stream.is_some() {
            return Ok(());
        }
        let control = Arc::clone(&self.control);
        match control.while_busy(|| self.open()) {
            Ok(stream) => {
                let stream = Arc::new(stream);
                self.control.register(&stream);
                self.stream = Some(stream);
                Ok(())
            }
            Err(message) => {
                (self.report)(message.clone());
                Err(SinkError::ConnectionRefused(message))
            }
        }
    }

    /// librespot treats an error here as fatal and exits the process, so a
    /// stream that cannot be drained is only logged.
    fn stop(&mut self) -> SinkResult<()> {
        if let Some(stream) = self.stream.take()
            && let Err(error) = self.control.while_busy(|| stream.drain())
        {
            log::debug!("drain: {error}");
        }
        Ok(())
    }

    fn write(&mut self, packet: AudioPacket, converter: &mut Converter) -> SinkResult<()> {
        if self.control.waiting_for_track.load(Ordering::SeqCst) {
            // Without a pace the old decoder would run to its song's end.
            std::thread::sleep(std::time::Duration::from_millis(5));
            return Ok(());
        }
        let samples = packet
            .samples()
            .map_err(|error| SinkError::OnWrite(error.to_string()))?;
        let bytes = bytes_of(&converter.f64_to_s16(samples));
        let Some(stream) = self.stream.clone() else {
            return Err(self.fail("No sound output".into()));
        };
        let control = Arc::clone(&self.control);
        control
            .while_busy(|| stream.write(&bytes))
            .map_err(|error| self.fail(format!("Sound output lost: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_buffer_is_counted_in_bytes_of_whole_frames() {
        assert_eq!(buffer_bytes(1000), 44_100 * 4);
        assert_eq!(buffer_bytes(300) % 4, 0);
    }

    #[test]
    fn an_interrupt_holds_sound_until_the_next_song_or_a_stop() {
        let control = AudioControl::new();
        control.interrupt();
        assert!(control.waiting_for_track.load(Ordering::SeqCst));
        control.stopped();
        assert!(!control.waiting_for_track.load(Ordering::SeqCst));
    }

    /// Needs a PulseAudio server: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn a_real_server_takes_sound_and_an_interrupt_drops_what_is_queued() {
        let failed = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&failed);
        let control = AudioControl::new();
        let mut sink = PulseSink::new(
            Arc::new(move |message| {
                eprintln!("{message}");
                seen.store(true, Ordering::SeqCst);
            }),
            400,
            Arc::clone(&control),
        );
        let mut converter = Converter::new(None);
        let second = || AudioPacket::Samples(vec![0.1; 44_100 * 2]);
        sink.start().unwrap();
        let started = std::time::Instant::now();
        sink.write(second(), &mut converter).unwrap();
        sink.write(second(), &mut converter).unwrap();
        // Two seconds against a 400 ms buffer: the server sets the pace.
        assert!(started.elapsed().as_millis() > 1_000);
        control.interrupt();
        let skipped = std::time::Instant::now();
        sink.write(second(), &mut converter).unwrap();
        sink.stop().unwrap();
        assert!(skipped.elapsed().as_millis() < 300);
        assert!(!failed.load(Ordering::SeqCst));
        // Pausing and playing again opens a new stream.
        control.stopped();
        sink.start().unwrap();
        sink.write(second(), &mut converter).unwrap();
        sink.stop().unwrap();
    }
}
