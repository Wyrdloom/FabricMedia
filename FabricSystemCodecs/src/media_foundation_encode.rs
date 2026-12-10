//! Encoding on Windows with Media Foundation's encoders (MFTs), Windows' own, so a game records on any Windows PC
//! without ffmpeg: H.264 on the GPU through the encoder its driver registers (AMD's, Intel's or NVIDIA's, found with
//! `MFTEnumEx`), else Microsoft's on the CPU (`CLSID_CMSH264EncoderMFT`); AAC-LC with Microsoft's
//! (`CLSID_AACMFTEncoder`). Their COM interfaces are declared in `media_foundation.rs`, with the decoders'.
//!
//! The GPU's encoders are asynchronous: unlocked (`MF_TRANSFORM_ASYNC_UNLOCK`), they say through their
//! IMFMediaEventGenerator when they want a picture (METransformNeedInput) and when one is encoded
//! (METransformHaveOutput), and they're given and asked only then. Microsoft's are synchronous: given a picture, then
//! asked for what's ready until they need more. Every encoder has its output type set before its input type, as
//! Microsoft's H.264 encoder requires, and its settings (rate control, key frame interval, no B-frames, so frames come
//! out in order) set through ICodecAPI where it takes them, which none must.
//!
//! Frames come out as Annex B, each sample's time (100 ns units) turned back into the frame it was given; the
//! parameter sets come in the stream and in the output type's `MF_MT_MPEG_SEQUENCE_HEADER`. COM is kept going by
//! `CoIncrementMTAUsage` rather than a thread's `CoInitializeEx` (as the decoders have it), so an encoder made on one
//! thread may be used and dropped on another (a recording's own).
//!
//! What's worked out without Windows (times, the AAC encoder's byte rate, its setup's place, PCM) is kept apart from
//! the COM, so its tests run everywhere.

use crate::CodecError;

#[cfg(windows)]
pub use mf::{Video, encode_aac};

/// Media Foundation's clock: 100 ns units a second.
const UNITS: i128 = 10_000_000;

/// `n / d`, rounded to the nearest (halves away from zero), `d` above zero.
fn div_round(n: i128, d: i128) -> i128 {
    if n >= 0 { (n + d / 2) / d } else { -((-n + d / 2) / d) }
}

/// `n` as an `i64`: the nearest it holds, for a time or frame too far off to be one.
fn nearest(n: i128) -> i64 {
    n.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// Frame `pts`'s time in 100 ns units, at `fps_num` / `fps_den` frames a second.
fn frame_time(pts: i64, fps_num: u32, fps_den: u32) -> i64 {
    nearest(div_round(i128::from(pts) * UNITS * i128::from(fps_den), i128::from(fps_num.max(1))))
}

/// Frame `pts`'s time and how long it's shown (100 ns units): until the frame after it.
fn frame_span(pts: i64, fps_num: u32, fps_den: u32) -> (i64, i64) {
    let time = frame_time(pts, fps_num, fps_den);
    (time, frame_time(pts.saturating_add(1), fps_num, fps_den).saturating_sub(time))
}

/// The frame shown at `time` (100 ns units): the nearest.
fn frame_at(time: i64, fps_num: u32, fps_den: u32) -> i64 {
    nearest(div_round(i128::from(time) * i128::from(fps_num), UNITS * i128::from(fps_den.max(1))))
}

/// The frame an encoded sample is of: the one its time says, or the one after the last when it has no time.
fn frame_of(time: Option<i64>, last: i64, fps_num: u32, fps_den: u32) -> i64 {
    time.map_or(last.saturating_add(1), |time| frame_at(time, fps_num, fps_den))
}

/// The time of the sound's `frame`th sample a channel, in 100 ns units, at `rate` samples a second.
fn sound_time(frame: usize, rate: u32) -> i64 {
    nearest(div_round(frame as i128 * UNITS, i128::from(rate.max(1))))
}

/// How often an encoder may say its output's type changed with no frame between, before it's an error.
const MOST_CHANGES: u32 = 8;

/// An encoder's output changes in a row, counted so one that says so time after time is refused rather than asked
/// for ever.
#[derive(Default)]
struct Changes(u32);

impl Changes {
    /// Its output changed again: an error once that's too often with no frame between.
    fn changed(&mut self) -> Result<(), CodecError> {
        self.0 += 1;
        if self.0 > MOST_CHANGES { Err(CodecError::Decode(String::from("The encoder kept changing its output without giving a frame."))) } else { Ok(()) }
    }

    /// It gave a frame.
    fn frame(&mut self) {
        self.0 = 0;
    }
}

/// Samples a channel before the sound's own, from the encoder's first frame's time (100 ns units): what's before
/// zero, when the encoder says it primed that way; else none, as Microsoft's encoder is reported to put none.
fn priming(first_time: Option<i64>, rate: u32) -> u32 {
    match first_time {
        Some(time) if time < 0 => div_round(-i128::from(time) * i128::from(rate), UNITS).min(i128::from(u32::MAX)) as u32,
        _ => 0,
    }
}

/// The bytes a second Microsoft's AAC encoder takes nearest `bit_rate` (bits a second, all channels): 12 000,
/// 16 000, 20 000 or 24 000, six times as many for 5.1 (its documentation's "AAC Encoder"); halfway, the higher.
fn aac_byte_rate(bit_rate: u32, channels: u16) -> u32 {
    let times = if channels == 6 { 6 } else { 1 };
    let wanted = i64::from(bit_rate / 8);
    [24_000, 20_000, 16_000, 12_000].into_iter().map(|rate| rate * times).min_by_key(|&rate| (i64::from(rate) - wanted).abs()).unwrap_or(12_000)
}

/// The AudioSpecificConfig in an AAC type's `MF_MT_USER_DATA`: what follows HEAACWAVEINFO's 12 bytes after its
/// WAVEFORMATEX (mmreg.h), when there's any.
fn audio_specific_config(user_data: &[u8]) -> Option<&[u8]> {
    user_data.get(12..).filter(|config| !config.is_empty())
}

/// Samples from -1 to 1 as 16-bit PCM, little-endian, those outside clamped.
fn pcm16(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes()).collect()
}

/// Two 32-bit numbers as Media Foundation packs them into one attribute (a size, a ratio): the first high.
fn pair(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

/// VT_UI4 and VT_BOOL (wtypes.h), and VARIANT_TRUE.
const VT_UI4: u16 = 19;
const VT_BOOL: u16 = 11;
const VARIANT_TRUE: i16 = -1;

/// A VARIANT (oaidl.h), as ICodecAPI takes its values: its type, three reserved words, then its value in a union of
/// two pointers' size (a BRECORD's), which makes it 24 bytes on 64-bit Windows and 16 on 32-bit.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Variant {
    vt: u16,
    reserved: [u16; 3],
    value: [usize; 2],
}

impl Variant {
    /// A ULONG.
    fn ui4(value: u32) -> Variant {
        Variant { vt: VT_UI4, reserved: [0; 3], value: [value as usize, 0] }
    }

    /// A VARIANT_BOOL.
    fn boolean(value: bool) -> Variant {
        Variant { vt: VT_BOOL, reserved: [0; 3], value: [if value { VARIANT_TRUE as u16 as usize } else { 0 }, 0] }
    }
}

