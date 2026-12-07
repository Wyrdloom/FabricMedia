//! Windows: Media Foundation's decoders (MFTs), Windows' own: H.264 (`CLSID_CMSH264DecoderMFT`), HEVC
//! (`CLSID_MSH265DecoderMFT`, which needs Microsoft's HEVC Video Extensions where Windows didn't come with it) and AAC
//! (`CLSID_CMSAACDecMFT`). Their COM interfaces are declared here in their vtables' order (mfobjects.h,
//! mftransform.h), as Fabric Audio's WASAPI is: `IMFTransform`, and the `IMFAttributes` that `IMFMediaType` and
//! `IMFSample` start with.
//!
//! The video decoders take Annex B (start codes, the parameter sets in the stream), so frames stored after their
//! lengths are turned into it, with the setup's parameter sets before the first frame and after each reset. Pictures
//! come out as NV12 (P010 for 10-bit HEVC), in the order they're shown, each with its frame's sample time, which is
//! the tag it was given (the decoder may hand times back in increasing order whatever frames they came with, so a
//! player tags frames in the order they're shown).

use crate::nal::{self, ParameterSets};
use crate::yuv::{self, Layout, Matrix, Yuv};
use crate::{CodecError, Picture, Sound, VideoCodec};
use std::ffi::c_void;

type HResult = i32;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid(u32, u16, u16, [u8; 8]);

/// A media type GUID: a FourCC or WAVE_FORMAT number, then MFVideoFormat_Base's tail (mfapi.h).
const fn media(format: u32) -> Guid {
    Guid(format, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71])
}

const IID_MF_TRANSFORM: Guid = Guid(0xbf94c121, 0x5b05, 0x4e6f, [0x80, 0x00, 0xba, 0x59, 0x89, 0x61, 0x41, 0x4d]);
const CLSID_H264_DECODER: Guid = Guid(0x62ce7e72, 0x4c71, 0x4d20, [0xb1, 0x5d, 0x45, 0x28, 0x31, 0xa8, 0x7d, 0x9d]);
const CLSID_HEVC_DECODER: Guid = Guid(0x420a51a3, 0xd605, 0x430c, [0xb4, 0xfc, 0x45, 0x27, 0x4f, 0xa6, 0xc5, 0x62]);
const CLSID_AAC_DECODER: Guid = Guid(0x32d186a7, 0x218f, 0x4c75, [0x88, 0x76, 0xdd, 0x77, 0x27, 0x3a, 0x89, 0x99]);

const MF_MT_MAJOR_TYPE: Guid = Guid(0x48eba18e, 0xf8c9, 0x4687, [0xbf, 0x11, 0x0a, 0x74, 0xc9, 0xf9, 0x6a, 0x8f]);
const MF_MT_SUBTYPE: Guid = Guid(0xf7e34c9a, 0x42e8, 0x4714, [0xb7, 0x4b, 0xcb, 0x29, 0xd7, 0x2c, 0x35, 0xe5]);
const MF_MT_FRAME_SIZE: Guid = Guid(0x1652c33d, 0xd6b2, 0x4012, [0xb8, 0x34, 0x72, 0x03, 0x08, 0x49, 0xa3, 0x7d]);
const MF_MT_DEFAULT_STRIDE: Guid = Guid(0x644b4e48, 0x1e02, 0x4516, [0xb0, 0xeb, 0xc0, 0x1c, 0xa9, 0xd4, 0x9a, 0xc6]);
const MF_MT_MINIMUM_DISPLAY_APERTURE: Guid = Guid(0xd7388766, 0x18fe, 0x48c6, [0xa1, 0x77, 0xee, 0x89, 0x48, 0x67, 0xc8, 0xc4]);
const MF_MT_YUV_MATRIX: Guid = Guid(0x3e23d450, 0x2c75, 0x4d25, [0xa0, 0x0e, 0xb9, 0x16, 0x70, 0xd1, 0x23, 0x27]);
const MF_MT_VIDEO_NOMINAL_RANGE: Guid = Guid(0xc21b8ee5, 0xb956, 0x4071, [0x8d, 0xaf, 0x32, 0x5e, 0xdf, 0x5c, 0xab, 0x11]);
const MF_MT_AUDIO_NUM_CHANNELS: Guid = Guid(0x37e48bf5, 0x645e, 0x4c5b, [0x89, 0xde, 0xad, 0xa9, 0xe2, 0x9b, 0x69, 0x6a]);
const MF_MT_AUDIO_SAMPLES_PER_SECOND: Guid = Guid(0x5faeeae7, 0x0290, 0x4c31, [0x9e, 0x8a, 0xc5, 0x34, 0xf6, 0x8d, 0x9d, 0xba]);
const MF_MT_AUDIO_BITS_PER_SAMPLE: Guid = Guid(0xf2deb57f, 0x40fa, 0x4764, [0xaa, 0x33, 0xed, 0x4f, 0x2d, 0x1f, 0xf6, 0x69]);
const MF_MT_AAC_PAYLOAD_TYPE: Guid = Guid(0xbfbabe79, 0x7434, 0x4d1c, [0x94, 0xf0, 0x72, 0xa3, 0xb9, 0xe1, 0x71, 0x88]);
const MF_MT_USER_DATA: Guid = Guid(0xb6bc765f, 0x4c3b, 0x40a4, [0xbd, 0x51, 0x25, 0x35, 0xb6, 0x6f, 0xe0, 0x9d]);

