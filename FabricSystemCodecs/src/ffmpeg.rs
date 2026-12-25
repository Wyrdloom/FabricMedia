//! Linux (and the other Unixes but macOS): FFmpeg's libavcodec, as the computer has it, loaded when first used with
//! `dlopen` (as Firefox does), never linked, so nothing is needed to build and a computer without it is told what to
//! install. Every major version from FFmpeg 4 (libavcodec 58) to FFmpeg 9 (63) is tried, newest first.
//!
//! Only what's the same in every one of those versions is used: functions, and the leading fields of three structs,
//! checked against each version's headers (FFmpeg 4.0, 4.4, 5.1, 6.1, 7.1, 8.0 and 9.1):
//!
//! - `AVPacket` (from `av_packet_alloc`): `buf`, `pts`, `dts`, `data`, `size`; the same in all.
//! - `AVCodecParameters` (from `avcodec_parameters_alloc`): `codec_type`, `codec_id`, `codec_tag`, `extradata`,
//!   `extradata_size`; the same in all (7.0 added fields after them).
//! - `AVFrame` (from `av_frame_alloc`): `data[8]`, `linesize[8]`, `extended_data`, `width`, `height`, `nb_samples`,
//!   `format`, then `pts` at byte 136. FFmpeg 4 to 7 have `key_frame` between `format` and `pict_type`, which 8
//!   removed; `pts` lands at 136 either way, as the 4-byte `key_frame` took the padding before it.
//! - `AVCodec` (from `avcodec_find_decoder_by_name`): `name`, `long_name`, `type`, `id`; the same in all.
//!
//! Everything else is read through AVOptions (`av_opt_get_int`): the sample rate (`ar`), and the stream's colour
//! matrix and range (`colorspace`, `color_range`). Pixel and sample formats are told by their names
//! (`av_get_pix_fmt_name`), whose numbers have moved between versions.

use crate::yuv::{self, Matrix, Yuv};
use crate::{CodecError, Picture, Sound, VideoCodec};
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::sync::OnceLock;

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}
const RTLD_NOW: c_int = 2;

/// libavcodec's names, newest first: FFmpeg 9 back to FFmpeg 4.
pub const LIBRARIES: [&str; 6] = ["libavcodec.so.63", "libavcodec.so.62", "libavcodec.so.61", "libavcodec.so.60", "libavcodec.so.59", "libavcodec.so.58"];
/// The majors whose layouts were checked.
const MAJORS: std::ops::RangeInclusive<c_uint> = 58..=63;

const MEDIA_VIDEO: c_int = 0;
const MEDIA_AUDIO: c_int = 1;
/// AVERROR(EAGAIN), which is the system's own number for it (35 on the BSDs, 11 on Linux and the other Unixes), and
/// AVERROR_EOF (-MKTAG('E','O','F',' ')).
#[cfg(any(target_os = "freebsd", target_os = "openbsd", target_os = "netbsd", target_os = "dragonfly"))]
pub(crate) const EAGAIN: c_int = -35;
#[cfg(not(any(target_os = "freebsd", target_os = "openbsd", target_os = "netbsd", target_os = "dragonfly")))]
pub(crate) const EAGAIN: c_int = -11;
const EOF: c_int = -0x2046_4F45;
/// The zeros FFmpeg's readers may read past the end of a packet's or setup's data.
const PADDING: usize = 64;
/// AV_NOPTS_VALUE.
const NO_TIME: i64 = i64::MIN;

#[repr(C)]
struct Packet {
    buf: *mut c_void,
    pts: i64,
    dts: i64,
    data: *mut u8,
    size: c_int,
}

#[repr(C)]
struct Parameters {
    codec_type: c_int,
    codec_id: c_int,
    codec_tag: u32,
    extradata: *mut u8,
    extradata_size: c_int,
}

#[repr(C)]
struct Frame {
    data: [*mut u8; 8],
    linesize: [c_int; 8],
    extended_data: *mut *mut u8,
    width: c_int,
    height: c_int,
    nb_samples: c_int,
    format: c_int,
    /// `key_frame` and `pict_type` (to FFmpeg 7), or `pict_type` and half of `sample_aspect_ratio` (from 8).
    _between: [c_int; 2],
    _aspect: [c_int; 2],
    pts: i64,
}

const _: () = assert!(std::mem::offset_of!(Frame, pts) == 136);
const _: () = assert!(std::mem::offset_of!(Frame, format) == 116);
const _: () = assert!(std::mem::offset_of!(Packet, size) == 32);
const _: () = assert!(std::mem::offset_of!(Parameters, extradata_size) == 24);

#[repr(C)]
struct Codec {
    name: *const c_char,
    long_name: *const c_char,
    kind: c_int,
    id: c_int,
}

/// The functions this needs, from libavcodec and the libavutil it was built with.
struct Lib {
    version: unsafe extern "C" fn() -> c_uint,
    find_decoder_by_name: unsafe extern "C" fn(*const c_char) -> *const Codec,
    alloc_context: unsafe extern "C" fn(*const Codec) -> *mut c_void,
    free_context: unsafe extern "C" fn(*mut *mut c_void),
    parameters_alloc: unsafe extern "C" fn() -> *mut Parameters,
    parameters_free: unsafe extern "C" fn(*mut *mut Parameters),
    parameters_to_context: unsafe extern "C" fn(*mut c_void, *const Parameters) -> c_int,
    open: unsafe extern "C" fn(*mut c_void, *const Codec, *mut *mut c_void) -> c_int,
    send_packet: unsafe extern "C" fn(*mut c_void, *const Packet) -> c_int,
    receive_frame: unsafe extern "C" fn(*mut c_void, *mut Frame) -> c_int,
    flush_buffers: unsafe extern "C" fn(*mut c_void),
    packet_alloc: unsafe extern "C" fn() -> *mut Packet,
    packet_free: unsafe extern "C" fn(*mut *mut Packet),
    new_packet: unsafe extern "C" fn(*mut Packet, c_int) -> c_int,
    packet_unref: unsafe extern "C" fn(*mut Packet),
    frame_alloc: unsafe extern "C" fn() -> *mut Frame,
    frame_free: unsafe extern "C" fn(*mut *mut Frame),
    frame_unref: unsafe extern "C" fn(*mut Frame),
    mallocz: unsafe extern "C" fn(usize) -> *mut c_void,
    opt_set: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, c_int) -> c_int,
    opt_get_int: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut i64) -> c_int,
    pix_fmt_name: unsafe extern "C" fn(c_int) -> *const c_char,
    sample_fmt_name: unsafe extern "C" fn(c_int) -> *const c_char,
    strerror: unsafe extern "C" fn(c_int, *mut c_char, usize) -> c_int,
    set_log_level: unsafe extern "C" fn(c_int),
}

/// What a codec needs when libavcodec can't be loaded: the error the app shows.
fn missing(codec: &str, why: &str) -> CodecError {
    CodecError::Missing(format!("{codec} needs FFmpeg's libavcodec: install ffmpeg. ({why})"))
}

/// libavcodec, loaded the first time it's asked for.
fn lib() -> Result<&'static Lib, String> {
    static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();
    LIB.get_or_init(|| load(&LIBRARIES)).as_ref().map_err(Clone::clone)
}

/// How libraries are loaded and their functions found: the system's dynamic loader ([`Dl`]), or a stand-in in tests.
pub(crate) trait Loader {
    /// A library loaded (never closed), or what the loader said of why it couldn't be.
    fn open(&self, name: &CStr) -> Result<*mut c_void, Option<String>>;
    /// A function of a library `open` loaded, or null when it has none of that name.
    fn symbol(&self, handle: *mut c_void, name: &CStr) -> *mut c_void;
}

/// The system's dynamic loader: `dlopen` and `dlsym`.
pub(crate) struct Dl;

