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

pub(crate) type HResult = i32;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Guid(pub(crate) u32, pub(crate) u16, pub(crate) u16, pub(crate) [u8; 8]);

/// A media type GUID: a FourCC or WAVE_FORMAT number, then MFVideoFormat_Base's tail (mfapi.h).
pub(crate) const fn media(format: u32) -> Guid {
    Guid(format, 0x0000, 0x0010, [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71])
}

pub(crate) const IID_MF_TRANSFORM: Guid = Guid(0xbf94c121, 0x5b05, 0x4e6f, [0x80, 0x00, 0xba, 0x59, 0x89, 0x61, 0x41, 0x4d]);
const CLSID_H264_DECODER: Guid = Guid(0x62ce7e72, 0x4c71, 0x4d20, [0xb1, 0x5d, 0x45, 0x28, 0x31, 0xa8, 0x7d, 0x9d]);
const CLSID_HEVC_DECODER: Guid = Guid(0x420a51a3, 0xd605, 0x430c, [0xb4, 0xfc, 0x45, 0x27, 0x4f, 0xa6, 0xc5, 0x62]);
const CLSID_AAC_DECODER: Guid = Guid(0x32d186a7, 0x218f, 0x4c75, [0x88, 0x76, 0xdd, 0x77, 0x27, 0x3a, 0x89, 0x99]);

pub(crate) const MF_MT_MAJOR_TYPE: Guid = Guid(0x48eba18e, 0xf8c9, 0x4687, [0xbf, 0x11, 0x0a, 0x74, 0xc9, 0xf9, 0x6a, 0x8f]);
pub(crate) const MF_MT_SUBTYPE: Guid = Guid(0xf7e34c9a, 0x42e8, 0x4714, [0xb7, 0x4b, 0xcb, 0x29, 0xd7, 0x2c, 0x35, 0xe5]);
pub(crate) const MF_MT_FRAME_SIZE: Guid = Guid(0x1652c33d, 0xd6b2, 0x4012, [0xb8, 0x34, 0x72, 0x03, 0x08, 0x49, 0xa3, 0x7d]);
const MF_MT_DEFAULT_STRIDE: Guid = Guid(0x644b4e48, 0x1e02, 0x4516, [0xb0, 0xeb, 0xc0, 0x1c, 0xa9, 0xd4, 0x9a, 0xc6]);
const MF_MT_MINIMUM_DISPLAY_APERTURE: Guid = Guid(0xd7388766, 0x18fe, 0x48c6, [0xa1, 0x77, 0xee, 0x89, 0x48, 0x67, 0xc8, 0xc4]);
pub(crate) const MF_MT_YUV_MATRIX: Guid = Guid(0x3e23d450, 0x2c75, 0x4d25, [0xa0, 0x0e, 0xb9, 0x16, 0x70, 0xd1, 0x23, 0x27]);
pub(crate) const MF_MT_VIDEO_NOMINAL_RANGE: Guid = Guid(0xc21b8ee5, 0xb956, 0x4071, [0x8d, 0xaf, 0x32, 0x5e, 0xdf, 0x5c, 0xab, 0x11]);
pub(crate) const MF_MT_AUDIO_NUM_CHANNELS: Guid = Guid(0x37e48bf5, 0x645e, 0x4c5b, [0x89, 0xde, 0xad, 0xa9, 0xe2, 0x9b, 0x69, 0x6a]);
pub(crate) const MF_MT_AUDIO_SAMPLES_PER_SECOND: Guid = Guid(0x5faeeae7, 0x0290, 0x4c31, [0x9e, 0x8a, 0xc5, 0x34, 0xf6, 0x8d, 0x9d, 0xba]);
pub(crate) const MF_MT_AUDIO_BITS_PER_SAMPLE: Guid = Guid(0xf2deb57f, 0x40fa, 0x4764, [0xaa, 0x33, 0xed, 0x4f, 0x2d, 0x1f, 0xf6, 0x69]);
pub(crate) const MF_MT_AAC_PAYLOAD_TYPE: Guid = Guid(0xbfbabe79, 0x7434, 0x4d1c, [0x94, 0xf0, 0x72, 0xa3, 0xb9, 0xe1, 0x71, 0x88]);
pub(crate) const MF_MT_USER_DATA: Guid = Guid(0xb6bc765f, 0x4c3b, 0x40a4, [0xbd, 0x51, 0x25, 0x35, 0xb6, 0x6f, 0xe0, 0x9d]);

pub(crate) const MEDIA_TYPE_VIDEO: Guid = media(0x7364_6976);
pub(crate) const MEDIA_TYPE_AUDIO: Guid = media(0x7364_7561);
pub(crate) const FORMAT_H264: Guid = media(u32::from_le_bytes(*b"H264"));
const FORMAT_HEVC: Guid = media(u32::from_le_bytes(*b"HEVC"));
pub(crate) const FORMAT_NV12: Guid = media(u32::from_le_bytes(*b"NV12"));
const FORMAT_P010: Guid = media(u32::from_le_bytes(*b"P010"));
/// WAVE_FORMAT_MPEG_HEAAC, and WAVE_FORMAT_IEEE_FLOAT.
pub(crate) const FORMAT_AAC: Guid = media(0x1610);
const FORMAT_FLOAT: Guid = media(0x0003);

const COINIT_MULTITHREADED: u32 = 0;
pub(crate) const CLSCTX_INPROC_SERVER: u32 = 1;
const RPC_E_CHANGED_MODE: HResult = 0x8001_0106_u32 as i32;
/// MF_VERSION (MF_SDK_VERSION 2 << 16 | MF_API_VERSION 0x70), and MFSTARTUP_LITE (no sockets).
pub(crate) const MF_VERSION: u32 = 0x0002_0070;
pub(crate) const MFSTARTUP_LITE: u32 = 1;
pub(crate) const MF_E_NOTACCEPTING: HResult = 0xC00D_36B5_u32 as i32;
pub(crate) const MF_E_TRANSFORM_NEED_MORE_INPUT: HResult = 0xC00D_6D72_u32 as i32;
pub(crate) const MF_E_TRANSFORM_STREAM_CHANGE: HResult = 0xC00D_6D61_u32 as i32;
pub(crate) const MF_E_NO_MORE_TYPES: HResult = 0xC00D_36B9_u32 as i32;
/// How often a decoder may say it's full for one frame, what it has ready taken each time, before it's an error.
const MOST_FULL: u32 = 8;
/// How often a decoder may say its output's format changed with no frame between, before it's an error.
const MOST_CHANGES: u32 = 8;
const MFT_MESSAGE_COMMAND_FLUSH: u32 = 0;
pub(crate) const MFT_MESSAGE_COMMAND_DRAIN: u32 = 1;
pub(crate) const MFT_MESSAGE_NOTIFY_BEGIN_STREAMING: u32 = 0x1000_0000;
pub(crate) const MFT_MESSAGE_NOTIFY_START_OF_STREAM: u32 = 0x1000_0003;
pub(crate) const MFT_OUTPUT_STREAM_PROVIDES_SAMPLES: u32 = 0x100;
pub(crate) const MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES: u32 = 0x200;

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

/// The system functions this calls, Windows' own ([`SYSTEM`]) or a test's. Everything else is reached through the
/// COM objects these give, so a test's own objects stand in for the rest.
pub(crate) struct Api {
    pub(crate) co_initialize_ex: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
    pub(crate) co_uninitialize: unsafe extern "system" fn(),
    pub(crate) co_create_instance: unsafe extern "system" fn(*const Guid, *mut c_void, u32, *const Guid, *mut *mut c_void) -> HResult,
    pub(crate) mf_startup: unsafe extern "system" fn(u32, u32) -> HResult,
    pub(crate) mf_shutdown: unsafe extern "system" fn() -> HResult,
    pub(crate) mf_create_media_type: unsafe extern "system" fn(*mut *mut c_void) -> HResult,
    pub(crate) mf_create_sample: unsafe extern "system" fn(*mut *mut c_void) -> HResult,
    pub(crate) mf_create_memory_buffer: unsafe extern "system" fn(u32, *mut *mut c_void) -> HResult,
}

/// Windows' own.
pub(crate) static SYSTEM: Api = Api {
    co_initialize_ex: CoInitializeEx,
    co_uninitialize: CoUninitialize,
    co_create_instance: CoCreateInstance,
    mf_startup: MFStartup,
    mf_shutdown: MFShutdown,
    mf_create_media_type: MFCreateMediaType,
    mf_create_sample: MFCreateSample,
    mf_create_memory_buffer: MFCreateMemoryBuffer,
};

#[repr(C)]
pub(crate) struct Unknown {
    pub(crate) query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult,
    pub(crate) add_ref: usize,
    pub(crate) release: unsafe extern "system" fn(*mut c_void) -> u32,
}

/// IMFAttributes, which IMFMediaType and IMFSample start with.
#[repr(C)]
pub(crate) struct AttributesVtbl {
    pub(crate) base: Unknown,
    pub(crate) get_item: usize,
    pub(crate) get_item_type: usize,
    pub(crate) compare_item: usize,
    pub(crate) compare: usize,
    pub(crate) get_uint32: unsafe extern "system" fn(*mut c_void, *const Guid, *mut u32) -> HResult,
    pub(crate) get_uint64: unsafe extern "system" fn(*mut c_void, *const Guid, *mut u64) -> HResult,
    pub(crate) get_double: usize,
    pub(crate) get_guid: unsafe extern "system" fn(*mut c_void, *const Guid, *mut Guid) -> HResult,
    pub(crate) get_string_length: unsafe extern "system" fn(*mut c_void, *const Guid, *mut u32) -> HResult,
    pub(crate) get_string: unsafe extern "system" fn(*mut c_void, *const Guid, *mut u16, u32, *mut u32) -> HResult,
    pub(crate) get_allocated_string: usize,
    pub(crate) get_blob_size: unsafe extern "system" fn(*mut c_void, *const Guid, *mut u32) -> HResult,
    pub(crate) get_blob: unsafe extern "system" fn(*mut c_void, *const Guid, *mut u8, u32, *mut u32) -> HResult,
    pub(crate) get_allocated_blob: usize,
    pub(crate) get_unknown: usize,
    pub(crate) set_item: usize,
    pub(crate) delete_item: usize,
    pub(crate) delete_all_items: usize,
    pub(crate) set_uint32: unsafe extern "system" fn(*mut c_void, *const Guid, u32) -> HResult,
    pub(crate) set_uint64: unsafe extern "system" fn(*mut c_void, *const Guid, u64) -> HResult,
    pub(crate) set_double: usize,
    pub(crate) set_guid: unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid) -> HResult,
    pub(crate) set_string: usize,
    pub(crate) set_blob: unsafe extern "system" fn(*mut c_void, *const Guid, *const u8, u32) -> HResult,
    pub(crate) set_unknown: usize,
    pub(crate) lock_store: usize,
    pub(crate) unlock_store: usize,
    pub(crate) get_count: usize,
    pub(crate) get_item_by_index: usize,
    pub(crate) copy_all_items: usize,
}

#[repr(C)]
pub(crate) struct SampleVtbl {
    pub(crate) attributes: AttributesVtbl,
    pub(crate) get_sample_flags: usize,
    pub(crate) set_sample_flags: usize,
    pub(crate) get_sample_time: unsafe extern "system" fn(*mut c_void, *mut i64) -> HResult,
    pub(crate) set_sample_time: unsafe extern "system" fn(*mut c_void, i64) -> HResult,
    pub(crate) get_sample_duration: usize,
    pub(crate) set_sample_duration: unsafe extern "system" fn(*mut c_void, i64) -> HResult,
    pub(crate) get_buffer_count: usize,
    pub(crate) get_buffer_by_index: usize,
    pub(crate) convert_to_contiguous_buffer: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub(crate) add_buffer: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
}

