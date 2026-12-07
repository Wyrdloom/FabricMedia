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
/// AVERROR(EAGAIN) on Linux, and AVERROR_EOF (-MKTAG('E','O','F',' ')).
const EAGAIN: c_int = -11;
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

/// Loads the first of `names` that's there, and the functions this needs from it. The error says what was tried.
fn load(names: &[&str]) -> Result<Lib, String> {
    let mut why = Vec::new();
    for name in names {
        let Ok(c_name) = CString::new(*name) else { continue };
        // SAFETY: dlopen is given a nul-terminated name, and dlerror's text is read at once.
        let handle = unsafe { dlopen(c_name.as_ptr(), RTLD_NOW) };
        if handle.is_null() {
            // SAFETY: as above.
            let said = unsafe { dlerror() };
            if !said.is_null() && why.is_empty() {
                // SAFETY: dlerror's text is a nul-terminated string.
                why.push(unsafe { CStr::from_ptr(said) }.to_string_lossy().into_owned());
            }
            continue;
        }
        // SAFETY: each symbol is looked up in the library just loaded (and the libavutil it depends on, which dlsym
        // searches through the handle) and turned into its function's C signature, as FFmpeg's headers give it for
        // every version from 58 to 63.
        return unsafe { functions(handle) }.map_err(|missing| format!("{name} has no {missing}"));
    }
    let tried = names.join(", ");
    Err(if why.is_empty() { format!("none of {tried} was found") } else { format!("none of {tried} was found: {}", why.join("; ")) })
}

/// A symbol as the function pointer type `T` it is.
///
/// SAFETY: `T` is a function pointer whose signature is the symbol's.
unsafe fn function<T: Copy>(f: *mut c_void) -> T {
    assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
    // SAFETY: a function pointer is the size of a data pointer here (checked), and `f` is the function.
    unsafe { std::mem::transmute_copy(&f) }
}

/// The functions, from a loaded libavcodec, checked to be a version whose layouts are known.
///
/// SAFETY: `handle` is a library dlopen loaded, which is never closed.
unsafe fn functions(handle: *mut c_void) -> Result<Lib, String> {
    macro_rules! symbol {
        ($name:literal) => {{
            // SAFETY: the name is nul-terminated; a symbol found is that function, whose signature the field's type
            // matches.
            let f = unsafe { dlsym(handle, concat!($name, "\0").as_ptr().cast()) };
            if f.is_null() {
                return Err(String::from($name));
            }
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
                let size = c_int::try_from(config.len()).map_err(|_| CodecError::Setup(format!("The {what} setup is too large.")))?;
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
}

impl Video {
    pub fn open(codec: VideoCodec, config: &[u8]) -> Result<Video, CodecError> {
        Video::open_with(lib().map_err(|why| missing(codec.name(), &why))?, codec, config)
    }

    fn open_with(lib: &'static Lib, codec: VideoCodec, config: &[u8]) -> Result<Video, CodecError> {
        Ok(Video { context: Context::open(lib, MEDIA_VIDEO, decoder_names(codec), codec.name(), config)?, codec })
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

    fn pass(&mut self, data: Option<&[u8]>, tag: i64) -> Result<Vec<Picture>, CodecError> {
        let mut pictures = Vec::new();
        let mut unreadable = None;
        let codec = self.codec;
        let sent = self.context.send(data, tag, &mut |frame, context| match picture(frame, context) {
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

/// A decoded frame as RGBA.
fn picture(frame: &Frame, context: &Context) -> Result<Picture, String> {
    let name = context.format_name(frame.format, true);
    let (layout, depth, high_bits, full_by_name) = yuv::ffmpeg_format(&name).ok_or_else(|| format!("its pixel format ({name}) isn't one this draws"))?;
    let (width, height) = (usize::try_from(frame.width).unwrap_or(0), usize::try_from(frame.height).unwrap_or(0));
    if width == 0 || height == 0 {
        return Err(String::from("it has no size"));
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
    // Channels: a planar frame's planes (beyond eight, its extended planes, as many as its configuration says); an
    // interleaved one's, its configuration's
    let channels = if planar {
        let shown = frame.data.iter().take_while(|p| !p.is_null()).count();
        if shown == 8 && usize::from(channels_by_config) > 8 { usize::from(channels_by_config) } else { shown }
    } else {
        usize::from(channels_by_config)
    };
    if channels == 0 {
        return Err(String::from("its channels aren't known"));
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

    /// A computer without libavcodec (names that aren't there stand in for it) is told to install ffmpeg, and the
    /// libraries tried.
    #[test]
    fn a_missing_libavcodec_says_to_install_ffmpeg() {
        let why = load(&["libavcodec-not-here.so.63", "libavcodec-not-here.so.58"]).err().unwrap();
        assert!(why.starts_with("none of libavcodec-not-here.so.63, libavcodec-not-here.so.58 was found"), "{why}");
        assert_eq!(missing("H.264", &why).to_string(), format!("H.264 needs FFmpeg's libavcodec: install ffmpeg. ({why})"));
    }

    /// A library that loads but isn't libavcodec says which function it lacks.
    #[test]
    fn a_library_that_isnt_libavcodec_is_refused() {
        let why = load(&["libm.so.6"]).err().unwrap();
        assert_eq!(why, "libm.so.6 has no avcodec_version");
    }

    /// The libavcodec the tests use: this computer's, which the tests need (ffmpeg is installed where they run).
    fn installed() -> &'static Lib {
        lib().unwrap_or_else(|why| panic!("The tests decode with this computer's libavcodec, which needs ffmpeg installed: {why}"))
    }

    #[test]
    fn a_decoder_this_ffmpeg_lacks_says_so() {
        let refused = Context::open(installed(), MEDIA_VIDEO, &["no-such-decoder", "nor-this"], "Nothing", &[]).err().unwrap();
        assert!(matches!(&refused, CodecError::Missing(why) if why.contains("built without no-such-decoder or nor-this")), "{refused}");
        // (One that's there, after one that isn't)
        assert!(Context::open(installed(), MEDIA_VIDEO, &["no-such-decoder", "h264"], "H.264", &[]).is_ok());
        assert!(LIBRARIES.iter().any(|name| name.ends_with(&format!(".{}", unsafe { (installed().version)() } >> 16))));
    }
}