/// An encoder refusing its setup: `what`, and what it said.
fn refused(what: &str, hr: i32) -> CodecError {
    CodecError::Setup(format!("{what} (HRESULT {:#010x}).", hr as u32))
}

#[cfg(windows)]
mod mf {
    use super::{Changes, Variant, aac_byte_rate, audio_specific_config, frame_of, frame_span, pair, pcm16, priming, refused, sound_time};
    use crate::encode::{AudioSettings, EncodedSound, Packer, VideoSettings};
    use crate::media_foundation::{
        ActivateVtbl, AttributesVtbl, BufferVtbl, CLSCTX_INPROC_SERVER, CodecApiVtbl, Com, EventGeneratorVtbl, FORMAT_AAC, FORMAT_H264, FORMAT_NV12, Guid, HResult, IID_MF_TRANSFORM, MEDIA_TYPE_AUDIO, MEDIA_TYPE_VIDEO, MF_E_NOTACCEPTING,
        MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
        MF_MT_USER_DATA, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_VERSION, MFSTARTUP_LITE, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
        MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MediaEventVtbl, OutputDataBuffer, OutputStreamInfo, SYSTEM, SampleVtbl, TransformVtbl, Unknown, check, empty_sample, failed, get_guid, get_u32, media, media_type, set_guid, set_u32,
    };
    use crate::{CodecError, nal};
    use std::ffi::c_void;

    // The encoders (wmcodecdsp.h), the interfaces asked for (mfobjects.h's IMFMediaEventGenerator, strmif.h's
    // ICodecAPI), and the category the GPUs' encoders are registered in (mfapi.h)
    const CLSID_H264_ENCODER: Guid = Guid(0x6ca50344, 0x051a, 0x4ded, [0x97, 0x79, 0xa4, 0x33, 0x05, 0x16, 0x5e, 0x35]);
    const CLSID_AAC_ENCODER: Guid = Guid(0x93af0c51, 0x2275, 0x45d2, [0xa3, 0x5b, 0xf2, 0xba, 0x21, 0xca, 0xed, 0x00]);
    const IID_MF_MEDIA_EVENT_GENERATOR: Guid = Guid(0x2cd0bd52, 0xbcd5, 0x4b89, [0xb6, 0x2c, 0xea, 0xdc, 0x0c, 0x03, 0x1e, 0x7d]);
    const IID_CODEC_API: Guid = Guid(0x901db4c7, 0x31ce, 0x41a2, [0x85, 0xdc, 0x8f, 0xa0, 0xbf, 0x41, 0xb8, 0xda]);
    const MFT_CATEGORY_VIDEO_ENCODER: Guid = Guid(0xf79eac7d, 0xe545, 0x4387, [0xbd, 0xee, 0xd6, 0x47, 0xd7, 0xbd, 0xe4, 0x2a]);

    // An MFT's attributes (mftransform.h)
    const MF_TRANSFORM_ASYNC: Guid = Guid(0xf81a699a, 0x649a, 0x497d, [0x8c, 0x73, 0x29, 0xf8, 0xfe, 0xd6, 0xad, 0x7a]);
    const MF_TRANSFORM_ASYNC_UNLOCK: Guid = Guid(0xe5666d6b, 0x3422, 0x4eb6, [0xa4, 0x21, 0xda, 0x7d, 0xb1, 0xf8, 0xe2, 0x07]);
    const MFT_FRIENDLY_NAME: Guid = Guid(0x314ffbae, 0x5b41, 0x4c95, [0x9c, 0x19, 0x4e, 0x7d, 0x58, 0x6f, 0xac, 0xe3]);

    // Media types' attributes (mfapi.h)
    const MF_MT_FRAME_RATE: Guid = Guid(0xc459a2e8, 0x3d2c, 0x4e44, [0xb1, 0x32, 0xfe, 0xe5, 0x15, 0x6c, 0x7b, 0xb0]);
    const MF_MT_AVG_BITRATE: Guid = Guid(0x20332624, 0xfb0d, 0x4d9e, [0xbd, 0x0d, 0xcb, 0xf6, 0x78, 0x6c, 0x10, 0x2e]);
    const MF_MT_INTERLACE_MODE: Guid = Guid(0xe2724bb8, 0xe676, 0x4806, [0xb4, 0xb2, 0xa8, 0xd6, 0xef, 0xb4, 0x4c, 0xcd]);
    const MF_MT_MPEG2_PROFILE: Guid = Guid(0xad76a80b, 0x2d5c, 0x4e0b, [0xb3, 0x75, 0x64, 0xe5, 0x20, 0x13, 0x70, 0x36]);
    const MF_MT_PIXEL_ASPECT_RATIO: Guid = Guid(0xc6376a1e, 0x8d0a, 0x4027, [0xbe, 0x45, 0x6d, 0x9a, 0x0a, 0xd3, 0x9b, 0xb6]);
    const MF_MT_VIDEO_PRIMARIES: Guid = Guid(0xdbfbe4d7, 0x0740, 0x4ee0, [0x81, 0x92, 0x85, 0x0a, 0xb0, 0xe2, 0x19, 0x35]);
    const MF_MT_TRANSFER_FUNCTION: Guid = Guid(0x5fb0fce9, 0xbe5c, 0x4935, [0xa8, 0x11, 0xec, 0x83, 0x8f, 0x8e, 0xed, 0x93]);
    const MF_MT_MPEG_SEQUENCE_HEADER: Guid = Guid(0x3c036de7, 0x3ad0, 0x4c9e, [0x92, 0x16, 0xee, 0x6d, 0x6a, 0xc2, 0x1c, 0xb3]);
    const MF_MT_AUDIO_AVG_BYTES_PER_SECOND: Guid = Guid(0x1aab75c8, 0xcfef, 0x451c, [0xab, 0x95, 0xac, 0x03, 0x4b, 0x8e, 0x17, 0x31]);
    const MF_MT_AUDIO_BLOCK_ALIGNMENT: Guid = Guid(0x322de230, 0x9eeb, 0x43bd, [0xab, 0x7a, 0xff, 0x41, 0x22, 0x51, 0x54, 0x1d]);
    const MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION: Guid = Guid(0x7632f0e6, 0x9538, 0x4d61, [0xac, 0xda, 0xea, 0x29, 0xc8, 0xc1, 0x44, 0x56]);

