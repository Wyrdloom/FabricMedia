//! A player: sound played from a thread of its own while the app goes on, started, paused, resumed and stopped, its
//! position and volume read and set at any time. It writes to any [`Sink`] (an [`Output`](crate::Output), or a
//! test's), a short piece at a time so pausing and stopping take effect at once.

use crate::{AudioError, Format, Output};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Where sound goes: an output, or a stand-in for one in tests.
pub trait Sink: Send + 'static {
    fn format(&self) -> Format;
    /// Plays whole frames, waiting while the device is full.
    fn write(&mut self, samples: &[f32]) -> Result<(), AudioError>;
}

impl Sink for Output {
    fn format(&self) -> Format {
        Output::format(self)
    }
    fn write(&mut self, samples: &[f32]) -> Result<(), AudioError> {
        Output::write(self, samples)
    }
}

/// What the player is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Stopped,
    Playing,
    Paused,
    /// It played to the end.
    Ended,
}

enum Command {
    Play(Arc<Vec<f32>>),
    Pause,
    Resume,
    Stop,
    Seek(u64),
    Quit,
}

/// What the player's thread and the app share.
struct Shared {
    /// Frames played of what's playing.
    position: AtomicU64,
    /// Volume, as an f32's bits, 0 to 1.
    volume: AtomicU32,
    state: Mutex<State>,
    /// Why playing stopped, when it failed.
    error: Mutex<Option<AudioError>>,
    quit: AtomicBool,
    /// Commands the thread has acted on (so a test knows it has, without waiting for time).
    handled: AtomicU64,
}

/// Frames written at a time: about 20 ms at 48 kHz, so a pause or stop takes effect that soon.
const PIECE: usize = 1024;

/// Plays sound on a thread of its own.
pub struct Player {
    format: Format,
    shared: Arc<Shared>,
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    /// A player writing to `sink`.
    pub fn new(sink: impl Sink) -> Player {
        let format = sink.format();
        let shared = Arc::new(Shared { position: AtomicU64::new(0), volume: AtomicU32::new(1.0f32.to_bits()), state: Mutex::new(State::Stopped), error: Mutex::new(None), quit: AtomicBool::new(false), handled: AtomicU64::new(0) });
        let (commands, inbox) = channel();
        let thread = {
            let shared = shared.clone();
            std::thread::spawn(move || run(sink, &shared, &inbox))
        };
        Player { format, shared, commands, thread: Some(thread) }
    }

    /// A player on the computer's default output, at `format`.
    pub fn open_default(format: Format) -> Result<Player, AudioError> {
        Ok(Player::new(Output::open_default(format)?))
    }

    pub fn format(&self) -> Format {
        self.format
    }

    /// Plays `samples` (interleaved, in the player's format) from their start, in place of what was playing.
    pub fn play(&self, samples: Arc<Vec<f32>>) {
        self.set_state(State::Playing);
        self.shared.position.store(0, Ordering::SeqCst);
        let _ = self.commands.send(Command::Play(samples));
    }

    pub fn pause(&self) {
        if self.state() == State::Playing {
            self.set_state(State::Paused);
            let _ = self.commands.send(Command::Pause);
        }
    }

    pub fn resume(&self) {
        if self.state() == State::Paused {
            self.set_state(State::Playing);
            let _ = self.commands.send(Command::Resume);
        }
    }

    /// Stops, back at the start.
    pub fn stop(&self) {
        self.set_state(State::Stopped);
        self.shared.position.store(0, Ordering::SeqCst);
        let _ = self.commands.send(Command::Stop);
    }

    /// Goes to `frame` of what's playing (or paused).
    pub fn seek(&self, frame: u64) {
        self.shared.position.store(frame, Ordering::SeqCst);
        let _ = self.commands.send(Command::Seek(frame));
    }

    /// Frames played so far.
    pub fn position(&self) -> u64 {
        self.shared.position.load(Ordering::SeqCst)
    }

    /// Seconds played so far.
    pub fn seconds(&self) -> f64 {
        self.position() as f64 / f64::from(self.format.sample_rate.max(1))
    }

    pub fn state(&self) -> State {
        self.shared.state.lock().map(|s| *s).unwrap_or(State::Stopped)
    }

    fn set_state(&self, state: State) {
        if let Ok(mut s) = self.shared.state.lock() {
            *s = state;
        }
    }

