//! Sound played on this computer: an output opened at a sample rate and channel count, written `f32` samples from -1
//! to 1, interleaved (one of each channel in turn), as the decoders give them.
//!
//! - **Linux:** ALSA, loaded when first used (`libasound.so.2`, so nothing is needed to build, and a computer without
//!   it is told so rather than failing to start). Its `default` device plays through PipeWire or PulseAudio where they
//!   run, as their ALSA plugins route it there.
//! - **Windows:** WASAPI in shared mode, its COM interfaces declared here; Windows converts the samples to the device's
//!   own rate and format (`AUTOCONVERTPCM`).
//! - **macOS:** Core Audio's AudioQueue, a few buffers filled as the queue hands them back.
//!
//! [`Player`] plays sound from a thread of its own (pause, resume, stop, seek, position, volume); [`Mixer`] plays any
//! number of sounds at once (a game's sound effects and music), each at its own rate, channels, volume and speed.
//!
//! ```no_run
//! # fn main() -> Result<(), fabric_audio::AudioError> {
//! let mut out = fabric_audio::Output::open_default(fabric_audio::Format { sample_rate: 44_100, channels: 2 })?;
//! out.write(&[0.0; 44_100 * 2])?; // a second of silence
//! out.drain()?;
//! # Ok(())
//! # }
//! ```

use std::fmt;

mod mixer;
mod player;
pub use mixer::{Mixer, Samples, Source, Voice};
pub use player::{Player, Sink, State};

/// What an output plays: its sample rate and channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub sample_rate: u32,
    pub channels: u16,
}

/// Why sound couldn't be played.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioError {
    /// This computer has no way to play sound Fabric Audio knows (no ALSA on Linux; Windows and macOS for now).
    NoBackend(String),
    /// The device couldn't be opened, or didn't take the format: what it said.
    Device(String),
    /// Writing sound failed and couldn't be recovered from: what it said.
    Write(String),
    /// A format with no channels or no rate.
    BadFormat,
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AudioError::NoBackend(why) => write!(f, "Sound can't be played here: {why}"),
            AudioError::Device(why) => write!(f, "The sound device couldn't be opened: {why}"),
            AudioError::Write(why) => write!(f, "Sound couldn't be played: {why}"),
            AudioError::BadFormat => write!(f, "Sound needs at least one channel and a sample rate."),
        }
    }
}

impl std::error::Error for AudioError {}

/// An open output, playing what's written to it.
pub struct Output {
    format: Format,
    #[cfg(target_os = "linux")]
    pcm: alsa::Pcm,
    #[cfg(windows)]
    client: wasapi::Client,
    #[cfg(target_os = "macos")]
    queue: coreaudio::Queue,
}

impl Output {
    /// The computer's default output.
    pub fn open_default(format: Format) -> Result<Output, AudioError> {
        Output::open("default", format)
    }

    /// The output named `device` (an ALSA device name on Linux, such as `default` or `null`, which plays nowhere).
    pub fn open(device: &str, format: Format) -> Result<Output, AudioError> {
        if format.channels == 0 || format.sample_rate == 0 {
            return Err(AudioError::BadFormat);
        }
        #[cfg(target_os = "linux")]
        {
            let pcm = alsa::Pcm::open(device, format)?;
            Ok(Output { format, pcm })
        }
        #[cfg(windows)]
        {
            // (Windows plays on the default device; other names are for later)
            let _ = device;
            let client = wasapi::Client::open(format)?;
            Ok(Output { format, client })
        }
        #[cfg(target_os = "macos")]
        {
            let _ = device;
            let queue = coreaudio::Queue::open(format)?;
            Ok(Output { format, queue })
        }
        #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
        {
            let _ = device;
            Err(AudioError::NoBackend(String::from("Fabric Audio doesn't play sound on this system yet.")))
        }
    }

    pub fn format(&self) -> Format {
        self.format
    }

    /// Plays `samples` (whole frames of the output's channels; a part frame at the end is left off), waiting while the
    /// device's buffer is full.
    pub fn write(&mut self, samples: &[f32]) -> Result<(), AudioError> {
        let channels = usize::from(self.format.channels);
        let whole = samples.len() - samples.len() % channels;
        #[cfg(target_os = "linux")]
        {
            self.pcm.write(&samples[..whole], channels)
        }
        #[cfg(windows)]
        {
            self.client.write(&samples[..whole], channels)
        }
        #[cfg(target_os = "macos")]
        {
            self.queue.write(&samples[..whole])
        }
        #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
        {
            let _ = (whole, channels);
            Ok(())
        }
    }

    /// Waits until what was written has played.
    pub fn drain(&mut self) -> Result<(), AudioError> {
        #[cfg(target_os = "linux")]
        {
            self.pcm.drain()
        }
        #[cfg(windows)]
        {
            self.client.drain()
        }
        #[cfg(target_os = "macos")]
        {
            self.queue.drain()
        }
        #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
        {
            Ok(())
        }
    }
}

