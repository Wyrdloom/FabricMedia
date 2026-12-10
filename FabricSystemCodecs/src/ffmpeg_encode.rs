//! Encoding on Linux (and the other Unixes but macOS) with FFmpeg's libavcodec, loaded at run time as for decoding
//! (`ffmpeg.rs`): H.264 on the GPU through VAAPI where it works, else the first of NVENC, AMF, Quick Sync, x264 and
//! OpenH264 that this computer's FFmpeg has and that opens; AAC with FFmpeg's own encoder.
//!
//! Encoding needs more of FFmpeg's structs than decoding does (the codec context's sample format, channel layout and
//! hardware frames; the frame's sample rate and channel layout; the hardware frames context), and their places move
//! between versions, so only versions whose headers they were read from are used: [`layout`]. FFmpeg 9 (libavcodec
//! 63), read with `offsetof` from its headers on 2026-12-09. Other versions are told what's needed: the game then
//! records through the `ffmpeg` program, as before, where it's installed. What every version has the same is set
//! through AVOptions (`video_size`, `pixel_format`, `time_base`, `b`, `g`, `bf`, the colours).

use crate::CodecError;
use crate::encode::{AudioSettings, EncodedSound, Packer, VideoSettings};
use crate::ffmpeg::{Dl, EAGAIN, LIBRARIES, Loader, function};
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::sync::OnceLock;

/// AVERROR_EOF, as `ffmpeg.rs` has it (and its AVERROR(EAGAIN) is used).
const EOF: c_int = -0x2046_4F45;
/// AV_HWDEVICE_TYPE_VAAPI.
const HWDEVICE_VAAPI: c_int = 3;
/// av_opt_set's AV_OPT_SEARCH_CHILDREN: an encoder's own options (x264's preset) too.
const SEARCH_CHILDREN: c_int = 1;

/// Where a version keeps what's set by place (bytes from the struct's start).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    /// AVCodecContext's.
    ctx_extradata: usize,
    ctx_extradata_size: usize,
    ctx_framerate: usize,
    ctx_sample_rate: usize,
    ctx_sample_fmt: usize,
    ctx_ch_layout: usize,
    ctx_frame_size: usize,
    ctx_initial_padding: usize,
    ctx_hw_frames_ctx: usize,
    /// AVFrame's.
    frame_sample_rate: usize,
    frame_ch_layout: usize,
    /// AVHWFramesContext's (in its AVBufferRef's `data`).
    hw_format: usize,
    hw_sw_format: usize,
    hw_width: usize,
    hw_height: usize,
    hw_pool_size: usize,
}

/// The layout of a libavcodec major version, where it's known.
pub(crate) fn layout(major: c_uint) -> Option<Layout> {
    match major {
        // FFmpeg 9.1's headers (offsetof)
        63 => Some(Layout {
            ctx_extradata: 72,
            ctx_extradata_size: 80,
            ctx_framerate: 100,
            ctx_sample_rate: 344,
            ctx_sample_fmt: 348,
            ctx_ch_layout: 352,
            ctx_frame_size: 376,
            ctx_initial_padding: 396,
            ctx_hw_frames_ctx: 552,
            frame_sample_rate: 180,
            frame_ch_layout: 384,
            hw_format: 60,
            hw_sw_format: 64,
            hw_width: 68,
            hw_height: 72,
            hw_pool_size: 56,
        }),
        _ => None,
    }
}

/// AVPacket's leading fields, the same in every version (as `ffmpeg.rs` reads them), and its flags after.
#[repr(C)]
struct Packet {
    buf: *mut c_void,
    pts: i64,
    dts: i64,
    data: *mut u8,
    size: c_int,
    stream_index: c_int,
    flags: c_int,
}

/// AVFrame's leading fields, the same in every version (as `ffmpeg.rs` reads them).
#[repr(C)]
struct Frame {
    data: [*mut u8; 8],
    linesize: [c_int; 8],
    extended_data: *mut *mut u8,
    width: c_int,
    height: c_int,
    nb_samples: c_int,
    format: c_int,
    _between: [c_int; 2],
    _aspect: [c_int; 2],
    pts: i64,
}