    // Encoders' settings through ICodecAPI (codecapi.h)
    const CODECAPI_RATE_CONTROL_MODE: Guid = Guid(0x1c0608e9, 0x370c, 0x4710, [0x8a, 0x58, 0xcb, 0x61, 0x81, 0xc4, 0x24, 0x23]);
    const CODECAPI_MEAN_BIT_RATE: Guid = Guid(0xf7222374, 0x2144, 0x4815, [0xb5, 0x50, 0xa3, 0x7f, 0x8e, 0x12, 0xee, 0x52]);
    const CODECAPI_MAX_BIT_RATE: Guid = Guid(0x9651eae4, 0x39b9, 0x4ebf, [0x85, 0xef, 0xd7, 0xf4, 0x44, 0xec, 0x74, 0x65]);
    const CODECAPI_GOP_SIZE: Guid = Guid(0x95f31b26, 0x95a4, 0x41aa, [0x93, 0x03, 0x24, 0x6a, 0x7f, 0xc6, 0xee, 0xf1]);
    const CODECAPI_B_PICTURE_COUNT: Guid = Guid(0x8d390aac, 0xdc5c, 0x4200, [0xb5, 0x7f, 0x81, 0x4d, 0x04, 0xba, 0xba, 0xb2]);
    const CODECAPI_LOW_LATENCY_MODE: Guid = Guid(0x9c27891a, 0xed7a, 0x40e1, [0x88, 0xe8, 0xb2, 0x27, 0x27, 0xa0, 0x24, 0xee]);
    const CODECAPI_CABAC_ENABLE: Guid = Guid(0xee6cad62, 0xd305, 0x4248, [0xa5, 0x0e, 0xe1, 0xb2, 0x55, 0xf7, 0xca, 0xf8]);
    /// eAVEncCommonRateControlMode_CBR and _PeakConstrainedVBR (codecapi.h).
    const RATE_CONTROL_CBR: u32 = 0;
    const RATE_CONTROL_PEAK_CONSTRAINED_VBR: u32 = 1;

    /// MFAudioFormat_PCM (WAVE_FORMAT_PCM).
    const FORMAT_PCM: Guid = media(0x0001);
    /// MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransFunc_709, MFVideoTransferMatrix_BT709 and
    /// MFNominalRange_16_235 (mfobjects.h); eAVEncH264VProfile_High and _Main (codecapi.h).
    const PROGRESSIVE: u32 = 2;
    const PRIMARIES_BT709: u32 = 2;
    const TRANSFER_709: u32 = 5;
    const MATRIX_BT709: u32 = 1;
    const RANGE_16_235: u32 = 2;
    const PROFILE_HIGH: u32 = 100;
    const PROFILE_MAIN: u32 = 77;
    /// AAC Profile L2, MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION's default.
    const AAC_PROFILE_L2: u32 = 0x29;

    /// MFT_ENUM_FLAG_HARDWARE and _SORTANDFILTER (mfapi.h).
    const ENUM_HARDWARE: u32 = 0x4;
    const ENUM_SORT_AND_FILTER: u32 = 0x40;
    /// MFT_MESSAGE_NOTIFY_END_STREAMING and _END_OF_STREAM (mftransform.h).
    const MFT_MESSAGE_NOTIFY_END_STREAMING: u32 = 0x1000_0001;
    const MFT_MESSAGE_NOTIFY_END_OF_STREAM: u32 = 0x1000_0002;
    /// METransformNeedInput, METransformHaveOutput and METransformDrainComplete (mfobjects.h's MediaEventType).
    const NEED_INPUT: u32 = 601;
    const HAVE_OUTPUT: u32 = 602;
    const DRAIN_COMPLETE: u32 = 603;
    /// MF_EVENT_FLAG_NO_WAIT (mfobjects.h), and MF_E_NO_EVENTS_AVAILABLE (mferror.h).
    const NO_WAIT: u32 = 1;
    const MF_E_NO_EVENTS_AVAILABLE: HResult = 0xC00D_3E80_u32 as i32;

    /// MFT_REGISTER_TYPE_INFO (mfobjects.h).
    #[repr(C)]
    struct TypeInfo {
        major: Guid,
        subtype: Guid,
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoIncrementMTAUsage(cookie: *mut *mut c_void) -> HResult;
        fn CoDecrementMTAUsage(cookie: *mut c_void) -> HResult;
        fn CoTaskMemFree(memory: *mut c_void);
    }

    #[link(name = "mfplat")]
    unsafe extern "system" {
        fn MFTEnumEx(category: Guid, flags: u32, input: *const TypeInfo, output: *const TypeInfo, found: *mut *mut *mut c_void, count: *mut u32) -> HResult;
    }

    /// COM's multithreaded apartment and Media Foundation, kept going for as long as an encoder lives: the apartment by
    /// its usage count rather than a thread's `CoInitializeEx`, so the encoder can be moved between threads and dropped
    /// on any (each thread without COM of its own is then in the apartment).
    struct Running {
        cookie: *mut c_void,
    }

    impl Running {
        fn new() -> Result<Running, CodecError> {
            let mut cookie = std::ptr::null_mut();
            // SAFETY: the apartment's usage and Media Foundation are each given back once for each start that
            // succeeded: here when Media Foundation won't start, else in drop.
            unsafe {
                let hr = CoIncrementMTAUsage(&mut cookie);
                if hr < 0 {
                    return Err(CodecError::Missing(format!("COM couldn't start (HRESULT {:#010x}).", hr as u32)));
                }
                let hr = (SYSTEM.mf_startup)(MF_VERSION, MFSTARTUP_LITE);
                if hr < 0 {
                    CoDecrementMTAUsage(cookie);
                    return Err(CodecError::Missing(format!("Media Foundation couldn't start (HRESULT {:#010x}): Windows N needs its Media Feature Pack.", hr as u32)));
                }
            }
            Ok(Running { cookie })
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            // SAFETY: balances the MFStartup and CoIncrementMTAUsage that made this.
            unsafe {
                (SYSTEM.mf_shutdown)();
                CoDecrementMTAUsage(self.cookie);
            }
        }
    }

    /// An attribute's blob (an output type's sequence header or user data).
    fn get_blob(t: &Com, key: &Guid) -> Option<Vec<u8>> {
        let mut size = 0;
        // SAFETY: `t` starts with IMFAttributes; the blob is copied into a buffer of the size it gave.
        unsafe {
            if (t.vtbl::<AttributesVtbl>().get_blob_size)(t.0, key, &mut size) < 0 {
                return None;
            }
            let mut blob = vec![0u8; size as usize];
            let mut got = 0;
            if (t.vtbl::<AttributesVtbl>().get_blob)(t.0, key, blob.as_mut_ptr(), size, &mut got) < 0 {
                return None;
            }
            blob.truncate(got as usize);
            Some(blob)
        }
    }

    fn set_u64(t: &Com, key: &Guid, value: u64) -> Result<(), CodecError> {
        // SAFETY: `t` starts with IMFAttributes.
        check("Setting a media type", unsafe { (t.vtbl::<AttributesVtbl>().set_uint64)(t.0, key, value) })
    }

    /// An attribute's string (an MFT's friendly name).
    fn get_string(t: &Com, key: &Guid) -> Option<String> {
        let mut length = 0;
        // SAFETY: `t` starts with IMFAttributes; the string is copied into a buffer of its length and its null.
        unsafe {
            if (t.vtbl::<AttributesVtbl>().get_string_length)(t.0, key, &mut length) < 0 {
                return None;
            }
            let mut wide = vec![0u16; length as usize + 1];
            let mut got = 0;
            if (t.vtbl::<AttributesVtbl>().get_string)(t.0, key, wide.as_mut_ptr(), length + 1, &mut got) < 0 {
                return None;
            }
            Some(String::from_utf16_lossy(&wide[..(got.min(length)) as usize]))
        }
    }

    /// The object's interface `iid`, when it has it.
    fn query(object: &Com, iid: &Guid) -> Option<Com> {
        let mut out = Com::null();
        // SAFETY: every COM object starts with IUnknown; the interface given is released with `out`.
        let hr = unsafe { (object.vtbl::<Unknown>().query_interface)(object.0, iid, &mut out.0) };
        (hr >= 0 && !out.0.is_null()).then_some(out)
    }