const MEDIA_TYPE_VIDEO: Guid = media(0x7364_6976);
const MEDIA_TYPE_AUDIO: Guid = media(0x7364_7561);
const FORMAT_H264: Guid = media(u32::from_le_bytes(*b"H264"));
const FORMAT_HEVC: Guid = media(u32::from_le_bytes(*b"HEVC"));
const FORMAT_NV12: Guid = media(u32::from_le_bytes(*b"NV12"));
const FORMAT_P010: Guid = media(u32::from_le_bytes(*b"P010"));
/// WAVE_FORMAT_MPEG_HEAAC, and WAVE_FORMAT_IEEE_FLOAT.
const FORMAT_AAC: Guid = media(0x1610);
const FORMAT_FLOAT: Guid = media(0x0003);

const COINIT_MULTITHREADED: u32 = 0;
const CLSCTX_INPROC_SERVER: u32 = 1;
const RPC_E_CHANGED_MODE: HResult = 0x8001_0106_u32 as i32;
/// MF_VERSION (MF_SDK_VERSION 2 << 16 | MF_API_VERSION 0x70), and MFSTARTUP_LITE (no sockets).
const MF_VERSION: u32 = 0x0002_0070;
const MFSTARTUP_LITE: u32 = 1;
const MF_E_NOTACCEPTING: HResult = 0xC00D_36B5_u32 as i32;
const MF_E_TRANSFORM_NEED_MORE_INPUT: HResult = 0xC00D_6D72_u32 as i32;
const MF_E_TRANSFORM_STREAM_CHANGE: HResult = 0xC00D_6D61_u32 as i32;
const MF_E_NO_MORE_TYPES: HResult = 0xC00D_36B9_u32 as i32;
const MFT_MESSAGE_COMMAND_FLUSH: u32 = 0;
const MFT_MESSAGE_COMMAND_DRAIN: u32 = 1;
const MFT_MESSAGE_NOTIFY_BEGIN_STREAMING: u32 = 0x1000_0000;
const MFT_MESSAGE_NOTIFY_START_OF_STREAM: u32 = 0x1000_0003;
const MFT_OUTPUT_STREAM_PROVIDES_SAMPLES: u32 = 0x100;
const MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES: u32 = 0x200;

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> HResult;
    fn CoUninitialize();
    fn CoCreateInstance(clsid: *const Guid, outer: *mut c_void, context: u32, iid: *const Guid, out: *mut *mut c_void) -> HResult;
}

#[link(name = "mfplat")]
unsafe extern "system" {
    fn MFStartup(version: u32, flags: u32) -> HResult;
    fn MFShutdown() -> HResult;
    fn MFCreateMediaType(out: *mut *mut c_void) -> HResult;
    fn MFCreateSample(out: *mut *mut c_void) -> HResult;
    fn MFCreateMemoryBuffer(max_length: u32, out: *mut *mut c_void) -> HResult;
}