    /// Volume, 0 (silent) to 1 (as the sound is).
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.shared.volume.load(Ordering::SeqCst))
    }

    pub fn set_volume(&self, volume: f32) {
        let v = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 };
        self.shared.volume.store(v.to_bits(), Ordering::SeqCst);
    }

    /// Why playing stopped, when the output failed (once: taken).
    pub fn take_error(&self) -> Option<AudioError> {
        self.shared.error.lock().ok().and_then(|mut e| e.take())
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.quit.store(true, Ordering::SeqCst);
        let _ = self.commands.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The player's thread: waits for something to play, then writes it a piece at a time, between commands.
fn run(mut sink: impl Sink, shared: &Shared, inbox: &Receiver<Command>) {
    let channels = usize::from(sink.format().channels.max(1));
    let mut playing: Option<Arc<Vec<f32>>> = None;
    let mut paused = false;
    let mut at = 0usize;
    let mut piece = Vec::with_capacity(PIECE * channels);
    loop {
        // Waiting (nothing playing, or paused) blocks on the next command; playing only looks
        let command = if playing.is_none() || paused {
            match inbox.recv() {
                Ok(c) => Some(c),
                Err(_) => return,
            }
        } else {
            match inbox.try_recv() {
                Ok(c) => Some(c),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return,
            }
        };
        if command.is_some() {
            shared.handled.fetch_add(1, Ordering::SeqCst);
        }
        match command {
            Some(Command::Play(samples)) => {
                playing = Some(samples);
                paused = false;
                at = 0;
                continue;
            }
            Some(Command::Pause) => {
                paused = true;
                continue;
            }
            Some(Command::Resume) => {
                paused = false;
                continue;
            }
            Some(Command::Stop) => {
                playing = None;
                continue;
            }
            Some(Command::Seek(frame)) => {
                at = (frame as usize * channels).min(playing.as_ref().map_or(0, |p| p.len()));
                continue;
            }
            Some(Command::Quit) => return,
            None => {}
        }
        if shared.quit.load(Ordering::SeqCst) {
            return;
        }
        let Some(samples) = playing.clone() else { continue };
        if at >= samples.len() {
            playing = None;
            if let Ok(mut s) = shared.state.lock()
                && *s == State::Playing
            {
                *s = State::Ended;
            }
            continue;
        }
        let end = (at + PIECE * channels).min(samples.len());
        let volume = f32::from_bits(shared.volume.load(Ordering::SeqCst));
        piece.clear();
        piece.extend(samples[at..end].iter().map(|s| s * volume));
        if let Err(err) = sink.write(&piece) {
            if let Ok(mut e) = shared.error.lock() {
                *e = Some(err);
            }
            if let Ok(mut s) = shared.state.lock() {
                *s = State::Stopped;
            }
            playing = None;
            continue;
        }
        at = end;
        shared.position.store((at / channels) as u64, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver as Rx, SyncSender, sync_channel};

    /// A sink that hands each piece to the test, waiting for the test to take it (`ahead` pieces may wait), so the
    /// test sets the pace.
    struct Stepped {
        format: Format,
        pieces: SyncSender<Vec<f32>>,
    }

    impl Sink for Stepped {
        fn format(&self) -> Format {
            self.format
        }
        fn write(&mut self, samples: &[f32]) -> Result<(), AudioError> {
            self.pieces.send(samples.to_vec()).map_err(|_| AudioError::Write(String::from("the test went")))
        }
    }

    fn player(ahead: usize) -> (Player, Rx<Vec<f32>>) {
        let (tx, rx) = sync_channel(ahead);
        (Player::new(Stepped { format: Format { sample_rate: 1000, channels: 2 }, pieces: tx }), rx)
    }

    /// Waits until `done` holds for the player, or fails.
    fn until(p: &Player, done: impl Fn(&Player) -> bool) {
        let started = std::time::Instant::now();
        while !done(p) {
            assert!(started.elapsed() < std::time::Duration::from_secs(10), "the player never got there: {:?} at {}", p.state(), p.position());
            std::thread::yield_now();
        }
    }

    /// The commands the thread has acted on.
    fn handled(p: &Player) -> u64 {
        p.shared.handled.load(Ordering::SeqCst)
    }

    #[test]
    fn it_plays_piece_by_piece_to_the_end_at_its_volume() {
        let (p, pieces) = player(0);
        let sound: Vec<f32> = (0..2500 * 2).map(|i| (i % 7) as f32 / 10.0).collect();
        p.set_volume(0.5);
        p.play(Arc::new(sound.clone()));
        assert_eq!(p.state(), State::Playing);
        let first = pieces.recv().unwrap();
        assert_eq!(first.len(), PIECE * 2);
        assert_eq!(first[..4], [0.0, 0.05, 0.1, 0.15], "at half volume");
        let mut played = first.len();
        while played < sound.len() {
            played += pieces.recv().unwrap().len();
        }
        assert_eq!(played, sound.len());
        until(&p, |p| p.state() == State::Ended);
        assert_eq!((p.position(), p.seconds()), (2500, 2.5));
        assert_eq!(p.volume(), 0.5);
        p.set_volume(3.0);
        assert_eq!(p.volume(), 1.0);
    }

    #[test]
    fn pausing_holds_it_where_it_is_and_stopping_goes_back_to_the_start() {
        // (Room for 2 pieces: the thread blocks writing once they're full, and acts on a command only between pieces,
        // so the test takes them while it waits, as a sound card would)
        let (p, pieces) = player(2);
        let take = || while pieces.try_recv().is_ok() {};
        p.play(Arc::new(vec![0.1; 100 * PIECE * 2]));
        // Paused once the sink is full and the thread waits to write the third piece, which it must finish first
        until(&p, |p| handled(p) == 1 && p.position() == 2 * PIECE as u64);
        p.pause();
        assert_eq!(p.state(), State::Paused);
        until(&p, |p| {
            take();
            handled(p) == 2
        });
        // Paused: the thread writes nothing more, whatever it acts on
        take();
        let held = p.position();
        p.seek(held);
        until(&p, |p| handled(p) == 3);
        assert!(pieces.try_recv().is_err(), "nothing plays while paused");
        assert_eq!(p.position(), held);
        p.resume();
        until(&p, |p| {
            take();
            p.position() > held
        });
        p.stop();
        assert_eq!((p.state(), p.position()), (State::Stopped, 0));
    }
}