    /// A sample holding `data`, at `time` for `duration` (100 ns units).
    fn filled_sample(data: &[u8], time: i64, duration: i64) -> Result<Com, CodecError> {
        let length = u32::try_from(data.len()).map_err(|_| CodecError::Setup(String::from("A picture or sound is too large to encode.")))?;
        let sample = empty_sample(&SYSTEM, length.max(1))?;
        // SAFETY: the sample has one buffer of at least `length` bytes, locked while it's written and its length set.
        unsafe {
            let mut buffer = Com::null();
            check("Filling a sample", (sample.vtbl::<SampleVtbl>().convert_to_contiguous_buffer)(sample.0, &mut buffer.0))?;
            let mut at = std::ptr::null_mut();
            check("Filling a sample", (buffer.vtbl::<BufferVtbl>().lock)(buffer.0, &mut at, std::ptr::null_mut(), std::ptr::null_mut()))?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), at, data.len());
            check("Filling a sample", (buffer.vtbl::<BufferVtbl>().unlock)(buffer.0))?;
            check("Filling a sample", (buffer.vtbl::<BufferVtbl>().set_current_length)(buffer.0, length))?;
            check("Timing a sample", (sample.vtbl::<SampleVtbl>().set_sample_time)(sample.0, time))?;
            check("Timing a sample", (sample.vtbl::<SampleVtbl>().set_sample_duration)(sample.0, duration))?;
        }
        Ok(sample)
    }

    /// A sample's time (when it has one) and bytes.
    fn sample_contents(sample: &Com) -> Result<(Option<i64>, Vec<u8>), CodecError> {
        // SAFETY: the sample is the encoder's output; its buffer is locked while it's copied.
        unsafe {
            let mut time = 0;
            let timed = (sample.vtbl::<SampleVtbl>().get_sample_time)(sample.0, &mut time) >= 0;
            let mut buffer = Com::null();
            check("Reading what was encoded", (sample.vtbl::<SampleVtbl>().convert_to_contiguous_buffer)(sample.0, &mut buffer.0))?;
            let (mut at, mut length) = (std::ptr::null_mut(), 0u32);
            check("Reading what was encoded", (buffer.vtbl::<BufferVtbl>().lock)(buffer.0, &mut at, std::ptr::null_mut(), &mut length))?;
            let bytes = if at.is_null() { Vec::new() } else { std::slice::from_raw_parts(at, length as usize).to_vec() };
            (buffer.vtbl::<BufferVtbl>().unlock)(buffer.0);
            Ok((timed.then_some(time), bytes))
        }
    }

    /// What an encoder gave when asked for output.
    enum Output {
        Sample(Com),
        /// Nothing ready: it needs more input.
        NeedMore,
        /// Its output's type changed, to be set again before it's asked again.
        Changed,
    }

    /// An encoder MFT and its streams' numbers.
    struct Mft {
        com: Com,
        input: u32,
        output: u32,
    }

    impl Mft {
        fn vtbl(&self) -> &TransformVtbl {
            // SAFETY: `com` is an IMFTransform.
            unsafe { self.com.vtbl::<TransformVtbl>() }
        }

        /// Reads its streams' numbers, which stay 0 and 0 when it says they're fixed (E_NOTIMPL), as most do.
        fn read_ids(&mut self) {
            let (mut input, mut output) = (0, 0);
            // SAFETY: one number of each is asked for, into the two given.
            if unsafe { (self.vtbl().get_stream_ids)(self.com.0, 1, &mut input, 1, &mut output) } >= 0 {
                (self.input, self.output) = (input, output);
            }
        }

        /// Its attributes, when it has them.
        fn attributes(&self) -> Option<Com> {
            let mut out = Com::null();
            // SAFETY: the MFT gives its attribute store, released with `out`.
            let hr = unsafe { (self.vtbl().get_attributes)(self.com.0, &mut out.0) };
            (hr >= 0 && !out.0.is_null()).then_some(out)
        }

        /// Sends a message, with its input stream's number (which the messages that take a parameter want).
        fn message(&self, message: u32) -> Result<(), CodecError> {
            // SAFETY: a message the MFT takes, with its input stream's number.
            check("Telling the encoder", unsafe { (self.vtbl().process_message)(self.com.0, message, self.input as usize) })
        }

        fn set_output(&self, t: &Com) -> HResult {
            // SAFETY: the type is a media type made for this encoder, or one it offered.
            unsafe { (self.vtbl().set_output_type)(self.com.0, self.output, t.0, 0) }
        }

        fn set_input(&self, t: &Com) -> HResult {
            // SAFETY: as above.
            unsafe { (self.vtbl().set_input_type)(self.com.0, self.input, t.0, 0) }
        }

        /// The input type it offers `index`th, when it offers so many.
        fn input_offered(&self, index: u32) -> Option<Com> {
            let mut t = Com::null();
            // SAFETY: the MFT gives a new media type, released with `t`.
            let hr = unsafe { (self.vtbl().get_input_available_type)(self.com.0, self.input, index, &mut t.0) };
            (hr >= 0 && !t.0.is_null()).then_some(t)
        }

        /// The output type set.
        fn output_type(&self) -> Result<Com, CodecError> {
            let mut t = Com::null();
            // SAFETY: the MFT gives its output type, released with `t`.
            check("Reading the encoder's output", unsafe { (self.vtbl().get_output_current_type)(self.com.0, self.output, &mut t.0) })?;
            if t.0.is_null() {
                return Err(CodecError::Decode(String::from("Windows' encoder said it gave its output's type, and gave none.")));
            }
            Ok(t)
        }

        /// Sets the output type it offers first, after its output changed (as an encoder expects).
        fn renegotiate(&self) -> Result<(), CodecError> {
            let mut t = Com::null();
            // SAFETY: the MFT gives its first output type, released with `t`.
            check("Reading the encoder's changed output", unsafe { (self.vtbl().get_output_available_type)(self.com.0, self.output, 0, &mut t.0) })?;
            if t.0.is_null() {
                return Err(CodecError::Decode(String::from("Windows' encoder said its output changed, and offered none.")));
            }
            check("Setting the encoder's changed output", self.set_output(&t))
        }

        /// Gives it a sample.
        fn input(&self, sample: &Com) -> HResult {
            // SAFETY: the sample is one made here; the MFT takes its own reference when it keeps it.
            unsafe { (self.vtbl().process_input)(self.com.0, self.input, sample.0, 0) }
        }

        /// Asks it for what it has ready: in a sample of its own where it gives them, else one made here of the size
        /// it asks for (`fallback` bytes when it asks for none).
        fn output(&self, fallback: u32) -> Result<Output, CodecError> {
            let mut info = OutputStreamInfo { flags: 0, size: 0, alignment: 0 };
            // SAFETY: the MFT fills in its output stream's info.
            check("Reading the encoder's output", unsafe { (self.vtbl().get_output_stream_info)(self.com.0, self.output, &mut info) })?;
            let provides = info.flags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES) != 0;
            let given = if provides { Com::null() } else { empty_sample(&SYSTEM, if info.size > 0 { info.size } else { fallback.max(1) })? };
            let mut buffer = OutputDataBuffer { stream_id: self.output, sample: given.0, status: 0, events: std::ptr::null_mut() };
            let mut status = 0;
            // SAFETY: one output buffer, its sample made here or left for the MFT to give (then the caller's reference).
            let hr = unsafe { (self.vtbl().process_output)(self.com.0, 0, 1, &mut buffer, &mut status) };
            drop(Com(buffer.events));
            // (A sample the MFT gave is the caller's to release; the one made here is held by `given`)
            let theirs = if provides { Com(buffer.sample) } else { Com::null() };
            match hr {
                MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Output::NeedMore),
                MF_E_TRANSFORM_STREAM_CHANGE => Ok(Output::Changed),
                _ => {
                    check("Encoding", hr)?;
                    let sample = if provides { theirs } else { given };
                    if sample.0.is_null() {
                        return Err(CodecError::Decode(String::from("Windows' encoder said it gave a frame, and gave none.")));
                    }
                    Ok(Output::Sample(sample))
                }
            }
        }
    }

    /// An IMFActivate whose MFT was activated, shut down (as the one activating it must) when dropped.
    struct Activated(Com);

    impl Drop for Activated {
        fn drop(&mut self) {
            if !self.0.0.is_null() {
                // SAFETY: `self.0` is an IMFActivate; it's released after, by its Com.
                unsafe { (self.0.vtbl::<ActivateVtbl>().shutdown_object)(self.0.0) };
            }
        }
    }

    /// The GPUs' H.264 encoders that take NV12, best first, as Media Foundation sorts them.
    fn hardware_encoders() -> Vec<Com> {
        let input = TypeInfo { major: MEDIA_TYPE_VIDEO, subtype: FORMAT_NV12 };
        let output = TypeInfo { major: MEDIA_TYPE_VIDEO, subtype: FORMAT_H264 };
        let (mut list, mut count) = (std::ptr::null_mut::<*mut c_void>(), 0u32);
        // SAFETY: MFTEnumEx gives an array of `count` IMFActivates (a reference to each now held here), the array
        // allocated by CoTaskMemAlloc and freed here.
        unsafe {
            if MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, ENUM_HARDWARE | ENUM_SORT_AND_FILTER, &input, &output, &mut list, &mut count) < 0 || list.is_null() {
                return Vec::new();
            }
            let found = (0..count as usize).map(|i| Com(*list.add(i))).filter(|a| !a.0.is_null()).collect();
            CoTaskMemFree(list.cast());
            found
        }
    }

    /// An H.264 encoder. (Its fields are dropped in order: the events and the MFT released, then the activation shut
    /// down, then Media Foundation stopped.)
    pub struct Video {
        /// The encoder's events, when it's asynchronous (null when it isn't).
        events: Com,
        mft: Mft,
        /// What activated it, for a GPU's encoder (null for Microsoft's).
        activate: Activated,
        _running: Running,
        settings: VideoSettings,
        name: String,
        hardware: bool,
        /// Inputs the asynchronous encoder has asked for and not been given.
        need_input: u32,
        drained: bool,
        /// The output type's parameter sets (Annex B), not yet given to the packer.
        header: Option<Vec<u8>>,
        /// Whether parameter sets have been given, or a frame has come out (which carries them when the type doesn't).
        header_given: bool,
        last_pts: i64,
    }

    // SAFETY: the encoder is used by one thread at a time (each call takes it mutably), Media Foundation's MFTs are
    // free-threaded, and COM's apartment is kept by its usage count rather than by the thread that made the encoder
    // (`Running`), so it may be moved to and dropped on another thread.
    unsafe impl Send for Video {}

    impl Drop for Video {
        fn drop(&mut self) {
            if !self.mft.com.0.is_null() {
                let _ = self.mft.message(MFT_MESSAGE_NOTIFY_END_STREAMING);
            }
        }
    }

    impl Video {
        pub fn open(settings: &VideoSettings) -> Result<Video, CodecError> {
            // (Kept going while the GPUs' encoders are tried, so Media Foundation isn't stopped and started for each)
            let _running = Running::new()?;
            for activate in hardware_encoders() {
                let name = get_string(&activate, &MFT_FRIENDLY_NAME).unwrap_or_else(|| String::from("GPU H.264 encoder"));
                if let Ok(video) = Video::activated(activate, &name, settings) {
                    return Ok(video);
                }
            }
            Video::software(settings)
        }

        /// The GPU's encoder `activate` makes, set up.
        fn activated(activate: Com, name: &str, settings: &VideoSettings) -> Result<Video, CodecError> {
            let mut video = Video::new(Running::new()?, Activated(activate), name, true, settings);
            let activate = &video.activate.0;
            // SAFETY: the activation gives its IMFTransform, released with the encoder.
            check("Starting the GPU's encoder", unsafe { (activate.vtbl::<ActivateVtbl>().activate_object)(activate.0, &IID_MF_TRANSFORM, &mut video.mft.com.0) })?;
            if video.mft.com.0.is_null() {
                return Err(CodecError::Setup(format!("{} gave no encoder.", video.name)));
            }
            video.configure()?;
            Ok(video)
        }

        /// Microsoft's encoder, on the CPU, set up.
        fn software(settings: &VideoSettings) -> Result<Video, CodecError> {
            let mut video = Video::new(Running::new()?, Activated(Com::null()), "H264 Encoder MFT", false, settings);
            // SAFETY: CoCreateInstance gives the encoder's IMFTransform, released with the encoder.
            let hr = unsafe { (SYSTEM.co_create_instance)(&CLSID_H264_ENCODER, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &IID_MF_TRANSFORM, &mut video.mft.com.0) };
            if hr < 0 || video.mft.com.0.is_null() {
                return Err(CodecError::Missing(format!("Windows' H.264 encoder isn't installed (HRESULT {:#010x}): Windows N needs its Media Feature Pack.", hr as u32)));
            }
            video.configure()?;
            Ok(video)
        }

        fn new(running: Running, activate: Activated, name: &str, hardware: bool, settings: &VideoSettings) -> Video {
            Video {
                events: Com::null(),
                mft: Mft { com: Com::null(), input: 0, output: 0 },
                activate,
                _running: running,
                settings: *settings,
                name: format!("Media Foundation: {name}"),
                hardware,
                need_input: 0,
                drained: false,
                header: None,
                header_given: false,
                last_pts: -1,
            }
        }

        /// Unlocks the encoder when it's asynchronous, sets it up through ICodecAPI where it takes that, sets its
        /// types (the output's first), and starts it.
        fn configure(&mut self) -> Result<(), CodecError> {
            let s = self.settings;
            let name = self.name.clone();
            let what = move || format!("{name} won't encode {}x{} at {:.2} frames a second", s.width, s.height, f64::from(s.fps_num) / f64::from(s.fps_den));
            if let Some(attributes) = self.mft.attributes()
                && get_u32(&attributes, &MF_TRANSFORM_ASYNC) == Some(1)
            {
                set_u32(&attributes, &MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                self.events = query(&self.mft.com, &IID_MF_MEDIA_EVENT_GENERATOR).ok_or_else(|| CodecError::Setup(format!("{} gives no events.", self.name)))?;
            }
            self.mft.read_ids();
            if let Some(codec) = query(&self.mft.com, &IID_CODEC_API) {
                // (Each is the encoder's to take or not: the media types say what matters as well)
                let set = |key: &Guid, value: Variant| {
                    let mut value = value;
                    // SAFETY: `codec` is an ICodecAPI; the VARIANT is read during the call.
                    unsafe { (codec.vtbl::<CodecApiVtbl>().set_value)(codec.0, key, (&raw mut value).cast()) >= 0 }
                };
                let peak = u32::try_from(u64::from(s.bit_rate) * 3 / 2).unwrap_or(u32::MAX);
                if !(set(&CODECAPI_RATE_CONTROL_MODE, Variant::ui4(RATE_CONTROL_PEAK_CONSTRAINED_VBR)) && set(&CODECAPI_MAX_BIT_RATE, Variant::ui4(peak))) {
                    set(&CODECAPI_RATE_CONTROL_MODE, Variant::ui4(RATE_CONTROL_CBR));
                }
                set(&CODECAPI_MEAN_BIT_RATE, Variant::ui4(s.bit_rate));
                set(&CODECAPI_GOP_SIZE, Variant::ui4(s.key_interval));
                set(&CODECAPI_B_PICTURE_COUNT, Variant::ui4(0));
                set(&CODECAPI_LOW_LATENCY_MODE, Variant::boolean(true));
                set(&CODECAPI_CABAC_ENABLE, Variant::boolean(true));
            }
            // The output first (High profile, or Main where it has no High), then the input
            let mut hr = 0;
            for profile in [PROFILE_HIGH, PROFILE_MAIN] {
                hr = self.mft.set_output(&self.output_type(profile)?);
                if hr >= 0 {
                    break;
                }
            }
            if hr < 0 {
                return Err(refused(&what(), hr));
            }
            let hr = self.mft.set_input(&self.input_type(None)?);
            if hr < 0 {
                // (Some take only a type of their own making: the NV12 one it offers, given the picture's size)
                let offered = (0..64).map_while(|i| self.mft.input_offered(i)).find(|t| get_guid(t, &MF_MT_SUBTYPE) == Some(FORMAT_NV12));
                let Some(offered) = offered else { return Err(refused(&what(), hr)) };
                let hr = self.mft.set_input(&self.input_type(Some(offered))?);
                if hr < 0 {
                    return Err(refused(&what(), hr));
                }
            }
            self.read_header();
            self.mft.message(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING)?;
            self.mft.message(MFT_MESSAGE_NOTIFY_START_OF_STREAM)
        }

        /// The output type: H.264 in `profile` at the settings' size, rate and bit rate, BT.709 in limited range.
        fn output_type(&self, profile: u32) -> Result<Com, CodecError> {
            let s = self.settings;
            media_type(&SYSTEM, |t| {
                set_guid(t, &MF_MT_MAJOR_TYPE, &MEDIA_TYPE_VIDEO)?;
                set_guid(t, &MF_MT_SUBTYPE, &FORMAT_H264)?;
                set_u32(t, &MF_MT_AVG_BITRATE, s.bit_rate)?;
                set_u32(t, &MF_MT_MPEG2_PROFILE, profile)?;
                picture(t, &s)
            })
        }

        /// The input type: NV12 at the settings' size and rate (on `offered`, the encoder's own, when given).
        fn input_type(&self, offered: Option<Com>) -> Result<Com, CodecError> {
            let s = self.settings;
            let fill = |t: &Com| {
                set_guid(t, &MF_MT_MAJOR_TYPE, &MEDIA_TYPE_VIDEO)?;
                set_guid(t, &MF_MT_SUBTYPE, &FORMAT_NV12)?;
                picture(t, &s)
            };
            match offered {
                Some(t) => fill(&t).map(|()| t),
                None => media_type(&SYSTEM, fill),
            }
        }

        /// Reads the output type's parameter sets, to be given before the next frame.
        fn read_header(&mut self) {
            if let Ok(t) = self.mft.output_type() {
                self.header = get_blob(&t, &MF_MT_MPEG_SEQUENCE_HEADER).filter(|h| !h.is_empty());
            }
        }

        /// Gives the packer the parameter sets read, if any.
        fn give_header(&mut self, out: &mut Packer) {
            if let Some(header) = self.header.take() {
                out.parameter_sets(nal::annex_b(&header));
                self.header_given = true;
            }
        }

        pub fn name(&self) -> &str {
            &self.name
        }

        pub fn hardware(&self) -> bool {
            self.hardware
        }

        pub fn encode(&mut self, nv12: &[u8], pts: i64, out: &mut Packer) -> Result<(), CodecError> {
            self.give_header(out);
            let (time, duration) = frame_span(pts, self.settings.fps_num, self.settings.fps_den);
            let sample = filled_sample(nv12, time, duration)?;
            if self.events.0.is_null() {
                // Synchronous: given the picture (what it has ready taken first, while it's full), then asked for all
                // it has ready
                let mut tries = 0;
                loop {
                    let hr = self.mft.input(&sample);
                    if hr == MF_E_NOTACCEPTING && tries < 2 {
                        tries += 1;
                        self.take_ready(out)?;
                        continue;
                    }
                    check("Encoding", hr)?;
                    break;
                }
                self.take_ready(out)
            } else {
                // Asynchronous: given the picture once it asks for one (what it has ready taken meanwhile), then what
                // it has ready since, without waiting
                while self.need_input == 0 {
                    self.event(true, out)?;
                }
                check("Encoding", self.mft.input(&sample))?;
                self.need_input -= 1;
                while self.event(false, out)? {}
                Ok(())
            }
        }

        pub fn finish(&mut self, out: &mut Packer) -> Result<(), CodecError> {
            self.mft.message(MFT_MESSAGE_NOTIFY_END_OF_STREAM)?;
            self.mft.message(MFT_MESSAGE_COMMAND_DRAIN)?;
            if self.events.0.is_null() {
                self.take_ready(out)?;
            } else {
                self.drained = false;
                while !self.drained {
                    self.event(true, out)?;
                }
            }
            self.give_header(out);
            Ok(())
        }

        /// Takes the asynchronous encoder's next event (waiting for one when `wait`) and does what it says: whether
        /// there was one.
        fn event(&mut self, wait: bool, out: &mut Packer) -> Result<bool, CodecError> {
            let mut event = Com::null();
            // SAFETY: `events` is the encoder's IMFMediaEventGenerator; the event is released with `event`.
            let hr = unsafe { (self.events.vtbl::<EventGeneratorVtbl>().get_event)(self.events.0, if wait { 0 } else { NO_WAIT }, &mut event.0) };
            if !wait && hr == MF_E_NO_EVENTS_AVAILABLE {
                return Ok(false);
            }
            check("Waiting for the encoder", hr)?;
            let (mut kind, mut status) = (0, 0);
            // SAFETY: the event is an IMFMediaEvent.
            unsafe {
                check("Reading the encoder's event", (event.vtbl::<MediaEventVtbl>().get_type)(event.0, &mut kind))?;
                if (event.vtbl::<MediaEventVtbl>().get_status)(event.0, &mut status) < 0 {
                    status = 0;
                }
            }
            if status < 0 {
                return Err(failed(&format!("Encoding with {}", self.name), status));
            }
            match kind {
                NEED_INPUT => self.need_input += 1,
                HAVE_OUTPUT => {
                    // (After its output changes, it says again when the frame is ready)
                    if let Output::Changed = self.take_one(out)? {
                        self.changed(out)?;
                    }
                }
                DRAIN_COMPLETE => self.drained = true,
                _ => {}
            }
            Ok(true)
        }

        /// Takes everything the synchronous encoder has ready.
        fn take_ready(&mut self, out: &mut Packer) -> Result<(), CodecError> {
            let mut changes = Changes::default();
            loop {
                match self.take_one(out)? {
                    Output::Sample(_) => changes.frame(),
                    Output::NeedMore => return Ok(()),
                    Output::Changed => {
                        changes.changed()?;
                        self.changed(out)?;
                    }
                }
            }
        }

        /// Asks the encoder for a frame, packing what it gives, at the frame its time says (the one after the last,
        /// when it has none).
        fn take_one(&mut self, out: &mut Packer) -> Result<Output, CodecError> {
            let taken = self.mft.output(self.settings.frame_bytes() as u32)?;
            if let Output::Sample(sample) = &taken {
                let (time, bytes) = sample_contents(sample)?;
                let pts = frame_of(time, self.last_pts, self.settings.fps_num, self.settings.fps_den);
                self.last_pts = pts;
                if !self.header_given {
                    // (Some encoders give the type's parameter sets only once the first frame is out)
                    self.read_header();
                    self.give_header(out);
                    self.header_given = true;
                }
                out.annex_b(&bytes, pts);
            }
            Ok(taken)
        }

        /// Its output's type changed: set again, and its parameter sets read again.
        fn changed(&mut self, out: &mut Packer) -> Result<(), CodecError> {
            self.mft.renegotiate()?;
            self.read_header();
            self.give_header(out);
            Ok(())
        }
    }

    /// What the input and output types say of the picture alike: its size, frame rate, square pixels, progressive,
    /// and BT.709 colours in limited range.
    fn picture(t: &Com, s: &VideoSettings) -> Result<(), CodecError> {
        set_u64(t, &MF_MT_FRAME_SIZE, pair(s.width, s.height))?;
        set_u64(t, &MF_MT_FRAME_RATE, pair(s.fps_num, s.fps_den))?;
        set_u64(t, &MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        set_u32(t, &MF_MT_INTERLACE_MODE, PROGRESSIVE)?;
        set_u32(t, &MF_MT_VIDEO_PRIMARIES, PRIMARIES_BT709)?;
        set_u32(t, &MF_MT_TRANSFER_FUNCTION, TRANSFER_709)?;
        set_u32(t, &MF_MT_YUV_MATRIX, MATRIX_BT709)?;
        set_u32(t, &MF_MT_VIDEO_NOMINAL_RANGE, RANGE_16_235)
    }

    /// Encodes sound as AAC-LC with Microsoft's encoder: 16-bit PCM in, at 44.1 or 48 kHz in 1, 2 or 6 channels (all
    /// it takes), each frame out its own packet.
    pub fn encode_aac(settings: &AudioSettings, samples: &[f32]) -> Result<EncodedSound, CodecError> {
        let (rate, channels) = (settings.sample_rate, settings.channels);
        if !matches!(rate, 44_100 | 48_000) || !matches!(channels, 1 | 2 | 6) {
            return Err(CodecError::Setup(format!("Windows' AAC encoder takes sound at 44.1 or 48 kHz in 1, 2 or 6 channels, not {rate} Hz in {channels}.")));
        }
        let _running = Running::new()?;
        let mut mft = Mft { com: Com::null(), input: 0, output: 0 };
        // SAFETY: CoCreateInstance gives the encoder's IMFTransform, released with `mft`.
        let hr = unsafe { (SYSTEM.co_create_instance)(&CLSID_AAC_ENCODER, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &IID_MF_TRANSFORM, &mut mft.com.0) };
        if hr < 0 || mft.com.0.is_null() {
            return Err(CodecError::Missing(format!("Windows' AAC encoder isn't installed (HRESULT {:#010x}): Windows N needs its Media Feature Pack.", hr as u32)));
        }
        mft.read_ids();
        let block = u32::from(channels) * 2;
        let audio = |t: &Com, subtype: &Guid| {
            set_guid(t, &MF_MT_MAJOR_TYPE, &MEDIA_TYPE_AUDIO)?;
            set_guid(t, &MF_MT_SUBTYPE, subtype)?;
            set_u32(t, &MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            set_u32(t, &MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
            set_u32(t, &MF_MT_AUDIO_NUM_CHANNELS, u32::from(channels))
        };
        // (Either type may go first, its documentation says)
        let what = format!("Windows' AAC encoder won't encode {rate} Hz in {channels} channels");
        let input = media_type(&SYSTEM, |t| {
            audio(t, &FORMAT_PCM)?;
            set_u32(t, &MF_MT_AUDIO_BLOCK_ALIGNMENT, block)?;
            set_u32(t, &MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate * block)
        })?;
        let hr = mft.set_input(&input);
        if hr < 0 {
            return Err(refused(&what, hr));
        }
        let output = media_type(&SYSTEM, |t| {
            audio(t, &FORMAT_AAC)?;
            set_u32(t, &MF_MT_AUDIO_AVG_BYTES_PER_SECOND, aac_byte_rate(settings.bit_rate, channels))?;
            set_u32(t, &MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            set_u32(t, &MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, AAC_PROFILE_L2)
        })?;
        let hr = mft.set_output(&output);
        if hr < 0 {
            return Err(refused(&what, hr));
        }
        let user_data = get_blob(&mft.output_type()?, &MF_MT_USER_DATA).unwrap_or_default();
        let config = audio_specific_config(&user_data).ok_or_else(|| CodecError::Setup(String::from("Windows' AAC encoder gave no AudioSpecificConfig.")))?.to_vec();
        mft.message(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING)?;
        mft.message(MFT_MESSAGE_NOTIFY_START_OF_STREAM)?;

        let mut packets = Vec::new();
        let mut first_time = None;
        let mut take = |mft: &Mft| -> Result<(), CodecError> {
            let mut changes = Changes::default();
            loop {
                match mft.output(8192)? {
                    Output::Sample(sample) => {
                        changes.frame();
                        let (time, bytes) = sample_contents(&sample)?;
                        if packets.is_empty() {
                            first_time = time;
                        }
                        packets.push(bytes);
                    }
                    Output::NeedMore => return Ok(()),
                    Output::Changed => {
                        changes.changed()?;
                        mft.renegotiate()?;
                    }
                }
            }
        };
        // Given in pieces of 16 frames' samples, each timed (the encoder refuses samples without a time and a
        // duration)
        let pcm = pcm16(samples);
        let piece = 1024 * 16;
        let frame_bytes = block as usize;
        for (n, chunk) in pcm.chunks(piece * frame_bytes).enumerate() {
            let start = n * piece;
            let time = sound_time(start, rate);
            let sample = filled_sample(chunk, time, sound_time(start + chunk.len() / frame_bytes, rate) - time)?;
            let mut tries = 0;
            loop {
                let hr = mft.input(&sample);
                if hr == MF_E_NOTACCEPTING && tries < 2 {
                    tries += 1;
                    take(&mft)?;
                    continue;
                }
                check("Encoding AAC", hr)?;
                break;
            }
            take(&mft)?;
        }
        mft.message(MFT_MESSAGE_NOTIFY_END_OF_STREAM)?;
        mft.message(MFT_MESSAGE_COMMAND_DRAIN)?;
        take(&mft)?;
        Ok(EncodedSound { config, packets, frame_length: 1024, priming: priming(first_time, rate), sample_rate: rate, channels })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames' times go to 100 ns units and back to the same frames, at whole and NTSC rates, and their durations
    /// add up to the times exactly.
    #[test]
    fn frame_times_go_to_100_ns_and_back() {
        assert_eq!(frame_time(1, 60, 1), 166_667);
        assert_eq!(frame_time(3, 60_000, 1001), 500_500);
        assert_eq!(frame_time(-1, 30, 1), -333_333);
        for (num, den) in [(60, 1), (30, 1), (60_000, 1001), (30_000, 1001), (24_000, 1001), (25, 1), (144, 1)] {
            let mut total = 0;
            for pts in 0..20_000 {
                assert_eq!(frame_at(frame_time(pts, num, den), num, den), pts, "{num}/{den} frame {pts}");
                total += frame_time(pts + 1, num, den) - frame_time(pts, num, den);
            }
            assert_eq!(total, frame_time(20_000, num, den));
        }
        // (A time a little off still gives the nearest frame)
        assert_eq!(frame_at(166_667 + 40_000, 60, 1), 1);
        assert_eq!(frame_at(166_667 + 90_000, 60, 1), 2);
    }

    /// A frame's time and how long it's shown; frames and times too far off to be counted stop at the furthest
    /// there is rather than wrapping round or panicking, and a sample with no time is the frame after the last.
    #[test]
    fn times_too_far_off_stop_at_the_furthest() {
        assert_eq!(frame_span(3, 60_000, 1001), (500_500, 166_833));
        assert_eq!(frame_span(i64::MAX, 60, 1), (i64::MAX, 0));
        assert_eq!(frame_span(i64::MIN, 60, 1).0, i64::MIN);
        assert_eq!(frame_time(i64::MAX / 2, 1, u32::MAX), i64::MAX);
        assert_eq!(frame_at(i64::MAX, u32::MAX, 1), i64::MAX);
        assert_eq!(frame_at(i64::MIN, u32::MAX, 1), i64::MIN);
        assert_eq!(sound_time(usize::MAX, 1), i64::MAX);
        assert_eq!(frame_of(Some(500_500), 7, 60_000, 1001), 3);
        assert_eq!(frame_of(None, 7, 60, 1), 8);
        assert_eq!(frame_of(None, i64::MAX, 60, 1), i64::MAX);
    }

    /// An encoder may say its output changed a few times in a row, and again after each frame; one that says so
    /// time after time with no frame between is an error, not asked for ever.
    #[test]
    fn an_encoder_changing_its_output_for_ever_is_refused() {
        let mut changes = Changes::default();
        for _ in 0..3 {
            for _ in 0..MOST_CHANGES {
                assert_eq!(changes.changed(), Ok(()));
            }
            changes.frame();
        }
        for _ in 0..MOST_CHANGES {
            assert_eq!(changes.changed(), Ok(()));
        }
        assert!(matches!(changes.changed(), Err(CodecError::Decode(why)) if why.contains("kept changing")));
    }

    /// Sound's samples go to 100 ns units; priming is read from a first frame timed before zero, else there's none.
    #[test]
    fn sound_times_and_priming() {
        assert_eq!(sound_time(48_000, 48_000), 10_000_000);
        assert_eq!(sound_time(1024, 44_100), 232_200);
        assert_eq!(priming(Some(-sound_time(1024, 48_000)), 48_000), 1024);
        assert_eq!(priming(Some(-sound_time(2112, 44_100)), 44_100), 2112);
        assert_eq!(priming(Some(0), 48_000), 0);
        assert_eq!(priming(Some(213_333), 48_000), 0);
        assert_eq!(priming(None, 48_000), 0);
    }

    /// The AAC encoder's bytes a second: the nearest it takes to the bit rate asked for, six times as many for 5.1.
    #[test]
    fn aac_byte_rate_is_the_nearest_taken() {
        assert_eq!(aac_byte_rate(192_000, 2), 24_000);
        assert_eq!(aac_byte_rate(160_000, 2), 20_000);
        assert_eq!(aac_byte_rate(128_000, 1), 16_000);
        assert_eq!(aac_byte_rate(96_000, 2), 12_000);
        assert_eq!(aac_byte_rate(0, 2), 12_000);
        assert_eq!(aac_byte_rate(1_000_000, 2), 24_000);
        // Halfway between 12 000 and 16 000: the higher
        assert_eq!(aac_byte_rate(112_000, 2), 16_000);
        assert_eq!(aac_byte_rate(768_000, 6), 96_000);
        assert_eq!(aac_byte_rate(2_000_000, 6), 144_000);
        assert_eq!(aac_byte_rate(192_000, 6), 72_000);
    }

    /// The AudioSpecificConfig follows HEAACWAVEINFO's 12 bytes, as Microsoft's example output type has it (44.1 kHz
    /// stereo AAC-LC) and as the decoder's user data is made.
    #[test]
    fn the_config_follows_heaacwaveinfo() {
        let example = [0x00, 0x00, 0x29, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x12, 0x10];
        let config = audio_specific_config(&example).unwrap();
        assert_eq!(config, [0x12, 0x10]);
        assert_eq!(crate::aac::config(config).map(|c| (c.object_type, c.sample_rate, c.channels)), Some((2, 44_100, 2)));
        assert_eq!(audio_specific_config(&crate::aac::heaac_user_data(&[0x11, 0x90])), Some(&[0x11, 0x90][..]));
        assert_eq!(audio_specific_config(&example[..12]), None);
        assert_eq!(audio_specific_config(&[]), None);
    }

    /// Samples become 16-bit PCM, little-endian, clamped; a NaN is silence.
    #[test]
    fn samples_become_16_bit_pcm() {
        let pcm = pcm16(&[0.0, 1.0, -1.0, 2.0, -2.0, 0.5, f32::NAN]);
        let values: Vec<i16> = pcm.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        assert_eq!(values, [0, 32767, -32767, 32767, -32767, 16384, 0]);
    }

    /// Sizes and ratios pack the first number high; a VARIANT is laid out as Windows' (24 bytes on 64-bit, 16 on
    /// 32-bit), its value in the union's low bytes; a refusal says what was refused and why.
    #[test]
    fn attributes_and_variants_are_laid_out_as_windows_has_them() {
        assert_eq!(pair(1920, 1080), 0x0000_0780_0000_0438);
        assert_eq!(pair(60_000, 1001) >> 32, 60_000);
        assert_eq!(std::mem::size_of::<Variant>(), 8 + 2 * std::mem::size_of::<usize>());
        assert_eq!(std::mem::offset_of!(Variant, value), 8);
        assert_eq!((Variant::ui4(7).vt, Variant::ui4(7).value), (19, [7, 0]));
        assert_eq!((Variant::boolean(true).vt, Variant::boolean(true).value[0]), (11, 0xFFFF));
        assert_eq!(Variant::boolean(false).value[0], 0);
        assert!(matches!(refused("No", 0x8000_4005_u32 as i32), CodecError::Setup(why) if why == "No (HRESULT 0x80004005)."));
    }
}