#[repr(C)]
struct Unknown {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

/// IMFAttributes, which IMFMediaType and IMFSample start with.
#[repr(C)]
struct AttributesVtbl {
    base: Unknown,
    get_item: usize,
    get_item_type: usize,
    compare_item: usize,
    compare: usize,
    get_uint32: unsafe extern "system" fn(*mut c_void, *const Guid, *mut u32) -> HResult,
    get_uint64: unsafe extern "system" fn(*mut c_void, *const Guid, *mut u64) -> HResult,
    get_double: usize,
    get_guid: unsafe extern "system" fn(*mut c_void, *const Guid, *mut Guid) -> HResult,
    get_string_length: usize,
    get_string: usize,
    get_allocated_string: usize,
    get_blob_size: usize,
    get_blob: unsafe extern "system" fn(*mut c_void, *const Guid, *mut u8, u32, *mut u32) -> HResult,
    get_allocated_blob: usize,
    get_unknown: usize,
    set_item: usize,
    delete_item: usize,
    delete_all_items: usize,
    set_uint32: unsafe extern "system" fn(*mut c_void, *const Guid, u32) -> HResult,
    set_uint64: usize,
    set_double: usize,
    set_guid: unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid) -> HResult,
    set_string: usize,
    set_blob: unsafe extern "system" fn(*mut c_void, *const Guid, *const u8, u32) -> HResult,
    set_unknown: usize,
    lock_store: usize,
    unlock_store: usize,
    get_count: usize,
    get_item_by_index: usize,
    copy_all_items: usize,
}

#[repr(C)]
struct SampleVtbl {
    attributes: AttributesVtbl,
    get_sample_flags: usize,
    set_sample_flags: usize,
    get_sample_time: unsafe extern "system" fn(*mut c_void, *mut i64) -> HResult,
    set_sample_time: unsafe extern "system" fn(*mut c_void, i64) -> HResult,
    get_sample_duration: usize,
    set_sample_duration: usize,
    get_buffer_count: usize,
    get_buffer_by_index: usize,
    convert_to_contiguous_buffer: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    add_buffer: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
}

#[repr(C)]
struct BufferVtbl {
    base: Unknown,
    lock: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> HResult,
    unlock: unsafe extern "system" fn(*mut c_void) -> HResult,
    get_current_length: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    set_current_length: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
    get_max_length: usize,
}

#[repr(C)]
struct OutputStreamInfo {
    flags: u32,
    size: u32,
    alignment: u32,
}

#[repr(C)]
struct OutputDataBuffer {
    stream_id: u32,
    sample: *mut c_void,
    status: u32,
    events: *mut c_void,
}

#[repr(C)]
struct TransformVtbl {
    base: Unknown,
    get_stream_limits: usize,
    get_stream_count: usize,
    get_stream_ids: usize,
    get_input_stream_info: usize,
    get_output_stream_info: unsafe extern "system" fn(*mut c_void, u32, *mut OutputStreamInfo) -> HResult,
    get_attributes: usize,
    get_input_stream_attributes: usize,
    get_output_stream_attributes: usize,
    delete_input_stream: usize,
    add_input_streams: usize,
    get_input_available_type: usize,
    get_output_available_type: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HResult,
    set_input_type: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HResult,
    set_output_type: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HResult,
    get_input_current_type: usize,
    get_output_current_type: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
    get_input_status: usize,
    get_output_status: usize,
    set_output_bounds: usize,
    process_event: usize,
    process_message: unsafe extern "system" fn(*mut c_void, u32, usize) -> HResult,
    process_input: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HResult,
    process_output: unsafe extern "system" fn(*mut c_void, u32, u32, *mut OutputDataBuffer, *mut u32) -> HResult,
}

/// A COM object, released when dropped.
struct Com(*mut c_void);

impl Com {
    /// Its vtable.
    ///
    /// SAFETY: the object's vtable is `T` (or starts with it).
    unsafe fn vtbl<T>(&self) -> &T {
        unsafe { &**(self.0 as *const *const T) }
    }

    fn null() -> Com {
        Com(std::ptr::null_mut())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: every COM object starts with IUnknown's vtable; this holds one reference, given back here.
            unsafe { (self.vtbl::<Unknown>().release)(self.0) };
        }
    }
}

fn failed(what: &str, hr: HResult) -> CodecError {
    CodecError::Decode(format!("{what} failed (HRESULT {:#010x}).", hr as u32))
}

fn check(what: &str, hr: HResult) -> Result<(), CodecError> {
    if hr < 0 { Err(failed(what, hr)) } else { Ok(()) }
}

/// COM (the multithreaded apartment) and Media Foundation, started for as long as a decoder lives.
struct Started {
    com: bool,
}