impl Loader for Dl {
    fn open(&self, name: &CStr) -> Result<*mut c_void, Option<String>> {
        // SAFETY: dlopen is given a nul-terminated name, and dlerror's text is read at once.
        let handle = unsafe { dlopen(name.as_ptr(), RTLD_NOW) };
        if !handle.is_null() {
            return Ok(handle);
        }
        // SAFETY: as above.
        let said = unsafe { dlerror() };
        // SAFETY: dlerror's text is a nul-terminated string.
        Err((!said.is_null()).then(|| unsafe { CStr::from_ptr(said) }.to_string_lossy().into_owned()))
    }

    fn symbol(&self, handle: *mut c_void, name: &CStr) -> *mut c_void {
        // SAFETY: the handle is a library dlopen loaded (dlsym searches the libavutil it depends on through it), and
        // the name is nul-terminated.
        unsafe { dlsym(handle, name.as_ptr()) }
    }
}

/// Loads the first of `names` that's there, and the functions this needs from it. The error says what was tried.
fn load(names: &[&str]) -> Result<Lib, String> {
    load_with(&Dl, names)
}

fn load_with(loader: &dyn Loader, names: &[&str]) -> Result<Lib, String> {
    let mut why = Vec::new();
    for name in names {
        let Ok(c_name) = CString::new(*name) else { continue };
        let handle = match loader.open(&c_name) {
            Ok(handle) => handle,
            Err(said) => {
                if why.is_empty() {
                    why.extend(said);
                }
                continue;
            }
        };
        // SAFETY: each symbol is looked up in the library just loaded and turned into its function's C signature, as
        // FFmpeg's headers give it for every version from 58 to 63.
        return unsafe { functions(loader, handle) }.map_err(|missing| format!("{name} has no {missing}"));
    }
    let tried = names.join(", ");
    Err(if why.is_empty() { format!("none of {tried} was found") } else { format!("none of {tried} was found: {}", why.join("; ")) })
}

/// A symbol as the function pointer type `T` it is.
///
/// SAFETY: `T` is a function pointer whose signature is the symbol's.
pub(crate) unsafe fn function<T: Copy>(f: *mut c_void) -> T {
    assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
    // SAFETY: a function pointer is the size of a data pointer here (checked), and `f` is the function.
    unsafe { std::mem::transmute_copy(&f) }
}

/// The functions, from a loaded libavcodec, checked to be a version whose layouts are known.
///
/// SAFETY: `handle` is a library `loader` loaded, which is never closed, whose symbols of these names are FFmpeg's
/// functions.
unsafe fn functions(loader: &dyn Loader, handle: *mut c_void) -> Result<Lib, String> {
    macro_rules! symbol {
        ($name:literal) => {{
            let f = loader.symbol(handle, CStr::from_bytes_with_nul(concat!($name, "\0").as_bytes()).unwrap_or_default());
            if f.is_null() {
                return Err(String::from($name));
            }
            // SAFETY: a symbol found is that function, whose signature the field's type matches.
            unsafe { function(f) }
        }};
    }
    let lib = Lib {
        version: symbol!("avcodec_version"),
        find_decoder_by_name: symbol!("avcodec_find_decoder_by_name"),
        alloc_context: symbol!("avcodec_alloc_context3"),
        free_context: symbol!("avcodec_free_context"),
        parameters_alloc: symbol!("avcodec_parameters_alloc"),
        parameters_free: symbol!("avcodec_parameters_free"),
        parameters_to_context: symbol!("avcodec_parameters_to_context"),
        open: symbol!("avcodec_open2"),
        send_packet: symbol!("avcodec_send_packet"),
        receive_frame: symbol!("avcodec_receive_frame"),
        flush_buffers: symbol!("avcodec_flush_buffers"),
        packet_alloc: symbol!("av_packet_alloc"),
        packet_free: symbol!("av_packet_free"),
        new_packet: symbol!("av_new_packet"),
        packet_unref: symbol!("av_packet_unref"),
        frame_alloc: symbol!("av_frame_alloc"),
        frame_free: symbol!("av_frame_free"),
        frame_unref: symbol!("av_frame_unref"),
        mallocz: symbol!("av_mallocz"),
        opt_set: symbol!("av_opt_set"),
        opt_get_int: symbol!("av_opt_get_int"),
        pix_fmt_name: symbol!("av_get_pix_fmt_name"),
        sample_fmt_name: symbol!("av_get_sample_fmt_name"),
        strerror: symbol!("av_strerror"),
        set_log_level: symbol!("av_log_set_level"),
    };
    // SAFETY: avcodec_version takes nothing and returns the version.
    let major = unsafe { (lib.version)() } >> 16;
    if !MAJORS.contains(&major) {
        return Err(format!("libavcodec {major} support (FFmpeg 4 to 9's, 58 to 63, are)"));
    }
    // (Damaged frames are said through the errors this gives, not FFmpeg's log on the app's stderr)
    // SAFETY: av_log_set_level takes a level; AV_LOG_QUIET is -8.
    unsafe { (lib.set_log_level)(-8) };
    Ok(lib)
}

/// What FFmpeg says of an error code.
fn said(lib: &Lib, code: c_int) -> String {
    let mut text = [0 as c_char; 128];
    // SAFETY: av_strerror writes at most the buffer's length, nul-terminated.
    unsafe {
        if (lib.strerror)(code, text.as_mut_ptr(), text.len()) < 0 {
            return format!("error {code}");
        }
        CStr::from_ptr(text.as_ptr()).to_string_lossy().into_owned()
    }
}

/// An open decoder: its context, and a packet and a frame to pass through it.
struct Context {
    lib: &'static Lib,
    ctx: *mut c_void,
    packet: *mut Packet,
    frame: *mut Frame,
}

// SAFETY: a decoder's context, packet and frame are used by their one owner at a time, which FFmpeg allows from any
// thread.
unsafe impl Send for Context {}

impl Context {
    /// The first of FFmpeg's decoders `decoders` it has (`h264`, then `libopenh264`, which builds without FFmpeg's
    /// own H.264 decoder have), given its setup.
    fn open(lib: &'static Lib, kind: c_int, decoders: &[&str], what: &str, config: &[u8]) -> Result<Context, CodecError> {
        // SAFETY: each call is FFmpeg's, given what its header asks; everything allocated is freed on every path
        // (the context, packet and frame by Context's drop once it's made; the parameters here).
        unsafe {
            let names: Vec<CString> = decoders.iter().filter_map(|d| CString::new(*d).ok()).collect();
            let codec = names.iter().map(|name| (lib.find_decoder_by_name)(name.as_ptr())).find(|c| !c.is_null()).unwrap_or(std::ptr::null());
            if codec.is_null() {
                return Err(CodecError::Missing(format!("This computer's FFmpeg can't decode {what} (its libavcodec was built without {}): install an ffmpeg that can.", decoders.join(" or "))));
            }
            let out = Context { lib, ctx: (lib.alloc_context)(codec), packet: (lib.packet_alloc)(), frame: (lib.frame_alloc)() };
            if out.ctx.is_null() || out.packet.is_null() || out.frame.is_null() {
                return Err(CodecError::Setup(String::from("FFmpeg couldn't make a decoder (out of memory).")));
            }
            let mut parameters = (lib.parameters_alloc)();
            if parameters.is_null() {
                return Err(CodecError::Setup(String::from("FFmpeg couldn't make a decoder (out of memory).")));
            }
            (*parameters).codec_type = kind;
            (*parameters).codec_id = (*codec).id;
            if !config.is_empty() {
                // (Freed when refused here too: it was let go without)
                let Ok(size) = c_int::try_from(config.len()) else {
                    (lib.parameters_free)(&mut parameters);
                    return Err(CodecError::Setup(format!("The {what} setup is too large.")));
                };
                let extradata = (lib.mallocz)(config.len() + PADDING).cast::<u8>();
                if extradata.is_null() {
                    (lib.parameters_free)(&mut parameters);
                    return Err(CodecError::Setup(String::from("FFmpeg couldn't make a decoder (out of memory).")));
                }
                std::ptr::copy_nonoverlapping(config.as_ptr(), extradata, config.len());
                // (Freed with the parameters)
                (*parameters).extradata = extradata;
                (*parameters).extradata_size = size;
            }
            let given = (lib.parameters_to_context)(out.ctx, parameters);
            (lib.parameters_free)(&mut parameters);
            if given < 0 {
                return Err(CodecError::Setup(format!("FFmpeg didn't take the {what} setup: {}", said(lib, given))));
            }
            if kind == MEDIA_VIDEO {
                // (As many threads as the computer has; failing to set it only decodes on one)
                (lib.opt_set)(out.ctx, c"threads".as_ptr(), c"auto".as_ptr(), 0);
            }
            let opened = (lib.open)(out.ctx, codec, std::ptr::null_mut());
            if opened < 0 {
                return Err(CodecError::Setup(format!("FFmpeg's {what} decoder didn't open: {}", said(lib, opened))));
            }
            Ok(out)
        }
    }

