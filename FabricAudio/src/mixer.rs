//! A mixer: any number of sounds played at once on one output, from a thread of its own, as a game plays its sound
//! effects and music. Each sound (a [`Source`]: samples in memory, or a stream made as it plays) has its own rate and
//! channels, a volume and a speed (2 plays it an octave up, in half the time); the mixer turns it to the output's rate
//! and channels, adds it in, and lets it go when it ends. While nothing plays, the thread waits and writes nothing.

use crate::{AudioError, Format, Output, Sink};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// A sound to mix: its format, and its samples as it plays.
pub trait Source: Send + 'static {
    /// Its rate and channels.
    fn format(&self) -> Format;
    /// Fills `out` (whole frames of its channels) with its next samples, from -1 to 1, interleaved; gives how many it
    /// wrote. Fewer than `out.len()` means it has ended.
    fn fill(&mut self, out: &mut [f32]) -> usize;
}

/// Samples in memory, played once.
pub struct Samples {
    format: Format,
    samples: Arc<Vec<f32>>,
    at: usize,
}

impl Samples {
    /// `samples` (interleaved, in `format`) from their start.
    pub fn new(format: Format, samples: Arc<Vec<f32>>) -> Samples {
        Samples { format, samples, at: 0 }
    }
}

impl Source for Samples {
    fn format(&self) -> Format {
        self.format
    }

    fn fill(&mut self, out: &mut [f32]) -> usize {
        let n = out.len().min(self.samples.len() - self.at);
        out[..n].copy_from_slice(&self.samples[self.at..self.at + n]);
        self.at += n;
        n
    }
}

/// Which playing sound: given by [`Mixer::play`], to stop it with [`Mixer::stop`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Voice(u64);

enum Command {
    Play(Voice, Box<dyn Source>, f32, f32),
    Stop(Voice),
    StopAll,
    Quit,
}

/// What the mixer's thread and the app share.
struct Shared {
    /// Sounds playing.
    playing: AtomicUsize,
    /// Why the output failed, when it did.
    error: Mutex<Option<AudioError>>,
    quit: AtomicBool,
    /// Commands the thread has acted on (so a test knows it has, without waiting for time).
    handled: AtomicU64,
}

/// Frames mixed and written at a time: about 10 ms at 48 kHz, so a sound starts that soon after it's asked for.
const PIECE: usize = 512;
/// Frames read from a sound at a time.
const READ: usize = 256;

/// Plays any number of sounds at once on one output, from a thread of its own.
pub struct Mixer {
    format: Format,
    shared: Arc<Shared>,
    commands: Sender<Command>,
    next: AtomicU64,
    thread: Option<JoinHandle<()>>,
}

impl Mixer {
    /// A mixer writing to `sink`.
    pub fn new(sink: impl Sink) -> Mixer {
        let format = sink.format();
        let shared = Arc::new(Shared { playing: AtomicUsize::new(0), error: Mutex::new(None), quit: AtomicBool::new(false), handled: AtomicU64::new(0) });
        let (commands, inbox) = channel();
        let thread = {
            let shared = shared.clone();
            std::thread::spawn(move || run(sink, &shared, &inbox))
        };
        Mixer { format, shared, commands, next: AtomicU64::new(1), thread: Some(thread) }
    }

    /// A mixer on the computer's default output, at `format`.
    pub fn open_default(format: Format) -> Result<Mixer, AudioError> {
        Ok(Mixer::new(Output::open_default(format)?))
    }

    /// The output's format.
    pub fn format(&self) -> Format {
        self.format
    }

    /// Starts `source` at `volume` (1 as it is; 0 silent) and `speed` (1 as it is; 2 an octave up, in half the time;
    /// kept from 0.01 to 100), alongside whatever else plays.
    pub fn play(&self, source: impl Source, volume: f32, speed: f32) -> Voice {
        let voice = Voice(self.next.fetch_add(1, Ordering::Relaxed));
        let volume = if volume.is_finite() { volume.max(0.0) } else { 0.0 };
        let speed = if speed.is_finite() { speed.clamp(0.01, 100.0) } else { 1.0 };
        let _ = self.commands.send(Command::Play(voice, Box::new(source), volume, speed));
        voice
    }

    /// Starts `samples` (interleaved, in `format`), as `play` does.
    pub fn play_samples(&self, format: Format, samples: Arc<Vec<f32>>, volume: f32, speed: f32) -> Voice {
        self.play(Samples::new(format, samples), volume, speed)
    }