impl Started {
    fn new() -> Result<Started, CodecError> {
        // SAFETY: COM and Media Foundation are started, and stopped in drop on every path that started them.
        unsafe {
            let hr = CoInitializeEx(std::ptr::null_mut(), COINIT_MULTITHREADED);
            if hr < 0 && hr != RPC_E_CHANGED_MODE {
                return Err(CodecError::Missing(format!("COM couldn't start (HRESULT {:#010x}).", hr as u32)));
            }
            let started = Started { com: hr >= 0 };
            let hr = MFStartup(MF_VERSION, MFSTARTUP_LITE);
            if hr < 0 {
                drop(started);
                return Err(CodecError::Missing(format!("Media Foundation couldn't start (HRESULT {:#010x}): Windows N needs its Media Feature Pack.", hr as u32)));
            }
            Ok(started)
        }
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        // SAFETY: balances MFStartup (which succeeded, or this wasn't made) and the CoInitializeEx that succeeded.
        unsafe {
            MFShutdown();
            if self.com {
                CoUninitialize();
            }
        }
    }
}

/// A media type made to be set.
fn media_type(fill: impl FnOnce(&Com) -> Result<(), CodecError>) -> Result<Com, CodecError> {
    let mut t = Com::null();
    // SAFETY: MFCreateMediaType gives a new media type, released with `t`.
    check("Making a media type", unsafe { MFCreateMediaType(&mut t.0) })?;
    fill(&t)?;
    Ok(t)
}

fn set_guid(t: &Com, key: &Guid, value: &Guid) -> Result<(), CodecError> {
    // SAFETY: `t` is an IMFMediaType, which starts with IMFAttributes.
    check("Setting a media type", unsafe { (t.vtbl::<AttributesVtbl>().set_guid)(t.0, key, value) })
}

fn set_u32(t: &Com, key: &Guid, value: u32) -> Result<(), CodecError> {
    // SAFETY: as above.
    check("Setting a media type", unsafe { (t.vtbl::<AttributesVtbl>().set_uint32)(t.0, key, value) })
}

fn get_u32(t: &Com, key: &Guid) -> Option<u32> {
    let mut v = 0;
    // SAFETY: as above.
    (unsafe { (t.vtbl::<AttributesVtbl>().get_uint32)(t.0, key, &mut v) } >= 0).then_some(v)
}

fn get_u64(t: &Com, key: &Guid) -> Option<u64> {
    let mut v = 0;
    // SAFETY: as above.
    (unsafe { (t.vtbl::<AttributesVtbl>().get_uint64)(t.0, key, &mut v) } >= 0).then_some(v)
}

fn get_guid(t: &Com, key: &Guid) -> Option<Guid> {
    let mut v = Guid(0, 0, 0, [0; 8]);
    // SAFETY: as above.
    (unsafe { (t.vtbl::<AttributesVtbl>().get_guid)(t.0, key, &mut v) } >= 0).then_some(v)
}

/// A decoder MFT, its input type set, and its output type chosen.
struct Transform {
    mft: Com,
    _started: Started,
}

impl Transform {
    fn open(clsid: &Guid, missing: &str) -> Result<Transform, CodecError> {
        let started = Started::new()?;
        let mut mft = Com::null();
        // SAFETY: CoCreateInstance gives the decoder's IMFTransform, released with `mft`.
        let hr = unsafe { CoCreateInstance(clsid, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &IID_MF_TRANSFORM, &mut mft.0) };
        if hr < 0 || mft.0.is_null() {
            return Err(CodecError::Missing(format!("{missing} (HRESULT {:#010x})", hr as u32)));
        }
        Ok(Transform { mft, _started: started })
    }

    fn vtbl(&self) -> &TransformVtbl {
        // SAFETY: `mft` is an IMFTransform.
        unsafe { self.mft.vtbl::<TransformVtbl>() }
    }

    fn set_input(&self, t: &Com) -> Result<(), CodecError> {
        // SAFETY: the type is a media type made for this decoder.
        check("Setting the decoder's input", unsafe { (self.vtbl().set_input_type)(self.mft.0, 0, t.0, 0) })
    }

    /// Sets the first output type the decoder offers of a subtype in `wanted` (the earlier ones preferred), giving
    /// which.
    fn choose_output(&self, wanted: &[Guid]) -> Result<Guid, CodecError> {
        let mut offered = Vec::new();
        for i in 0.. {
            let mut t = Com::null();
            // SAFETY: the decoder gives its i-th output type, released with `t`.
            let hr = unsafe { (self.vtbl().get_output_available_type)(self.mft.0, 0, i, &mut t.0) };
            if hr == MF_E_NO_MORE_TYPES || hr < 0 {
                break;
            }
            if let Some(subtype) = get_guid(&t, &MF_MT_SUBTYPE) {
                offered.push((subtype, t));
            }
        }
        for want in wanted {
            if let Some((subtype, t)) = offered.iter().find(|(s, _)| s == want) {
                // SAFETY: the type is one the decoder offered.
                check("Setting the decoder's output", unsafe { (self.vtbl().set_output_type)(self.mft.0, 0, t.0, 0) })?;
                return Ok(*subtype);
            }
        }
        Err(CodecError::Setup(String::from("Windows' decoder offers no output this reads.")))
    }

