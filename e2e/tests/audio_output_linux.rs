//! Sound written to this computer's ALSA (its `null` device, which plays nowhere). It needs ALSA (`libasound.so.2`),
//! and fails without it: an end-to-end test, run only on a developer's computer.
#![cfg(target_os = "linux")]

use fabric_audio::{AudioError, Format, Output};

/// Writing, a part frame left off, and draining work; a device that isn't there says so.
#[test]
fn sound_is_written_to_alsas_null_device() {
    let mut out = Output::open("null", Format { sample_rate: 48_000, channels: 2 }).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.format(), Format { sample_rate: 48_000, channels: 2 });
    let tone: Vec<f32> = (0..4_801).map(|i| (i as f32 * 0.05).sin() * 0.2).collect();
    out.write(&tone).unwrap();
    out.drain().unwrap();
    assert!(matches!(Output::open("no-such-device-for-fabric", Format { sample_rate: 48_000, channels: 2 }), Err(AudioError::Device(_))));
}

/// The `null` device, counting the frames written to it, its first write held until the test lets it go.
struct Counted(Output, std::sync::Arc<std::sync::atomic::AtomicUsize>, Option<std::sync::mpsc::Receiver<()>>);

impl fabric_audio::Sink for Counted {
    fn format(&self) -> Format {
        self.0.format()
    }
    fn write(&mut self, samples: &[f32]) -> Result<(), AudioError> {
        if let Some(gate) = self.2.take() {
            let _ = gate.recv();
        }
        self.0.write(samples)?;
        self.1.fetch_add(samples.len() / usize::from(self.0.format().channels), std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

/// A mixer on the `null` device plays a sound at the device's rate and one at another rate and speed at once, each
/// to its end.
#[test]
fn a_mixer_plays_sounds_at_once_on_alsas_null_device() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let format = Format { sample_rate: 48_000, channels: 2 };
    let written = Arc::new(AtomicUsize::new(0));
    let (open, gate) = std::sync::mpsc::channel();
    let mixer = fabric_audio::Mixer::new(Counted(Output::open("null", format).unwrap_or_else(|e| panic!("{e}")), written.clone(), Some(gate)));
    let tone = |rate: u32| Arc::new((0..rate / 20).map(|i| (i as f32 * 0.05).sin() * 0.2).collect::<Vec<f32>>());
    mixer.play_samples(Format { sample_rate: 48_000, channels: 1 }, tone(48_000), 1.0, 1.0);
    mixer.play_samples(Format { sample_rate: 22_050, channels: 1 }, tone(22_050), 0.5, 1.5);
    // (The first piece held until both are asked for: the second joins the next piece at the latest)
    open.send(()).unwrap();
    // The longer is 2400 frames at 48 kHz (the other about 1600): written through, and nothing left playing
    let started = std::time::Instant::now();
    while written.load(Ordering::SeqCst) < 2400 || mixer.playing() > 0 {
        assert!(started.elapsed() < std::time::Duration::from_secs(60), "still playing after {} frames", written.load(Ordering::SeqCst));
        std::thread::yield_now();
    }
    assert_eq!(mixer.take_error(), None);
}