    /// Stops `voice` (nothing when it has ended).
    pub fn stop(&self, voice: Voice) {
        let _ = self.commands.send(Command::Stop(voice));
    }

    /// Stops every sound.
    pub fn stop_all(&self) {
        let _ = self.commands.send(Command::StopAll);
    }

    /// Sounds playing, as of the last piece mixed.
    pub fn playing(&self) -> usize {
        self.shared.playing.load(Ordering::SeqCst)
    }

    /// Why the output failed, when it did (once: taken). The sounds playing then were let go; later ones try again.
    pub fn take_error(&self) -> Option<AudioError> {
        self.shared.error.lock().ok().and_then(|mut e| e.take())
    }
}

impl Drop for Mixer {
    fn drop(&mut self) {
        self.shared.quit.store(true, Ordering::SeqCst);
        let _ = self.commands.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A sound playing: its source, and its frames read but not yet passed.
struct Playing {
    voice: Voice,
    source: Box<dyn Source>,
    channels: usize,
    volume: f32,
    /// Source frames for each output frame.
    step: f64,
    /// Frames read from the source, interleaved, and where in them the next output frame falls.
    buf: Vec<f32>,
    pos: f64,
    ended: bool,
}

impl Playing {
    fn new(voice: Voice, source: Box<dyn Source>, volume: f32, speed: f32, out_rate: u32) -> Playing {
        let format = source.format();
        let step = f64::from(format.sample_rate.max(1)) * f64::from(speed) / f64::from(out_rate.max(1));
        Playing { voice, channels: usize::from(format.channels.max(1)), source, volume, step, buf: Vec::new(), pos: 0.0, ended: false }
    }

    fn frames(&self) -> usize {
        self.buf.len() / self.channels
    }

    /// Reads until frame `i + 1` is there, or the source ends.
    fn read_to(&mut self, i: usize) {
        while !self.ended && self.frames() <= i + 1 {
            let at = self.buf.len();
            self.buf.resize(at + READ * self.channels, 0.0);
            let n = self.source.fill(&mut self.buf[at..]);
            let n = n - n % self.channels;
            self.buf.truncate(at + n);
            if n < READ * self.channels {
                self.ended = true;
            }
        }
    }

    /// Adds its next output frames into `out` (`channels` interleaved), as many as it has up to filling it; gives how
    /// many (fewer once it has ended).
    fn mix_into(&mut self, out: &mut [f32], channels: usize) -> usize {
        let frames = out.len() / channels;
        let c = self.channels;
        for f in 0..frames {
            let i = self.pos as usize;
            self.read_to(i);
            if i >= self.frames() {
                return f;
            }
            // Linear between this frame and the next (the last frame alone)
            let u = (self.pos - i as f64) as f32;
            let next = if i + 1 < self.frames() { i + 1 } else { i };
            let sample = |k: usize| {
                let k = k.min(c - 1);
                self.buf[i * c + k] * (1.0 - u) + self.buf[next * c + k] * u
            };
            let o = &mut out[f * channels..(f + 1) * channels];
            if c == channels {
                for (k, v) in o.iter_mut().enumerate() {
                    *v += sample(k) * self.volume;
                }
            } else if channels == 1 {
                // Many to one: their average
                o[0] += (0..c).map(sample).sum::<f32>() / c as f32 * self.volume;
            } else {
                // One to many: on each; otherwise channel by channel, the source's last for any more
                for (k, v) in o.iter_mut().enumerate() {
                    *v += sample(if c == 1 { 0 } else { k }) * self.volume;
                }
            }
            self.pos += self.step;
        }
        // Passed frames let go
        let passed = (self.pos as usize).min(self.frames());
        if passed > 0 {
            self.buf.drain(..passed * c);
            self.pos -= passed as f64;
        }
        frames
    }
}

/// The mixer's thread: waits while nothing plays; otherwise mixes a piece at a time, acting on commands between.
fn run(mut sink: impl Sink, shared: &Shared, inbox: &Receiver<Command>) {
    let format = sink.format();
    let channels = usize::from(format.channels.max(1));
    let mut playing: Vec<Playing> = Vec::new();
    let mut piece = vec![0.0f32; PIECE * channels];
    loop {
        // Every command waiting (blocking for one while nothing plays)
        loop {
            let command = if playing.is_empty() {
                match inbox.recv() {
                    Ok(c) => c,
                    Err(_) => return,
                }
            } else {
                match inbox.try_recv() {
                    Ok(c) => c,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            };
            match command {
                Command::Play(voice, source, volume, speed) => playing.push(Playing::new(voice, source, volume, speed, format.sample_rate)),
                Command::Stop(voice) => playing.retain(|p| p.voice != voice),
                Command::StopAll => playing.clear(),
                Command::Quit => return,
            }
            shared.playing.store(playing.len(), Ordering::SeqCst);
            shared.handled.fetch_add(1, Ordering::SeqCst);
        }
        if shared.quit.load(Ordering::SeqCst) {
            return;
        }
        piece.iter_mut().for_each(|v| *v = 0.0);
        let mut mixed = 0;
        playing.retain_mut(|p| {
            let n = p.mix_into(&mut piece, channels);
            mixed = mixed.max(n);
            n == PIECE
        });
        // (Sounds that had ended with the last piece: nothing to write)
        if mixed == 0 {
            shared.playing.store(playing.len(), Ordering::SeqCst);
            continue;
        }
        for v in piece.iter_mut() {
            *v = crate::player::within_one(*v);
        }
        if let Err(err) = sink.write(&piece) {
            if let Ok(mut e) = shared.error.lock() {
                *e = Some(err);
            }
            playing.clear();
        }
        shared.playing.store(playing.len(), Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver as Rx, SyncSender, sync_channel};

    /// A sink that says when the thread has a piece ready (`entered`), then waits for the test to take it (`pieces`),
    /// so the test sets the pace: what it asks for once a piece is ready joins the piece after.
    struct Stepped {
        format: Format,
        entered: Sender<()>,
        pieces: SyncSender<Vec<f32>>,
        fail: bool,
    }

    impl Sink for Stepped {
        fn format(&self) -> Format {
            self.format
        }
        fn write(&mut self, samples: &[f32]) -> Result<(), AudioError> {
            if self.fail {
                return Err(AudioError::Write(String::from("unplugged")));
            }
            let _ = self.entered.send(());
            self.pieces.send(samples.to_vec()).map_err(|_| AudioError::Write(String::from("the test went")))
        }
    }

    /// (The mixer last: it goes after what its thread may be waiting on, so a test that fails ends, rather than
    /// waiting for a thread that waits for the test to take a piece.)
    struct Test {
        entered: Rx<()>,
        pieces: Rx<Vec<f32>>,
        mixer: Mixer,
    }

    impl Test {
        fn new(rate: u32, channels: u16) -> Test {
            let (entered_tx, entered) = channel();
            let (tx, pieces) = sync_channel(0);
            let mixer = Mixer::new(Stepped { format: Format { sample_rate: rate, channels }, entered: entered_tx, pieces: tx, fail: false });
            Test { mixer, entered, pieces }
        }

        /// Waits until the next piece is mixed (what's asked for from now on joins the piece after it).
        fn ready(&self) {
            self.entered.recv().unwrap();
        }

        /// The next piece.
        fn take(&self) -> Vec<f32> {
            self.pieces.recv().unwrap()
        }

        /// Waits until nothing plays, and checks nothing more is written.
        fn done(&self) {
            until(&self.mixer, |m| m.playing() == 0);
            assert!(self.pieces.try_recv().is_err(), "nothing written once nothing plays");
        }
    }

    /// Waits until `done` holds for the mixer, or fails.
    fn until(m: &Mixer, done: impl Fn(&Mixer) -> bool) {
        let started = std::time::Instant::now();
        while !done(m) {
            assert!(started.elapsed() < std::time::Duration::from_secs(60), "the mixer never got there: {} playing", m.playing());
            std::thread::yield_now();
        }
    }

    fn handled(m: &Mixer) -> u64 {
        m.shared.handled.load(Ordering::SeqCst)
    }

    fn mono(rate: u32) -> Format {
        Format { sample_rate: rate, channels: 1 }
    }

    /// A source that never ends: `value` always.
    struct Steady(f32);

    impl Source for Steady {
        fn format(&self) -> Format {
            mono(1000)
        }
        fn fill(&mut self, out: &mut [f32]) -> usize {
            out.iter_mut().for_each(|v| *v = self.0);
            out.len()
        }
    }

    #[test]
    fn sounds_played_together_add_up_at_their_volumes_and_end() {
        let t = Test::new(1000, 1);
        let a: Vec<f32> = (0..PIECE + 100).map(|i| (i % 10) as f32 / 100.0).collect();
        t.mixer.play_samples(mono(1000), Arc::new(a.clone()), 1.0, 1.0);
        t.ready();
        t.mixer.play_samples(mono(1000), Arc::new(vec![0.25; 50]), 0.5, 1.0);
        assert_eq!(t.take(), a[..PIECE], "the first alone");
        let second = t.take();
        for (i, &v) in second.iter().enumerate() {
            let want = a.get(PIECE + i).copied().unwrap_or(0.0) + if i < 50 { 0.125 } else { 0.0 };
            assert!((v - want).abs() < 1e-6, "{i}: {v} not {want}");
        }
        t.done();
    }

    #[test]
    fn channels_are_turned_to_the_outputs() {
        // Mono to stereo: on both
        let t = Test::new(1000, 2);
        t.mixer.play_samples(mono(1000), Arc::new(vec![0.5; PIECE]), 1.0, 1.0);
        assert!(t.take().iter().all(|&v| v == 0.5));
        t.done();
        // Stereo to stereo: each on its own
        t.mixer.play_samples(Format { sample_rate: 1000, channels: 2 }, Arc::new([0.1, -0.2].repeat(PIECE)), 1.0, 1.0);
        assert!(t.take().chunks(2).all(|f| f == [0.1, -0.2]));
        t.done();
        // Stereo to mono: their average
        let t = Test::new(1000, 1);
        t.mixer.play_samples(Format { sample_rate: 1000, channels: 2 }, Arc::new([0.4, 0.2].repeat(PIECE)), 1.0, 1.0);
        assert!(t.take().iter().all(|&v| (v - 0.3).abs() < 1e-6));
        t.done();
    }

    #[test]
    fn a_sound_at_another_rate_or_speed_takes_as_long_as_it_should() {
        // 500 frames at 500 Hz is a second: 1000 frames at 1000 Hz, in a straight line between its own
        let t = Test::new(1000, 1);
        let ramp: Vec<f32> = (1..=500).map(|i| i as f32 / 1000.0).collect();
        t.mixer.play_samples(mono(500), Arc::new(ramp), 1.0, 1.0);
        let mut out = t.take();
        out.extend(t.take());
        assert!((out[0] - 0.001).abs() < 1e-6 && (out[1] - 0.0015).abs() < 1e-6 && (out[2] - 0.002).abs() < 1e-6, "{:?}", &out[..3]);
        assert_eq!(out.iter().filter(|&&v| v != 0.0).count(), 1000);
        t.done();
        // At speed 2, 1000 frames at 1000 Hz take half a second
        t.mixer.play_samples(mono(1000), Arc::new(vec![0.5; 1000]), 1.0, 2.0);
        assert_eq!(t.take().iter().filter(|&&v| v == 0.5).count(), 500);
        t.done();
    }

    #[test]
    fn stopping_lets_a_sound_go_and_loud_sums_are_kept_within_one() {
        let t = Test::new(1000, 1);
        let first = t.mixer.play(Steady(0.75), 1.0, 1.0);
        t.ready();
        t.mixer.play(Steady(0.75), 1.0, 1.0);
        assert!(t.take().iter().all(|&v| v == 0.75));
        t.ready();
        t.mixer.stop(first);
        assert!(t.take().iter().all(|&v| v == 1.0), "1.5 kept to 1");
        t.ready();
        t.mixer.stop_all();
        assert!(t.take().iter().all(|&v| v == 0.75), "the one left");
        t.done();
    }

    /// A sound whose samples aren't numbers (a float file's may be anything) is silence, not what the device is
    /// given.
    #[test]
    fn samples_that_arent_numbers_are_silence() {
        let t = Test::new(1000, 1);
        t.mixer.play(Steady(f32::NAN), 1.0, 1.0);
        t.ready();
        assert!(t.take().iter().all(|&v| v == 0.0));
        t.ready();
        t.mixer.stop_all();
        t.take();
        t.done();
    }

    #[test]
    fn a_failed_output_is_said_and_its_sounds_let_go() {
        let (entered, _) = channel();
        let (tx, _pieces) = sync_channel(0);
        let m = Mixer::new(Stepped { format: mono(1000), entered, pieces: tx, fail: true });
        m.play(Steady(0.5), 1.0, 1.0);
        until(&m, |m| handled(m) == 1 && m.playing() == 0);
        assert_eq!(m.take_error(), Some(AudioError::Write(String::from("unplugged"))));
        assert_eq!(m.take_error(), None);
    }

    #[test]
    fn samples_fill_until_they_end() {
        let mut s = Samples::new(mono(1000), Arc::new(vec![1.0, 2.0, 3.0]));
        let mut out = [0.0; 2];
        assert_eq!(s.fill(&mut out), 2);
        assert_eq!(s.fill(&mut out), 1);
        assert_eq!(out[0], 3.0);
        assert_eq!(s.fill(&mut out), 0);
    }
}