    /// The output type set.
    fn output_type(&self) -> Result<Com, CodecError> {
        let mut t = Com::null();
        // SAFETY: the decoder gives its output type, released with `t`.
        check("Reading the decoder's output", unsafe { (self.vtbl().get_output_current_type)(self.mft.0, 0, &mut t.0) })?;
        Ok(t)
    }

    fn message(&self, message: u32) -> Result<(), CodecError> {
        // SAFETY: a message the decoder takes, with no parameter.
        check("Telling the decoder", unsafe { (self.vtbl().process_message)(self.mft.0, message, 0) })
    }

    /// Gives the decoder `data`, at `time`, first taking what it has ready when it's full (`ready` gets it).
    fn input(&self, data: &[u8], time: i64, ready: &mut dyn FnMut(&Transform) -> Result<(), CodecError>) -> Result<(), CodecError> {
        let sample = sample_of(data, time)?;
        loop {
            // SAFETY: the sample is one made here, holding the data.
            let hr = unsafe { (self.vtbl().process_input)(self.mft.0, 0, sample.0, 0) };
            if hr == MF_E_NOTACCEPTING {
                ready(self)?;
                continue;
            }
            return check("Decoding", hr);
        }
    }

    /// The next output sample, None when the decoder needs more input; `changed` is told when its output's format
    /// changes (and then asked again).
    fn output(&self, changed: &mut dyn FnMut(&Transform) -> Result<(), CodecError>) -> Result<Option<Com>, CodecError> {
        loop {
            let mut info = OutputStreamInfo { flags: 0, size: 0, alignment: 0 };
            // SAFETY: the decoder fills in its output stream's info.
            check("Reading the decoder's output", unsafe { (self.vtbl().get_output_stream_info)(self.mft.0, 0, &mut info) })?;
            let provides = info.flags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES) != 0;
            let given = if provides { Com::null() } else { empty_sample(info.size.max(1))? };
            let mut buffer = OutputDataBuffer { stream_id: 0, sample: given.0, status: 0, events: std::ptr::null_mut() };
            let mut status = 0;
            // SAFETY: one output buffer, its sample made here or left for the decoder to give.
            let hr = unsafe { (self.vtbl().process_output)(self.mft.0, 0, 1, &mut buffer, &mut status) };
            drop(Com(buffer.events));
            if hr == MF_E_TRANSFORM_NEED_MORE_INPUT {
                if provides {
                    drop(Com(buffer.sample));
                }
                return Ok(None);
            }
            if hr == MF_E_TRANSFORM_STREAM_CHANGE {
                if provides {
                    drop(Com(buffer.sample));
                }
                changed(self)?;
                continue;
            }
            check("Decoding", hr)?;
            return Ok(Some(if provides {
                Com(buffer.sample)
            } else {
                // (The sample given back is the one made here, which `given` still holds a reference to)
                given
            }));
        }
    }
}

/// A sample holding `data`, at `time`.
fn sample_of(data: &[u8], time: i64) -> Result<Com, CodecError> {
    let length = u32::try_from(data.len()).map_err(|_| CodecError::Decode(String::from("A frame is too large.")))?;
    let sample = empty_sample(length.max(1))?;
    // SAFETY: the sample has one buffer of at least `length` bytes, locked while it's written and its length set.
    unsafe {
        let mut buffer = Com::null();
        check("Reading a sample", (sample.vtbl::<SampleVtbl>().convert_to_contiguous_buffer)(sample.0, &mut buffer.0))?;
        let mut at = std::ptr::null_mut();
        check("Filling a sample", (buffer.vtbl::<BufferVtbl>().lock)(buffer.0, &mut at, std::ptr::null_mut(), std::ptr::null_mut()))?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), at, data.len());
        check("Filling a sample", (buffer.vtbl::<BufferVtbl>().unlock)(buffer.0))?;
        check("Filling a sample", (buffer.vtbl::<BufferVtbl>().set_current_length)(buffer.0, length))?;
        check("Timing a sample", (sample.vtbl::<SampleVtbl>().set_sample_time)(sample.0, time))?;
    }
    Ok(sample)
}