const _: () = assert!(std::mem::offset_of!(Packet, flags) == 40);
const _: () = assert!(std::mem::offset_of!(Frame, width) == 104);
const _: () = assert!(std::mem::offset_of!(Frame, pts) == 136);

/// AVBufferRef: its data, after the buffer it refers to.
#[repr(C)]
struct BufferRef {
    buffer: *mut c_void,
    data: *mut u8,
}

/// The functions encoding needs, from libavcodec and the libavutil it was built with.
struct Lib {
    layout: Layout,
    find_encoder_by_name: unsafe extern "C" fn(*const c_char) -> *const c_void,
    alloc_context: unsafe extern "C" fn(*const c_void) -> *mut c_void,
    free_context: unsafe extern "C" fn(*mut *mut c_void),
    open: unsafe extern "C" fn(*mut c_void, *const c_void, *mut *mut c_void) -> c_int,
    send_frame: unsafe extern "C" fn(*mut c_void, *const Frame) -> c_int,
    receive_packet: unsafe extern "C" fn(*mut c_void, *mut Packet) -> c_int,
    packet_alloc: unsafe extern "C" fn() -> *mut Packet,
    packet_free: unsafe extern "C" fn(*mut *mut Packet),
    packet_unref: unsafe extern "C" fn(*mut Packet),
    frame_alloc: unsafe extern "C" fn() -> *mut Frame,
    frame_free: unsafe extern "C" fn(*mut *mut Frame),
    frame_unref: unsafe extern "C" fn(*mut Frame),
    frame_get_buffer: unsafe extern "C" fn(*mut Frame, c_int) -> c_int,
    frame_make_writable: unsafe extern "C" fn(*mut Frame) -> c_int,
    opt_set: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, c_int) -> c_int,
    pix_fmt: unsafe extern "C" fn(*const c_char) -> c_int,
    sample_fmt: unsafe extern "C" fn(*const c_char) -> c_int,
    strerror: unsafe extern "C" fn(c_int, *mut c_char, usize) -> c_int,
    hwdevice_create: unsafe extern "C" fn(*mut *mut BufferRef, c_int, *const c_char, *mut c_void, c_int) -> c_int,
    hwframe_alloc: unsafe extern "C" fn(*mut BufferRef) -> *mut BufferRef,
    hwframe_init: unsafe extern "C" fn(*mut BufferRef) -> c_int,
    hwframe_get_buffer: unsafe extern "C" fn(*mut BufferRef, *mut Frame, c_int) -> c_int,
    hwframe_transfer: unsafe extern "C" fn(*mut Frame, *const Frame, c_int) -> c_int,
    buffer_ref: unsafe extern "C" fn(*const BufferRef) -> *mut BufferRef,
    buffer_unref: unsafe extern "C" fn(*mut *mut BufferRef),
    layout_default: unsafe extern "C" fn(*mut c_void, c_int),
    layout_copy: unsafe extern "C" fn(*mut c_void, *const c_void) -> c_int,
}

/// libavcodec for encoding, loaded the first time it's asked for.
fn lib() -> Result<&'static Lib, CodecError> {
    static LIB: OnceLock<Result<Lib, CodecError>> = OnceLock::new();
    LIB.get_or_init(|| load(&Dl)).as_ref().map_err(Clone::clone)
}

/// The first libavcodec there, and its functions, when its layout is known.
fn load(loader: &dyn Loader) -> Result<Lib, CodecError> {
    let mut why = String::new();
    for name in LIBRARIES {
        let Ok(c_name) = CString::new(name) else { continue };
        let handle = match loader.open(&c_name) {
            Ok(handle) => handle,
            Err(said) => {
                if why.is_empty() {
                    why = said.unwrap_or_default();
                }
                continue;
            }
        };
        // SAFETY: each symbol is looked up in the library just loaded and turned into its function's C signature, as
        // FFmpeg 9's headers give it (and its layout is checked to be known before any is used).
        return unsafe { functions(loader, handle) };
    }
    Err(CodecError::Missing(format!("Encoding needs FFmpeg's libavcodec: install ffmpeg. ({why})")))
}

