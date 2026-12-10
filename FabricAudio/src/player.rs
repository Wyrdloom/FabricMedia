//! A player: sound played from a thread of its own while the app goes on, started, paused, resumed and stopped, its
//! position and volume read and set at any time. It writes to any [`Sink`] (an [`Output`](crate::Output), or a
//! test's), a short piece at a time so pausing and stopping take effect at once.

use crate::{AudioError, Format, Output};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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

/// Where the player is, as the app last asked or the thread last got to.
struct Now {
    /// How many commands the app has sent: what the thread writes stands only while it has acted on them all, so its
    /// news of a moment ago (the piece it was writing when the app stopped, sought or played another sound) can't
    /// take the place of what the app has asked for since.
    asked: u64,
    /// Frames played of what's playing.
    position: u64,
    state: State,
}

/// What the player's thread and the app share.
struct Shared {
    now: Mutex<Now>,
    /// Volume, as an f32's bits, 0 to 1.
    volume: AtomicU32,
    /// Why playing stopped, when it failed.
    error: Mutex<Option<AudioError>>,
    quit: AtomicBool,
    /// Commands the thread has acted on (so a test knows it has, without waiting for time).
    handled: AtomicU64,
}

impl Shared {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The thread's news, taken only when it has acted on every command sent (`acted` of them); whether it was.
    fn tell(&self, acted: u64, news: impl FnOnce(&mut Now)) -> bool {
        let mut now = self.now();
        let current = now.asked == acted;
        if current {
            news(&mut now);
        }
        current
    }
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
        let shared = Arc::new(Shared { now: Mutex::new(Now { asked: 0, position: 0, state: State::Stopped }), volume: AtomicU32::new(1.0f32.to_bits()), error: Mutex::new(None), quit: AtomicBool::new(false), handled: AtomicU64::new(0) });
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

    /// Makes `change` to where the player is and sends the thread the command it gives, as one step: commands reach
    /// the thread in the order their changes were made.
    fn ask(&self, change: impl FnOnce(&mut Now) -> Option<Command>) {
        let mut now = self.shared.now();
        if let Some(command) = change(&mut now) {
            now.asked += 1;
            let _ = self.commands.send(command);
        }
    }

    /// Plays `samples` (interleaved, in the player's format) from their start, in place of what was playing.
    pub fn play(&self, samples: Arc<Vec<f32>>) {
        self.ask(|now| {
            (now.state, now.position) = (State::Playing, 0);
            Some(Command::Play(samples))
        });
    }

    pub fn pause(&self) {
        self.ask(|now| {
            (now.state == State::Playing).then(|| {
                now.state = State::Paused;
                Command::Pause
            })
        });
    }

    pub fn resume(&self) {
        self.ask(|now| {
            (now.state == State::Paused).then(|| {
                now.state = State::Playing;
                Command::Resume
            })
        });
    }

    /// Stops, back at the start.
    pub fn stop(&self) {
        self.ask(|now| {
            (now.state, now.position) = (State::Stopped, 0);
            Some(Command::Stop)
        });
    }

    /// Goes to `frame` of what's playing (or paused); past its end, to its end.
    pub fn seek(&self, frame: u64) {
        self.ask(|now| {
            now.position = frame;
            Some(Command::Seek(frame))
        });
    }

    /// Frames played so far.
    pub fn position(&self) -> u64 {
        self.shared.now().position
    }

    /// Seconds played so far.
    pub fn seconds(&self) -> f64 {
        self.position() as f64 / f64::from(self.format.sample_rate.max(1))
    }