/// A sample with one empty buffer of `size` bytes.
fn empty_sample(size: u32) -> Result<Com, CodecError> {
    let (mut sample, mut buffer) = (Com::null(), Com::null());
    // SAFETY: each is made new, released with its Com; the sample keeps its own reference to the buffer.
    unsafe {
        check("Making a sample", MFCreateSample(&mut sample.0))?;
        check("Making a sample", MFCreateMemoryBuffer(size, &mut buffer.0))?;
        check("Making a sample", (sample.vtbl::<SampleVtbl>().add_buffer)(sample.0, buffer.0))?;
    }
    Ok(sample)
}

/// A sample's time and bytes.
fn read_sample(sample: &Com) -> Result<(i64, Vec<u8>), CodecError> {
    // SAFETY: the sample is the decoder's output; its buffer is locked while it's copied.
    unsafe {
        let mut time = 0;
        (sample.vtbl::<SampleVtbl>().get_sample_time)(sample.0, &mut time);
        let mut buffer = Com::null();
        check("Reading a picture", (sample.vtbl::<SampleVtbl>().convert_to_contiguous_buffer)(sample.0, &mut buffer.0))?;
        let (mut at, mut length) = (std::ptr::null_mut(), 0u32);
        check("Reading a picture", (buffer.vtbl::<BufferVtbl>().lock)(buffer.0, &mut at, std::ptr::null_mut(), &mut length))?;
        let bytes = if at.is_null() { Vec::new() } else { std::slice::from_raw_parts(at, length as usize).to_vec() };
        (buffer.vtbl::<BufferVtbl>().unlock)(buffer.0);
        Ok((time, bytes))
    }
}

/// How the decoder's pictures are laid out, from its output type.
struct Format {
    layout_depth: (u8, bool),
    /// The buffer's height, rows' length in bytes, and the part shown (left, top, width, height).
    height: usize,
    stride: usize,
    shown: (usize, usize, usize, usize),
    matrix: Option<Matrix>,
    full_range: bool,
}

impl Format {
    fn read(t: &Com, subtype: Guid) -> Result<Format, CodecError> {
        let size = get_u64(t, &MF_MT_FRAME_SIZE).ok_or_else(|| CodecError::Decode(String::from("Windows' decoder gave no picture size.")))?;
        let (width, height) = ((size >> 32) as usize, (size & 0xFFFF_FFFF) as usize);
        let wide = subtype == FORMAT_P010;
        let stride = get_u32(t, &MF_MT_DEFAULT_STRIDE).map(|s| s as i32).filter(|s| *s > 0).map_or(width * if wide { 2 } else { 1 }, |s| s as usize);
        // (MFVideoArea: two MFOffsets, a fraction and a whole number each, then a SIZE)
        let mut area = [0u8; 16];
        let mut got = 0;
        // SAFETY: the blob is copied into the 16 bytes given, as long as it fits.
        let has_area = unsafe { (t.vtbl::<AttributesVtbl>().get_blob)(t.0, &MF_MT_MINIMUM_DISPLAY_APERTURE, area.as_mut_ptr(), 16, &mut got) } >= 0 && got == 16;
        let shown = if has_area {
            let x = i16::from_le_bytes([area[2], area[3]]).max(0) as usize;
            let y = i16::from_le_bytes([area[6], area[7]]).max(0) as usize;
            let w = i32::from_le_bytes([area[8], area[9], area[10], area[11]]).max(0) as usize;
            let h = i32::from_le_bytes([area[12], area[13], area[14], area[15]]).max(0) as usize;
            (x.min(width), y.min(height), w.min(width - x.min(width)), h.min(height - y.min(height)))
        } else {
            (0, 0, width, height)
        };
        // (MFVideoTransferMatrix: 1 BT.709, 2 BT.601, 4 BT.2020; MFNominalRange 1 is 0 to 255)
        let matrix = match get_u32(t, &MF_MT_YUV_MATRIX) {
            Some(1) => Some(Matrix::Bt709),
            Some(2) => Some(Matrix::Bt601),
            Some(4) => Some(Matrix::Bt2020),
            _ => None,
        };
        let full_range = get_u32(t, &MF_MT_VIDEO_NOMINAL_RANGE) == Some(1);
        Ok(Format { layout_depth: if wide { (10, true) } else { (8, false) }, height, stride, shown, matrix, full_range })
    }