#[cfg(target_os = "linux")]
mod alsa {
    //! ALSA's PCM functions, loaded from `libasound.so.2` with `dlopen`.

    use super::{AudioError, Format};
    use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
    use std::sync::OnceLock;

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }
    const RTLD_NOW: c_int = 2;
    const PLAYBACK: c_int = 0;
    const FORMAT_FLOAT_LE: c_int = 14;
    const ACCESS_RW_INTERLEAVED: c_int = 3;
    /// How much sound the device holds ahead, in microseconds.
    const LATENCY_US: c_uint = 100_000;

    type Open = unsafe extern "C" fn(*mut *mut c_void, *const c_char, c_int, c_int) -> c_int;
    type SetParams = unsafe extern "C" fn(*mut c_void, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int;
    type WriteI = unsafe extern "C" fn(*mut c_void, *const c_void, c_ulong) -> c_long;
    type Recover = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int;
    type Simple = unsafe extern "C" fn(*mut c_void) -> c_int;
    type StrError = unsafe extern "C" fn(c_int) -> *const c_char;

    /// The functions this needs.
    struct Lib {
        open: Open,
        set_params: SetParams,
        writei: WriteI,
        recover: Recover,
        drain: Simple,
        close: Simple,
        strerror: StrError,
    }

    fn lib() -> Result<&'static Lib, AudioError> {
        static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();
        LIB.get_or_init(|| load(&Dl)).as_ref().map_err(|why| AudioError::NoBackend(why.clone()))
    }

    /// How libraries are loaded and their functions found: the system's dynamic loader ([`Dl`]), or a stand-in in
    /// tests.
    trait Loader {
        /// The library loaded (never closed), or what the loader said of why it couldn't be.
        fn open(&self, name: &CStr) -> Result<*mut c_void, Option<String>>;
        /// A function of the library, or null when it has none of that name.
        fn symbol(&self, handle: *mut c_void, name: &CStr) -> *mut c_void;
    }

    /// `dlopen` and `dlsym`.
    struct Dl;

    impl Loader for Dl {
        fn open(&self, name: &CStr) -> Result<*mut c_void, Option<String>> {
            // SAFETY: dlopen is given a nul-terminated name, and dlerror's text is read at once.
            unsafe {
                let handle = dlopen(name.as_ptr(), RTLD_NOW);
                if !handle.is_null() {
                    return Ok(handle);
                }
                let why = dlerror();
                Err((!why.is_null()).then(|| CStr::from_ptr(why).to_string_lossy().into_owned()))
            }
        }

        fn symbol(&self, handle: *mut c_void, name: &CStr) -> *mut c_void {
            // SAFETY: the handle is a library dlopen loaded, and the name is nul-terminated.
            unsafe { dlsym(handle, name.as_ptr()) }
        }
    }

    fn load(loader: &dyn Loader) -> Result<Lib, String> {
        let handle = loader.open(c"libasound.so.2").map_err(|why| format!("ALSA isn't installed ({}).", why.unwrap_or_else(|| String::from("libasound.so.2 wasn't found"))))?;
        let symbol = |name: &CStr| -> Result<*mut c_void, String> {
            let f = loader.symbol(handle, name);
            if f.is_null() { Err(format!("ALSA has no {}.", name.to_string_lossy())) } else { Ok(f) }
        };
        // SAFETY: each symbol found is ALSA's function of that name, whose C signature the type it's turned into
        // matches (alsa/pcm.h).
        unsafe {
            Ok(Lib {
                open: std::mem::transmute::<*mut c_void, Open>(symbol(c"snd_pcm_open")?),
                set_params: std::mem::transmute::<*mut c_void, SetParams>(symbol(c"snd_pcm_set_params")?),
                writei: std::mem::transmute::<*mut c_void, WriteI>(symbol(c"snd_pcm_writei")?),
                recover: std::mem::transmute::<*mut c_void, Recover>(symbol(c"snd_pcm_recover")?),
                drain: std::mem::transmute::<*mut c_void, Simple>(symbol(c"snd_pcm_drain")?),
                close: std::mem::transmute::<*mut c_void, Simple>(symbol(c"snd_pcm_close")?),
                strerror: std::mem::transmute::<*mut c_void, StrError>(symbol(c"snd_strerror")?),
            })
        }
    }

    fn said(lib: &Lib, err: c_int) -> String {
        // SAFETY: snd_strerror returns a static string for any code.
        unsafe {
            let text = (lib.strerror)(err);
            if text.is_null() { format!("error {err}") } else { CStr::from_ptr(text).to_string_lossy().into_owned() }
        }
    }

    /// An open ALSA playback device.
    pub struct Pcm {
        lib: &'static Lib,
        handle: *mut c_void,
    }

    // SAFETY: a PCM handle is used by its one owner at a time, which ALSA allows from any thread.
    unsafe impl Send for Pcm {}

    impl Pcm {
        pub fn open(device: &str, format: Format) -> Result<Pcm, AudioError> {
            Pcm::open_with(lib()?, device, format)
        }

        fn open_with(lib: &'static Lib, device: &str, format: Format) -> Result<Pcm, AudioError> {
            let name = CString::new(device).map_err(|_| AudioError::Device(String::from("The device's name has a nul in it.")))?;
            let mut handle = std::ptr::null_mut();
            // SAFETY: ALSA is given a place for the handle and a nul-terminated name; the handle is closed on drop.
            unsafe {
                let err = (lib.open)(&mut handle, name.as_ptr(), PLAYBACK, 0);
                if err < 0 {
                    return Err(AudioError::Device(format!("{device}: {}", said(lib, err))));
                }
                let pcm = Pcm { lib, handle };
                let err = (lib.set_params)(handle, FORMAT_FLOAT_LE, ACCESS_RW_INTERLEAVED, c_uint::from(format.channels), format.sample_rate, 1, LATENCY_US);
                if err < 0 {
                    return Err(AudioError::Device(format!("{device} didn't take {} Hz, {} channels: {}", format.sample_rate, format.channels, said(lib, err))));
                }
                Ok(pcm)
            }
        }

        pub fn write(&mut self, samples: &[f32], channels: usize) -> Result<(), AudioError> {
            let mut at = 0;
            while at < samples.len() {
                let frames = (samples.len() - at) / channels;
                // SAFETY: ALSA reads `frames` interleaved frames of f32 from the slice, which holds them.
                let wrote = unsafe { (self.lib.writei)(self.handle, samples[at..].as_ptr().cast(), frames as c_ulong) };
                if wrote < 0 {
                    // An underrun or a suspend: recovered, and the write tried again
                    // SAFETY: the handle is open.
                    let err = unsafe { (self.lib.recover)(self.handle, wrote as c_int, 1) };
                    if err < 0 {
                        return Err(AudioError::Write(said(self.lib, err)));
                    }
                    continue;
                }
                at += wrote as usize * channels;
            }
            Ok(())
        }

        pub fn drain(&mut self) -> Result<(), AudioError> {
            // SAFETY: the handle is open.
            let err = unsafe { (self.lib.drain)(self.handle) };
            if err < 0 { Err(AudioError::Write(said(self.lib, err))) } else { Ok(()) }
        }
    }

    impl Drop for Pcm {
        fn drop(&mut self) {
            // SAFETY: the handle is open, and closed only here.
            unsafe {
                (self.lib.close)(self.handle);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::Output;

        /// A stand-in for ALSA (`libasound`): its functions written in Rust, so the tests need neither ALSA nor a
        /// sound device. It has the devices `null` and `default`; a device takes at most 8 channels and at most 1,000
        /// frames a write; its first write underruns (-EPIPE), which `snd_pcm_recover` recovers from unless told to
        /// fail. What's done to each device is recorded.
        mod fake {
            use super::super::*;
            use std::cell::RefCell;

            /// -ENOENT, -EINVAL, -EPIPE, -EIO.
            pub const NO_DEVICE: c_int = -2;
            const INVALID: c_int = -22;
            const UNDERRUN: c_int = -32;
            const IO: c_int = -5;

            #[derive(Default)]
            pub struct Device {
                pub name: String,
                pub params: Vec<(c_int, c_int, c_uint, c_uint, c_int, c_uint)>,
                pub samples: Vec<f32>,
                pub writes: usize,
                pub recovered: Vec<c_int>,
                pub drained: bool,
                pub closed: bool,
            }

            thread_local! {
                /// Every device opened, in order.
                pub static DEVICES: RefCell<Vec<Device>> = const { RefCell::new(Vec::new()) };
                /// Whether recovering from an underrun fails.
                pub static RECOVER_FAILS: RefCell<bool> = const { RefCell::new(false) };
            }

            /// The device a handle is: its place in DEVICES, plus one.
            fn with<T>(handle: *mut c_void, f: impl FnOnce(&mut Device) -> T) -> T {
                DEVICES.with(|d| f(&mut d.borrow_mut()[handle.addr() - 1]))
            }

            pub unsafe extern "C" fn open(handle: *mut *mut c_void, name: *const c_char, stream: c_int, mode: c_int) -> c_int {
                // SAFETY: the name is nul-terminated; the handle's place is given.
                let name = unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned();
                if !matches!(name.as_str(), "null" | "default") || stream != PLAYBACK || mode != 0 {
                    return NO_DEVICE;
                }
                let at = DEVICES.with(|d| {
                    let mut d = d.borrow_mut();
                    d.push(Device { name, ..Device::default() });
                    d.len()
                });
                // SAFETY: as above.
                unsafe { *handle = std::ptr::without_provenance_mut(at) };
                0
            }

            pub unsafe extern "C" fn set_params(handle: *mut c_void, format: c_int, access: c_int, channels: c_uint, rate: c_uint, resample: c_int, latency: c_uint) -> c_int {
                with(handle, |d| d.params.push((format, access, channels, rate, resample, latency)));
                if channels > 8 { INVALID } else { 0 }
            }

            pub unsafe extern "C" fn writei(handle: *mut c_void, buffer: *const c_void, frames: c_ulong) -> c_long {
                with(handle, |d| {
                    d.writes += 1;
                    if d.writes == 1 {
                        return c_long::from(UNDERRUN);
                    }
                    let channels = d.params.last().map_or(1, |p| p.2 as usize);
                    let taken = (frames as usize).min(1_000);
                    // SAFETY: the buffer holds `frames` interleaved frames of f32, as ALSA is told.
                    d.samples.extend_from_slice(unsafe { std::slice::from_raw_parts(buffer.cast::<f32>(), taken * channels) });
                    taken as c_long
                })
            }

            pub unsafe extern "C" fn recover(handle: *mut c_void, err: c_int, silent: c_int) -> c_int {
                with(handle, |d| d.recovered.push(err));
                if RECOVER_FAILS.with(|f| *f.borrow()) || silent != 1 { IO } else { 0 }
            }

            pub unsafe extern "C" fn drain(handle: *mut c_void) -> c_int {
                with(handle, |d| d.drained = true);
                0
            }

            pub unsafe extern "C" fn close(handle: *mut c_void) -> c_int {
                with(handle, |d| d.closed = true);
                0
            }

            pub unsafe extern "C" fn strerror(err: c_int) -> *const c_char {
                match err {
                    NO_DEVICE => c"No such file or directory".as_ptr(),
                    INVALID => c"Invalid argument".as_ptr(),
                    IO => c"Input/output error".as_ptr(),
                    _ => std::ptr::null(),
                }
            }

            pub static LIB: Lib = Lib { open, set_params, writei, recover, drain, close, strerror };

            /// The stand-in's functions by their symbols' names, as dlsym finds them.
            pub fn symbol(name: &[u8]) -> *mut c_void {
                let f: *const () = match name {
                    b"snd_pcm_open" => LIB.open as *const (),
                    b"snd_pcm_set_params" => LIB.set_params as *const (),
                    b"snd_pcm_writei" => LIB.writei as *const (),
                    b"snd_pcm_recover" => LIB.recover as *const (),
                    b"snd_pcm_drain" => LIB.drain as *const (),
                    b"snd_pcm_close" => LIB.close as *const (),
                    b"snd_strerror" => LIB.strerror as *const (),
                    _ => std::ptr::null(),
                };
                f.cast_mut().cast()
            }
        }

        /// A stand-in loader: libasound there or not (and what it says), maybe lacking a function.
        struct Loader {
            there: bool,
            said: Option<&'static str>,
            lacking: &'static [u8],
        }

        impl super::Loader for Loader {
            fn open(&self, name: &CStr) -> Result<*mut c_void, Option<String>> {
                assert_eq!(name, c"libasound.so.2");
                if self.there { Ok(std::ptr::without_provenance_mut(1)) } else { Err(self.said.map(String::from)) }
            }

            fn symbol(&self, _handle: *mut c_void, name: &CStr) -> *mut c_void {
                if name.to_bytes() == self.lacking { std::ptr::null_mut() } else { fake::symbol(name.to_bytes()) }
            }
        }

        fn devices<T>(f: impl FnOnce(&[fake::Device]) -> T) -> T {
            fake::DEVICES.with(|d| f(&d.borrow()))
        }

        fn output(device: &str, format: Format) -> Result<Output, AudioError> {
            Pcm::open_with(&fake::LIB, device, format).map(|pcm| Output { format, pcm })
        }

        /// A computer without ALSA, or with one lacking a function, is told so (as Output says it: no backend).
        #[test]
        fn a_missing_alsa_is_said() {
            let none = Loader { there: false, said: Some("libasound.so.2: cannot open shared object file"), lacking: b"" };
            assert_eq!(load(&none).err().unwrap(), "ALSA isn't installed (libasound.so.2: cannot open shared object file).");
            let silent = Loader { there: false, said: None, lacking: b"" };
            assert_eq!(load(&silent).err().unwrap(), "ALSA isn't installed (libasound.so.2 wasn't found).");
            let lacking = Loader { there: true, said: None, lacking: b"snd_pcm_recover" };
            assert_eq!(load(&lacking).err().unwrap(), "ALSA has no snd_pcm_recover.");
            assert!(load(&Loader { there: true, said: None, lacking: b"" }).is_ok());
            assert_eq!(AudioError::NoBackend(String::from("ALSA isn't installed.")).to_string(), "Sound can't be played here: ALSA isn't installed.");
        }

        /// Sound is written whole (in as many writes as the device takes, an underrun recovered from and the write
        /// tried again), a part frame at the end left off; the device is asked for float samples at the format's rate
        /// and channels, drained, and closed when the output goes.
        #[test]
        fn sound_is_written_to_the_device_and_drained() {
            let mut out = output("null", Format { sample_rate: 48_000, channels: 2 }).unwrap();
            assert_eq!(out.format(), Format { sample_rate: 48_000, channels: 2 });
            let tone: Vec<f32> = (0..4_801).map(|i| (i as f32 * 0.05).sin() * 0.2).collect();
            out.write(&tone).unwrap();
            out.drain().unwrap();
            devices(|d| {
                assert_eq!(d[0].name, "null");
                assert_eq!(d[0].params, [(FORMAT_FLOAT_LE, ACCESS_RW_INTERLEAVED, 2, 48_000, 1, LATENCY_US)]);
                assert_eq!(d[0].samples, tone[..4_800]);
                assert_eq!((d[0].writes, d[0].recovered.as_slice()), (4, [-32].as_slice()), "an underrun, then 1,000, 1,000 and 400 frames");
                assert!(d[0].drained && !d[0].closed);
            });
            drop(out);
            devices(|d| assert!(d[0].closed));
        }

        /// A device that isn't there, or doesn't take the format, says so (closing what it opened); a write that
        /// can't be recovered from says why.
        #[test]
        fn a_device_that_cant_play_says_why() {
            assert_eq!(output("no-such-device", Format { sample_rate: 48_000, channels: 2 }).err(), Some(AudioError::Device(String::from("no-such-device: No such file or directory"))));
            assert_eq!(output("default", Format { sample_rate: 48_000, channels: 9 }).err(), Some(AudioError::Device(String::from("default didn't take 48000 Hz, 9 channels: Invalid argument"))));
            devices(|d| assert!(d[0].closed));
            fake::RECOVER_FAILS.with(|f| *f.borrow_mut() = true);
            let mut out = output("default", Format { sample_rate: 44_100, channels: 1 }).unwrap();
            assert_eq!(out.write(&[0.0; 10]), Err(AudioError::Write(String::from("Input/output error"))));
        }
    }

}

#[cfg(windows)]
mod wasapi {
    //! WASAPI in shared mode: the default render device's `IAudioClient`, written through its `IAudioRenderClient`.
    //! The COM interfaces' methods are declared in their vtables' order (mmdeviceapi.h, audioclient.h).

    use super::{AudioError, Format};
    use std::ffi::c_void;

    type HResult = i32;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid(u32, u16, u16, [u8; 8]);

    const CLSID_MM_DEVICE_ENUMERATOR: Guid = Guid(0xbcde0395, 0xe52f, 0x467c, [0x8e, 0x3d, 0xc4, 0x57, 0x92, 0x91, 0x69, 0x2e]);
    const IID_MM_DEVICE_ENUMERATOR: Guid = Guid(0xa95664d2, 0x9614, 0x4f35, [0xa7, 0x46, 0xde, 0x8d, 0xb6, 0x36, 0x17, 0xe6]);
    const IID_AUDIO_CLIENT: Guid = Guid(0x1cb9ad4c, 0xdbfa, 0x4c32, [0xb1, 0x78, 0xc2, 0xf5, 0x68, 0xa7, 0x03, 0xb2]);
    const IID_AUDIO_RENDER_CLIENT: Guid = Guid(0xf294acfc, 0x3146, 0x4483, [0xa7, 0xbf, 0xad, 0xdc, 0xa7, 0xc2, 0x60, 0xe2]);

    const COINIT_MULTITHREADED: u32 = 0;
    const CLSCTX_ALL: u32 = 0x17;
    const RPC_E_CHANGED_MODE: HResult = 0x8001_0106_u32 as i32;
    const SHAREMODE_SHARED: i32 = 0;
    /// Windows converts the samples to the device's mix format, resampling at good quality.
    const STREAMFLAGS: u32 = 0x8000_0000 | 0x0800_0000;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    /// How much sound the device holds ahead, in 100-nanosecond units (100 ms).
    const BUFFER: i64 = 1_000_000;

    #[repr(C)]
    struct WaveFormatEx {
        format_tag: u16,
        channels: u16,
        samples_per_sec: u32,
        avg_bytes_per_sec: u32,
        block_align: u16,
        bits_per_sample: u16,
        cb_size: u16,
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> HResult;
        fn CoUninitialize();
        fn CoCreateInstance(clsid: *const Guid, outer: *mut c_void, context: u32, iid: *const Guid, out: *mut *mut c_void) -> HResult;
    }

    #[repr(C)]
    struct Unknown {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    #[repr(C)]
    struct EnumeratorVtbl {
        base: Unknown,
        enum_audio_endpoints: usize,
        get_default_audio_endpoint: unsafe extern "system" fn(*mut c_void, i32, i32, *mut *mut c_void) -> HResult,
    }

    #[repr(C)]
    struct DeviceVtbl {
        base: Unknown,
        activate: unsafe extern "system" fn(*mut c_void, *const Guid, u32, *mut c_void, *mut *mut c_void) -> HResult,
    }

    #[repr(C)]
    struct ClientVtbl {
        base: Unknown,
        initialize: unsafe extern "system" fn(*mut c_void, i32, u32, i64, i64, *const WaveFormatEx, *const Guid) -> HResult,
        get_buffer_size: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
        get_stream_latency: usize,
        get_current_padding: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
        is_format_supported: usize,
        get_mix_format: usize,
        get_device_period: usize,
        start: unsafe extern "system" fn(*mut c_void) -> HResult,
        stop: unsafe extern "system" fn(*mut c_void) -> HResult,
        reset: usize,
        set_event_handle: usize,
        get_service: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult,
    }

    #[repr(C)]
    struct RenderVtbl {
        base: Unknown,
        get_buffer: unsafe extern "system" fn(*mut c_void, u32, *mut *mut u8) -> HResult,
        release_buffer: unsafe extern "system" fn(*mut c_void, u32, u32) -> HResult,
    }

    /// The vtable a COM object points to first.
    ///
    /// SAFETY: `object` is a live COM object whose vtable is `T`.
    unsafe fn vtbl<'a, T>(object: *mut c_void) -> &'a T {
        unsafe { &**(object as *const *const T) }
    }

    /// Releases a COM object, when there is one.
    fn release(object: *mut c_void) {
        if !object.is_null() {
            // SAFETY: every COM object starts with IUnknown's vtable.
            unsafe { (vtbl::<Unknown>(object).release)(object) };
        }
    }

    fn check(what: &str, hr: HResult) -> Result<(), AudioError> {
        if hr < 0 { Err(AudioError::Device(format!("{what} failed (HRESULT {:#010x}).", hr as u32))) } else { Ok(()) }
    }

    /// The default render device's audio client, started, and its render client.
    pub struct Client {
        client: *mut c_void,
        render: *mut c_void,
        /// Frames its buffer holds.
        frames: u32,
        /// COM was initialized for this, and is uninitialized with it.
        com: bool,
    }

    // SAFETY: the objects live in the multithreaded apartment, which any thread may call them from.
    unsafe impl Send for Client {}

    impl Client {
        pub fn open(format: Format) -> Result<Client, AudioError> {
            // SAFETY: COM is initialized for the multithreaded apartment, each object created is released on every
            // path, and each method is called through its interface's vtable with the arguments its header gives.
            unsafe {
                let hr = CoInitializeEx(std::ptr::null_mut(), COINIT_MULTITHREADED);
                let com = hr >= 0;
                if hr < 0 && hr != RPC_E_CHANGED_MODE {
                    return Err(AudioError::NoBackend(format!("COM couldn't start (HRESULT {:#010x}).", hr as u32)));
                }
                let mut out = Client { client: std::ptr::null_mut(), render: std::ptr::null_mut(), frames: 0, com };
                let mut enumerator = std::ptr::null_mut();
                check("Listing sound devices", CoCreateInstance(&CLSID_MM_DEVICE_ENUMERATOR, std::ptr::null_mut(), CLSCTX_ALL, &IID_MM_DEVICE_ENUMERATOR, &mut enumerator))?;
                let mut device = std::ptr::null_mut();
                let hr = (vtbl::<EnumeratorVtbl>(enumerator).get_default_audio_endpoint)(enumerator, 0, 0, &mut device);
                release(enumerator);
                check("Finding the default sound device", hr)?;
                let hr = (vtbl::<DeviceVtbl>(device).activate)(device, &IID_AUDIO_CLIENT, CLSCTX_ALL, std::ptr::null_mut(), &mut out.client);
                release(device);
                check("Opening the sound device", hr)?;
                let block = format.channels * 4;
                let wave = WaveFormatEx {
                    format_tag: WAVE_FORMAT_IEEE_FLOAT,
                    channels: format.channels,
                    samples_per_sec: format.sample_rate,
                    avg_bytes_per_sec: format.sample_rate * u32::from(block),
                    block_align: block,
                    bits_per_sample: 32,
                    cb_size: 0,
                };
                let client = vtbl::<ClientVtbl>(out.client);
                check("Setting the sound format", (client.initialize)(out.client, SHAREMODE_SHARED, STREAMFLAGS, BUFFER, 0, &wave, std::ptr::null()))?;
                check("Reading the sound buffer's size", (client.get_buffer_size)(out.client, &mut out.frames))?;
                check("Opening the sound buffer", (client.get_service)(out.client, &IID_AUDIO_RENDER_CLIENT, &mut out.render))?;
                check("Starting the sound", (client.start)(out.client))?;
                Ok(out)
            }
        }

        /// Frames waiting in the buffer, not yet played.
        fn padding(&self) -> Result<u32, AudioError> {
            let mut padding = 0;
            // SAFETY: the client is open.
            let hr = unsafe { (vtbl::<ClientVtbl>(self.client).get_current_padding)(self.client, &mut padding) };
            check("Reading the sound buffer", hr).map_err(|e| AudioError::Write(e.to_string()))?;
            Ok(padding)
        }

        pub fn write(&mut self, samples: &[f32], channels: usize) -> Result<(), AudioError> {
            let mut at = 0;
            while at < samples.len() {
                let room = self.frames.saturating_sub(self.padding()?) as usize;
                if room == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                let frames = room.min((samples.len() - at) / channels);
                let mut buffer = std::ptr::null_mut();
                // SAFETY: the render client gives a buffer of `frames` frames, filled from the slice and released.
                unsafe {
                    let render = vtbl::<RenderVtbl>(self.render);
                    check("Filling the sound buffer", (render.get_buffer)(self.render, frames as u32, &mut buffer)).map_err(|e| AudioError::Write(e.to_string()))?;
                    std::ptr::copy_nonoverlapping(samples[at..].as_ptr(), buffer.cast::<f32>(), frames * channels);
                    check("Playing the sound buffer", (render.release_buffer)(self.render, frames as u32, 0)).map_err(|e| AudioError::Write(e.to_string()))?;
                }
                at += frames * channels;
            }
            Ok(())
        }

        pub fn drain(&mut self) -> Result<(), AudioError> {
            while self.padding()? > 0 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Ok(())
        }
    }

    impl Drop for Client {
        fn drop(&mut self) {
            if !self.client.is_null() {
                // SAFETY: the client is open; it's stopped before it's released.
                unsafe { (vtbl::<ClientVtbl>(self.client).stop)(self.client) };
            }
            release(self.render);
            release(self.client);
            if self.com {
                // SAFETY: balances the CoInitializeEx that succeeded in `open`.
                unsafe { CoUninitialize() };
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod coreaudio {
    //! Core Audio's AudioQueue (AudioToolbox): a few buffers, each filled and enqueued as the queue hands it back.

    use super::{AudioError, Format};
    use std::ffi::c_void;
    use std::sync::{Arc, Condvar, Mutex};

    type OsStatus = i32;
    type QueueRef = *mut c_void;

    #[repr(C)]
    struct StreamDescription {
        sample_rate: f64,
        format_id: u32,
        format_flags: u32,
        bytes_per_packet: u32,
        frames_per_packet: u32,
        bytes_per_frame: u32,
        channels_per_frame: u32,
        bits_per_channel: u32,
        reserved: u32,
    }

    #[repr(C)]
    struct QueueBuffer {
        capacity: u32,
        data: *mut c_void,
        size: u32,
        user_data: *mut c_void,
        packet_description_capacity: u32,
        packet_descriptions: *mut c_void,
        packet_description_count: u32,
    }

    type Callback = extern "C" fn(*mut c_void, QueueRef, *mut QueueBuffer);

    #[link(name = "AudioToolbox", kind = "framework")]
    unsafe extern "C" {
        fn AudioQueueNewOutput(format: *const StreamDescription, callback: Callback, user: *mut c_void, run_loop: *mut c_void, mode: *mut c_void, flags: u32, queue: *mut QueueRef) -> OsStatus;
        fn AudioQueueAllocateBuffer(queue: QueueRef, bytes: u32, buffer: *mut *mut QueueBuffer) -> OsStatus;
        fn AudioQueueEnqueueBuffer(queue: QueueRef, buffer: *mut QueueBuffer, packets: u32, descriptions: *const c_void) -> OsStatus;
        fn AudioQueueStart(queue: QueueRef, at: *const c_void) -> OsStatus;
        fn AudioQueueDispose(queue: QueueRef, immediate: u8) -> OsStatus;
    }

    /// 'lpcm', floating point and packed.
    const LINEAR_PCM: u32 = 0x6c70_636d;
    const FLOAT_PACKED: u32 = 1 | 8;
    const BUFFERS: usize = 3;

    /// The buffers the queue has handed back, free to fill, and a condition to wait on for one.
    type Free = (Mutex<Vec<usize>>, Condvar);

    extern "C" fn played(user: *mut c_void, _queue: QueueRef, buffer: *mut QueueBuffer) {
        // SAFETY: `user` is the queue's `Free`, which outlives the queue (it's disposed of first).
        let free = unsafe { &*(user as *const Free) };
        if let Ok(mut list) = free.0.lock() {
            list.push(buffer as usize);
        }
        free.1.notify_all();
    }

    pub struct Queue {
        queue: QueueRef,
        free: Arc<Free>,
        started: bool,
        /// Samples each buffer holds.
        capacity: usize,
    }

    // SAFETY: the queue calls back on its own thread; everything shared with it is behind the mutex.
    unsafe impl Send for Queue {}

    impl Queue {
        pub fn open(format: Format) -> Result<Queue, AudioError> {
            let channels = u32::from(format.channels);
            let description = StreamDescription {
                sample_rate: f64::from(format.sample_rate),
                format_id: LINEAR_PCM,
                format_flags: FLOAT_PACKED,
                bytes_per_packet: 4 * channels,
                frames_per_packet: 1,
                bytes_per_frame: 4 * channels,
                channels_per_frame: channels,
                bits_per_channel: 32,
                reserved: 0,
            };
            let free: Arc<Free> = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
            // About 33 ms a buffer
            let frames = (format.sample_rate / 30).max(256);
            let capacity = frames as usize * channels as usize;
            let mut queue = std::ptr::null_mut();
            // SAFETY: the description and the callback match AudioQueue's; `free` is kept by the Queue, which disposes of
            // the AudioQueue before it lets `free` go.
            unsafe {
                let status = AudioQueueNewOutput(&description, played, Arc::as_ptr(&free) as *mut c_void, std::ptr::null_mut(), std::ptr::null_mut(), 0, &mut queue);
                if status != 0 {
                    return Err(AudioError::Device(format!("The sound queue couldn't be made (OSStatus {status}).")));
                }
                let out = Queue { queue, free: free.clone(), started: false, capacity };
                for _ in 0..BUFFERS {
                    let mut buffer = std::ptr::null_mut();
                    let status = AudioQueueAllocateBuffer(queue, (capacity * 4) as u32, &mut buffer);
                    if status != 0 {
                        return Err(AudioError::Device(format!("A sound buffer couldn't be made (OSStatus {status}).")));
                    }
                    free.0.lock().map_err(|_| AudioError::Device(String::from("The sound buffers can't be reached.")))?.push(buffer as usize);
                }
                Ok(out)
            }
        }

        /// A buffer the queue isn't playing, waiting for one.
        fn take_free(&self) -> Result<*mut QueueBuffer, AudioError> {
            let mut list = self.free.0.lock().map_err(|_| AudioError::Write(String::from("The sound buffers can't be reached.")))?;
            loop {
                if let Some(buffer) = list.pop() {
                    return Ok(buffer as *mut QueueBuffer);
                }
                list = self.free.1.wait(list).map_err(|_| AudioError::Write(String::from("The sound buffers can't be reached.")))?;
            }
        }

        pub fn write(&mut self, samples: &[f32]) -> Result<(), AudioError> {
            for chunk in samples.chunks(self.capacity) {
                let buffer = self.take_free()?;
                // SAFETY: the buffer is one the queue made with room for `capacity` samples and isn't playing.
                unsafe {
                    std::ptr::copy_nonoverlapping(chunk.as_ptr(), (*buffer).data.cast::<f32>(), chunk.len());
                    (*buffer).size = (chunk.len() * 4) as u32;
                    let status = AudioQueueEnqueueBuffer(self.queue, buffer, 0, std::ptr::null());
                    if status != 0 {
                        return Err(AudioError::Write(format!("A sound buffer couldn't be played (OSStatus {status}).")));
                    }
                    if !self.started {
                        let status = AudioQueueStart(self.queue, std::ptr::null());
                        if status != 0 {
                            return Err(AudioError::Write(format!("The sound couldn't start (OSStatus {status}).")));
                        }
                        self.started = true;
                    }
                }
            }
            Ok(())
        }

        pub fn drain(&mut self) -> Result<(), AudioError> {
            let mut list = self.free.0.lock().map_err(|_| AudioError::Write(String::from("The sound buffers can't be reached.")))?;
            while list.len() < BUFFERS && self.started {
                list = self.free.1.wait(list).map_err(|_| AudioError::Write(String::from("The sound buffers can't be reached.")))?;
            }
            Ok(())
        }
    }

    impl Drop for Queue {
        fn drop(&mut self) {
            // SAFETY: the queue is disposed of at once, before `free` (which its callback uses) is let go.
            unsafe {
                AudioQueueDispose(self.queue, 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_format_with_no_channels_or_rate_is_refused() {
        assert!(matches!(Output::open("null", Format { sample_rate: 0, channels: 2 }), Err(AudioError::BadFormat)));
        assert!(matches!(Output::open("null", Format { sample_rate: 44_100, channels: 0 }), Err(AudioError::BadFormat)));
    }
}