    pub fn state(&self) -> State {
        self.shared.now().state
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

/// A sample as an output takes it: from -1 to 1 (a float file's may be anything, and louder than 1 isn't sound a
/// device plays), nothing for one that isn't a number.
pub(crate) fn within_one(sample: f32) -> f32 {
    if sample.is_nan() { 0.0 } else { sample.clamp(-1.0, 1.0) }
}

/// The player's thread: waits for something to play, then writes it a piece at a time, between commands.
fn run(mut sink: impl Sink, shared: &Shared, inbox: &Receiver<Command>) {
    let channels = usize::from(sink.format().channels.max(1));
    let mut playing: Option<Arc<Vec<f32>>> = None;
    let mut paused = false;
    // (The output failed, and nothing has been played since)
    let mut failed = false;
    let mut at = 0usize;
    // (Commands acted on: all the app has sent, when what's written here of where the player is stands)
    let mut acted = 0u64;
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
        if let Some(command) = command {
            acted += 1;
            match command {
                Command::Play(samples) => {
                    playing = Some(samples);
                    (paused, failed, at) = (false, false, 0);
                }
                Command::Pause => paused = true,
                Command::Resume => paused = false,
                Command::Stop => (playing, failed) = (None, false),
                Command::Seek(frame) => {
                    if let Some(samples) = &playing {
                        let whole = samples.len() - samples.len() % channels;
                        at = usize::try_from(frame).unwrap_or(usize::MAX).saturating_mul(channels).min(whole);
                    }
                }
                Command::Quit => return,
            }
            // (Where it is now, with what was written while the command was on its way)
            if playing.is_some() {
                shared.tell(acted, |now| now.position = (at / channels) as u64);
            }
            // (Paused, resumed or sought once the output had failed: stopped, as the failure left it)
            if failed {
                shared.tell(acted, |now| now.state = State::Stopped);
            }
            shared.handled.fetch_add(1, Ordering::SeqCst);
            continue;
        }
        if shared.quit.load(Ordering::SeqCst) {
            return;
        }
        let Some(samples) = playing.clone() else { continue };
        if at >= samples.len() {
            // (With a command on its way, that's acted on first: a seek back plays on, a pause is ended by its resume)
            let ended = shared.tell(acted, |now| {
                if now.state == State::Playing {
                    now.state = State::Ended;
                }
            });
            if ended {
                playing = None;
            }
            continue;
        }
        let end = (at + PIECE * channels).min(samples.len());
        let volume = f32::from_bits(shared.volume.load(Ordering::SeqCst));
        piece.clear();
        piece.extend(samples[at..end].iter().map(|s| within_one(s * volume)));
        if let Err(err) = sink.write(&piece) {
            if let Ok(mut e) = shared.error.lock() {
                *e = Some(err);
            }
            (playing, failed) = (None, true);
            shared.tell(acted, |now| now.state = State::Stopped);
            continue;
        }
        at = end;
        shared.tell(acted, |now| now.position = (at / channels) as u64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver as Rx, Sender, SyncSender, channel, sync_channel};

    /// A sink that says when the thread has a piece to write (`entered`), then hands it to the test, waiting for the
    /// test to take it (`ahead` pieces may wait), so the test sets the pace.
    struct Stepped {
        format: Format,
        entered: Sender<()>,
        pieces: SyncSender<Vec<f32>>,
    }

    impl Sink for Stepped {
        fn format(&self) -> Format {
            self.format
        }
        fn write(&mut self, samples: &[f32]) -> Result<(), AudioError> {
            let _ = self.entered.send(());
            self.pieces.send(samples.to_vec()).map_err(|_| AudioError::Write(String::from("the test went")))
        }
    }

    fn player(ahead: usize) -> (Player, Rx<Vec<f32>>) {
        let (player, pieces, _) = stepped(ahead);
        (player, pieces)
    }

    /// A player, the pieces it writes, and word of each write as it starts.
    fn stepped(ahead: usize) -> (Player, Rx<Vec<f32>>, Rx<()>) {
        let (tx, rx) = sync_channel(ahead);
        let (entered, writing) = channel();
        (Player::new(Stepped { format: Format { sample_rate: 1000, channels: 2 }, entered, pieces: tx }), rx, writing)
    }

    /// Waits until `done` holds for the player, or fails: at once when its thread has ended, or when it never gets
    /// there.
    fn until(p: &Player, done: impl Fn(&Player) -> bool) {
        let started = std::time::Instant::now();
        while !done(p) {
            assert!(p.thread.as_ref().is_some_and(|t| !t.is_finished()), "the player's thread ended: {:?} at {}", p.state(), p.position());
            assert!(started.elapsed() < std::time::Duration::from_secs(60), "the player never got there: {:?} at {}", p.state(), p.position());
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

    /// Stopping while a piece is being written stays stopped at the start once that piece is written: the thread's
    /// word of where it got to is older than the stop (the position went back to where the piece ended, for good).
    #[test]
    fn a_stop_while_a_piece_is_written_stays_at_the_start() {
        let (p, pieces, writing) = stepped(0);
        p.play(Arc::new(vec![0.1; 10 * PIECE * 2]));
        writing.recv().unwrap();
        p.stop();
        assert_eq!(pieces.recv().unwrap().len(), PIECE * 2, "the piece it was writing");
        until(&p, |p| handled(p) == 2);
        assert_eq!((p.state(), p.position()), (State::Stopped, 0));
        assert!(pieces.try_recv().is_err(), "nothing more is written");
    }

    /// Seeking while a piece is being written goes where it was asked, not back to where that piece ended; and
    /// seeking past the end (however far) goes to the end.
    #[test]
    fn a_seek_while_a_piece_is_written_goes_where_it_was_asked() {
        let (p, pieces, writing) = stepped(0);
        p.play(Arc::new(vec![0.1; 2500 * 2]));
        writing.recv().unwrap();
        p.seek(5);
        pieces.recv().unwrap();
        until(&p, |p| handled(p) == 2);
        assert_eq!(p.position(), 5);
        p.seek(u64::MAX);
        until(&p, |p| {
            while pieces.try_recv().is_ok() {}
            p.state() == State::Ended
        });
        assert_eq!(p.position(), 2500);
    }

    /// Samples outside -1 to 1 (a float file's may be anything) are kept within it, and ones that aren't numbers are
    /// silence, before they reach the device.
    #[test]
    fn samples_are_kept_within_what_a_device_plays() {
        let (p, pieces) = player(0);
        p.play(Arc::new(vec![f32::NAN, 2.0, -3.0, 0.5, f32::INFINITY, f32::NEG_INFINITY]));
        assert_eq!(pieces.recv().unwrap(), [0.0, 1.0, -1.0, 0.5, 1.0, -1.0]);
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