    /// A picture's bytes (Y rows, then the interleaved UV rows below them) as RGBA, cropped to the part shown.
    fn picture(&self, tag: i64, bytes: &[u8]) -> Result<Picture, CodecError> {
        let (x, y, w, h) = self.shown;
        if w == 0 || h == 0 {
            return Err(CodecError::Decode(String::from("Windows' decoder gave a picture with no size.")));
        }
        let (depth, high_bits) = self.layout_depth;
        let bytes_per = if depth > 8 { 2 } else { 1 };
        let luma_size = self.stride * self.height;
        let (luma, chroma) = bytes.split_at(luma_size.min(bytes.len()));
        // (The part shown, from its corner: whole chroma samples, so an even corner)
        let (x, y) = (x & !1, y & !1);
        let luma = luma.get(y * self.stride + x * bytes_per..).unwrap_or_default();
        let chroma = chroma.get((y / 2) * self.stride + x * bytes_per..).unwrap_or_default();
        let matrix = self.matrix.unwrap_or(Matrix::unspecified(h as u32));
        let rgba = yuv::to_rgba(&Yuv { width: w, height: h, layout: Layout::SemiPlanar, depth, high_bits, planes: [luma, chroma, &[]], strides: [self.stride, self.stride, 0], matrix, full_range: self.full_range });
        Ok(Picture { tag, width: w as u32, height: h as u32, rgba })
    }
}

/// A video decoder.
pub struct Video {
    transform: Transform,
    subtype: Guid,
    format: Option<Format>,
    /// The setup's parameter sets and lengths' size, when frames come after their lengths.
    sets: Option<ParameterSets>,
    /// Whether the parameter sets go before the next frame (the first, and after a reset).
    send_sets: bool,
}

impl Video {
    pub fn open(codec: VideoCodec, config: &[u8]) -> Result<Video, CodecError> {
        let (clsid, format, missing) = match codec {
            VideoCodec::H264 => (CLSID_H264_DECODER, FORMAT_H264, "Windows' H.264 decoder isn't installed (Windows N needs its Media Feature Pack)"),
            VideoCodec::Hevc => (CLSID_HEVC_DECODER, FORMAT_HEVC, "HEVC needs Microsoft's HEVC Video Extensions, from the Microsoft Store"),
        };
        let sets = if config.is_empty() {
            None
        } else {
            Some(match codec {
                VideoCodec::H264 => nal::avcc(config),
                VideoCodec::Hevc => nal::hvcc(config),
            }
            .ok_or_else(|| CodecError::Setup(format!("The {} setup is damaged.", codec.name())))?)
        };
        let transform = Transform::open(&clsid, missing)?;
        transform.set_input(&media_type(|t| {
            set_guid(t, &MF_MT_MAJOR_TYPE, &MEDIA_TYPE_VIDEO)?;
            set_guid(t, &MF_MT_SUBTYPE, &format)
        })?)?;
        let subtype = transform.choose_output(&[FORMAT_NV12, FORMAT_P010])?;
        let format = transform.output_type().and_then(|t| Format::read(&t, subtype)).ok();
        transform.message(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING)?;
        transform.message(MFT_MESSAGE_NOTIFY_START_OF_STREAM)?;
        Ok(Video { transform, subtype, format, sets, send_sets: true })
    }

    pub fn decode(&mut self, data: &[u8], tag: i64) -> Result<Vec<Picture>, CodecError> {
        let annex_b = match &self.sets {
            Some(sets) => {
                let units = nal::length_prefixed(data, sets.length_size).ok_or_else(|| CodecError::Decode(String::from("A frame's units run past it.")))?;
                let before: Vec<&[u8]> = if self.send_sets { sets.sets.iter().map(Vec::as_slice).collect() } else { Vec::new() };
                nal::to_annex_b(before.into_iter().chain(units))
            }
            None => data.to_vec(),
        };
        self.send_sets = false;
        let mut pictures = Vec::new();
        let (subtype, format) = (&mut self.subtype, &mut self.format);
        let mut ready = |t: &Transform| take_pictures(t, subtype, format, &mut pictures);
        self.transform.input(&annex_b, tag, &mut ready)?;
        take_pictures(&self.transform, &mut self.subtype, &mut self.format, &mut pictures)?;
        Ok(pictures)
    }