#[repr(C)]
pub(crate) struct BufferVtbl {
    pub(crate) base: Unknown,
    pub(crate) lock: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> HResult,
    pub(crate) unlock: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub(crate) get_current_length: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    pub(crate) set_current_length: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
    pub(crate) get_max_length: usize,
}

#[repr(C)]
pub(crate) struct OutputStreamInfo {
    pub(crate) flags: u32,
    pub(crate) size: u32,
    pub(crate) alignment: u32,
}

#[repr(C)]
pub(crate) struct OutputDataBuffer {
    pub(crate) stream_id: u32,
    pub(crate) sample: *mut c_void,
    pub(crate) status: u32,
    pub(crate) events: *mut c_void,
}

#[repr(C)]
pub(crate) struct TransformVtbl {
    pub(crate) base: Unknown,
    pub(crate) get_stream_limits: usize,
    pub(crate) get_stream_count: usize,
    pub(crate) get_stream_ids: unsafe extern "system" fn(*mut c_void, u32, *mut u32, u32, *mut u32) -> HResult,
    pub(crate) get_input_stream_info: usize,
    pub(crate) get_output_stream_info: unsafe extern "system" fn(*mut c_void, u32, *mut OutputStreamInfo) -> HResult,
    pub(crate) get_attributes: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub(crate) get_input_stream_attributes: usize,
    pub(crate) get_output_stream_attributes: usize,
    pub(crate) delete_input_stream: usize,
    pub(crate) add_input_streams: usize,
    pub(crate) get_input_available_type: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HResult,
    pub(crate) get_output_available_type: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HResult,
    pub(crate) set_input_type: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HResult,
    pub(crate) set_output_type: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HResult,
    pub(crate) get_input_current_type: usize,
    pub(crate) get_output_current_type: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
    pub(crate) get_input_status: usize,
    pub(crate) get_output_status: usize,
    pub(crate) set_output_bounds: usize,
    pub(crate) process_event: usize,
    pub(crate) process_message: unsafe extern "system" fn(*mut c_void, u32, usize) -> HResult,
    pub(crate) process_input: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32) -> HResult,
    pub(crate) process_output: unsafe extern "system" fn(*mut c_void, u32, u32, *mut OutputDataBuffer, *mut u32) -> HResult,
}

/// IMFActivate (mfobjects.h), which starts with IMFAttributes: what MFTEnumEx gives for each MFT it finds.
#[repr(C)]
pub(crate) struct ActivateVtbl {
    pub(crate) attributes: AttributesVtbl,
    pub(crate) activate_object: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult,
    pub(crate) shutdown_object: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub(crate) detach_object: usize,
}

/// IMFMediaEvent (mfobjects.h), which starts with IMFAttributes.
#[repr(C)]
pub(crate) struct MediaEventVtbl {
    pub(crate) attributes: AttributesVtbl,
    pub(crate) get_type: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    pub(crate) get_extended_type: usize,
    pub(crate) get_status: unsafe extern "system" fn(*mut c_void, *mut HResult) -> HResult,
    pub(crate) get_value: usize,
}

/// IMFMediaEventGenerator (mfobjects.h): how an asynchronous MFT says what it wants. (BeginGetEvent and EndGetEvent
/// are `[local]`, so they hold their places in the vtable; their `call_as` twins don't.)
#[repr(C)]
pub(crate) struct EventGeneratorVtbl {
    pub(crate) base: Unknown,
    pub(crate) get_event: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
    pub(crate) begin_get_event: usize,
    pub(crate) end_get_event: usize,
    pub(crate) queue_event: usize,
}

/// ICodecAPI (strmif.h, icodecapi.h): an encoder's settings, each a GUID and a VARIANT.
#[repr(C)]
pub(crate) struct CodecApiVtbl {
    pub(crate) base: Unknown,
    pub(crate) is_supported: usize,
    pub(crate) is_modifiable: usize,
    pub(crate) get_parameter_range: usize,
    pub(crate) get_parameter_values: usize,
    pub(crate) get_default_value: usize,
    pub(crate) get_value: usize,
    pub(crate) set_value: unsafe extern "system" fn(*mut c_void, *const Guid, *mut c_void) -> HResult,
    pub(crate) register_for_event: usize,
    pub(crate) unregister_for_event: usize,
    pub(crate) set_all_defaults: usize,
    pub(crate) set_value_with_notify: usize,
    pub(crate) set_all_defaults_with_notify: usize,
    pub(crate) get_all_settings: usize,
    pub(crate) set_all_settings: usize,
    pub(crate) set_all_settings_with_notify: usize,
}

/// A COM object, released when dropped.
pub(crate) struct Com(pub(crate) *mut c_void);

impl Com {
    /// Its vtable.
    ///
    /// SAFETY: the object's vtable is `T` (or starts with it).
    pub(crate) unsafe fn vtbl<T>(&self) -> &T {
        unsafe { &**(self.0 as *const *const T) }
    }