    /// Sends one packet (None: the end, to give what's held), and hands each frame it gives to `each`.
    fn send(&mut self, data: Option<&[u8]>, tag: i64, each: &mut dyn FnMut(&Frame, &Context)) -> Result<(), CodecError> {
        let lib = self.lib;
        // SAFETY: the packet is FFmpeg's own, given room for the data and padding by av_new_packet, and unreferenced
        // after it's sent (FFmpeg copies or references what it keeps); frames are unreferenced after each is used.
        unsafe {
            let packet = match data {
                Some(data) => {
                    let size = c_int::try_from(data.len()).map_err(|_| CodecError::Decode(String::from("A packet is too large.")))?;
                    let made = (lib.new_packet)(self.packet, size);
                    if made < 0 {
                        return Err(CodecError::Decode(format!("FFmpeg couldn't take a packet: {}", said(lib, made))));
                    }
                    std::ptr::copy_nonoverlapping(data.as_ptr(), (*self.packet).data, data.len());
                    (*self.packet).pts = tag;
                    (*self.packet).dts = NO_TIME;
                    self.packet.cast_const()
                }
                None => std::ptr::null(),
            };
            let mut sent = (lib.send_packet)(self.ctx, packet);
            // (It's full: what it holds is taken, then the packet sent again)
            let mut result = self.receive(each);
            if sent == EAGAIN {
                sent = (lib.send_packet)(self.ctx, packet);
                result = result.and(self.receive(each));
            }
            if !packet.is_null() {
                (lib.packet_unref)(self.packet);
            }
            if sent < 0 && sent != EOF {
                return Err(CodecError::Decode(said(lib, sent)));
            }
            result
        }
    }

    /// Hands each frame the decoder has ready to `each`.
    fn receive(&mut self, each: &mut dyn FnMut(&Frame, &Context)) -> Result<(), CodecError> {
        loop {
            // SAFETY: the frame is FFmpeg's, filled by receive_frame and unreferenced once used.
            let got = unsafe { (self.lib.receive_frame)(self.ctx, self.frame) };
            if got == EAGAIN || got == EOF {
                return Ok(());
            }
            if got < 0 {
                return Err(CodecError::Decode(said(self.lib, got)));
            }
            // SAFETY: as above.
            unsafe {
                each(&*self.frame, self);
                (self.lib.frame_unref)(self.frame);
            }
        }
    }

    /// An integer AVOption of the decoder's context (None when it has none of that name).
    fn option(&self, name: &CStr) -> Option<i64> {
        let mut value = 0;
        // SAFETY: the context is open; av_opt_get_int writes one int64 when it finds the option.
        (unsafe { (self.lib.opt_get_int)(self.ctx, name.as_ptr(), 0, &mut value) } >= 0).then_some(value)
    }

    /// FFmpeg's name of a pixel or sample format.
    fn format_name(&self, format: c_int, video: bool) -> String {
        // SAFETY: both return a static string, or null for a format they don't know.
        let name = unsafe { if video { (self.lib.pix_fmt_name)(format) } else { (self.lib.sample_fmt_name)(format) } };
        if name.is_null() { String::new() } else { unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned() }
    }

    fn flush(&mut self) {
        // SAFETY: the context is open.
        unsafe { (self.lib.flush_buffers)(self.ctx) };
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: each was allocated by FFmpeg (or is null, which these take) and is freed only here.
        unsafe {
            (self.lib.frame_free)(&mut self.frame);
            (self.lib.packet_free)(&mut self.packet);
            (self.lib.free_context)(&mut self.ctx);
        }
    }
}

/// FFmpeg's decoders for a codec, its own first.
fn decoder_names(codec: VideoCodec) -> &'static [&'static str] {
    match codec {
        VideoCodec::H264 => &["h264", "libopenh264"],
        VideoCodec::Hevc => &["hevc"],
    }
}

/// A video decoder.
pub struct Video {
    context: Context,
    codec: VideoCodec,
    /// Pictures tagged below this are given without their pixels.
    skip: i64,
}

impl Video {
    pub fn open(codec: VideoCodec, config: &[u8]) -> Result<Video, CodecError> {
        Video::open_with(lib().map_err(|why| missing(codec.name(), &why))?, codec, config)
    }

    fn open_with(lib: &'static Lib, codec: VideoCodec, config: &[u8]) -> Result<Video, CodecError> {
        Ok(Video { context: Context::open(lib, MEDIA_VIDEO, decoder_names(codec), codec.name(), config)?, codec, skip: i64::MIN })
    }

    pub fn decode(&mut self, data: &[u8], tag: i64) -> Result<Vec<Picture>, CodecError> {
        self.pass(Some(data), tag)
    }

    pub fn finish(&mut self) -> Result<Vec<Picture>, CodecError> {
        let out = self.pass(None, 0);
        self.context.flush();
        out
    }

    pub fn reset(&mut self) {
        self.context.flush();
    }

    pub fn skip_before(&mut self, tag: i64) {
        self.skip = tag;
    }

    fn pass(&mut self, data: Option<&[u8]>, tag: i64) -> Result<Vec<Picture>, CodecError> {
        let mut pictures = Vec::new();
        let mut unreadable = None;
        let (codec, skip) = (self.codec, self.skip);
        let sent = self.context.send(data, tag, &mut |frame, context| match picture(frame, context, frame.pts >= skip) {
            Ok(p) => pictures.push(p),
            Err(why) => unreadable = Some(why),
        });
        // (Pictures given before a later packet failed are still given)
        if pictures.is_empty() {
            sent?;
            if let Some(why) = unreadable {
                return Err(CodecError::Decode(format!("This {} picture can't be shown: {why}", codec.name())));
            }
        }
        Ok(pictures)
    }
}