    pub fn finish(&mut self) -> Result<Vec<Picture>, CodecError> {
        self.transform.message(MFT_MESSAGE_COMMAND_DRAIN)?;
        let mut pictures = Vec::new();
        take_pictures(&self.transform, &mut self.subtype, &mut self.format, &mut pictures)?;
        self.send_sets = true;
        Ok(pictures)
    }

    pub fn reset(&mut self) {
        let _ = self.transform.message(MFT_MESSAGE_COMMAND_FLUSH);
        self.send_sets = true;
    }
}

/// Every picture the decoder has ready, its output's format read again when it changes.
fn take_pictures(t: &Transform, subtype: &mut Guid, format: &mut Option<Format>, pictures: &mut Vec<Picture>) -> Result<(), CodecError> {
    loop {
        let mut changed = |t: &Transform| {
            *subtype = t.choose_output(&[FORMAT_NV12, FORMAT_P010])?;
            *format = Some(Format::read(&t.output_type()?, *subtype)?);
            Ok(())
        };
        let Some(sample) = t.output(&mut changed)? else { return Ok(()) };
        if format.is_none() {
            *format = Some(Format::read(&t.output_type()?, *subtype)?);
        }
        let (time, bytes) = read_sample(&sample)?;
        if let Some(format) = format.as_ref() {
            pictures.push(format.picture(time, &bytes)?);
        }
    }
}

/// AAC decoded by Windows' decoder, every packet, in order.
pub fn decode_aac(config: &[u8], channels: u16, packets: &[&[u8]]) -> Result<Sound, CodecError> {
    let setup = crate::aac::config(config).ok_or_else(|| CodecError::Setup(String::from("The AAC setup is damaged.")))?;
    if channels == 0 {
        return Err(CodecError::Setup(String::from("Windows' AAC decoder can't take channels given in the stream (a program config element).")));
    }
    let transform = Transform::open(&CLSID_AAC_DECODER, "Windows' AAC decoder isn't installed (Windows N needs its Media Feature Pack)")?;
    let user_data = crate::aac::heaac_user_data(config);
    transform.set_input(&media_type(|t| {
        set_guid(t, &MF_MT_MAJOR_TYPE, &MEDIA_TYPE_AUDIO)?;
        set_guid(t, &MF_MT_SUBTYPE, &FORMAT_AAC)?;
        set_u32(t, &MF_MT_AUDIO_SAMPLES_PER_SECOND, setup.sbr_rate.unwrap_or(setup.sample_rate))?;
        set_u32(t, &MF_MT_AUDIO_NUM_CHANNELS, u32::from(channels))?;
        set_u32(t, &MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        set_u32(t, &MF_MT_AAC_PAYLOAD_TYPE, 0)?;
        let length = u32::try_from(user_data.len()).map_err(|_| CodecError::Setup(String::from("The AAC setup is too large.")))?;
        // SAFETY: the blob is copied from the bytes given.
        check("Setting a media type", unsafe { (t.vtbl::<AttributesVtbl>().set_blob)(t.0, &MF_MT_USER_DATA, user_data.as_ptr(), length) })
    })?)?;
    transform.choose_output(&[FORMAT_FLOAT])?;
    let out = transform.output_type()?;
    let (rate, out_channels) = (get_u32(&out, &MF_MT_AUDIO_SAMPLES_PER_SECOND), get_u32(&out, &MF_MT_AUDIO_NUM_CHANNELS).and_then(|c| u16::try_from(c).ok()).unwrap_or(channels));
    transform.message(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING)?;
    transform.message(MFT_MESSAGE_NOTIFY_START_OF_STREAM)?;
    let mut sound = crate::Gathered::default();
    let take = |t: &Transform, frames: &mut Vec<crate::SoundFrame>| -> Result<(), CodecError> {
        while let Some(sample) = t.output(&mut |_| Ok(()))? {
            let (_, bytes) = read_sample(&sample)?;
            frames.push(Ok((out_channels, bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect())));
        }
        Ok(())
    };
    for (n, packet) in packets.iter().enumerate() {
        let mut frames = Vec::new();
        let given = transform.input(packet, n as i64, &mut |t| take(t, &mut frames)).and_then(|()| take(&transform, &mut frames));
        sound.add(given.map(|()| frames));
    }
    let mut frames = Vec::new();
    if transform.message(MFT_MESSAGE_COMMAND_DRAIN).and_then(|()| take(&transform, &mut frames)).is_ok() && !frames.is_empty() {
        sound.add(Ok(frames));
    }
    sound.finish(rate)
}