    pub(crate) fn null() -> Com {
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

pub(crate) fn failed(what: &str, hr: HResult) -> CodecError {
    CodecError::Decode(format!("{what} failed (HRESULT {:#010x}).", hr as u32))
}

pub(crate) fn check(what: &str, hr: HResult) -> Result<(), CodecError> {
    if hr < 0 { Err(failed(what, hr)) } else { Ok(()) }
}

/// COM (the multithreaded apartment) and Media Foundation, started for as long as a decoder lives.
pub(crate) struct Started {
    pub(crate) api: &'static Api,
    pub(crate) com: bool,
}

impl Started {
    pub(crate) fn new(api: &'static Api) -> Result<Started, CodecError> {
        // SAFETY: COM and Media Foundation are started, and each stopped once for each start that succeeded: here
        // when Media Foundation won't start (which mustn't be shut down then, its starts being counted for the whole
        // process), else in drop.
        unsafe {
            let hr = (api.co_initialize_ex)(std::ptr::null_mut(), COINIT_MULTITHREADED);
            if hr < 0 && hr != RPC_E_CHANGED_MODE {
                return Err(CodecError::Missing(format!("COM couldn't start (HRESULT {:#010x}).", hr as u32)));
            }
            let com = hr >= 0;
            let hr = (api.mf_startup)(MF_VERSION, MFSTARTUP_LITE);
            if hr < 0 {
                if com {
                    (api.co_uninitialize)();
                }
                return Err(CodecError::Missing(format!("Media Foundation couldn't start (HRESULT {:#010x}): Windows N needs its Media Feature Pack.", hr as u32)));
            }
            Ok(Started { api, com })
        }
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        // SAFETY: balances MFStartup (which succeeded, or this wasn't made) and the CoInitializeEx, when it succeeded.
        unsafe {
            (self.api.mf_shutdown)();
            if self.com {
                (self.api.co_uninitialize)();
            }
        }
    }
}

/// A media type made to be set.
pub(crate) fn media_type(api: &Api, fill: impl FnOnce(&Com) -> Result<(), CodecError>) -> Result<Com, CodecError> {
    let mut t = Com::null();
    // SAFETY: MFCreateMediaType gives a new media type, released with `t`.
    check("Making a media type", unsafe { (api.mf_create_media_type)(&mut t.0) })?;
    fill(&t)?;
    Ok(t)
}

pub(crate) fn set_guid(t: &Com, key: &Guid, value: &Guid) -> Result<(), CodecError> {
    // SAFETY: `t` is an IMFMediaType, which starts with IMFAttributes.
    check("Setting a media type", unsafe { (t.vtbl::<AttributesVtbl>().set_guid)(t.0, key, value) })
}

pub(crate) fn set_u32(t: &Com, key: &Guid, value: u32) -> Result<(), CodecError> {
    // SAFETY: as above.
    check("Setting a media type", unsafe { (t.vtbl::<AttributesVtbl>().set_uint32)(t.0, key, value) })
}

pub(crate) fn get_u32(t: &Com, key: &Guid) -> Option<u32> {
    let mut v = 0;
    // SAFETY: as above.
    (unsafe { (t.vtbl::<AttributesVtbl>().get_uint32)(t.0, key, &mut v) } >= 0).then_some(v)
}

fn get_u64(t: &Com, key: &Guid) -> Option<u64> {
    let mut v = 0;
    // SAFETY: as above.
    (unsafe { (t.vtbl::<AttributesVtbl>().get_uint64)(t.0, key, &mut v) } >= 0).then_some(v)
}

pub(crate) fn get_guid(t: &Com, key: &Guid) -> Option<Guid> {
    let mut v = Guid(0, 0, 0, [0; 8]);
    // SAFETY: as above.
    (unsafe { (t.vtbl::<AttributesVtbl>().get_guid)(t.0, key, &mut v) } >= 0).then_some(v)
}

/// A decoder MFT, its input type set, and its output type chosen.
struct Transform {
    mft: Com,
    api: &'static Api,
    _started: Started,
}

impl Transform {
    fn open(api: &'static Api, clsid: &Guid, missing: &str) -> Result<Transform, CodecError> {
        let started = Started::new(api)?;
        let mut mft = Com::null();
        // SAFETY: CoCreateInstance gives the decoder's IMFTransform, released with `mft`.
        let hr = unsafe { (api.co_create_instance)(clsid, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &IID_MF_TRANSFORM, &mut mft.0) };
        if hr < 0 || mft.0.is_null() {
            return Err(CodecError::Missing(format!("{missing} (HRESULT {:#010x})", hr as u32)));
        }
        Ok(Transform { mft, api, _started: started })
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
            if hr == MF_E_NO_MORE_TYPES || hr < 0 || t.0.is_null() {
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
        if t.0.is_null() {
            return Err(CodecError::Decode(String::from("Windows' decoder said it gave its output's type, and gave none.")));
        }
        Ok(t)
    }

    fn message(&self, message: u32) -> Result<(), CodecError> {
        // SAFETY: a message the decoder takes, with no parameter.
        check("Telling the decoder", unsafe { (self.vtbl().process_message)(self.mft.0, message, 0) })
    }

    /// Gives the decoder `data`, at `time`, first taking what it has ready when it's full (`ready` gets it).
    fn input(&self, data: &[u8], time: i64, ready: &mut dyn FnMut(&Transform) -> Result<(), CodecError>) -> Result<(), CodecError> {
        let sample = sample_of(self.api, data, time)?;
        // (A decoder still full once what it has ready is taken, time after time, is refused rather than asked for
        // ever)
        let mut full = 0;
        loop {
            // SAFETY: the sample is one made here, holding the data.
            let hr = unsafe { (self.vtbl().process_input)(self.mft.0, 0, sample.0, 0) };
            if hr == MF_E_NOTACCEPTING && full < MOST_FULL {
                full += 1;
                ready(self)?;
                continue;
            }
            return check("Decoding", hr);
        }
    }

    /// The next output sample, None when the decoder needs more input; `changed` is told when its output's format
    /// changes (and then asked again).
    fn output(&self, changed: &mut dyn FnMut(&Transform) -> Result<(), CodecError>) -> Result<Option<Com>, CodecError> {
        // (A decoder that says its format changed time after time, giving nothing, is refused rather than asked for
        // ever)
        let mut changes = 0;
        loop {
            let mut info = OutputStreamInfo { flags: 0, size: 0, alignment: 0 };
            // SAFETY: the decoder fills in its output stream's info.
            check("Reading the decoder's output", unsafe { (self.vtbl().get_output_stream_info)(self.mft.0, 0, &mut info) })?;
            let provides = info.flags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES) != 0;
            let given = if provides { Com::null() } else { empty_sample(self.api, info.size.max(1))? };
            let mut buffer = OutputDataBuffer { stream_id: 0, sample: given.0, status: 0, events: std::ptr::null_mut() };
            let mut status = 0;
            // SAFETY: one output buffer, its sample made here or left for the decoder to give.
            let hr = unsafe { (self.vtbl().process_output)(self.mft.0, 0, 1, &mut buffer, &mut status) };
            drop(Com(buffer.events));
            // (A sample of the decoder's own is held from here, so it's released whatever the decoder answered; the
            // one made here is the one given back, which `given` still holds a reference to)
            let sample = if provides { Com(buffer.sample) } else { given };
            if hr == MF_E_TRANSFORM_NEED_MORE_INPUT {
                return Ok(None);
            }
            if hr == MF_E_TRANSFORM_STREAM_CHANGE {
                changes += 1;
                if changes > MOST_CHANGES {
                    return Err(CodecError::Decode(String::from("Windows' decoder kept changing its output without giving a frame.")));
                }
                changed(self)?;
                continue;
            }
            check("Decoding", hr)?;
            if sample.0.is_null() {
                return Err(CodecError::Decode(String::from("Windows' decoder said it gave a sample, and gave none.")));
            }
            return Ok(Some(sample));
        }
    }
}

/// A sample holding `data`, at `time`.
fn sample_of(api: &Api, data: &[u8], time: i64) -> Result<Com, CodecError> {
    let length = u32::try_from(data.len()).map_err(|_| CodecError::Decode(String::from("A frame is too large.")))?;
    let sample = empty_sample(api, length.max(1))?;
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
pub(crate) fn empty_sample(api: &Api, size: u32) -> Result<Com, CodecError> {
    let (mut sample, mut buffer) = (Com::null(), Com::null());
    // SAFETY: each is made new, released with its Com; the sample keeps its own reference to the buffer.
    unsafe {
        check("Making a sample", (api.mf_create_sample)(&mut sample.0))?;
        check("Making a sample", (api.mf_create_memory_buffer)(size, &mut buffer.0))?;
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

    /// A picture's bytes (Y rows, then the interleaved UV rows below them) as RGBA, cropped to the part shown, when it's
    /// `wanted`: else without its pixels.
    fn picture(&self, tag: i64, bytes: &[u8], wanted: bool) -> Result<Picture, CodecError> {
        let (x, y, w, h) = self.shown;
        if w == 0 || h == 0 {
            return Err(CodecError::Decode(String::from("Windows' decoder gave a picture with no size.")));
        }
        if !wanted {
            return Ok(Picture { tag, width: w as u32, height: h as u32, rgba: Vec::new() });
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
    /// Pictures tagged below this are given without their pixels.
    skip: i64,
}

impl Video {
    pub fn open(codec: VideoCodec, config: &[u8]) -> Result<Video, CodecError> {
        Video::open_with(&SYSTEM, codec, config)
    }

    fn open_with(api: &'static Api, codec: VideoCodec, config: &[u8]) -> Result<Video, CodecError> {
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
        let transform = Transform::open(api, &clsid, missing)?;
        transform.set_input(&media_type(api, |t| {
            set_guid(t, &MF_MT_MAJOR_TYPE, &MEDIA_TYPE_VIDEO)?;
            set_guid(t, &MF_MT_SUBTYPE, &format)
        })?)?;
        let subtype = transform.choose_output(&[FORMAT_NV12, FORMAT_P010])?;
        let format = transform.output_type().and_then(|t| Format::read(&t, subtype)).ok();
        transform.message(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING)?;
        transform.message(MFT_MESSAGE_NOTIFY_START_OF_STREAM)?;
        Ok(Video { transform, subtype, format, sets, send_sets: true, skip: i64::MIN })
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
        let mut pictures = Vec::new();
        let (subtype, format, skip) = (&mut self.subtype, &mut self.format, self.skip);
        let mut ready = |t: &Transform| take_pictures(t, subtype, format, skip, &mut pictures);
        self.transform.input(&annex_b, tag, &mut ready)?;
        // (Once the decoder has taken them: a frame it refused leaves the parameter sets to go before the next)
        self.send_sets = false;
        take_pictures(&self.transform, &mut self.subtype, &mut self.format, self.skip, &mut pictures)?;
        Ok(pictures)
    }

    pub fn finish(&mut self) -> Result<Vec<Picture>, CodecError> {
        self.transform.message(MFT_MESSAGE_COMMAND_DRAIN)?;
        let mut pictures = Vec::new();
        take_pictures(&self.transform, &mut self.subtype, &mut self.format, self.skip, &mut pictures)?;
        self.send_sets = true;
        Ok(pictures)
    }

    pub fn skip_before(&mut self, tag: i64) {
        self.skip = tag;
    }

    pub fn reset(&mut self) {
        let _ = self.transform.message(MFT_MESSAGE_COMMAND_FLUSH);
        self.send_sets = true;
    }
}

/// Every picture the decoder has ready, its output's format read again when it changes.
fn take_pictures(t: &Transform, subtype: &mut Guid, format: &mut Option<Format>, skip: i64, pictures: &mut Vec<Picture>) -> Result<(), CodecError> {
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
            pictures.push(format.picture(time, &bytes, time >= skip)?);
        }
    }
}

/// AAC decoded by Windows' decoder, every packet, in order.
pub fn decode_aac(config: &[u8], channels: u16, packets: &[&[u8]]) -> Result<Sound, CodecError> {
    decode_aac_with(&SYSTEM, config, channels, packets)
}

fn decode_aac_with(api: &'static Api, config: &[u8], channels: u16, packets: &[&[u8]]) -> Result<Sound, CodecError> {
    let setup = crate::aac::config(config).ok_or_else(|| CodecError::Setup(String::from("The AAC setup is damaged.")))?;
    if channels == 0 {
        return Err(CodecError::Setup(String::from("Windows' AAC decoder can't take channels given in the stream (a program config element).")));
    }
    let transform = Transform::open(api, &CLSID_AAC_DECODER, "Windows' AAC decoder isn't installed (Windows N needs its Media Feature Pack)")?;
    let user_data = crate::aac::heaac_user_data(config);
    transform.set_input(&media_type(api, |t| {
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

#[cfg(test)]
mod tests {
    //! Windows' functions and decoders stood in for by fakes written here, which do what Media Foundation's do as its
    //! documentation says (who holds which reference, what each call answers), so the tests need no decoder installed.
    //! Every object a fake makes is counted until its last reference is released, and COM and Media Foundation until
    //! they're stopped, so each test checks nothing is left. The fakes are called on the test's own thread, which
    //! keeps their counts and what they were given.

    use super::*;
    use std::cell::{Cell, RefCell};

    const S_OK: HResult = 0;
    const S_FALSE: HResult = 1;
    const E_FAIL: HResult = 0x8000_4005_u32 as i32;
    const E_NOTIMPL: HResult = 0x8000_4001_u32 as i32;
    const E_NOINTERFACE: HResult = 0x8000_4002_u32 as i32;
    const E_INVALIDARG: HResult = 0x8007_0057_u32 as i32;
    const E_OUTOFMEMORY: HResult = 0x8007_000E_u32 as i32;
    const E_NOT_SUFFICIENT_BUFFER: HResult = 0x8007_007A_u32 as i32;
    const REGDB_E_CLASSNOTREG: HResult = 0x8004_0154_u32 as i32;
    const MF_E_BUFFERTOOSMALL: HResult = 0xC00D_36B1_u32 as i32;
    const MF_E_INVALIDSTREAMNUMBER: HResult = 0xC00D_36B3_u32 as i32;
    const MF_E_INVALIDMEDIATYPE: HResult = 0xC00D_36B4_u32 as i32;
    const MF_E_INVALIDTYPE: HResult = 0xC00D_36BD_u32 as i32;
    const MF_E_ATTRIBUTENOTFOUND: HResult = 0xC00D_36E6_u32 as i32;
    const MF_E_TRANSFORM_TYPE_NOT_SET: HResult = 0xC00D_6D60_u32 as i32;
    const MFT_SET_TYPE_TEST_ONLY: u32 = 1;
    const MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE: u32 = 0x100;
    /// I420 (IYUV), and 16-bit PCM (WAVE_FORMAT_PCM): outputs offered that this doesn't take.
    const FORMAT_IYUV: Guid = media(u32::from_le_bytes(*b"IYUV"));
    const FORMAT_PCM: Guid = media(0x0001);

    thread_local! {
        /// Objects made and not yet released.
        static LIVE: Cell<i64> = const { Cell::new(0) };
        /// COM's and Media Foundation's starts not yet stopped.
        static COM: Cell<i64> = const { Cell::new(0) };
        static MF: Cell<i64> = const { Cell::new(0) };
        /// How the next decoder made behaves.
        static PLAN: Cell<Plan> = const { Cell::new(Plan::SIMPLE) };
        /// What the decoders were given.
        static LOG: RefCell<Log> = const { RefCell::new(Log { inputs: Vec::new(), full: 0, messages: Vec::new(), input_type: None, outputs_set: Vec::new() }) };
        /// What a fake was asked that Windows' would refuse or that's a mistake (a fake can't panic: it's called
        /// across `extern "system"`).
        static PROBLEMS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    fn problem(what: &str) {
        PROBLEMS.with_borrow_mut(|problems| problems.push(String::from(what)));
    }

    /// How a fake decoder behaves.
    #[derive(Clone, Copy)]
    struct Plan {
        /// Frames it holds before giving one (video: the one shown first; AAC: the oldest), refusing more.
        hold: usize,
        /// Whether it gives samples of its own, rather than filling the caller's.
        provides: bool,
        /// Whether it gives a frame only once it has refused input (so only a caller that takes its output when
        /// refused gets any before the end).
        lazy: bool,
        /// After how many frames given its output's format changes (once).
        change_after: Option<usize>,
        /// How many inputs it fails (E_FAIL) before it takes any.
        fail_first: usize,
        /// Whether, giving samples of its own, it gives one along with a failure (the caller's to release, as any).
        sample_with_failure: bool,
        /// Whether, giving samples of its own, it says it gave a frame and gives no sample.
        no_sample: bool,
        /// Whether, after the output types it offers, it says it has another and gives none.
        null_type: bool,
        /// Whether it says it gave the output type set, and gives none.
        null_current_type: bool,
        /// Whether its output's format changes every time it has a frame to give, so it never gives one.
        always_changing: bool,
    }

    impl Plan {
        const SIMPLE: Plan = Plan { hold: 1, provides: false, lazy: false, change_after: None, fail_first: 0, sample_with_failure: false, no_sample: false, null_type: false, null_current_type: false, always_changing: false };
    }

    /// A sample a decoder was given: its time and bytes.
    struct Input {
        time: i64,
        bytes: Vec<u8>,
    }

    #[derive(Default)]
    struct Log {
        inputs: Vec<Input>,
        /// How often a decoder said it was full.
        full: u32,
        messages: Vec<u32>,
        input_type: Option<Store>,
        /// The subtype of each output type set.
        outputs_set: Vec<Guid>,
    }

    /// Starts a test: nothing made, and the next decoder made by `plan`.
    fn begin(plan: Plan) {
        LIVE.set(0);
        COM.set(0);
        MF.set(0);
        PLAN.set(plan);
        LOG.take();
        PROBLEMS.take();
    }

    /// Checks every object made was released, COM and Media Foundation were stopped as often as started, and the
    /// fakes were asked nothing amiss.
    fn all_released() {
        assert_eq!(PROBLEMS.take(), Vec::<String>::new());
        assert_eq!(LIVE.get(), 0, "objects made and never released");
        assert_eq!((COM.get(), MF.get()), (0, 0), "COM and Media Foundation started and never stopped");
    }

    // The objects: an IMFAttributes store (media types), memory buffers, samples, and decoders

    #[derive(Clone)]
    enum Value {
        U32(u32),
        U64(u64),
        Guid(Guid),
        Blob(Vec<u8>),
    }

    #[derive(Clone, Default)]
    struct Store(Vec<(Guid, Value)>);

    impl Store {
        fn get(&self, key: &Guid) -> Option<&Value> {
            self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
        }

        fn set(&mut self, key: Guid, value: Value) {
            self.0.retain(|(k, _)| *k != key);
            self.0.push((key, value));
        }

        fn guid(&self, key: &Guid) -> Option<Guid> {
            match self.get(key) {
                Some(Value::Guid(v)) => Some(*v),
                _ => None,
            }
        }

        fn u32(&self, key: &Guid) -> Option<u32> {
            match self.get(key) {
                Some(Value::U32(v)) => Some(*v),
                _ => None,
            }
        }

        fn blob(&self, key: &Guid) -> Option<&[u8]> {
            match self.get(key) {
                Some(Value::Blob(v)) => Some(v),
                _ => None,
            }
        }
    }

    /// What holds an object's attributes.
    trait Attrs {
        fn attrs(&mut self) -> &mut Store;
    }

    impl Attrs for Store {
        fn attrs(&mut self) -> &mut Store {
            self
        }
    }

    impl Attrs for SampleData {
        fn attrs(&mut self) -> &mut Store {
            &mut self.attrs
        }
    }

    /// A fake COM object: its vtable first, as COM's are, then its references and what it holds.
    #[repr(C)]
    struct Object<V, T> {
        vtbl: *const V,
        refs: u32,
        data: T,
    }

    /// A new object holding `data`, with one reference (the caller's).
    fn make<V, T>(vtbl: &'static V, data: T) -> *mut c_void {
        LIVE.set(LIVE.get() + 1);
        Box::into_raw(Box::new(Object { vtbl, refs: 1, data })).cast()
    }

    /// What an object holds.
    ///
    /// SAFETY: `this` is an `Object<V, T>` from `make`, still referenced, and nothing else borrows what it holds
    /// while this does.
    unsafe fn held<'a, V, T>(this: *mut c_void) -> &'a mut T {
        unsafe { &mut (*this.cast::<Object<V, T>>()).data }
    }

    /// SAFETY: as `held`.
    unsafe fn add_ref<V, T>(this: *mut c_void) {
        unsafe { (*this.cast::<Object<V, T>>()).refs += 1 };
    }

    unsafe extern "system" fn release<V, T>(this: *mut c_void) -> u32 {
        let object = this.cast::<Object<V, T>>();
        // SAFETY: the caller gives back a reference it holds; the object is freed with the last.
        unsafe {
            (*object).refs -= 1;
            let refs = (*object).refs;
            if refs == 0 {
                drop(Box::from_raw(object));
                LIVE.set(LIVE.get() - 1);
            }
            refs
        }
    }

    unsafe extern "system" fn get_uint32<V, T: Attrs>(this: *mut c_void, key: *const Guid, out: *mut u32) -> HResult {
        // SAFETY: `this` is the object called, `key` a GUID, and `out` where the value goes.
        unsafe {
            match held::<V, T>(this).attrs().get(&*key) {
                Some(Value::U32(v)) => {
                    *out = *v;
                    S_OK
                }
                Some(_) => MF_E_INVALIDTYPE,
                None => MF_E_ATTRIBUTENOTFOUND,
            }
        }
    }

    unsafe extern "system" fn get_uint64<V, T: Attrs>(this: *mut c_void, key: *const Guid, out: *mut u64) -> HResult {
        // SAFETY: as above.
        unsafe {
            match held::<V, T>(this).attrs().get(&*key) {
                Some(Value::U64(v)) => {
                    *out = *v;
                    S_OK
                }
                Some(_) => MF_E_INVALIDTYPE,
                None => MF_E_ATTRIBUTENOTFOUND,
            }
        }
    }

    unsafe extern "system" fn get_guid<V, T: Attrs>(this: *mut c_void, key: *const Guid, out: *mut Guid) -> HResult {
        // SAFETY: as above.
        unsafe {
            match held::<V, T>(this).attrs().get(&*key) {
                Some(Value::Guid(v)) => {
                    *out = *v;
                    S_OK
                }
                Some(_) => MF_E_INVALIDTYPE,
                None => MF_E_ATTRIBUTENOTFOUND,
            }
        }
    }

    unsafe extern "system" fn get_blob<V, T: Attrs>(this: *mut c_void, key: *const Guid, buffer: *mut u8, size: u32, got: *mut u32) -> HResult {
        // SAFETY: as above, `buffer` holding `size` bytes, and `got` where the blob's size goes when it's given.
        unsafe {
            match held::<V, T>(this).attrs().get(&*key) {
                Some(Value::Blob(blob)) if blob.len() > size as usize => E_NOT_SUFFICIENT_BUFFER,
                Some(Value::Blob(blob)) => {
                    std::ptr::copy_nonoverlapping(blob.as_ptr(), buffer, blob.len());
                    if !got.is_null() {
                        *got = blob.len() as u32;
                    }
                    S_OK
                }
                Some(_) => MF_E_INVALIDTYPE,
                None => MF_E_ATTRIBUTENOTFOUND,
            }
        }
    }

    unsafe extern "system" fn set_uint32<V, T: Attrs>(this: *mut c_void, key: *const Guid, value: u32) -> HResult {
        // SAFETY: as above.
        unsafe { held::<V, T>(this).attrs().set(*key, Value::U32(value)) };
        S_OK
    }

    unsafe extern "system" fn set_guid<V, T: Attrs>(this: *mut c_void, key: *const Guid, value: *const Guid) -> HResult {
        // SAFETY: as above.
        unsafe { held::<V, T>(this).attrs().set(*key, Value::Guid(*value)) };
        S_OK
    }

    unsafe extern "system" fn set_blob<V, T: Attrs>(this: *mut c_void, key: *const Guid, data: *const u8, size: u32) -> HResult {
        // SAFETY: as above, `data` holding `size` bytes (the blob is copied, as Windows' attributes copy it).
        unsafe {
            let blob = if size == 0 { Vec::new() } else { std::slice::from_raw_parts(data, size as usize).to_vec() };
            held::<V, T>(this).attrs().set(*key, Value::Blob(blob));
        }
        S_OK
    }

    unsafe extern "system" fn get_blob_size<V, T: Attrs>(this: *mut c_void, key: *const Guid, out: *mut u32) -> HResult {
        // SAFETY: as above, `out` where the blob's size goes.
        unsafe {
            match held::<V, T>(this).attrs().get(&*key) {
                Some(Value::Blob(blob)) => {
                    *out = blob.len() as u32;
                    S_OK
                }
                Some(_) => MF_E_INVALIDTYPE,
                None => MF_E_ATTRIBUTENOTFOUND,
            }
        }
    }

    unsafe extern "system" fn set_uint64<V, T: Attrs>(this: *mut c_void, key: *const Guid, value: u64) -> HResult {
        // SAFETY: as above.
        unsafe { held::<V, T>(this).attrs().set(*key, Value::U64(value)) };
        S_OK
    }

    // What the decoders never call, answered as Windows' objects answer what they don't have

    unsafe extern "system" fn no_interface(_this: *mut c_void, _iid: *const Guid, out: *mut *mut c_void) -> HResult {
        // SAFETY: `out` is where the interface would go.
        unsafe { *out = std::ptr::null_mut() };
        E_NOINTERFACE
    }

    unsafe extern "system" fn no_string_length(_this: *mut c_void, _key: *const Guid, _out: *mut u32) -> HResult {
        MF_E_ATTRIBUTENOTFOUND
    }

    unsafe extern "system" fn no_string(_this: *mut c_void, _key: *const Guid, _out: *mut u16, _size: u32, _got: *mut u32) -> HResult {
        MF_E_ATTRIBUTENOTFOUND
    }

    unsafe extern "system" fn no_attributes(_this: *mut c_void, out: *mut *mut c_void) -> HResult {
        // SAFETY: `out` is where the attributes would go.
        unsafe { *out = std::ptr::null_mut() };
        E_NOTIMPL
    }

    unsafe extern "system" fn no_input_types(_this: *mut c_void, _stream: u32, _index: u32, out: *mut *mut c_void) -> HResult {
        // SAFETY: `out` is where the type would go.
        unsafe { *out = std::ptr::null_mut() };
        E_NOTIMPL
    }

    /// A decoder's streams are numbered from 0, which E_NOTIMPL says.
    unsafe extern "system" fn get_stream_ids(_this: *mut c_void, _inputs: u32, _input: *mut u32, _outputs: u32, _output: *mut u32) -> HResult {
        E_NOTIMPL
    }

    /// IMFAttributes for objects of `T` (with vtable `V`), the parts this module calls.
    const fn attributes<V, T: Attrs>() -> AttributesVtbl {
        AttributesVtbl {
            base: Unknown { query_interface: no_interface, add_ref: 0, release: release::<V, T> },
            get_item: 0,
            get_item_type: 0,
            compare_item: 0,
            compare: 0,
            get_uint32: get_uint32::<V, T>,
            get_uint64: get_uint64::<V, T>,
            get_double: 0,
            get_guid: get_guid::<V, T>,
            get_string_length: no_string_length,
            get_string: no_string,
            get_allocated_string: 0,
            get_blob_size: get_blob_size::<V, T>,
            get_blob: get_blob::<V, T>,
            get_allocated_blob: 0,
            get_unknown: 0,
            set_item: 0,
            delete_item: 0,
            delete_all_items: 0,
            set_uint32: set_uint32::<V, T>,
            set_uint64: set_uint64::<V, T>,
            set_double: 0,
            set_guid: set_guid::<V, T>,
            set_string: 0,
            set_blob: set_blob::<V, T>,
            set_unknown: 0,
            lock_store: 0,
            unlock_store: 0,
            get_count: 0,
            get_item_by_index: 0,
            copy_all_items: 0,
        }
    }

    static MEDIA_TYPE_VTBL: AttributesVtbl = attributes::<AttributesVtbl, Store>();

    /// SAFETY: `t` is a media type made by these fakes, borrowed by nothing else.
    unsafe fn media_type_of<'a>(t: *mut c_void) -> &'a mut Store {
        unsafe { held::<AttributesVtbl, Store>(t) }
    }

    /// A memory buffer: its bytes (as many as its most), the length of what it holds, and its locks.
    struct Memory {
        bytes: Vec<u8>,
        current: u32,
        locks: u32,
    }

    impl Drop for Memory {
        fn drop(&mut self) {
            if self.locks != 0 {
                problem("a buffer released while locked");
            }
        }
    }

    /// SAFETY: `b` is a buffer made by these fakes, borrowed by nothing else.
    unsafe fn memory<'a>(b: *mut c_void) -> &'a mut Memory {
        unsafe { held::<BufferVtbl, Memory>(b) }
    }

    unsafe extern "system" fn lock(this: *mut c_void, at: *mut *mut u8, max: *mut u32, current: *mut u32) -> HResult {
        // SAFETY: `this` is a buffer; `at` is where its bytes go, and the lengths where they're asked for (or null).
        unsafe {
            let m = memory(this);
            m.locks += 1;
            *at = m.bytes.as_mut_ptr();
            if !max.is_null() {
                *max = m.bytes.len() as u32;
            }
            if !current.is_null() {
                *current = m.current;
            }
        }
        S_OK
    }

    unsafe extern "system" fn unlock(this: *mut c_void) -> HResult {
        // SAFETY: `this` is a buffer.
        let m = unsafe { memory(this) };
        if m.locks == 0 {
            problem("a buffer unlocked that wasn't locked");
            return E_FAIL;
        }
        m.locks -= 1;
        S_OK
    }

    unsafe extern "system" fn current_length(this: *mut c_void, out: *mut u32) -> HResult {
        // SAFETY: `this` is a buffer, `out` where its length goes.
        unsafe { *out = memory(this).current };
        S_OK
    }

    unsafe extern "system" fn set_current_length(this: *mut c_void, length: u32) -> HResult {
        // SAFETY: `this` is a buffer.
        let m = unsafe { memory(this) };
        if length as usize > m.bytes.len() {
            return E_INVALIDARG;
        }
        m.current = length;
        S_OK
    }

    static BUFFER_VTBL: BufferVtbl = BufferVtbl {
        base: Unknown { query_interface: no_interface, add_ref: 0, release: release::<BufferVtbl, Memory> },
        lock,
        unlock,
        get_current_length: current_length,
        set_current_length,
        get_max_length: 0,
    };

    /// A sample: its attributes, time, and buffers (a reference to each held).
    #[derive(Default)]
    struct SampleData {
        attrs: Store,
        time: Option<i64>,
        buffers: Vec<*mut c_void>,
    }

    impl Drop for SampleData {
        fn drop(&mut self) {
            for buffer in self.buffers.drain(..) {
                // SAFETY: the sample holds a reference to each of its buffers.
                unsafe { release::<BufferVtbl, Memory>(buffer) };
            }
        }
    }

    /// SAFETY: `s` is a sample made by these fakes, borrowed by nothing else.
    unsafe fn sample_data<'a>(s: *mut c_void) -> &'a mut SampleData {
        unsafe { held::<SampleVtbl, SampleData>(s) }
    }

    /// What a sample's buffers hold, one after another.
    ///
    /// SAFETY: as `sample_data`.
    unsafe fn sample_bytes(s: *mut c_void) -> Vec<u8> {
        let mut bytes = Vec::new();
        // SAFETY: the sample's buffers are buffers made by these fakes, each holding at least its current length.
        unsafe {
            for &buffer in &sample_data(s).buffers {
                let m = memory(buffer);
                bytes.extend_from_slice(&m.bytes[..m.current as usize]);
            }
        }
        bytes
    }

    unsafe extern "system" fn sample_time(this: *mut c_void, out: *mut i64) -> HResult {
        // SAFETY: `this` is a sample, `out` where its time goes (Windows says MF_E_NO_SAMPLE_TIMESTAMP for none).
        unsafe {
            match sample_data(this).time {
                Some(time) => {
                    *out = time;
                    S_OK
                }
                None => E_FAIL,
            }
        }
    }

    unsafe extern "system" fn set_sample_time(this: *mut c_void, time: i64) -> HResult {
        // SAFETY: `this` is a sample.
        unsafe { sample_data(this).time = Some(time) };
        S_OK
    }

    /// The sample's one buffer, a new reference; or, holding more than one, a new buffer of all their bytes, which
    /// replaces them (as Windows' does).
    unsafe extern "system" fn contiguous(this: *mut c_void, out: *mut *mut c_void) -> HResult {
        // SAFETY: `this` is a sample, `out` where the buffer goes; the buffers it holds are buffers made here.
        unsafe {
            let joined = match sample_data(this).buffers.len() {
                0 => return E_FAIL,
                1 => sample_data(this).buffers[0],
                _ => {
                    let bytes = sample_bytes(this);
                    let current = bytes.len() as u32;
                    let joined = make(&BUFFER_VTBL, Memory { bytes, current, locks: 0 });
                    for buffer in std::mem::replace(&mut sample_data(this).buffers, vec![joined]) {
                        release::<BufferVtbl, Memory>(buffer);
                    }
                    joined
                }
            };
            add_ref::<BufferVtbl, Memory>(joined);
            *out = joined;
        }
        S_OK
    }

    unsafe extern "system" fn set_sample_duration(_this: *mut c_void, _duration: i64) -> HResult {
        S_OK
    }

    unsafe extern "system" fn add_buffer(this: *mut c_void, buffer: *mut c_void) -> HResult {
        if buffer.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `this` is a sample and `buffer` a buffer, which it takes a reference to.
        unsafe {
            add_ref::<BufferVtbl, Memory>(buffer);
            sample_data(this).buffers.push(buffer);
        }
        S_OK
    }

    static SAMPLE_VTBL: SampleVtbl = SampleVtbl {
        attributes: attributes::<SampleVtbl, SampleData>(),
        get_sample_flags: 0,
        set_sample_flags: 0,
        get_sample_time: sample_time,
        set_sample_time,
        get_sample_duration: 0,
        set_sample_duration,
        get_buffer_count: 0,
        get_buffer_by_index: 0,
        convert_to_contiguous_buffer: contiguous,
        add_buffer,
    };

    /// A sample a decoder gives of its own, holding `bytes` at `time`.
    fn new_sample(bytes: Vec<u8>, time: i64) -> *mut c_void {
        let current = bytes.len() as u32;
        let buffer = make(&BUFFER_VTBL, Memory { bytes, current, locks: 0 });
        make(&SAMPLE_VTBL, SampleData { attrs: Store::default(), time: Some(time), buffers: vec![buffer] })
    }

    // The pictures the fake video decoders give

    /// How a decoder's pictures are laid out: their size, rows' length in bytes, the part shown (left, top, width,
    /// height), their chroma (U and V) where shown, and the type's MFVideoTransferMatrix and MFNominalRange.
    struct Shape {
        width: usize,
        height: usize,
        stride: Option<usize>,
        shown: Option<(usize, usize, usize, usize)>,
        chroma: (u8, u8),
        matrix: u32,
        range: u32,
    }

    const SHAPES: [Shape; 2] = [
        // 16 by 8 in rows of 20 bytes, the 10 by 4 from (2, 2) shown, BT.601 from 16 to 235
        Shape { width: 16, height: 8, stride: Some(20), shown: Some((2, 2, 10, 4)), chroma: (90, 200), matrix: 2, range: 2 },
        // After the format changes: 12 by 6, all shown, BT.709 using every value
        Shape { width: 12, height: 6, stride: None, shown: None, chroma: (60, 170), matrix: 1, range: 1 },
    ];

    impl Shape {
        fn stride(&self) -> usize {
            self.stride.unwrap_or(self.width)
        }

        fn shown(&self) -> (usize, usize, usize, usize) {
            self.shown.unwrap_or((0, 0, self.width, self.height))
        }

        /// An NV12 picture's bytes.
        fn size(&self) -> usize {
            self.stride() * self.height * 3 / 2
        }

        /// A picture, NV12: luma `y` and the shape's chroma where it's shown, black outside.
        fn picture(&self, y: u8) -> Vec<u8> {
            let (stride, (left, top, w, h)) = (self.stride(), self.shown());
            let shown = |col: usize, row: usize| (left..left + w).contains(&col) && (top..top + h).contains(&row);
            let mut bytes = vec![0; self.size()];
            for row in 0..self.height {
                for col in (0..self.width).filter(|&col| shown(col, row)) {
                    bytes[row * stride + col] = y;
                }
            }
            let chroma = stride * self.height;
            for row in 0..self.height / 2 {
                for col in (0..self.width).step_by(2) {
                    let (u, v) = if shown(col, row * 2) { self.chroma } else { (128, 128) };
                    bytes[chroma + row * stride + col] = u;
                    bytes[chroma + row * stride + col + 1] = v;
                }
            }
            bytes
        }

        /// Its media type, of `subtype`.
        fn media_type(&self, subtype: Guid) -> Store {
            let mut t = Store::default();
            t.set(MF_MT_MAJOR_TYPE, Value::Guid(MEDIA_TYPE_VIDEO));
            t.set(MF_MT_SUBTYPE, Value::Guid(subtype));
            t.set(MF_MT_FRAME_SIZE, Value::U64(((self.width as u64) << 32) | self.height as u64));
            if let Some(stride) = self.stride {
                t.set(MF_MT_DEFAULT_STRIDE, Value::U32(stride as u32));
            }
            if let Some((left, top, w, h)) = self.shown {
                // (MFVideoArea: each offset's fraction then whole number, then the size)
                let mut area = Vec::new();
                for offset in [left, top] {
                    area.extend(0u16.to_le_bytes());
                    area.extend((offset as i16).to_le_bytes());
                }
                for size in [w, h] {
                    area.extend((size as i32).to_le_bytes());
                }
                t.set(MF_MT_MINIMUM_DISPLAY_APERTURE, Value::Blob(area));
            }
            t.set(MF_MT_YUV_MATRIX, Value::U32(self.matrix));
            t.set(MF_MT_VIDEO_NOMINAL_RANGE, Value::U32(self.range));
            t
        }
    }

    /// An audio media type of `subtype` and `bits`, at the input's rate and channels.
    fn audio_type(subtype: Guid, bits: u32, input: &Store) -> Store {
        let mut t = Store::default();
        t.set(MF_MT_MAJOR_TYPE, Value::Guid(MEDIA_TYPE_AUDIO));
        t.set(MF_MT_SUBTYPE, Value::Guid(subtype));
        for key in [MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AUDIO_NUM_CHANNELS] {
            if let Some(v) = input.u32(&key) {
                t.set(key, Value::U32(v));
            }
        }
        t.set(MF_MT_AUDIO_BITS_PER_SAMPLE, Value::U32(bits));
        t
    }

    /// What the AAC decoder makes of a packet: four samples of its first byte's 256ths.
    fn level(packet: &[u8]) -> f32 {
        f32::from(packet.first().copied().unwrap_or(0)) / 256.0
    }

    // The decoders

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Kind {
        H264,
        Hevc,
        Aac,
    }

    struct Decoder {
        kind: Kind,
        plan: Plan,
        input: Option<Store>,
        output: Option<Store>,
        /// Which of `SHAPES` its pictures are.
        phase: usize,
        /// Frames held, each its time and what it decodes to (video: its picture's luma; AAC: the packet).
        held: Vec<(i64, Vec<u8>)>,
        draining: bool,
        /// Whether it has refused input since it last gave a frame.
        refused: bool,
        given: usize,
        /// Inputs it has failed.
        failed: usize,
    }

    impl Decoder {
        /// The output types it offers, once its input's is set.
        fn offered(&self) -> Vec<Store> {
            match (self.kind, &self.input) {
                (_, None) => Vec::new(),
                (Kind::Aac, Some(input)) => vec![audio_type(FORMAT_PCM, 16, input), audio_type(FORMAT_FLOAT, 32, input)],
                (_, Some(_)) => [FORMAT_IYUV, FORMAT_P010, FORMAT_NV12].iter().map(|&subtype| SHAPES[self.phase].media_type(subtype)).collect(),
            }
        }

        /// The bytes a frame given out needs.
        fn frame_size(&self) -> usize {
            if self.kind == Kind::Aac { 16 } else { SHAPES[self.phase].size() }
        }
    }

    /// SAFETY: `m` is a decoder made by these fakes, borrowed by nothing else.
    unsafe fn decoder<'a>(m: *mut c_void) -> &'a mut Decoder {
        unsafe { held::<TransformVtbl, Decoder>(m) }
    }

    unsafe extern "system" fn output_stream_info(this: *mut c_void, stream: u32, info: *mut OutputStreamInfo) -> HResult {
        // SAFETY: `this` is a decoder, `info` where its output stream's info goes.
        unsafe {
            let d = decoder(this);
            if stream != 0 {
                return MF_E_INVALIDSTREAMNUMBER;
            }
            if d.output.is_none() {
                return MF_E_TRANSFORM_TYPE_NOT_SET;
            }
            let flags = if d.plan.provides { MFT_OUTPUT_STREAM_PROVIDES_SAMPLES } else { 0 };
            *info = OutputStreamInfo { flags, size: d.frame_size() as u32, alignment: 0 };
        }
        S_OK
    }

    unsafe extern "system" fn output_available_type(this: *mut c_void, stream: u32, index: u32, out: *mut *mut c_void) -> HResult {
        // SAFETY: `this` is a decoder, `out` where a new media type goes, the caller's reference.
        unsafe {
            let d = decoder(this);
            if stream != 0 {
                return MF_E_INVALIDSTREAMNUMBER;
            }
            if d.input.is_none() {
                return MF_E_TRANSFORM_TYPE_NOT_SET;
            }
            match d.offered().into_iter().nth(index as usize) {
                Some(t) => {
                    *out = make(&MEDIA_TYPE_VTBL, t);
                    S_OK
                }
                None if d.plan.null_type => {
                    *out = std::ptr::null_mut();
                    S_OK
                }
                None => MF_E_NO_MORE_TYPES,
            }
        }
    }

    unsafe extern "system" fn set_input_type(this: *mut c_void, stream: u32, t: *mut c_void, flags: u32) -> HResult {
        if stream != 0 || t.is_null() {
            return MF_E_INVALIDSTREAMNUMBER;
        }
        // SAFETY: `this` is a decoder and `t` a media type made by the fakes, read (and copied, not held) here.
        let (d, given) = unsafe { (decoder(this), media_type_of(t).clone()) };
        let (major, subtype) = match d.kind {
            Kind::H264 => (MEDIA_TYPE_VIDEO, FORMAT_H264),
            Kind::Hevc => (MEDIA_TYPE_VIDEO, FORMAT_HEVC),
            Kind::Aac => (MEDIA_TYPE_AUDIO, FORMAT_AAC),
        };
        let audio_lacks = d.kind == Kind::Aac && ([MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AUDIO_NUM_CHANNELS].iter().any(|key| given.u32(key).is_none()) || given.blob(&MF_MT_USER_DATA).is_none());
        if given.guid(&MF_MT_MAJOR_TYPE) != Some(major) || given.guid(&MF_MT_SUBTYPE) != Some(subtype) || audio_lacks {
            return MF_E_INVALIDMEDIATYPE;
        }
        if flags & MFT_SET_TYPE_TEST_ONLY == 0 {
            d.input = Some(given.clone());
            d.output = None;
            LOG.with_borrow_mut(|log| log.input_type = Some(given));
        }
        S_OK
    }

    unsafe extern "system" fn set_output_type(this: *mut c_void, stream: u32, t: *mut c_void, flags: u32) -> HResult {
        if stream != 0 || t.is_null() {
            return MF_E_INVALIDSTREAMNUMBER;
        }
        // SAFETY: as above.
        let (d, given) = unsafe { (decoder(this), media_type_of(t).clone()) };
        if d.input.is_none() {
            return MF_E_TRANSFORM_TYPE_NOT_SET;
        }
        let Some(subtype) = given.guid(&MF_MT_SUBTYPE).filter(|s| d.offered().iter().any(|o| o.guid(&MF_MT_SUBTYPE) == Some(*s))) else {
            return MF_E_INVALIDMEDIATYPE;
        };
        if flags & MFT_SET_TYPE_TEST_ONLY == 0 {
            d.output = Some(given);
            LOG.with_borrow_mut(|log| log.outputs_set.push(subtype));
        }
        S_OK
    }

    unsafe extern "system" fn output_current_type(this: *mut c_void, stream: u32, out: *mut *mut c_void) -> HResult {
        // SAFETY: `this` is a decoder, `out` where a new media type goes, the caller's reference.
        unsafe {
            match (stream, &decoder(this).output) {
                (0, Some(_)) if decoder(this).plan.null_current_type => {
                    *out = std::ptr::null_mut();
                    S_OK
                }
                (0, Some(t)) => {
                    *out = make(&MEDIA_TYPE_VTBL, t.clone());
                    S_OK
                }
                (0, None) => MF_E_TRANSFORM_TYPE_NOT_SET,
                _ => MF_E_INVALIDSTREAMNUMBER,
            }
        }
    }

    unsafe extern "system" fn process_message(this: *mut c_void, message: u32, _param: usize) -> HResult {
        // SAFETY: `this` is a decoder.
        let d = unsafe { decoder(this) };
        LOG.with_borrow_mut(|log| log.messages.push(message));
        match message {
            MFT_MESSAGE_COMMAND_FLUSH => {
                d.held.clear();
                d.draining = false;
                d.refused = false;
            }
            MFT_MESSAGE_COMMAND_DRAIN => d.draining = true,
            _ => {}
        }
        S_OK
    }

    /// Takes a frame (Annex B, its picture's luma the last unit's last byte) or AAC packet (refused when it starts
    /// 0xFF, as damaged), unless it's full or draining, or planned to fail its first inputs. The sample's bytes are
    /// copied, so it holds no reference.
    unsafe extern "system" fn process_input(this: *mut c_void, stream: u32, sample: *mut c_void, _flags: u32) -> HResult {
        // SAFETY: `this` is a decoder.
        let d = unsafe { decoder(this) };
        if stream != 0 || sample.is_null() {
            return E_INVALIDARG;
        }
        if d.output.is_none() {
            return MF_E_TRANSFORM_TYPE_NOT_SET;
        }
        if d.draining || d.held.len() >= d.plan.hold {
            d.refused = true;
            LOG.with_borrow_mut(|log| log.full += 1);
            return MF_E_NOTACCEPTING;
        }
        if d.failed < d.plan.fail_first {
            d.failed += 1;
            return E_FAIL;
        }
        // SAFETY: the sample is one made by the fakes, read here.
        let (time, bytes) = unsafe { (sample_data(sample).time, sample_bytes(sample)) };
        let Some(time) = time else {
            problem("a sample given with no time");
            return E_INVALIDARG;
        };
        LOG.with_borrow_mut(|log| log.inputs.push(Input { time, bytes: bytes.clone() }));
        let decoded = match d.kind {
            Kind::Aac if bytes.first() == Some(&0xFF) => return E_FAIL,
            Kind::Aac => bytes,
            _ => match nal::annex_b(&bytes).last().and_then(|unit| unit.last()) {
                Some(&y) => vec![y],
                None => return E_FAIL,
            },
        };
        d.held.push((time, decoded));
        S_OK
    }

    /// Gives a frame held (video: the earliest time; AAC: the oldest) when it holds enough (and, lazy, has refused
    /// input) or is draining, into the caller's sample or a new one of its own; else asks for more input, which
    /// ends a drain. Its format changes once, as planned, before a frame. Planned to, it gives a sample of its own
    /// with a failure, or says it gave a frame with no sample.
    unsafe extern "system" fn process_output(this: *mut c_void, _flags: u32, count: u32, buffers: *mut OutputDataBuffer, status: *mut u32) -> HResult {
        if count != 1 || buffers.is_null() || status.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `this` is a decoder; `buffers` is the caller's one output buffer, `status` where its status goes.
        let (d, out) = unsafe {
            *status = 0;
            (decoder(this), &mut *buffers)
        };
        if out.stream_id != 0 {
            return MF_E_INVALIDSTREAMNUMBER;
        }
        if d.output.is_none() {
            return MF_E_TRANSFORM_TYPE_NOT_SET;
        }
        let ready = !d.held.is_empty() && (d.draining || (d.held.len() >= d.plan.hold && (d.refused || !d.plan.lazy)));
        if !ready {
            d.draining = false;
            return MF_E_TRANSFORM_NEED_MORE_INPUT;
        }
        if d.plan.always_changing {
            d.output = None;
            out.status |= MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE;
            return MF_E_TRANSFORM_STREAM_CHANGE;
        }
        if d.plan.change_after == Some(d.given) && d.phase == 0 {
            // (The output's type is unset until the caller sets one of those offered now)
            d.phase = 1;
            d.output = None;
            out.status |= MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE;
            return MF_E_TRANSFORM_STREAM_CHANGE;
        }
        let next = match d.kind {
            Kind::Aac => 0,
            _ => (0..d.held.len()).min_by_key(|&n| d.held[n].0).unwrap_or(0),
        };
        let (time, decoded) = (d.held[next].0, &d.held[next].1);
        let bytes = match d.kind {
            Kind::Aac => [level(decoded); 4].iter().flat_map(|s| s.to_le_bytes()).collect(),
            _ => SHAPES[d.phase].picture(decoded[0]),
        };
        if d.plan.provides {
            if !out.sample.is_null() {
                problem("a sample given to a decoder that gives its own");
                return E_INVALIDARG;
            }
            if d.plan.no_sample {
                d.held.remove(next);
                d.refused = false;
                d.given += 1;
                return S_OK;
            }
            // (A new sample, whose reference is the caller's)
            out.sample = new_sample(bytes, time);
            if d.plan.sample_with_failure {
                return E_FAIL;
            }
        } else {
            if out.sample.is_null() {
                return E_INVALIDARG;
            }
            // SAFETY: the caller's sample is one made by the fakes, filled here; the caller keeps its reference.
            unsafe {
                let sample = sample_data(out.sample);
                let Some(&buffer) = sample.buffers.first() else { return E_INVALIDARG };
                let m = memory(buffer);
                if m.bytes.len() < bytes.len() {
                    return MF_E_BUFFERTOOSMALL;
                }
                m.bytes[..bytes.len()].copy_from_slice(&bytes);
                m.current = bytes.len() as u32;
                sample.time = Some(time);
            }
        }
        d.held.remove(next);
        d.refused = false;
        d.given += 1;
        S_OK
    }

    static TRANSFORM_VTBL: TransformVtbl = TransformVtbl {
        base: Unknown { query_interface: no_interface, add_ref: 0, release: release::<TransformVtbl, Decoder> },
        get_stream_limits: 0,
        get_stream_count: 0,
        get_stream_ids,
        get_input_stream_info: 0,
        get_output_stream_info: output_stream_info,
        get_attributes: no_attributes,
        get_input_stream_attributes: 0,
        get_output_stream_attributes: 0,
        delete_input_stream: 0,
        add_input_streams: 0,
        get_input_available_type: no_input_types,
        get_output_available_type: output_available_type,
        set_input_type,
        set_output_type,
        get_input_current_type: 0,
        get_output_current_type: output_current_type,
        get_input_status: 0,
        get_output_status: 0,
        set_output_bounds: 0,
        process_event: 0,
        process_message,
        process_input,
        process_output,
    };

    // The system's functions

    unsafe extern "system" fn co_initialize(reserved: *mut c_void, coinit: u32) -> HResult {
        if !reserved.is_null() || coinit != COINIT_MULTITHREADED {
            problem("COM started other than in the multithreaded apartment");
        }
        let was = COM.get();
        COM.set(was + 1);
        if was > 0 { S_FALSE } else { S_OK }
    }

    /// COM already started on this thread in the other apartment.
    unsafe extern "system" fn co_initialize_other_apartment(_reserved: *mut c_void, _coinit: u32) -> HResult {
        RPC_E_CHANGED_MODE
    }

    unsafe extern "system" fn co_initialize_refused(_reserved: *mut c_void, _coinit: u32) -> HResult {
        E_OUTOFMEMORY
    }

    unsafe extern "system" fn co_uninitialize() {
        if COM.get() == 0 {
            problem("COM stopped more often than started");
        } else {
            COM.set(COM.get() - 1);
        }
    }

    unsafe extern "system" fn co_create_instance(clsid: *const Guid, outer: *mut c_void, context: u32, iid: *const Guid, out: *mut *mut c_void) -> HResult {
        if MF.get() == 0 {
            problem("a decoder made before Media Foundation started");
        }
        // SAFETY: the GUIDs given, and `out` where the decoder goes, the caller's reference.
        unsafe {
            *out = std::ptr::null_mut();
            if !outer.is_null() || context != CLSCTX_INPROC_SERVER || *iid != IID_MF_TRANSFORM {
                return E_INVALIDARG;
            }
            let kind = match *clsid {
                CLSID_H264_DECODER => Kind::H264,
                CLSID_HEVC_DECODER => Kind::Hevc,
                CLSID_AAC_DECODER => Kind::Aac,
                _ => return REGDB_E_CLASSNOTREG,
            };
            let plan = PLAN.get();
            *out = make(&TRANSFORM_VTBL, Decoder { kind, plan, input: None, output: None, phase: 0, held: Vec::new(), draining: false, refused: false, given: 0, failed: 0 });
        }
        S_OK
    }

    unsafe extern "system" fn class_not_registered(_clsid: *const Guid, _outer: *mut c_void, _context: u32, _iid: *const Guid, out: *mut *mut c_void) -> HResult {
        // SAFETY: `out` is where the decoder would go.
        unsafe { *out = std::ptr::null_mut() };
        REGDB_E_CLASSNOTREG
    }

    unsafe extern "system" fn mf_startup(version: u32, _flags: u32) -> HResult {
        if version != MF_VERSION {
            problem("Media Foundation started at another version");
        }
        MF.set(MF.get() + 1);
        S_OK
    }

    /// Windows N without its Media Feature Pack.
    unsafe extern "system" fn mf_startup_missing(_version: u32, _flags: u32) -> HResult {
        E_NOTIMPL
    }

    unsafe extern "system" fn mf_shutdown() -> HResult {
        if MF.get() == 0 {
            problem("Media Foundation stopped more often than started");
        } else {
            MF.set(MF.get() - 1);
        }
        S_OK
    }

    fn started() {
        if MF.get() == 0 {
            problem("an object made before Media Foundation started");
        }
    }

    unsafe extern "system" fn create_media_type(out: *mut *mut c_void) -> HResult {
        started();
        // SAFETY: `out` is where the new media type goes, the caller's reference.
        unsafe { *out = make(&MEDIA_TYPE_VTBL, Store::default()) };
        S_OK
    }

    unsafe extern "system" fn create_sample(out: *mut *mut c_void) -> HResult {
        started();
        // SAFETY: as above.
        unsafe { *out = make(&SAMPLE_VTBL, SampleData::default()) };
        S_OK
    }

    unsafe extern "system" fn create_memory_buffer(max: u32, out: *mut *mut c_void) -> HResult {
        started();
        // SAFETY: as above.
        unsafe { *out = make(&BUFFER_VTBL, Memory { bytes: vec![0; max as usize], current: 0, locks: 0 }) };
        S_OK
    }

    const FAKE: Api = Api {
        co_initialize_ex: co_initialize,
        co_uninitialize,
        co_create_instance,
        mf_startup,
        mf_shutdown,
        mf_create_media_type: create_media_type,
        mf_create_sample: create_sample,
        mf_create_memory_buffer: create_memory_buffer,
    };
    const NO_DECODERS: Api = Api { co_create_instance: class_not_registered, ..FAKE };
    const NO_MEDIA_FOUNDATION: Api = Api { mf_startup: mf_startup_missing, ..FAKE };
    const NO_COM: Api = Api { co_initialize_ex: co_initialize_refused, ..FAKE };
    const OTHER_APARTMENT: Api = Api { co_initialize_ex: co_initialize_other_apartment, ..FAKE };

    // What the tests decode

    const SPS: [u8; 3] = [0x67, 0x64, 0x1F];
    const PPS: [u8; 2] = [0x68, 0xEB];
    const VPS: [u8; 3] = [0x40, 0x01, 0x0C];
    const HEVC_SPS: [u8; 3] = [0x42, 0x01, 0x01];
    const HEVC_PPS: [u8; 3] = [0x44, 0x01, 0xC1];

    /// An `avcC` with SPS and PPS, lengths in four bytes.
    fn avcc() -> Vec<u8> {
        let mut config = vec![1, 0x64, 0x00, 0x1F, 0xFF, 0xE1];
        config.extend((SPS.len() as u16).to_be_bytes());
        config.extend(SPS);
        config.push(1);
        config.extend((PPS.len() as u16).to_be_bytes());
        config.extend(PPS);
        config
    }

    /// An `hvcC` with VPS, SPS and PPS, lengths in four bytes.
    fn hvcc() -> Vec<u8> {
        let mut config = vec![1];
        config.extend([0; 20]);
        config.extend([0x03, 3]);
        for (kind, unit) in [(32, &VPS), (33, &HEVC_SPS), (34, &HEVC_PPS)] {
            config.push(kind);
            config.extend(1u16.to_be_bytes());
            config.extend((unit.len() as u16).to_be_bytes());
            config.extend(unit);
        }
        config
    }

    /// The luma of the picture tagged `tag`.
    fn shade(tag: i64) -> u8 {
        40 + 20 * tag as u8
    }

    /// An H.264 slice that decodes to the picture tagged `tag`.
    fn h264_slice(tag: i64) -> Vec<u8> {
        vec![0x65, shade(tag)]
    }

    fn hevc_slice(tag: i64) -> Vec<u8> {
        vec![0x26, 0x01, shade(tag)]
    }

    /// A frame as MP4 stores it: its slice after its length.
    fn stored(slice: &[u8]) -> Vec<u8> {
        nal::to_length_prefixed([slice])
    }

    /// The units of the `n`th sample a decoder was given.
    fn units(n: usize) -> Vec<Vec<u8>> {
        LOG.with_borrow(|log| nal::annex_b(&log.inputs[n].bytes).into_iter().map(<[u8]>::to_vec).collect())
    }

    /// A pixel of luma `y` and chroma `u`, `v`, as RGBA.
    fn pixel(y: u8, (u, v): (u8, u8), matrix: Matrix, full_range: bool) -> Vec<u8> {
        yuv::to_rgba(&Yuv { width: 1, height: 1, layout: Layout::SemiPlanar, depth: 8, high_bits: false, planes: [&[y], &[u, v], &[]], strides: [1, 2, 0], matrix, full_range })
    }

    fn tags(pictures: &[Picture]) -> Vec<i64> {
        pictures.iter().map(|p| p.tag).collect()
    }

    /// Frames decoded in the order stored come out in the order shown, each its frame's tag, as RGBA cropped from
    /// NV12 (chosen over the types offered before it) by the type's stride, aperture, matrix and range. The
    /// parameter sets go before the first frame, and again after the end and after a reset, which forgets frames
    /// held.
    #[test]
    fn pictures_come_in_the_order_shown_cropped_with_the_parameter_sets_first() {
        begin(Plan { hold: 3, ..Plan::SIMPLE });
        let mut video = Video::open_with(&FAKE, VideoCodec::H264, &avcc()).unwrap();
        let stored_order = [0, 3, 1, 2, 6, 4, 5];
        let mut pictures = Vec::new();
        for tag in stored_order {
            pictures.extend(video.decode(&stored(&h264_slice(tag)), tag).unwrap());
        }
        assert_eq!(tags(&pictures), [0, 1, 2, 3, 4]);
        pictures.extend(video.finish().unwrap());
        assert_eq!(tags(&pictures), [0, 1, 2, 3, 4, 5, 6]);
        for p in &pictures {
            assert_eq!((p.width, p.height), (10, 4));
            assert_eq!(p.rgba, pixel(shade(p.tag), SHAPES[0].chroma, Matrix::Bt601, false).repeat(40), "picture {}", p.tag);
        }
        LOG.with_borrow(|log| {
            let input = log.input_type.as_ref().unwrap();
            assert!(input.guid(&MF_MT_MAJOR_TYPE) == Some(MEDIA_TYPE_VIDEO) && input.guid(&MF_MT_SUBTYPE) == Some(FORMAT_H264));
            assert!(log.outputs_set == [FORMAT_NV12]);
            assert_eq!(log.inputs.iter().map(|input| input.time).collect::<Vec<_>>(), stored_order);
            assert_eq!(log.inputs[1].bytes, [&[0, 0, 0, 1][..], &h264_slice(3)].concat());
            assert_eq!(log.messages, [MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_COMMAND_DRAIN]);
        });
        assert_eq!(units(0), [SPS.to_vec(), PPS.to_vec(), h264_slice(0)]);
        for (n, &tag) in stored_order.iter().enumerate().skip(1) {
            assert_eq!(units(n), [h264_slice(tag)]);
        }
        // After the end, and after a reset
        assert!(video.decode(&stored(&h264_slice(7)), 7).unwrap().is_empty());
        assert_eq!(units(7), [SPS.to_vec(), PPS.to_vec(), h264_slice(7)]);
        video.reset();
        assert!(video.decode(&stored(&h264_slice(8)), 8).unwrap().is_empty());
        assert_eq!(units(8), [SPS.to_vec(), PPS.to_vec(), h264_slice(8)]);
        assert_eq!(tags(&video.finish().unwrap()), [8]);
        LOG.with_borrow(|log| assert_eq!(log.messages[3..], [MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_COMMAND_DRAIN]));
        drop(video);
        all_released();
    }

    /// A decoder that gives samples of its own, gives frames only once it has refused input (so they're taken then,
    /// and the input given again), and changes its output's format partway is followed: the pictures after the
    /// change are read by the format set then.
    #[test]
    fn a_decoder_giving_its_own_samples_and_changing_format_is_followed() {
        begin(Plan { hold: 2, provides: true, lazy: true, change_after: Some(2), ..Plan::SIMPLE });
        let mut video = Video::open_with(&FAKE, VideoCodec::Hevc, &hvcc()).unwrap();
        let stored_order = [0, 2, 1, 4, 3, 5];
        let mut pictures = Vec::new();
        for tag in stored_order {
            pictures.extend(video.decode(&stored(&hevc_slice(tag)), tag).unwrap());
        }
        pictures.extend(video.finish().unwrap());
        assert_eq!(tags(&pictures), [0, 1, 2, 3, 4, 5]);
        for p in &pictures {
            let (size, rgba) = if p.tag < 2 {
                ((10, 4), pixel(shade(p.tag), SHAPES[0].chroma, Matrix::Bt601, false).repeat(40))
            } else {
                ((12, 6), pixel(shade(p.tag), SHAPES[1].chroma, Matrix::Bt709, true).repeat(72))
            };
            assert_eq!(((p.width, p.height), &p.rgba), (size, &rgba), "picture {}", p.tag);
        }
        LOG.with_borrow(|log| {
            assert!(log.input_type.as_ref().unwrap().guid(&MF_MT_SUBTYPE) == Some(FORMAT_HEVC));
            assert!(log.outputs_set == [FORMAT_NV12, FORMAT_NV12]);
            // (Each frame taken once, those refused given again)
            assert_eq!(log.inputs.iter().map(|input| input.time).collect::<Vec<_>>(), stored_order);
        });
        assert_eq!(units(0), [VPS.to_vec(), HEVC_SPS.to_vec(), HEVC_PPS.to_vec(), hevc_slice(0)]);
        assert_eq!(units(1), [hevc_slice(2)]);
        drop(video);
        all_released();
    }

    /// Annex B frames with no setup go to the decoder as they are; a damaged setup is refused before anything
    /// starts, and a frame whose units run past it is refused.
    #[test]
    fn annex_b_frames_go_as_given_and_damage_is_refused() {
        begin(Plan::SIMPLE);
        assert_eq!(Video::open_with(&FAKE, VideoCodec::H264, &[1, 2, 3]).err(), Some(CodecError::Setup(String::from("The H.264 setup is damaged."))));
        assert_eq!(Video::open_with(&FAKE, VideoCodec::Hevc, &[1]).err(), Some(CodecError::Setup(String::from("The HEVC setup is damaged."))));
        all_released();
        let mut video = Video::open_with(&FAKE, VideoCodec::H264, &[]).unwrap();
        let stream = nal::to_annex_b([&SPS[..], &PPS, &h264_slice(0)]);
        let pictures = video.decode(&stream, 0).unwrap();
        assert_eq!(tags(&pictures), [0]);
        assert_eq!(pictures[0].rgba, pixel(shade(0), SHAPES[0].chroma, Matrix::Bt601, false).repeat(40));
        LOG.with_borrow(|log| assert_eq!(log.inputs[0].bytes, stream));
        let mut framed = Video::open_with(&FAKE, VideoCodec::H264, &avcc()).unwrap();
        assert_eq!(framed.decode(&[0, 0, 0, 9, 0x65], 1).err(), Some(CodecError::Decode(String::from("A frame's units run past it."))));
        drop((video, framed));
        all_released();
    }

    /// A decoder that says it's full however often what it has ready is taken is refused, not asked for ever.
    #[test]
    fn a_decoder_always_full_is_refused_not_asked_for_ever() {
        begin(Plan { hold: 0, ..Plan::SIMPLE });
        let mut video = Video::open_with(&FAKE, VideoCodec::H264, &avcc()).unwrap();
        assert_eq!(video.decode(&stored(&h264_slice(0)), 0).err(), Some(CodecError::Decode(String::from("Decoding failed (HRESULT 0xc00d36b5)."))));
        LOG.with_borrow(|log| {
            assert_eq!(log.full, MOST_FULL + 1);
            assert!(log.inputs.is_empty());
        });
        drop(video);
        all_released();
    }

    /// A sample a decoder gives of its own along with a failure is released; a decoder that says it gave a frame and
    /// gives no sample is an error, never a sample read that isn't there.
    #[test]
    fn a_sample_given_with_a_failure_is_released_and_none_given_is_an_error() {
        begin(Plan { provides: true, sample_with_failure: true, ..Plan::SIMPLE });
        let mut video = Video::open_with(&FAKE, VideoCodec::H264, &avcc()).unwrap();
        assert_eq!(video.decode(&stored(&h264_slice(0)), 0).err(), Some(CodecError::Decode(String::from("Decoding failed (HRESULT 0x80004005)."))));
        drop(video);
        all_released();
        begin(Plan { provides: true, no_sample: true, ..Plan::SIMPLE });
        let mut video = Video::open_with(&FAKE, VideoCodec::H264, &avcc()).unwrap();
        assert_eq!(video.decode(&stored(&h264_slice(0)), 0).err(), Some(CodecError::Decode(String::from("Windows' decoder said it gave a sample, and gave none."))));
        drop(video);
        all_released();
    }

    /// A decoder that says it has another output type and gives none is asked no further: the types it gave before
    /// are chosen from.
    #[test]
    fn an_output_type_said_to_be_there_and_not_given_ends_the_types() {
        begin(Plan { null_type: true, ..Plan::SIMPLE });
        let mut video = Video::open_with(&FAKE, VideoCodec::H264, &avcc()).unwrap();
        LOG.with_borrow(|log| assert!(log.outputs_set == [FORMAT_NV12]));
        assert_eq!(tags(&video.decode(&stored(&h264_slice(0)), 0).unwrap()), [0]);
        drop(video);
        all_released();
    }

    /// A frame the decoder fails leaves the parameter sets to go before the next frame, which is the first it takes;
    /// the one after goes without them.
    #[test]
    fn the_parameter_sets_go_again_after_a_frame_the_decoder_failed() {
        begin(Plan { fail_first: 1, ..Plan::SIMPLE });
        let mut video = Video::open_with(&FAKE, VideoCodec::H264, &avcc()).unwrap();
        assert_eq!(video.decode(&stored(&h264_slice(0)), 0).err(), Some(CodecError::Decode(String::from("Decoding failed (HRESULT 0x80004005)."))));
        assert_eq!(tags(&video.decode(&stored(&h264_slice(1)), 1).unwrap()), [1]);
        assert_eq!(tags(&video.decode(&stored(&h264_slice(2)), 2).unwrap()), [2]);
        assert_eq!(units(0), [SPS.to_vec(), PPS.to_vec(), h264_slice(1)]);
        assert_eq!(units(1), [h264_slice(2)]);
        drop(video);
        all_released();
    }

    /// A decoder that says it gave its output's type and gives none is an error when a picture's format or a
    /// sound's rate is read from it, never a type read that isn't there.
    #[test]
    fn an_output_type_said_to_be_given_and_not_is_an_error() {
        begin(Plan { null_current_type: true, ..Plan::SIMPLE });
        let none = Some(CodecError::Decode(String::from("Windows' decoder said it gave its output's type, and gave none.")));
        let mut video = Video::open_with(&FAKE, VideoCodec::H264, &avcc()).unwrap();
        assert_eq!(video.decode(&stored(&h264_slice(0)), 0).err(), none);
        drop(video);
        assert_eq!(decode_aac_with(&FAKE, &[0x12, 0x10], 2, &[&[0x10]]).err(), none);
        all_released();
    }

    /// A decoder whose output's format changes every time it's asked for a frame is followed a few times, then
    /// refused, not asked for ever.
    #[test]
    fn a_decoder_changing_its_format_for_ever_is_refused() {
        begin(Plan { always_changing: true, ..Plan::SIMPLE });
        let mut video = Video::open_with(&FAKE, VideoCodec::H264, &avcc()).unwrap();
        assert_eq!(video.decode(&stored(&h264_slice(0)), 0).err(), Some(CodecError::Decode(String::from("Windows' decoder kept changing its output without giving a frame."))));
        // (The type set when it opened, then once for each change followed)
        LOG.with_borrow(|log| assert_eq!(log.outputs_set.len() as u32, 1 + MOST_CHANGES));
        drop(video);
        all_released();
    }

    /// A decoder Windows lacks says what to install, with nothing left started.
    #[test]
    fn a_missing_decoder_says_what_to_install() {
        begin(Plan::SIMPLE);
        let missing = |why: &str| Some(CodecError::Missing(format!("{why} (HRESULT 0x80040154)")));
        assert_eq!(Video::open_with(&NO_DECODERS, VideoCodec::Hevc, &hvcc()).err(), missing("HEVC needs Microsoft's HEVC Video Extensions, from the Microsoft Store"));
        assert_eq!(Video::open_with(&NO_DECODERS, VideoCodec::H264, &[]).err(), missing("Windows' H.264 decoder isn't installed (Windows N needs its Media Feature Pack)"));
        assert_eq!(decode_aac_with(&NO_DECODERS, &[0x12, 0x10], 2, &[]).err(), missing("Windows' AAC decoder isn't installed (Windows N needs its Media Feature Pack)"));
        all_released();
    }

    /// Media Foundation or COM that won't start says so, with COM stopped again and Media Foundation never shut down
    /// (it once was, unstarted); COM already started on the thread in the other apartment is used as it is, and never
    /// stopped here.
    #[test]
    fn media_foundation_or_com_that_wont_start_says_so() {
        begin(Plan::SIMPLE);
        let no_mf = Some(CodecError::Missing(String::from("Media Foundation couldn't start (HRESULT 0x80004001): Windows N needs its Media Feature Pack.")));
        assert_eq!(Video::open_with(&NO_MEDIA_FOUNDATION, VideoCodec::H264, &[]).err(), no_mf);
        assert_eq!(decode_aac_with(&NO_MEDIA_FOUNDATION, &[0x12, 0x10], 2, &[]).err(), no_mf);
        assert_eq!(Video::open_with(&NO_COM, VideoCodec::H264, &[]).err(), Some(CodecError::Missing(String::from("COM couldn't start (HRESULT 0x8007000e)."))));
        all_released();
        let mut video = Video::open_with(&OTHER_APARTMENT, VideoCodec::H264, &[]).unwrap();
        assert_eq!(tags(&video.decode(&nal::to_annex_b([&SPS[..], &PPS, &h264_slice(0)]), 0).unwrap()), [0]);
        drop(video);
        all_released();
    }

    /// AAC decodes to float (chosen over PCM, offered first) with the type set as Windows' decoder takes it (its
    /// user data the HEAACWAVEINFO tail and AudioSpecificConfig), and a packet it refuses is a frame's silence.
    #[test]
    fn aac_decodes_in_order_with_a_refused_packet_as_silence() {
        begin(Plan::SIMPLE);
        let config = [0x12, 0x10];
        let packets: [&[u8]; 3] = [&[0x10, 1], &[0xFF, 0xF1], &[0x20, 2]];
        let sound = decode_aac_with(&FAKE, &config, 2, &packets).unwrap();
        assert_eq!((sound.sample_rate, sound.channels), (44_100, 2));
        assert_eq!(sound.samples, [[level(packets[0]); 4], [0.0; 4], [level(packets[2]); 4]].concat());
        LOG.with_borrow(|log| {
            let input = log.input_type.as_ref().unwrap();
            assert!(input.guid(&MF_MT_MAJOR_TYPE) == Some(MEDIA_TYPE_AUDIO) && input.guid(&MF_MT_SUBTYPE) == Some(FORMAT_AAC));
            let numbers = [MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AAC_PAYLOAD_TYPE].map(|key| input.u32(&key));
            assert_eq!(numbers, [Some(44_100), Some(2), Some(16), Some(0)]);
            assert_eq!(input.blob(&MF_MT_USER_DATA), Some(&crate::aac::heaac_user_data(&config)[..]));
            assert!(log.outputs_set == [FORMAT_FLOAT]);
            assert_eq!(log.inputs.iter().map(|input| input.time).collect::<Vec<_>>(), [0, 1, 2]);
            assert_eq!(log.messages, [MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_COMMAND_DRAIN]);
        });
        all_released();
    }

    /// HE-AAC is given at the rate SBR gives; a packet the decoder still holds at the end comes with the drain;
    /// nothing decoded says why; and setups it can't take are refused before anything starts.
    #[test]
    fn aac_held_to_the_end_comes_with_the_drain_and_bad_setups_are_refused() {
        begin(Plan { hold: 2, ..Plan::SIMPLE });
        let packets: [&[u8]; 3] = [&[0x10], &[0x20], &[0x30]];
        let sound = decode_aac_with(&FAKE, &[0x2B, 0x11, 0x88, 0x00], 2, &packets).unwrap();
        assert_eq!((sound.sample_rate, sound.channels), (48_000, 2));
        assert_eq!(sound.samples, packets.map(|p| [level(p); 4]).concat());
        LOG.with_borrow(|log| assert_eq!(log.input_type.as_ref().unwrap().u32(&MF_MT_AUDIO_SAMPLES_PER_SECOND), Some(48_000)));
        let nothing = decode_aac_with(&FAKE, &[0x12, 0x10], 2, &[&[0xFF], &[0xFF, 1]]).err().unwrap();
        assert!(matches!(&nothing, CodecError::Decode(why) if why.starts_with("This AAC sound couldn't be decoded: Decoding failed (HRESULT 0x80004005)")), "{nothing}");
        all_released();
        let in_stream = CodecError::Setup(String::from("Windows' AAC decoder can't take channels given in the stream (a program config element)."));
        assert_eq!(decode_aac_with(&FAKE, &[0x12, 0x10], 0, &packets).err(), Some(in_stream));
        assert_eq!(decode_aac_with(&FAKE, &[], 2, &packets).err(), Some(CodecError::Setup(String::from("The AAC setup is damaged."))));
        all_released();
    }
}