/// A decoded frame as RGBA, when it's `wanted`: else without its pixels.
fn picture(frame: &Frame, context: &Context, wanted: bool) -> Result<Picture, String> {
    let name = context.format_name(frame.format, true);
    let (layout, depth, high_bits, full_by_name) = yuv::ffmpeg_format(&name).ok_or_else(|| format!("its pixel format ({name}) isn't one this draws"))?;
    let (width, height) = (usize::try_from(frame.width).unwrap_or(0), usize::try_from(frame.height).unwrap_or(0));
    if width == 0 || height == 0 {
        return Err(String::from("it has no size"));
    }
    if !wanted {
        return Ok(Picture { tag: frame.pts, width: width as u32, height: height as u32, rgba: Vec::new() });
    }
    let bytes = if depth > 8 { 2 } else { 1 };
    let (chroma_width, chroma_height, planes) = match layout {
        yuv::Layout::Planar { x_shift, y_shift } => (width.div_ceil(1 << x_shift) * bytes, height.div_ceil(1 << y_shift), 3),
        yuv::Layout::SemiPlanar => (width.div_ceil(2) * 2 * bytes, height.div_ceil(2), 2),
        yuv::Layout::Gray => (0, 0, 1),
    };
    let mut slices: [&[u8]; 3] = [&[]; 3];
    let mut strides = [0usize; 3];
    for p in 0..planes {
        let (row_bytes, rows) = if p == 0 { (width * bytes, height) } else { (chroma_width, chroma_height) };
        let stride = usize::try_from(frame.linesize[p]).map_err(|_| String::from("its rows run bottom to top"))?;
        if frame.data[p].is_null() || stride < row_bytes {
            return Err(String::from("a plane is missing"));
        }
        // SAFETY: FFmpeg's frame holds `rows` rows of `stride` bytes in this plane, the last at least `row_bytes`.
        slices[p] = unsafe { std::slice::from_raw_parts(frame.data[p], stride * (rows - 1) + row_bytes) };
        strides[p] = stride;
    }
    // The stream's colours, as the decoder read them (AVColorSpace 1 BT.709, 4 to 6 BT.601, 9 and 10 BT.2020, 7
    // SMPTE 240M, close to BT.709; AVColorRange 2 JPEG's full range)
    let matrix = match context.option(c"colorspace") {
        Some(1 | 7) => Matrix::Bt709,
        Some(4..=6) => Matrix::Bt601,
        Some(9 | 10) => Matrix::Bt2020,
        _ => Matrix::unspecified(height as u32),
    };
    let full_range = full_by_name || context.option(c"color_range") == Some(2);
    let rgba = yuv::to_rgba(&Yuv { width, height, layout, depth, high_bits, planes: slices, strides, matrix, full_range });
    Ok(Picture { tag: frame.pts, width: width as u32, height: height as u32, rgba })
}

/// AAC decoded, every packet, in order.
pub fn decode_aac(config: &[u8], channels_by_config: u16, packets: &[&[u8]]) -> Result<Sound, CodecError> {
    let lib = lib().map_err(|why| missing("AAC", &why))?;
    decode_aac_with(lib, config, channels_by_config, packets)
}

fn decode_aac_with(lib: &'static Lib, config: &[u8], channels_by_config: u16, packets: &[&[u8]]) -> Result<Sound, CodecError> {
    let mut context = Context::open(lib, MEDIA_AUDIO, &["aac", "libfdk_aac"], "AAC", config)?;
    let mut sound = crate::Gathered::default();
    for packet in packets {
        let mut frames = Vec::new();
        let sent = context.send(Some(packet), NO_TIME, &mut |frame, context| frames.push(samples(frame, context, channels_by_config)));
        sound.add(sent.map(|()| frames));
    }
    // (What the decoder still holds, at the end)
    let mut frames = Vec::new();
    if context.send(None, NO_TIME, &mut |frame, context| frames.push(samples(frame, context, channels_by_config))).is_ok() && !frames.is_empty() {
        sound.add(Ok(frames));
    }
    let rate = context.option(c"ar").and_then(|r| u32::try_from(r).ok()).filter(|r| *r > 0);
    sound.finish(rate)
}