/// The functions, from a loaded libavcodec whose layout is known.
///
/// SAFETY: `handle` is a library `loader` loaded, never closed, whose symbols of these names are FFmpeg's functions.
unsafe fn functions(loader: &dyn Loader, handle: *mut c_void) -> Result<Lib, CodecError> {
    macro_rules! symbol {
        ($name:literal) => {{
            let f = loader.symbol(handle, CStr::from_bytes_with_nul(concat!($name, "\0").as_bytes()).unwrap_or_default());
            if f.is_null() {
                return Err(CodecError::Missing(format!("This computer's libavcodec has no {}: install a newer ffmpeg.", $name)));
            }
            // SAFETY: a symbol found is that function, whose signature the field's type matches.
            unsafe { function(f) }
        }};
    }
    let version: unsafe extern "C" fn() -> c_uint = symbol!("avcodec_version");
    // SAFETY: avcodec_version takes nothing and returns the version.
    let major = unsafe { version() } >> 16;
    let Some(layout) = layout(major) else {
        return Err(CodecError::Missing(format!("Encoding without the ffmpeg program needs FFmpeg 9's libavcodec (63); this computer has {major}.")));
    };
    let set_log_level: unsafe extern "C" fn(c_int) = symbol!("av_log_set_level");
    // (Said through the errors this gives, not FFmpeg's log on the app's stderr; AV_LOG_QUIET is -8)
    // SAFETY: av_log_set_level takes a level.
    unsafe { set_log_level(-8) };
    Ok(Lib {
        layout,
        find_encoder_by_name: symbol!("avcodec_find_encoder_by_name"),
        alloc_context: symbol!("avcodec_alloc_context3"),
        free_context: symbol!("avcodec_free_context"),
        open: symbol!("avcodec_open2"),
        send_frame: symbol!("avcodec_send_frame"),
        receive_packet: symbol!("avcodec_receive_packet"),
        packet_alloc: symbol!("av_packet_alloc"),
        packet_free: symbol!("av_packet_free"),
        packet_unref: symbol!("av_packet_unref"),
        frame_alloc: symbol!("av_frame_alloc"),
        frame_free: symbol!("av_frame_free"),
        frame_unref: symbol!("av_frame_unref"),
        frame_get_buffer: symbol!("av_frame_get_buffer"),
        frame_make_writable: symbol!("av_frame_make_writable"),
        opt_set: symbol!("av_opt_set"),
        pix_fmt: symbol!("av_get_pix_fmt"),
        sample_fmt: symbol!("av_get_sample_fmt"),
        strerror: symbol!("av_strerror"),
        hwdevice_create: symbol!("av_hwdevice_ctx_create"),
        hwframe_alloc: symbol!("av_hwframe_ctx_alloc"),
        hwframe_init: symbol!("av_hwframe_ctx_init"),
        hwframe_get_buffer: symbol!("av_hwframe_get_buffer"),
        hwframe_transfer: symbol!("av_hwframe_transfer_data"),
        buffer_ref: symbol!("av_buffer_ref"),
        buffer_unref: symbol!("av_buffer_unref"),
        layout_default: symbol!("av_channel_layout_default"),
        layout_copy: symbol!("av_channel_layout_copy"),
    })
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

/// A field of type `T` at `offset` bytes into `base`.
///
/// SAFETY: `base` is a live struct with a `T` at `offset`, by the version's layout.
unsafe fn field<T>(base: *mut c_void, offset: usize) -> *mut T {
    unsafe { base.cast::<u8>().add(offset).cast::<T>() }
}

/// The video encoders tried, in turn: FFmpeg's name, ours, and whether it's hardware.
const VIDEO_ENCODERS: [(&str, &str, bool); 6] = [
    ("h264_vaapi", "VAAPI", true),
    ("h264_nvenc", "NVENC", true),
    ("h264_amf", "AMF", true),
    ("h264_qsv", "Quick Sync", true),
    ("libx264", "x264", false),
    ("libopenh264", "OpenH264", false),
];

/// An open encoder: its context, a frame to fill and a packet to take from it.
struct Context {
    lib: &'static Lib,
    ctx: *mut c_void,
    packet: *mut Packet,
    frame: *mut Frame,
}

// SAFETY: an encoder's context, packet and frame are used by their one owner at a time, which FFmpeg allows from any
// thread.
unsafe impl Send for Context {}

impl Context {
    /// An encoder of `name`'s context, not yet open, and its codec (None: this FFmpeg hasn't it).
    fn new(lib: &'static Lib, name: &str) -> Result<Option<(Context, *const c_void)>, CodecError> {
        let Ok(c_name) = CString::new(name) else { return Ok(None) };
        // SAFETY: each is FFmpeg's, given what its header asks; Context's drop frees what's made.
        unsafe {
            let codec = (lib.find_encoder_by_name)(c_name.as_ptr());
            if codec.is_null() {
                return Ok(None);
            }
            let out = Context { lib, ctx: (lib.alloc_context)(codec), packet: (lib.packet_alloc)(), frame: (lib.frame_alloc)() };
            if out.ctx.is_null() || out.packet.is_null() || out.frame.is_null() {
                return Err(CodecError::Setup(String::from("FFmpeg couldn't make an encoder (out of memory).")));
            }
            Ok(Some((out, codec)))
        }
    }

    /// Sets an option of the context (or, with `children`, the encoder's own): whether it took it.
    fn set(&self, name: &CStr, value: &str, children: bool) -> bool {
        let Ok(value) = CString::new(value) else { return false };
        // SAFETY: the context is FFmpeg's; av_opt_set copies the value.
        unsafe { (self.lib.opt_set)(self.ctx, name.as_ptr(), value.as_ptr(), if children { SEARCH_CHILDREN } else { 0 }) >= 0 }
    }

    /// Opens it as `codec`, its options set.
    fn open(&self, codec: *const c_void) -> Result<(), String> {
        // SAFETY: the context was made for `codec`.
        let opened = unsafe { (self.lib.open)(self.ctx, codec, std::ptr::null_mut()) };
        if opened < 0 { Err(said(self.lib, opened)) } else { Ok(()) }
    }

    /// Sends `frame` (null: the end, to give what's held), handing each packet to `each`.
    fn send(&mut self, frame: *const Frame, each: &mut dyn FnMut(&Packet)) -> Result<(), CodecError> {
        // SAFETY: the context is open; `frame` is a filled frame or null.
        let mut sent = unsafe { (self.lib.send_frame)(self.ctx, frame) };
        let mut result = self.receive(each);
        // (It's full: what it holds is taken, then the frame sent again)
        if sent == EAGAIN {
            // SAFETY: as above.
            sent = unsafe { (self.lib.send_frame)(self.ctx, frame) };
            result = result.and(self.receive(each));
        }
        if sent < 0 && sent != EOF {
            return Err(CodecError::Decode(format!("FFmpeg's encoder didn't take a frame: {}", said(self.lib, sent))));
        }
        result
    }

    /// Hands each packet the encoder has ready to `each`.
    fn receive(&mut self, each: &mut dyn FnMut(&Packet)) -> Result<(), CodecError> {
        loop {
            // SAFETY: the packet is FFmpeg's, filled by receive_packet and unreferenced once used.
            let got = unsafe { (self.lib.receive_packet)(self.ctx, self.packet) };
            if got == EAGAIN || got == EOF {
                return Ok(());
            }
            if got < 0 {
                return Err(CodecError::Decode(format!("FFmpeg's encoder failed: {}", said(self.lib, got))));
            }
            // SAFETY: as above.
            unsafe {
                each(&*self.packet);
                (self.lib.packet_unref)(self.packet);
            }
        }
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

/// A packet's bytes.
fn bytes(packet: &Packet) -> &[u8] {
    if packet.data.is_null() || packet.size <= 0 {
        return &[];
    }
    // SAFETY: a packet the encoder filled holds `size` bytes at `data`.
    unsafe { std::slice::from_raw_parts(packet.data, packet.size as usize) }
}

/// VAAPI's frames on the GPU: its device, frames of the picture's size, and the frame each picture is uploaded to.
struct HwFrames {
    lib: &'static Lib,
    device: *mut BufferRef,
    frames: *mut BufferRef,
    upload: *mut Frame,
}

// SAFETY: as Context's.
unsafe impl Send for HwFrames {}

impl HwFrames {
    /// VAAPI's device and frames of `settings`' size (None: no VAAPI here).
    fn new(lib: &'static Lib, settings: &VideoSettings) -> Option<HwFrames> {
        let layout = lib.layout;
        // SAFETY: each call is FFmpeg's, given what its header asks; the frames context's fields are set by the
        // version's layout before it's initialised; drop frees what's made.
        unsafe {
            let mut out = HwFrames { lib, device: std::ptr::null_mut(), frames: std::ptr::null_mut(), upload: (lib.frame_alloc)() };
            if out.upload.is_null() || (lib.hwdevice_create)(&mut out.device, HWDEVICE_VAAPI, std::ptr::null(), std::ptr::null_mut(), 0) < 0 {
                return None;
            }
            out.frames = (lib.hwframe_alloc)(out.device);
            if out.frames.is_null() {
                return None;
            }
            let data = (*out.frames).data.cast::<c_void>();
            *field::<c_int>(data, layout.hw_format) = (lib.pix_fmt)(c"vaapi".as_ptr());
            *field::<c_int>(data, layout.hw_sw_format) = (lib.pix_fmt)(c"nv12".as_ptr());
            *field::<c_int>(data, layout.hw_width) = settings.width as c_int;
            *field::<c_int>(data, layout.hw_height) = settings.height as c_int;
            *field::<c_int>(data, layout.hw_pool_size) = 16;
            ((lib.hwframe_init)(out.frames) >= 0).then_some(out)
        }
    }
}

impl Drop for HwFrames {
    fn drop(&mut self) {
        // SAFETY: each was made by FFmpeg (or is null, which these take) and is freed only here.
        unsafe {
            (self.lib.frame_free)(&mut self.upload);
            (self.lib.buffer_unref)(&mut self.frames);
            (self.lib.buffer_unref)(&mut self.device);
        }
    }
}

/// An open H.264 encoder (the context is dropped before the hardware frames it refers to).
pub struct Video {
    context: Context,
    hw: Option<HwFrames>,
    name: String,
    hardware: bool,
    settings: VideoSettings,
}

impl Video {
    pub fn open(settings: &VideoSettings) -> Result<Video, CodecError> {
        let lib = lib()?;
        let mut tried = Vec::new();
        for (encoder, name, hardware) in VIDEO_ENCODERS {
            let hw = if encoder == "h264_vaapi" {
                match HwFrames::new(lib, settings) {
                    Some(hw) => Some(hw),
                    None => continue,
                }
            } else {
                None
            };
            let Some((context, codec)) = Context::new(lib, encoder)? else { continue };
            configure(&context, settings, hw.as_ref());
            match context.open(codec) {
                Ok(()) => return Ok(Video { context, hw, name: format!("FFmpeg: {name}"), hardware, settings: *settings }),
                Err(why) => tried.push(format!("{encoder}: {why}")),
            }
        }
        Err(CodecError::Missing(if tried.is_empty() {
            String::from("This computer's FFmpeg has no H.264 encoder: install an ffmpeg with x264.")
        } else {
            format!("None of this computer's H.264 encoders opened ({}).", tried.join("; "))
        }))
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn hardware(&self) -> bool {
        self.hardware
    }

    pub fn encode(&mut self, nv12: &[u8], pts: i64, out: &mut Packer) -> Result<(), CodecError> {
        let lib = self.context.lib;
        let (w, h) = (self.settings.width as usize, self.settings.height as usize);
        let frame = self.context.frame;
        // SAFETY: the frame is FFmpeg's, given buffers of the picture's size (av_frame_get_buffer, or made writable
        // again if the encoder still holds them), and its rows written within their line sizes; the upload frame is
        // the hardware frames' own, given a surface afresh each picture and unreferenced once sent.
        unsafe {
            if (*frame).data[0].is_null() {
                (*frame).format = (lib.pix_fmt)(c"nv12".as_ptr());
                (*frame).width = w as c_int;
                (*frame).height = h as c_int;
                let got = (lib.frame_get_buffer)(frame, 0);
                if got < 0 {
                    return Err(CodecError::Decode(format!("FFmpeg couldn't make a frame: {}", said(lib, got))));
                }
            } else if (lib.frame_make_writable)(frame) < 0 {
                return Err(CodecError::Decode(String::from("FFmpeg couldn't make a frame writable.")));
            }
            let (luma, chroma) = nv12.split_at(w * h);
            for (plane, rows, src) in [(0, h, luma), (1, h / 2, chroma)] {
                let stride = (*frame).linesize[plane] as usize;
                for row in 0..rows {
                    std::ptr::copy_nonoverlapping(src[row * w..].as_ptr(), (*frame).data[plane].add(row * stride), w);
                }
            }
            (*frame).pts = pts;
            match &self.hw {
                Some(hw) => {
                    let got = (lib.hwframe_get_buffer)(hw.frames, hw.upload, 0);
                    if got < 0 {
                        return Err(CodecError::Decode(format!("VAAPI gave no frame: {}", said(lib, got))));
                    }
                    let moved = (lib.hwframe_transfer)(hw.upload, frame, 0);
                    if moved < 0 {
                        (lib.frame_unref)(hw.upload);
                        return Err(CodecError::Decode(format!("The picture couldn't be uploaded to VAAPI: {}", said(lib, moved))));
                    }
                    (*hw.upload).pts = pts;
                    let result = self.context.send(hw.upload, &mut |p| out.annex_b(bytes(p), p.pts));
                    (lib.frame_unref)(hw.upload);
                    result
                }
                None => self.context.send(frame, &mut |p| out.annex_b(bytes(p), p.pts)),
            }
        }
    }

    pub fn finish(&mut self, out: &mut Packer) -> Result<(), CodecError> {
        self.context.send(std::ptr::null(), &mut |p| out.annex_b(bytes(p), p.pts))
    }
}

/// Sets an encoder's context for `settings`: what every version has through AVOptions, the frame rate and VAAPI's
/// frames by the version's layout.
fn configure(context: &Context, settings: &VideoSettings, hw: Option<&HwFrames>) {
    let lib = context.lib;
    context.set(c"video_size", &format!("{}x{}", settings.width, settings.height), false);
    context.set(c"pixel_format", if hw.is_some() { "vaapi" } else { "nv12" }, false);
    context.set(c"time_base", &format!("{}/{}", settings.fps_den, settings.fps_num), false);
    context.set(c"b", &settings.bit_rate.to_string(), false);
    context.set(c"maxrate", &(u64::from(settings.bit_rate) * 3 / 2).to_string(), false);
    context.set(c"bufsize", &(u64::from(settings.bit_rate) * 2).to_string(), false);
    context.set(c"g", &settings.key_interval.to_string(), false);
    // (No B-frames: frames come out in the order they went in)
    context.set(c"bf", "0", false);
    context.set(c"color_primaries", "bt709", false);
    context.set(c"color_trc", "bt709", false);
    context.set(c"colorspace", "bt709", false);
    context.set(c"color_range", "tv", false);
    // (x264's, for live recording: quick, and no frames held back)
    context.set(c"preset", "veryfast", true);
    context.set(c"tune", "zerolatency", true);
    // SAFETY: the context is FFmpeg's, its fields placed by the version's layout; it takes its own reference to the
    // hardware frames, freed with it.
    unsafe {
        *field::<[c_int; 2]>(context.ctx, lib.layout.ctx_framerate) = [settings.fps_num as c_int, settings.fps_den as c_int];
        if let Some(hw) = hw {
            *field::<*mut BufferRef>(context.ctx, lib.layout.ctx_hw_frames_ctx) = (lib.buffer_ref)(hw.frames);
        }
    }
}

pub fn encode_aac(settings: &AudioSettings, samples: &[f32]) -> Result<EncodedSound, CodecError> {
    let lib = lib()?;
    let layout = lib.layout;
    let Some((mut context, codec)) = Context::new(lib, "aac")? else {
        return Err(CodecError::Missing(String::from("This computer's FFmpeg has no AAC encoder: install a full ffmpeg.")));
    };
    let channels = usize::from(settings.channels);
    // SAFETY: av_get_sample_fmt reads a nul-terminated name.
    let fltp = unsafe { (lib.sample_fmt)(c"fltp".as_ptr()) };
    context.set(c"b", &settings.bit_rate.to_string(), false);
    context.set(c"time_base", &format!("1/{}", settings.sample_rate), false);
    // SAFETY: the context's fields placed by the version's layout; its channel layout is set by FFmpeg's own call.
    unsafe {
        *field::<c_int>(context.ctx, layout.ctx_sample_rate) = settings.sample_rate as c_int;
        *field::<c_int>(context.ctx, layout.ctx_sample_fmt) = fltp;
        (lib.layout_default)(field(context.ctx, layout.ctx_ch_layout), c_int::from(settings.channels));
    }
    context.open(codec).map_err(|why| CodecError::Setup(format!("FFmpeg's AAC encoder didn't open: {why}")))?;
    // SAFETY: as above; the setup is the encoder's extradata, `size` bytes.
    let (frame_length, priming, config) = unsafe {
        let data = *field::<*mut u8>(context.ctx, layout.ctx_extradata);
        let size = *field::<c_int>(context.ctx, layout.ctx_extradata_size);
        let config = if data.is_null() || size <= 0 { Vec::new() } else { std::slice::from_raw_parts(data, size as usize).to_vec() };
        (*field::<c_int>(context.ctx, layout.ctx_frame_size), *field::<c_int>(context.ctx, layout.ctx_initial_padding), config)
    };
    if frame_length <= 0 || config.is_empty() {
        return Err(CodecError::Setup(String::from("FFmpeg's AAC encoder gave no setup.")));
    }
    let frame_length = frame_length as usize;
    let mut packets = Vec::new();
    let frames = samples.len() / channels;
    let frame = context.frame;
    let mut at = 0;
    while at < frames {
        let n = frame_length.min(frames - at);
        // SAFETY: the frame is FFmpeg's, given planar buffers of `n` samples a channel by av_frame_get_buffer (after
        // the last's are unreferenced), its fields placed by the version's layout; each channel's plane is written
        // within its `n` floats.
        unsafe {
            (lib.frame_unref)(frame);
            (*frame).format = fltp;
            (*frame).nb_samples = n as c_int;
            *field::<c_int>(frame.cast(), layout.frame_sample_rate) = settings.sample_rate as c_int;
            (lib.layout_copy)(field(frame.cast(), layout.frame_ch_layout), field(context.ctx, layout.ctx_ch_layout));
            let got = (lib.frame_get_buffer)(frame, 0);
            if got < 0 {
                return Err(CodecError::Decode(format!("FFmpeg couldn't make a frame: {}", said(lib, got))));
            }
            for c in 0..channels {
                let plane = (*frame).data[c].cast::<f32>();
                for i in 0..n {
                    *plane.add(i) = samples[(at + i) * channels + c].clamp(-1.0, 1.0);
                }
            }
            (*frame).pts = at as i64;
        }
        context.send(frame, &mut |p| packets.push(bytes(p).to_vec()))?;
        at += n;
    }
    context.send(std::ptr::null(), &mut |p| packets.push(bytes(p).to_vec()))?;
    Ok(EncodedSound { config, packets, frame_length: frame_length as u32, priming: priming.max(0) as u32, sample_rate: settings.sample_rate, channels: settings.channels })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only versions whose layouts were read from their headers are used; the rest are told what's needed.
    #[test]
    fn only_known_layouts_encode() {
        assert!(layout(63).is_some());
        for major in [58, 59, 60, 61, 62, 64] {
            assert_eq!(layout(major), None, "{major}");
        }
        let l = layout(63).unwrap();
        // (The sample format right after the rate, the channel layout after it, as FFmpeg 9 has them)
        assert_eq!((l.ctx_sample_fmt - l.ctx_sample_rate, l.ctx_ch_layout - l.ctx_sample_fmt), (4, 4));
    }

    thread_local! {
        /// The level the stand-in's log was set to.
        static LOG_LEVEL: std::cell::Cell<c_int> = const { std::cell::Cell::new(0) };
    }

    unsafe extern "C" fn version_62() -> c_uint {
        62 << 16 | 3 << 8
    }

    unsafe extern "C" fn version_63() -> c_uint {
        63 << 16 | 1 << 8
    }

    unsafe extern "C" fn set_log_level(level: c_int) {
        LOG_LEVEL.set(level);
    }

    /// Any other function: found, never called.
    unsafe extern "C" fn other() {}

    /// A stand-in loader: no library, or one libavcodec of a version, with every function but `lacking`.
    struct StandIn {
        version: Option<unsafe extern "C" fn() -> c_uint>,
        lacking: &'static str,
    }

    impl Loader for StandIn {
        fn open(&self, name: &CStr) -> Result<*mut c_void, Option<String>> {
            match self.version {
                Some(_) if name == c"libavcodec.so.63" => Ok(std::ptr::without_provenance_mut(8)),
                _ => Err(Some(format!("{}: cannot open shared object file", name.to_string_lossy()))),
            }
        }

        fn symbol(&self, _handle: *mut c_void, name: &CStr) -> *mut c_void {
            match (name.to_bytes(), self.version) {
                (name, _) if name == self.lacking.as_bytes() => std::ptr::null_mut(),
                (b"avcodec_version", Some(version)) => version as *mut c_void,
                (b"av_log_set_level", _) => set_log_level as unsafe extern "C" fn(c_int) as *mut c_void,
                _ => other as unsafe extern "C" fn() as *mut c_void,
            }
        }
    }

    /// Why loading with `loader` was refused.
    fn refused(loader: &StandIn) -> Option<CodecError> {
        load(loader).err()
    }

    /// A computer without libavcodec is told to install ffmpeg, with what the loader said of the first name tried;
    /// one whose libavcodec is another version, or lacks a function encoding needs, is told which. None is used.
    #[test]
    fn a_missing_or_unknown_libavcodec_says_what_is_needed() {
        LOG_LEVEL.set(0);
        let none = StandIn { version: None, lacking: "" };
        assert_eq!(refused(&none), Some(CodecError::Missing(String::from("Encoding needs FFmpeg's libavcodec: install ffmpeg. (libavcodec.so.63: cannot open shared object file)"))));
        let older = StandIn { version: Some(version_62), lacking: "" };
        assert_eq!(refused(&older), Some(CodecError::Missing(String::from("Encoding without the ffmpeg program needs FFmpeg 9's libavcodec (63); this computer has 62."))));
        let lacking = StandIn { version: Some(version_63), lacking: "av_hwframe_transfer_data" };
        assert_eq!(refused(&lacking), Some(CodecError::Missing(String::from("This computer's libavcodec has no av_hwframe_transfer_data: install a newer ffmpeg."))));
        let no_version = StandIn { version: Some(version_63), lacking: "avcodec_version" };
        assert_eq!(refused(&no_version), Some(CodecError::Missing(String::from("This computer's libavcodec has no avcodec_version: install a newer ffmpeg."))));
    }

    /// A libavcodec of a known version with every function loads, by that version's layout, its log quieted.
    #[test]
    fn a_known_libavcodec_loads_with_its_layout_and_its_log_quieted() {
        LOG_LEVEL.set(0);
        let lib = load(&StandIn { version: Some(version_63), lacking: "" }).ok().unwrap();
        assert_eq!(Some(lib.layout), layout(63));
        assert_eq!(LOG_LEVEL.get(), -8);
    }
}