/// A decoded frame's samples, interleaved, and its channels; or why it can't be read.
fn samples(frame: &Frame, context: &Context, channels_by_config: u16) -> Result<(u16, Vec<f32>), String> {
    let name = context.format_name(frame.format, false);
    let count = usize::try_from(frame.nb_samples).unwrap_or(0);
    let (planar, format) = match name.strip_suffix('p') {
        Some(base) => (true, base),
        None => (false, name.as_str()),
    };
    let size = match format {
        "flt" | "s32" => 4,
        "s16" => 2,
        "dbl" => 8,
        _ => return Err(format!("its sample format ({name}) isn't one this reads")),
    };
    // Channels: the decoder's own count (`ac`), never only what the file's configuration claims (an AAC config
    // claiming 8 over a mono stream had this read past FFmpeg's buffer); else a planar frame's planes, or the
    // configuration's
    let decoder = context.option(c"ac").and_then(|n| usize::try_from(n).ok()).filter(|n| *n > 0);
    let channels = match decoder {
        Some(n) => n,
        None if planar => frame.data.iter().take_while(|p| !p.is_null()).count(),
        None => usize::from(channels_by_config),
    };
    if channels == 0 || channels > 255 {
        return Err(String::from("its channels aren't known"));
    }
    // (Each plane, or the one interleaved, holds no less than what's read from it: FFmpeg's line size says)
    let line = usize::try_from(frame.linesize[0]).unwrap_or(0);
    let needed = count.saturating_mul(size).saturating_mul(if planar { 1 } else { channels });
    if needed > line {
        return Err(String::from("its frame holds less than it says"));
    }
    let value = |bytes: &[u8]| -> f32 {
        match format {
            "flt" => f32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            "s32" => i32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32 / 2_147_483_648.0,
            "s16" => f32::from(i16::from_ne_bytes([bytes[0], bytes[1]])) / 32_768.0,
            _ => f64::from_ne_bytes(bytes.try_into().unwrap_or_default()) as f32,
        }
    };
    let mut out = vec![0.0; count * channels];
    // SAFETY: FFmpeg's frame holds `count` samples of `size` bytes in each of its planes (planar), or `count` frames
    // of every channel in its first (interleaved); `extended_data` points to every plane.
    unsafe {
        if planar {
            for c in 0..channels {
                let plane = *frame.extended_data.add(c);
                if plane.is_null() {
                    return Err(String::from("a channel is missing"));
                }
                let bytes = std::slice::from_raw_parts(plane, count * size);
                for (i, s) in bytes.chunks_exact(size).enumerate() {
                    out[i * channels + c] = value(s);
                }
            }
        } else if !frame.data[0].is_null() {
            let bytes = std::slice::from_raw_parts(frame.data[0], count * channels * size);
            for (o, s) in out.iter_mut().zip(bytes.chunks_exact(size)) {
                *o = value(s);
            }
        }
    }
    Ok((channels as u16, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A stand-in for libavcodec and libavutil: the functions this module calls, written in Rust with FFmpeg's
    /// signatures and the struct layouts this module reads, so the tests need no FFmpeg. Its decoders are made up,
    /// each picture a plain colour, but follow FFmpeg's send and receive contract:
    ///
    /// - `h264`: yuv420p, its rows padded; holds two frames back and gives them in the order of their times, as
    ///   B-frames are put in order; no colours said (so BT.601 by its size, limited range).
    /// - `hevc`: nv12, BT.709 at full range; busy every other packet (`EAGAIN` until what it has is taken, as FFmpeg's
    ///   frame threads are).
    /// - `aac`: fltp, two channels of four samples a packet, at 44.1 kHz.
    ///
    /// A packet or setup starting with 0xFF is damaged (`AVERROR_INVALIDDATA`). Everything allocated is counted, so a
    /// test can check it was all freed.
    mod fake {
        use super::super::*;
        use std::alloc::{Layout, alloc_zeroed, dealloc};
        use std::cell::{Cell, RefCell};

        /// AVERROR_INVALIDDATA (-MKTAG('I','N','D','A')).
        pub const INVALID_DATA: c_int = -0x4144_4E49;
        const H264: c_int = 27;
        const HEVC: c_int = 173;
        const AAC: c_int = 86018;
        /// Pictures' size, and their rows' length (padded, as FFmpeg's are).
        pub const WIDTH: usize = 6;
        pub const HEIGHT: usize = 4;
        const STRIDE: usize = 8;

        thread_local! {
            /// Allocations not yet freed.
            pub static LIVE: Cell<isize> = const { Cell::new(0) };
            /// The tags of the packets each decoder took, in order.
            pub static TAKEN: RefCell<Vec<i64>> = const { RefCell::new(Vec::new()) };
            /// The setup each decoder was given, and the options set on it, in order.
            pub static SETUPS: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
            pub static OPTIONS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
            pub static LOG_LEVEL: Cell<c_int> = const { Cell::new(0) };
        }

        struct Codecs([Codec; 3]);
        // SAFETY: the names are static strings, never written.
        unsafe impl Sync for Codecs {}
        static CODECS: Codecs = Codecs([
            Codec { name: c"h264".as_ptr(), long_name: c"H.264".as_ptr(), kind: MEDIA_VIDEO, id: H264 },
            Codec { name: c"hevc".as_ptr(), long_name: c"HEVC".as_ptr(), kind: MEDIA_VIDEO, id: HEVC },
            Codec { name: c"aac".as_ptr(), long_name: c"AAC".as_ptr(), kind: MEDIA_AUDIO, id: AAC },
        ]);

        /// A decoder's context.
        struct Ctx {
            id: c_int,
            kind: c_int,
            opened: bool,
            /// Packets taken and not yet given back as frames: their tags and bytes.
            held: Vec<(i64, Vec<u8>)>,
            draining: bool,
            busy: bool,
            /// The planes of the frame last given, and pointers to them (its `extended_data`).
            planes: Vec<Vec<u8>>,
            pointers: Vec<*mut u8>,
        }

        fn live(change: isize) {
            LIVE.with(|l| l.set(l.get() + change));
        }

        /// av_mallocz: zeroed, its size kept before it so it can be freed.
        pub unsafe extern "C" fn mallocz(size: usize) -> *mut c_void {
            let Ok(layout) = Layout::from_size_align(size + 16, 16) else { return std::ptr::null_mut() };
            // SAFETY: the layout isn't empty; the size is written in the 16 bytes before what's given.
            unsafe {
                let base = alloc_zeroed(layout);
                if base.is_null() {
                    return std::ptr::null_mut();
                }
                base.cast::<usize>().write(size);
                live(1);
                base.add(16).cast()
            }
        }

        /// What `mallocz` gave, freed.
        unsafe fn free_block(at: *mut u8) {
            if at.is_null() {
                return;
            }
            // SAFETY: `at` came from `mallocz`, its size 16 bytes before it.
            unsafe {
                let base = at.sub(16);
                let size = base.cast::<usize>().read();
                dealloc(base, Layout::from_size_align_unchecked(size + 16, 16));
            }
            live(-1);
        }

        pub unsafe extern "C" fn version() -> c_uint {
            (61 << 16) | (3 << 8)
        }

        pub unsafe extern "C" fn version_57() -> c_uint {
            57 << 16
        }

        pub unsafe extern "C" fn find_decoder_by_name(name: *const c_char) -> *const Codec {
            // SAFETY: the name is nul-terminated, as are the codecs'.
            let name = unsafe { CStr::from_ptr(name) };
            CODECS.0.iter().find(|c| unsafe { CStr::from_ptr(c.name) } == name).map_or(std::ptr::null(), |c| c as *const Codec)
        }

        pub unsafe extern "C" fn alloc_context(codec: *const Codec) -> *mut c_void {
            // SAFETY: the codec is one of CODECS.
            let (id, kind) = unsafe { ((*codec).id, (*codec).kind) };
            live(1);
            Box::into_raw(Box::new(Ctx { id, kind, opened: false, held: Vec::new(), draining: false, busy: false, planes: Vec::new(), pointers: Vec::new() })).cast()
        }

        pub unsafe extern "C" fn free_context(ctx: *mut *mut c_void) {
            // SAFETY: the context is one alloc_context made, or null.
            unsafe {
                if !(*ctx).is_null() {
                    drop(Box::from_raw((*ctx).cast::<Ctx>()));
                    live(-1);
                }
                *ctx = std::ptr::null_mut();
            }
        }

        pub unsafe extern "C" fn parameters_alloc() -> *mut Parameters {
            live(1);
            Box::into_raw(Box::new(Parameters { codec_type: -1, codec_id: 0, codec_tag: 0, extradata: std::ptr::null_mut(), extradata_size: 0 }))
        }

        pub unsafe extern "C" fn parameters_free(parameters: *mut *mut Parameters) {
            // SAFETY: the parameters are ones parameters_alloc made (their extradata av_mallocz's), or null.
            unsafe {
                if !(*parameters).is_null() {
                    let p = Box::from_raw(*parameters);
                    free_block(p.extradata);
                    live(-1);
                }
                *parameters = std::ptr::null_mut();
            }
        }

        pub unsafe extern "C" fn parameters_to_context(ctx: *mut c_void, parameters: *const Parameters) -> c_int {
            // SAFETY: both are the fake's own.
            unsafe {
                let (ctx, p) = (&*ctx.cast::<Ctx>(), &*parameters);
                if p.codec_type != ctx.kind || p.codec_id != ctx.id {
                    return -22;
                }
                let setup = if p.extradata.is_null() { Vec::new() } else { std::slice::from_raw_parts(p.extradata, p.extradata_size as usize).to_vec() };
                let damaged = setup.first() == Some(&0xFF);
                SETUPS.with(|s| s.borrow_mut().push(setup));
                if damaged { INVALID_DATA } else { 0 }
            }
        }

        pub unsafe extern "C" fn open(ctx: *mut c_void, _codec: *const Codec, _options: *mut *mut c_void) -> c_int {
            // SAFETY: the context is the fake's own.
            unsafe { (*ctx.cast::<Ctx>()).opened = true };
            0
        }

        pub unsafe extern "C" fn send_packet(ctx: *mut c_void, packet: *const Packet) -> c_int {
            // SAFETY: the context is the fake's own, open; the packet is one av_new_packet filled, or null (the end).
            unsafe {
                let ctx = &mut *ctx.cast::<Ctx>();
                if !ctx.opened {
                    return -22;
                }
                if ctx.draining {
                    return EOF;
                }
                if packet.is_null() {
                    ctx.draining = true;
                    return 0;
                }
                if ctx.id == HEVC {
                    ctx.busy = !ctx.busy;
                    if ctx.busy {
                        return EAGAIN;
                    }
                }
                let data = std::slice::from_raw_parts((*packet).data, (*packet).size as usize);
                if data.first() == Some(&0xFF) {
                    return INVALID_DATA;
                }
                TAKEN.with(|t| t.borrow_mut().push((*packet).pts));
                ctx.held.push(((*packet).pts, data.to_vec()));
                0
            }
        }

        pub unsafe extern "C" fn receive_frame(ctx: *mut c_void, frame: *mut Frame) -> c_int {
            // SAFETY: the context and frame are the fake's own; the frame's planes point into the context, which keeps
            // them until its next frame.
            unsafe {
                let ctx = &mut *ctx.cast::<Ctx>();
                let delay = if ctx.id == H264 { 2 } else { 0 };
                if ctx.held.is_empty() || (ctx.held.len() <= delay && !ctx.draining) {
                    return if ctx.draining { EOF } else { EAGAIN };
                }
                let next = (0..ctx.held.len()).min_by_key(|&i| ctx.held[i].0).unwrap_or(0);
                let (tag, data) = ctx.held.remove(next);
                let value = data.first().copied().unwrap_or(0);
                let f = &mut *frame;
                f.pts = tag;
                match ctx.id {
                    H264 => {
                        let plane = |w: usize, h: usize, stride: usize, v: u8| (0..h).flat_map(|_| (0..stride).map(move |x| if x < w { v } else { 0 })).collect::<Vec<u8>>();
                        ctx.planes = vec![plane(WIDTH, HEIGHT, STRIDE, value), plane(3, 2, 4, 90), plane(3, 2, 4, 160)];
                        (f.width, f.height, f.format) = (WIDTH as c_int, HEIGHT as c_int, 0);
                        f.linesize[..3].copy_from_slice(&[STRIDE as c_int, 4, 4]);
                    }
                    HEVC => {
                        let luma = (0..HEIGHT).flat_map(|_| (0..STRIDE).map(|x| if x < WIDTH { value } else { 0 })).collect();
                        let chroma = (0..2).flat_map(|_| (0..STRIDE).map(|x| if x < WIDTH { if x % 2 == 0 { 90 } else { 160 } } else { 0 })).collect();
                        ctx.planes = vec![luma, chroma];
                        (f.width, f.height, f.format) = (WIDTH as c_int, HEIGHT as c_int, 23);
                        f.linesize[..2].copy_from_slice(&[STRIDE as c_int, STRIDE as c_int]);
                    }
                    _ => {
                        let left = f32::from(value) / 100.0;
                        ctx.planes = vec![[left; 4].iter().flat_map(|s| s.to_ne_bytes()).collect(), [-left; 4].iter().flat_map(|s| s.to_ne_bytes()).collect()];
                        (f.nb_samples, f.format) = (4, 8);
                        f.linesize[0] = 16;
                    }
                }
                ctx.pointers = ctx.planes.iter_mut().map(|p| p.as_mut_ptr()).collect();
                for (p, at) in ctx.pointers.iter().enumerate() {
                    f.data[p] = *at;
                }
                f.extended_data = ctx.pointers.as_mut_ptr();
                0
            }
        }

        pub unsafe extern "C" fn flush_buffers(ctx: *mut c_void) {
            // SAFETY: the context is the fake's own.
            let ctx = unsafe { &mut *ctx.cast::<Ctx>() };
            ctx.held.clear();
            (ctx.draining, ctx.busy) = (false, false);
        }

        pub unsafe extern "C" fn packet_alloc() -> *mut Packet {
            live(1);
            Box::into_raw(Box::new(Packet { buf: std::ptr::null_mut(), pts: NO_TIME, dts: NO_TIME, data: std::ptr::null_mut(), size: 0 }))
        }

        pub unsafe extern "C" fn packet_free(packet: *mut *mut Packet) {
            // SAFETY: the packet is one packet_alloc made, or null.
            unsafe {
                if !(*packet).is_null() {
                    packet_unref(*packet);
                    drop(Box::from_raw(*packet));
                    live(-1);
                }
                *packet = std::ptr::null_mut();
            }
        }

        pub unsafe extern "C" fn new_packet(packet: *mut Packet, size: c_int) -> c_int {
            // SAFETY: the packet is the fake's own; its data has room for the size and FFmpeg's padding.
            unsafe {
                let data = mallocz(size as usize + PADDING).cast::<u8>();
                *packet = Packet { buf: data.cast(), pts: NO_TIME, dts: NO_TIME, data, size };
            }
            0
        }

        pub unsafe extern "C" fn packet_unref(packet: *mut Packet) {
            // SAFETY: the packet is the fake's own; its data new_packet's, or null.
            unsafe {
                free_block((*packet).data);
                *packet = Packet { buf: std::ptr::null_mut(), pts: NO_TIME, dts: NO_TIME, data: std::ptr::null_mut(), size: 0 };
            }
        }

        pub unsafe extern "C" fn frame_alloc() -> *mut Frame {
            live(1);
            // SAFETY: a frame of nulls and zeros is an empty one.
            Box::into_raw(Box::new(unsafe { std::mem::zeroed::<Frame>() }))
        }

        pub unsafe extern "C" fn frame_free(frame: *mut *mut Frame) {
            // SAFETY: the frame is one frame_alloc made, or null.
            unsafe {
                if !(*frame).is_null() {
                    drop(Box::from_raw(*frame));
                    live(-1);
                }
                *frame = std::ptr::null_mut();
            }
        }

        pub unsafe extern "C" fn frame_unref(frame: *mut Frame) {
            // SAFETY: as above; its planes are the context's.
            unsafe { *frame = std::mem::zeroed() };
        }

        pub unsafe extern "C" fn opt_set(_ctx: *mut c_void, name: *const c_char, value: *const c_char, _flags: c_int) -> c_int {
            // SAFETY: both are nul-terminated.
            let (name, value) = unsafe { (CStr::from_ptr(name).to_string_lossy(), CStr::from_ptr(value).to_string_lossy()) };
            OPTIONS.with(|o| o.borrow_mut().push(format!("{name}={value}")));
            0
        }

        pub unsafe extern "C" fn opt_get_int(ctx: *mut c_void, name: *const c_char, _flags: c_int, out: *mut i64) -> c_int {
            // SAFETY: the context is the fake's own, the name nul-terminated, and `out` one int64.
            unsafe {
                let value = match ((*ctx.cast::<Ctx>()).id, CStr::from_ptr(name).to_bytes()) {
                    (HEVC, b"colorspace") => 1,
                    (HEVC, b"color_range") => 2,
                    (AAC, b"ar") => 44_100,
                    (AAC, b"ac") => 2,
                    // (AVERROR_OPTION_NOT_FOUND)
                    _ => return -0x5446_50F8,
                };
                *out = value;
            }
            0
        }

        pub unsafe extern "C" fn pix_fmt_name(format: c_int) -> *const c_char {
            match format {
                0 => c"yuv420p".as_ptr(),
                23 => c"nv12".as_ptr(),
                2 => c"rgb24".as_ptr(),
                _ => std::ptr::null(),
            }
        }

        pub unsafe extern "C" fn sample_fmt_name(format: c_int) -> *const c_char {
            match format {
                1 => c"s16".as_ptr(),
                2 => c"s32".as_ptr(),
                3 => c"flt".as_ptr(),
                4 => c"dbl".as_ptr(),
                5 => c"u8p".as_ptr(),
                8 => c"fltp".as_ptr(),
                9 => c"dblp".as_ptr(),
                _ => std::ptr::null(),
            }
        }

        pub unsafe extern "C" fn strerror(code: c_int, text: *mut c_char, size: usize) -> c_int {
            let said: &[u8] = match code {
                INVALID_DATA => b"Invalid data found when processing input\0",
                _ => return -1,
            };
            // SAFETY: at most `size` bytes are written, nul-terminated.
            unsafe { std::ptr::copy_nonoverlapping(said.as_ptr().cast(), text, said.len().min(size)) };
            0
        }

        pub unsafe extern "C" fn set_log_level(level: c_int) {
            LOG_LEVEL.with(|l| l.set(level));
        }

        /// The fake's functions, as libavcodec gives them.
        pub static LIB: Lib = Lib {
            version,
            find_decoder_by_name,
            alloc_context,
            free_context,
            parameters_alloc,
            parameters_free,
            parameters_to_context,
            open,
            send_packet,
            receive_frame,
            flush_buffers,
            packet_alloc,
            packet_free,
            new_packet,
            packet_unref,
            frame_alloc,
            frame_free,
            frame_unref,
            mallocz,
            opt_set,
            opt_get_int,
            pix_fmt_name,
            sample_fmt_name,
            strerror,
            set_log_level,
        };

        /// A function of the fake by its symbol's name, as dlsym finds it.
        pub fn symbol(name: &[u8]) -> *mut c_void {
            let l = &LIB;
            let f: *const () = match name {
                b"avcodec_version" => l.version as *const (),
                b"avcodec_find_decoder_by_name" => l.find_decoder_by_name as *const (),
                b"avcodec_alloc_context3" => l.alloc_context as *const (),
                b"avcodec_free_context" => l.free_context as *const (),
                b"avcodec_parameters_alloc" => l.parameters_alloc as *const (),
                b"avcodec_parameters_free" => l.parameters_free as *const (),
                b"avcodec_parameters_to_context" => l.parameters_to_context as *const (),
                b"avcodec_open2" => l.open as *const (),
                b"avcodec_send_packet" => l.send_packet as *const (),
                b"avcodec_receive_frame" => l.receive_frame as *const (),
                b"avcodec_flush_buffers" => l.flush_buffers as *const (),
                b"av_packet_alloc" => l.packet_alloc as *const (),
                b"av_packet_free" => l.packet_free as *const (),
                b"av_new_packet" => l.new_packet as *const (),
                b"av_packet_unref" => l.packet_unref as *const (),
                b"av_frame_alloc" => l.frame_alloc as *const (),
                b"av_frame_free" => l.frame_free as *const (),
                b"av_frame_unref" => l.frame_unref as *const (),
                b"av_mallocz" => l.mallocz as *const (),
                b"av_opt_set" => l.opt_set as *const (),
                b"av_opt_get_int" => l.opt_get_int as *const (),
                b"av_get_pix_fmt_name" => l.pix_fmt_name as *const (),
                b"av_get_sample_fmt_name" => l.sample_fmt_name as *const (),
                b"av_strerror" => l.strerror as *const (),
                b"av_log_set_level" => l.set_log_level as *const (),
                _ => std::ptr::null(),
            };
            f.cast_mut().cast()
        }
    }

    /// A stand-in for the dynamic loader: the libraries it has by name, each FFmpeg's (the fake's functions, of a
    /// version, maybe lacking one) or some other library with none of them; and what it says of one it hasn't.
    struct Loader {
        libraries: Vec<(&'static str, Library)>,
        said: Option<&'static str>,
    }

    #[derive(Clone, Copy)]
    enum Library {
        Other,
        Ffmpeg { version: unsafe extern "C" fn() -> c_uint, lacking: &'static str },
    }

    impl super::Loader for Loader {
        fn open(&self, name: &CStr) -> Result<*mut c_void, Option<String>> {
            let at = self.libraries.iter().position(|(n, _)| n.as_bytes() == name.to_bytes()).ok_or_else(|| self.said.map(|s| format!("{}: {s}", name.to_string_lossy())))?;
            Ok(std::ptr::without_provenance_mut(at + 1))
        }

        fn symbol(&self, handle: *mut c_void, name: &CStr) -> *mut c_void {
            match self.libraries[handle.addr() - 1].1 {
                Library::Other => std::ptr::null_mut(),
                Library::Ffmpeg { lacking, .. } if lacking.as_bytes() == name.to_bytes() => std::ptr::null_mut(),
                Library::Ffmpeg { version, .. } if name.to_bytes() == b"avcodec_version" => (version as *const ()).cast_mut().cast(),
                Library::Ffmpeg { .. } => fake::symbol(name.to_bytes()),
            }
        }
    }

    /// Whatever the fake allocated, all freed.
    fn all_freed() -> bool {
        fake::LIVE.with(Cell::get) == 0
    }

    fn taken() -> Vec<i64> {
        fake::TAKEN.with(|t| std::mem::take(&mut *t.borrow_mut()))
    }

    /// A plain picture of the fake's size, as this module draws it: luma `y`, chroma 90 and 160.
    fn plain(y: u8, matrix: Matrix, full_range: bool) -> Vec<u8> {
        let (w, h) = (fake::WIDTH, fake::HEIGHT);
        let (luma, u, v) = (vec![y; w * h], vec![90; 6], vec![160; 6]);
        yuv::to_rgba(&Yuv { width: w, height: h, layout: yuv::Layout::Planar { x_shift: 1, y_shift: 1 }, depth: 8, high_bits: false, planes: [&luma, &u, &v], strides: [w, 3, 3], matrix, full_range })
    }

    /// A computer without libavcodec is told to install ffmpeg, the libraries tried, and what the loader said.
    #[test]
    fn a_missing_libavcodec_says_to_install_ffmpeg() {
        let loader = Loader { libraries: Vec::new(), said: Some("cannot open shared object file") };
        let why = load_with(&loader, &["libavcodec.so.63", "libavcodec.so.58"]).err().unwrap();
        assert_eq!(why, "none of libavcodec.so.63, libavcodec.so.58 was found: libavcodec.so.63: cannot open shared object file");
        assert_eq!(missing("H.264", &why).to_string(), format!("H.264 needs FFmpeg's libavcodec: install ffmpeg. ({why})"));
        let silent = Loader { libraries: Vec::new(), said: None };
        assert_eq!(load_with(&silent, &["a.so"]).err().unwrap(), "none of a.so was found");
    }

    /// A library that loads but isn't libavcodec, or lacks one of its functions, says which function it lacks.
    #[test]
    fn a_library_that_isnt_libavcodec_is_refused() {
        let loader = Loader { libraries: vec![("libm.so.6", Library::Other)], said: None };
        assert_eq!(load_with(&loader, &["libm.so.6"]).err().unwrap(), "libm.so.6 has no avcodec_version");
        let lacking = Loader { libraries: vec![("libavcodec.so.61", Library::Ffmpeg { version: fake::version, lacking: "av_strerror" })], said: None };
        assert_eq!(load_with(&lacking, &["libavcodec.so.61"]).err().unwrap(), "libavcodec.so.61 has no av_strerror");
    }

    /// A libavcodec of a version whose layouts weren't checked is refused; one that was is found after names that
    /// aren't there, and FFmpeg's log is quieted.
    #[test]
    fn only_a_libavcodec_of_a_known_version_is_used_and_its_log_quieted() {
        let old = Loader { libraries: vec![("libavcodec.so.57", Library::Ffmpeg { version: fake::version_57, lacking: "" })], said: None };
        assert_eq!(load_with(&old, &["libavcodec.so.57"]).err().unwrap(), "libavcodec.so.57 has no libavcodec 57 support (FFmpeg 4 to 9's, 58 to 63, are)");
        let loader = Loader { libraries: vec![("libavcodec.so.61", Library::Ffmpeg { version: fake::version, lacking: "" })], said: Some("not here") };
        let lib = load_with(&loader, &LIBRARIES).unwrap();
        // SAFETY: the fake's version takes nothing.
        assert_eq!(unsafe { (lib.version)() } >> 16, 61);
        assert_eq!(fake::LOG_LEVEL.with(Cell::get), -8);
    }

    /// The first of a codec's decoders FFmpeg has is used; when it has none, it says it was built without them.
    #[test]
    fn a_decoder_this_ffmpeg_lacks_says_so() {
        let refused = Context::open(&fake::LIB, MEDIA_VIDEO, &["no-such-decoder", "nor-this"], "Nothing", &[]).err().unwrap();
        assert_eq!(refused, CodecError::Missing(String::from("This computer's FFmpeg can't decode Nothing (its libavcodec was built without no-such-decoder or nor-this): install an ffmpeg that can.")));
        assert!(Context::open(&fake::LIB, MEDIA_VIDEO, &["no-such-decoder", "h264"], "H.264", &[]).is_ok());
        assert!(all_freed());
    }

    /// The setup goes to the decoder as given (threads set before it opens); one it refuses says why, and nothing's
    /// left allocated.
    #[test]
    fn the_setup_is_given_and_a_refused_one_says_why() {
        drop(Video::open_with(&fake::LIB, VideoCodec::H264, &[1, 0x64, 0, 0x1F]).unwrap());
        assert_eq!(fake::SETUPS.with(|s| s.borrow().clone()), [vec![1, 0x64, 0, 0x1F]]);
        assert_eq!(fake::OPTIONS.with(|o| o.borrow().clone()), ["threads=auto"]);
        let refused = Video::open_with(&fake::LIB, VideoCodec::H264, &[0xFF, 1]).err().unwrap();
        assert_eq!(refused, CodecError::Setup(String::from("FFmpeg didn't take the H.264 setup: Invalid data found when processing input")));
        assert!(all_freed());
    }

    /// A decoder that holds frames back gives every picture in the order shown, the last ones at the end, each read
    /// from its padded rows; after the end, and after a reset, it decodes from the start again.
    #[test]
    fn pictures_come_in_the_order_shown_from_padded_rows() {
        let mut video = Video::open_with(&fake::LIB, VideoCodec::H264, &[]).unwrap();
        let stored = [0, 3, 1, 2, 5, 4];
        let mut pictures = Vec::new();
        for tag in stored {
            pictures.extend(video.decode(&[16 + 20 * tag as u8, 1, 2], tag).unwrap());
        }
        assert_eq!(pictures.iter().map(|p| p.tag).collect::<Vec<_>>(), [0, 1, 2, 3], "two held back");
        pictures.extend(video.finish().unwrap());
        assert_eq!(pictures.iter().map(|p| p.tag).collect::<Vec<_>>(), [0, 1, 2, 3, 4, 5]);
        for p in &pictures {
            assert_eq!((p.width, p.height), (fake::WIDTH as u32, fake::HEIGHT as u32));
            assert!(p.rgba == plain(16 + 20 * p.tag as u8, Matrix::Bt601, false), "picture {}", p.tag);
        }
        assert_eq!(taken(), stored);
        // Again from the start after the end; and a reset lets go of what's held
        assert!(video.decode(&[40], 7).unwrap().is_empty());
        video.reset();
        assert!(video.finish().unwrap().is_empty());
        drop(video);
        assert!(all_freed());
    }

    /// A decoder that's busy every other packet (taking what it has first, then the packet again) takes every
    /// packet once; its NV12 pictures are read with the colours it says (BT.709, full range).
    #[test]
    fn pictures_to_skip_come_without_their_pixels() {
        let mut video = Video::open_with(&fake::LIB, VideoCodec::H264, &[]).unwrap();
        video.skip_before(2);
        let mut pictures = Vec::new();
        for tag in 0..4 {
            pictures.extend(video.decode(&[16 + 20 * tag as u8, 1, 2], tag).unwrap());
        }
        pictures.extend(video.finish().unwrap());
        assert_eq!(pictures.iter().map(|p| (p.tag, p.rgba.is_empty())).collect::<Vec<_>>(), [(0, true), (1, true), (2, false), (3, false)]);
        drop(video);
        assert!(all_freed());
    }

    #[test]
    fn a_busy_decoder_takes_every_packet_once_and_says_its_colours() {
        let mut video = Video::open_with(&fake::LIB, VideoCodec::Hevc, &[]).unwrap();
        let mut pictures = Vec::new();
        for tag in 0..5 {
            pictures.extend(video.decode(&[30 + 40 * tag as u8], tag).unwrap());
        }
        assert_eq!(taken(), [0, 1, 2, 3, 4]);
        assert_eq!(pictures.iter().map(|p| p.tag).collect::<Vec<_>>(), [0, 1, 2, 3, 4]);
        for p in &pictures {
            assert!(p.rgba == plain(30 + 40 * p.tag as u8, Matrix::Bt709, true), "picture {}", p.tag);
        }
        drop(video);
        assert!(all_freed());
    }

    /// A damaged frame says what FFmpeg said, and the pictures before and after it still come.
    #[test]
    fn a_damaged_frame_says_why_and_decoding_goes_on() {
        let mut video = Video::open_with(&fake::LIB, VideoCodec::H264, &[]).unwrap();
        assert!(video.decode(&[50], 0).unwrap().is_empty());
        assert_eq!(video.decode(&[0xFF, 0], 1), Err(CodecError::Decode(String::from("Invalid data found when processing input"))));
        assert!(video.decode(&[60], 2).unwrap().is_empty());
        assert_eq!(video.decode(&[70], 3).unwrap().iter().map(|p| p.tag).collect::<Vec<_>>(), [0]);
        assert_eq!(video.finish().unwrap().iter().map(|p| p.tag).collect::<Vec<_>>(), [2, 3]);
        drop(video);
        assert!(all_freed());
    }

    /// AAC: every packet's samples interleaved, in order, at the rate the decoder says; a damaged packet becomes a
    /// frame's silence, so what follows keeps its time.
    #[test]
    fn aac_decodes_every_packet_and_a_damaged_one_keeps_its_time() {
        let packets: [&[u8]; 3] = [&[50, 1], &[0xFF, 2], &[25, 3]];
        let sound = decode_aac_with(&fake::LIB, &[0x12, 0x10], 2, &packets).unwrap();
        assert_eq!((sound.sample_rate, sound.channels), (44_100, 2));
        assert_eq!(sound.samples, [[0.5, -0.5].repeat(4), vec![0.0; 8], [0.25, -0.25].repeat(4)].concat());
        assert_eq!(fake::SETUPS.with(|s| s.borrow().clone()), [vec![0x12, 0x10]]);
        let all_damaged: [&[u8]; 1] = [&[0xFF]];
        assert!(matches!(decode_aac_with(&fake::LIB, &[0x12, 0x10], 2, &all_damaged), Err(CodecError::Decode(why)) if why.contains("Invalid data")));
        assert!(all_freed());
    }

    /// Each sample format FFmpeg's AAC decoders give is read into interleaved samples from -1 to 1: interleaved by
    /// the setup's channels, planar by its planes; one it doesn't know is said.
    #[test]
    fn sample_formats_are_read_into_interleaved_samples() {
        let context = Context::open(&fake::LIB, MEDIA_AUDIO, &["aac"], "AAC", &[]).unwrap();
        // SAFETY: a frame of nulls and zeros is an empty one, filled in below with planes that outlive its use.
        let mut frame: Frame = unsafe { std::mem::zeroed() };
        let mut s16: Vec<u8> = [16_384i16, -16_384, 8_192, 0].iter().flat_map(|s| s.to_ne_bytes()).collect();
        (frame.format, frame.nb_samples, frame.data[0], frame.linesize[0]) = (1, 2, s16.as_mut_ptr(), 8);
        assert_eq!(samples(&frame, &context, 2), Ok((2, vec![0.5, -0.5, 0.25, 0.0])));
        // The decoder's channels, not the file's setup's claim (8 claimed over 2 read past the frame)
        assert_eq!(samples(&frame, &context, 8), Ok((2, vec![0.5, -0.5, 0.25, 0.0])));
        // A frame holding less than its samples: refused, never read past
        frame.linesize[0] = 6;
        assert_eq!(samples(&frame, &context, 2), Err(String::from("its frame holds less than it says")));
        frame.linesize[0] = 16;
        let mut left: Vec<u8> = [0.5f64, 0.25].iter().flat_map(|s| s.to_ne_bytes()).collect();
        let mut right: Vec<u8> = [-1.0f64, 1.0].iter().flat_map(|s| s.to_ne_bytes()).collect();
        let mut planes = [left.as_mut_ptr(), right.as_mut_ptr()];
        (frame.format, frame.data[0], frame.data[1], frame.extended_data) = (9, planes[0], planes[1], planes.as_mut_ptr());
        assert_eq!(samples(&frame, &context, 2), Ok((2, vec![0.5, -1.0, 0.25, 1.0])));
        frame.format = 5;
        assert_eq!(samples(&frame, &context, 2), Err(String::from("its sample format (u8p) isn't one this reads")));
        frame.format = 3;
        assert!(samples(&frame, &context, 0).is_ok(), "the decoder says its channels when the setup doesn't");
        // (A picture in a pixel format it doesn't draw)
        frame.format = 2;
        assert_eq!(picture(&frame, &context, true).err(), Some(String::from("its pixel format (rgb24) isn't one this draws")));
        drop(context);
        assert!(all_freed());
    }
}
