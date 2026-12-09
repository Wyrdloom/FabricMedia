//! macOS: VideoToolbox for H.264 and HEVC (a `VTDecompressionSession`, its pictures asked for as BGRA so VideoToolbox
//! applies the stream's own colours), and AudioToolbox's `AudioConverter` for AAC (its setup given as the ES
//! descriptor Apple's decoders take for a magic cookie, as FFmpeg's AudioToolbox decoder gives it). Their C functions
//! are declared here, as Fabric Audio's AudioQueue is.
//!
//! VideoToolbox decodes each frame as it's given and hands its picture back at once, in the order frames are decoded
//! (not shown), each with the time it was given, which is its tag.
//!
//! Every call into the frameworks goes through an [`Api`]: the frameworks' own ([`SYSTEM`]), or the tests' fakes, so
//! the tests need no framework, decoder or device.

use crate::nal::{self, ParameterSets};
use crate::{CodecError, Picture, Sound, VideoCodec};
use std::ffi::c_void;
use std::sync::Mutex;

pub(crate) type OsStatus = i32;
pub(crate) type CfRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CmTime {
    pub(crate) value: i64,
    pub(crate) timescale: i32,
    pub(crate) flags: u32,
    pub(crate) epoch: i64,
}

/// kCMTimeFlags_Valid.
pub(crate) const TIME_VALID: u32 = 1;
const NO_TIME: CmTime = CmTime { value: 0, timescale: 0, flags: 0, epoch: 0 };

#[repr(C)]
struct SampleTimingInfo {
    duration: CmTime,
    presentation: CmTime,
    decode: CmTime,
}

type OutputCallback = extern "C" fn(refcon: *mut c_void, frame_refcon: *mut c_void, status: OsStatus, flags: u32, image: CfRef, presentation: CmTime, duration: CmTime);

#[repr(C)]
struct OutputCallbackRecord {
    callback: OutputCallback,
    refcon: *mut c_void,
}

/// A Core Foundation struct only taken the address of.
#[repr(C)]
pub(crate) struct Opaque {
    _private: [u8; 0],
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub(crate) static kCFTypeDictionaryKeyCallBacks: Opaque;
    pub(crate) static kCFTypeDictionaryValueCallBacks: Opaque;
    pub(crate) fn CFRelease(cf: CfRef);
    pub(crate) fn CFDictionaryCreate(allocator: CfRef, keys: *const CfRef, values: *const CfRef, count: isize, key_callbacks: *const Opaque, value_callbacks: *const Opaque) -> CfRef;
    pub(crate) fn CFNumberCreate(allocator: CfRef, kind: isize, value: *const c_void) -> CfRef;
    // (The encoder's: CFNumber.h's booleans, and CFBase.h's type IDs to tell one before it's read)
    pub(crate) static kCFBooleanTrue: CfRef;
    pub(crate) static kCFBooleanFalse: CfRef;
    pub(crate) fn CFBooleanGetValue(boolean: CfRef) -> u8;
    pub(crate) fn CFBooleanGetTypeID() -> usize;
    pub(crate) fn CFGetTypeID(cf: CfRef) -> usize;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(allocator: CfRef, count: usize, pointers: *const *const u8, sizes: *const usize, nal_unit_header_length: i32, out: *mut CfRef) -> OsStatus;
    fn CMVideoFormatDescriptionCreateFromHEVCParameterSets(allocator: CfRef, count: usize, pointers: *const *const u8, sizes: *const usize, nal_unit_header_length: i32, extensions: CfRef, out: *mut CfRef) -> OsStatus;
    fn CMBlockBufferCreateWithMemoryBlock(structure_allocator: CfRef, memory: *mut c_void, length: usize, block_allocator: CfRef, custom_source: *const c_void, offset: usize, data_length: usize, flags: u32, out: *mut CfRef) -> OsStatus;
    fn CMBlockBufferReplaceDataBytes(source: *const c_void, destination: CfRef, offset: usize, length: usize) -> OsStatus;
    fn CMSampleBufferCreateReady(allocator: CfRef, data: CfRef, format: CfRef, samples: isize, timings: isize, timing: *const SampleTimingInfo, sizes_count: isize, sizes: *const usize, out: *mut CfRef) -> OsStatus;
    // (The encoder's: CMTime.h's invalid time, CMSampleBuffer.h's getters (each lends, never retains),
    // CMBlockBuffer.h's copy, and CMFormatDescription.h's parameter sets)
    pub(crate) static kCMTimeInvalid: CmTime;
    pub(crate) fn CMSampleBufferGetDataBuffer(sample: CfRef) -> CfRef;
    pub(crate) fn CMSampleBufferGetFormatDescription(sample: CfRef) -> CfRef;
    pub(crate) fn CMBlockBufferGetDataLength(buffer: CfRef) -> usize;
    pub(crate) fn CMBlockBufferCopyDataBytes(source: CfRef, offset: usize, length: usize, destination: *mut c_void) -> OsStatus;
    pub(crate) fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format: CfRef, index: usize, set_out: *mut *const u8, size_out: *mut usize, count_out: *mut usize, nal_unit_header_length_out: *mut i32) -> OsStatus;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    pub(crate) static kCVPixelBufferPixelFormatTypeKey: CfRef;
    pub(crate) fn CVPixelBufferLockBaseAddress(buffer: CfRef, flags: u64) -> i32;
    pub(crate) fn CVPixelBufferUnlockBaseAddress(buffer: CfRef, flags: u64) -> i32;
    fn CVPixelBufferGetWidth(buffer: CfRef) -> usize;
    fn CVPixelBufferGetHeight(buffer: CfRef) -> usize;
    fn CVPixelBufferGetBytesPerRow(buffer: CfRef) -> usize;
    fn CVPixelBufferGetBaseAddress(buffer: CfRef) -> *mut c_void;
    fn CVPixelBufferGetPixelFormatType(buffer: CfRef) -> u32;
    // (The encoder's: CVPixelBuffer.h's attribute keys and planes, CVPixelBufferPool.h's buffers, and
    // CVImageBuffer.h's BT.709 values, which VideoToolbox's colour properties take)
    pub(crate) static kCVPixelBufferWidthKey: CfRef;
    pub(crate) static kCVPixelBufferHeightKey: CfRef;
    pub(crate) static kCVPixelBufferIOSurfacePropertiesKey: CfRef;
    pub(crate) static kCVImageBufferColorPrimaries_ITU_R_709_2: CfRef;
    pub(crate) static kCVImageBufferTransferFunction_ITU_R_709_2: CfRef;
    pub(crate) static kCVImageBufferYCbCrMatrix_ITU_R_709_2: CfRef;
    pub(crate) fn CVPixelBufferCreate(allocator: CfRef, width: usize, height: usize, format: u32, attributes: CfRef, out: *mut CfRef) -> i32;
    pub(crate) fn CVPixelBufferPoolCreatePixelBuffer(allocator: CfRef, pool: CfRef, out: *mut CfRef) -> i32;
    pub(crate) fn CVPixelBufferGetPlaneCount(buffer: CfRef) -> usize;
    pub(crate) fn CVPixelBufferGetWidthOfPlane(buffer: CfRef, plane: usize) -> usize;
    pub(crate) fn CVPixelBufferGetHeightOfPlane(buffer: CfRef, plane: usize) -> usize;
    pub(crate) fn CVPixelBufferGetBytesPerRowOfPlane(buffer: CfRef, plane: usize) -> usize;
    pub(crate) fn CVPixelBufferGetBaseAddressOfPlane(buffer: CfRef, plane: usize) -> *mut c_void;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTDecompressionSessionCreate(allocator: CfRef, format: CfRef, decoder_specification: CfRef, image_attributes: CfRef, callback: *const OutputCallbackRecord, out: *mut CfRef) -> OsStatus;
    fn VTDecompressionSessionDecodeFrame(session: CfRef, sample: CfRef, flags: u32, frame_refcon: *mut c_void, info_out: *mut u32) -> OsStatus;
    fn VTDecompressionSessionFinishDelayedFrames(session: CfRef) -> OsStatus;
    fn VTDecompressionSessionWaitForAsynchronousFrames(session: CfRef) -> OsStatus;
    fn VTDecompressionSessionInvalidate(session: CfRef);
    // (The encoder's: VTCompressionSession.h, VTSession.h, and VTCompressionProperties.h's keys and values)
    pub(crate) fn VTCompressionSessionCreate(allocator: CfRef, width: i32, height: i32, codec: u32, encoder_specification: CfRef, source_attributes: CfRef, compressed_data_allocator: CfRef, callback: Option<CompressionOutputCallback>, refcon: *mut c_void, out: *mut CfRef) -> OsStatus;
    pub(crate) fn VTCompressionSessionPrepareToEncodeFrames(session: CfRef) -> OsStatus;
    pub(crate) fn VTCompressionSessionGetPixelBufferPool(session: CfRef) -> CfRef;
    pub(crate) fn VTCompressionSessionEncodeFrame(session: CfRef, image: CfRef, presentation: CmTime, duration: CmTime, frame_properties: CfRef, frame_refcon: *mut c_void, info_out: *mut u32) -> OsStatus;
    pub(crate) fn VTCompressionSessionCompleteFrames(session: CfRef, until: CmTime) -> OsStatus;
    pub(crate) fn VTCompressionSessionInvalidate(session: CfRef);
    pub(crate) fn VTSessionSetProperty(session: CfRef, key: CfRef, value: CfRef) -> OsStatus;
    pub(crate) fn VTSessionCopyProperty(session: CfRef, key: CfRef, allocator: CfRef, value_out: *mut c_void) -> OsStatus;
    pub(crate) static kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: CfRef;
    pub(crate) static kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder: CfRef;
    pub(crate) static kVTCompressionPropertyKey_RealTime: CfRef;
    pub(crate) static kVTCompressionPropertyKey_ProfileLevel: CfRef;
    pub(crate) static kVTCompressionPropertyKey_AverageBitRate: CfRef;
    pub(crate) static kVTCompressionPropertyKey_MaxKeyFrameInterval: CfRef;
    pub(crate) static kVTCompressionPropertyKey_AllowFrameReordering: CfRef;
    pub(crate) static kVTCompressionPropertyKey_ExpectedFrameRate: CfRef;
    pub(crate) static kVTCompressionPropertyKey_ColorPrimaries: CfRef;
    pub(crate) static kVTCompressionPropertyKey_TransferFunction: CfRef;
    pub(crate) static kVTCompressionPropertyKey_YCbCrMatrix: CfRef;
    pub(crate) static kVTProfileLevel_H264_High_AutoLevel: CfRef;
}

/// VTCompressionOutputCallback (VTCompressionSession.h): the session's refcon, the frame's, its status, its
/// VTEncodeInfoFlags, and its CMSampleBuffer (lent for the call; null when the frame was dropped or failed).
pub(crate) type CompressionOutputCallback = extern "C" fn(refcon: *mut c_void, frame_refcon: *mut c_void, status: OsStatus, flags: u32, sample: CfRef);

/// kCVPixelFormatType_32BGRA ('BGRA'), kCFNumberSInt32Type, kCVPixelBufferLock_ReadOnly,
/// kCMBlockBufferAssureMemoryNowFlag.
const PIXEL_FORMAT_BGRA: u32 = 0x4247_5241;
pub(crate) const NUMBER_SINT32: isize = 3;
const LOCK_READ_ONLY: u64 = 1;
const BLOCK_ASSURE_MEMORY_NOW: u32 = 1;

type DictionaryCreate = unsafe extern "C" fn(CfRef, *const CfRef, *const CfRef, isize, *const Opaque, *const Opaque) -> CfRef;
type FormatFromH264 = unsafe extern "C" fn(CfRef, usize, *const *const u8, *const usize, i32, *mut CfRef) -> OsStatus;
type FormatFromHevc = unsafe extern "C" fn(CfRef, usize, *const *const u8, *const usize, i32, CfRef, *mut CfRef) -> OsStatus;
type BlockCreate = unsafe extern "C" fn(CfRef, *mut c_void, usize, CfRef, *const c_void, usize, usize, u32, *mut CfRef) -> OsStatus;
type SampleCreate = unsafe extern "C" fn(CfRef, CfRef, CfRef, isize, isize, *const SampleTimingInfo, isize, *const usize, *mut CfRef) -> OsStatus;
type SessionCreate = unsafe extern "C" fn(CfRef, CfRef, CfRef, CfRef, *const OutputCallbackRecord, *mut CfRef) -> OsStatus;
type ConverterFill = unsafe extern "C" fn(CfRef, InputProc, *mut c_void, *mut u32, *mut AudioBufferList, *mut PacketDescription) -> OsStatus;

/// Every framework function and static this module uses, each as the framework declares it: the frameworks' own
/// ([`SYSTEM`]) for the app, fakes written in Rust for the tests.
struct Api {
    cf_release: unsafe extern "C" fn(CfRef),
    cf_dictionary_create: DictionaryCreate,
    cf_number_create: unsafe extern "C" fn(CfRef, isize, *const c_void) -> CfRef,
    /// kCFTypeDictionaryKeyCallBacks' and kCFTypeDictionaryValueCallBacks' addresses.
    dictionary_callbacks: unsafe fn() -> (*const Opaque, *const Opaque),
    /// kCVPixelBufferPixelFormatTypeKey.
    pixel_format_key: unsafe fn() -> CfRef,
    cm_format_h264: FormatFromH264,
    cm_format_hevc: FormatFromHevc,
    cm_block_create: BlockCreate,
    cm_block_replace: unsafe extern "C" fn(*const c_void, CfRef, usize, usize) -> OsStatus,
    cm_sample_create: SampleCreate,
    cv_lock: unsafe extern "C" fn(CfRef, u64) -> i32,
    cv_unlock: unsafe extern "C" fn(CfRef, u64) -> i32,
    cv_width: unsafe extern "C" fn(CfRef) -> usize,
    cv_height: unsafe extern "C" fn(CfRef) -> usize,
    cv_bytes_per_row: unsafe extern "C" fn(CfRef) -> usize,
    cv_base_address: unsafe extern "C" fn(CfRef) -> *mut c_void,
    cv_pixel_format: unsafe extern "C" fn(CfRef) -> u32,
    vt_session_create: SessionCreate,
    vt_decode_frame: unsafe extern "C" fn(CfRef, CfRef, u32, *mut c_void, *mut u32) -> OsStatus,
    vt_finish_delayed: unsafe extern "C" fn(CfRef) -> OsStatus,
    vt_wait_async: unsafe extern "C" fn(CfRef) -> OsStatus,
    vt_invalidate: unsafe extern "C" fn(CfRef),
    audio_format_get_property: unsafe extern "C" fn(u32, u32, *const c_void, *mut u32, *mut c_void) -> OsStatus,
    converter_new: unsafe extern "C" fn(*const StreamDescription, *const StreamDescription, *mut CfRef) -> OsStatus,
    converter_dispose: unsafe extern "C" fn(CfRef) -> OsStatus,
    converter_set_property: unsafe extern "C" fn(CfRef, u32, u32, *const c_void) -> OsStatus,
    converter_get_property: unsafe extern "C" fn(CfRef, u32, *mut u32, *mut c_void) -> OsStatus,
    converter_fill: ConverterFill,
}

fn system_dictionary_callbacks() -> (*const Opaque, *const Opaque) {
    (&raw const kCFTypeDictionaryKeyCallBacks, &raw const kCFTypeDictionaryValueCallBacks)
}

fn system_pixel_format_key() -> CfRef {
    // SAFETY: CoreVideo's constant key, set before anything here runs and never changed.
    unsafe { kCVPixelBufferPixelFormatTypeKey }
}

/// The frameworks' own functions.
static SYSTEM: Api = Api {
    cf_release: CFRelease,
    cf_dictionary_create: CFDictionaryCreate,
    cf_number_create: CFNumberCreate,
    dictionary_callbacks: system_dictionary_callbacks,
    pixel_format_key: system_pixel_format_key,
    cm_format_h264: CMVideoFormatDescriptionCreateFromH264ParameterSets,
    cm_format_hevc: CMVideoFormatDescriptionCreateFromHEVCParameterSets,
    cm_block_create: CMBlockBufferCreateWithMemoryBlock,
    cm_block_replace: CMBlockBufferReplaceDataBytes,
    cm_sample_create: CMSampleBufferCreateReady,
    cv_lock: CVPixelBufferLockBaseAddress,
    cv_unlock: CVPixelBufferUnlockBaseAddress,
    cv_width: CVPixelBufferGetWidth,
    cv_height: CVPixelBufferGetHeight,
    cv_bytes_per_row: CVPixelBufferGetBytesPerRow,
    cv_base_address: CVPixelBufferGetBaseAddress,
    cv_pixel_format: CVPixelBufferGetPixelFormatType,
    vt_session_create: VTDecompressionSessionCreate,
    vt_decode_frame: VTDecompressionSessionDecodeFrame,
    vt_finish_delayed: VTDecompressionSessionFinishDelayedFrames,
    vt_wait_async: VTDecompressionSessionWaitForAsynchronousFrames,
    vt_invalidate: VTDecompressionSessionInvalidate,
    audio_format_get_property: AudioFormatGetProperty,
    converter_new: AudioConverterNew,
    converter_dispose: AudioConverterDispose,
    converter_set_property: AudioConverterSetProperty,
    converter_get_property: AudioConverterGetProperty,
    converter_fill: AudioConverterFillComplexBuffer,
};

/// A Core Foundation object, released when dropped.
pub(crate) struct Cf {
    api: &'static Api,
    pub(crate) cf: CfRef,
}

impl Cf {
    /// One reference to `cf` (or none, when it's null), given back to the frameworks' own CFRelease when dropped.
    pub(crate) fn owned(cf: CfRef) -> Cf {
        Cf { api: &SYSTEM, cf }
    }

    /// None yet, for a function to give one.
    fn null(api: &'static Api) -> Cf {
        Cf { api, cf: std::ptr::null() }
    }
}

impl Drop for Cf {
    fn drop(&mut self) {
        if !self.cf.is_null() {
            // SAFETY: this holds one reference to the object, given back here.
            unsafe { (self.api.cf_release)(self.cf) };
        }
    }
}

pub(crate) fn check(what: &str, status: OsStatus) -> Result<(), CodecError> {
    if status != 0 { Err(CodecError::Decode(format!("{what} failed (OSStatus {status})."))) } else { Ok(()) }
}

/// What VideoToolbox's callback is given: the functions it reads pictures with, and where it gathers them.
struct Gathering {
    api: &'static Api,
    pictures: Mutex<Vec<Picture>>,
}

extern "C" fn decoded(refcon: *mut c_void, _frame: *mut c_void, status: OsStatus, _flags: u32, image: CfRef, presentation: CmTime, _duration: CmTime) {
    if status != 0 || image.is_null() {
        return;
    }
    // SAFETY: `refcon` is the session's Gathering, which outlives it (the session is invalidated first); `image` is a
    // CVPixelBuffer in BGRA, as asked for, lent for the call (never released here), locked while it's read.
    unsafe {
        let gathering = &*(refcon as *const Gathering);
        let api = gathering.api;
        if (api.cv_pixel_format)(image) != PIXEL_FORMAT_BGRA || (api.cv_lock)(image, LOCK_READ_ONLY) != 0 {
            return;
        }
        let (width, height, stride) = ((api.cv_width)(image), (api.cv_height)(image), (api.cv_bytes_per_row)(image));
        let base = (api.cv_base_address)(image) as *const u8;
        if !base.is_null() && width > 0 && height > 0 && stride >= width * 4 {
            let bytes = std::slice::from_raw_parts(base, stride * (height - 1) + width * 4);
            let mut rgba = Vec::with_capacity(width * height * 4);
            for row in bytes.chunks(stride).take(height) {
                for bgra in row[..width * 4].as_chunks::<4>().0 {
                    rgba.extend_from_slice(&[bgra[2], bgra[1], bgra[0], 255]);
                }
            }
            if let Ok(mut list) = gathering.pictures.lock() {
                list.push(Picture { tag: presentation.value, width: width as u32, height: height as u32, rgba });
            }
        }
        (api.cv_unlock)(image, LOCK_READ_ONLY);
    }
}

/// An open decompression session and what it needs.
struct Session {
    api: &'static Api,
    session: Cf,
    format: Cf,
}

impl Session {
    fn new(api: &'static Api, codec: VideoCodec, sets: &ParameterSets, gathering: &Gathering) -> Result<Session, CodecError> {
        let pointers: Vec<*const u8> = sets.sets.iter().map(|s| s.as_ptr()).collect();
        let sizes: Vec<usize> = sets.sets.iter().map(Vec::len).collect();
        let mut format = Cf::null(api);
        // SAFETY: the parameter sets are each a pointer and size of bytes that live through the call; the
        // description made is released with `format`.
        let status = unsafe {
            match codec {
                VideoCodec::H264 => (api.cm_format_h264)(std::ptr::null(), pointers.len(), pointers.as_ptr(), sizes.as_ptr(), sets.length_size as i32, &mut format.cf),
                VideoCodec::Hevc => (api.cm_format_hevc)(std::ptr::null(), pointers.len(), pointers.as_ptr(), sizes.as_ptr(), sets.length_size as i32, std::ptr::null(), &mut format.cf),
            }
        };
        if status != 0 {
            return Err(CodecError::Setup(format!("macOS didn't take the {} setup (OSStatus {status}).", codec.name())));
        }
        // Pictures as BGRA, which VideoToolbox converts to with the stream's own colours
        let bgra = PIXEL_FORMAT_BGRA as i32;
        // SAFETY: the number and dictionary are made from values that live through the calls, and released with their
        // Cfs; the session is given the callback with the Gathering, which outlives it.
        unsafe {
            let number = Cf { api, cf: (api.cf_number_create)(std::ptr::null(), NUMBER_SINT32, (&bgra as *const i32).cast()) };
            let keys = [(api.pixel_format_key)()];
            let values = [number.cf];
            let (key_callbacks, value_callbacks) = (api.dictionary_callbacks)();
            let attributes = Cf { api, cf: (api.cf_dictionary_create)(std::ptr::null(), keys.as_ptr(), values.as_ptr(), 1, key_callbacks, value_callbacks) };
            let record = OutputCallbackRecord { callback: decoded, refcon: (gathering as *const Gathering).cast_mut().cast() };
            let mut session = Cf::null(api);
            let status = (api.vt_session_create)(std::ptr::null(), format.cf, std::ptr::null(), attributes.cf, &record, &mut session.cf);
            if status != 0 {
                let why = if codec == VideoCodec::Hevc { "this Mac may have no HEVC decoder" } else { "this Mac's decoder didn't take it" };
                return Err(CodecError::Missing(format!("{} can't be decoded here: {why} (OSStatus {status}).", codec.name())));
            }
            Ok(Session { api, session, format })
        }
    }

    /// Decodes one frame (its units after their lengths, as the session's setup says), tagged.
    fn decode(&self, data: &[u8], tag: i64) -> Result<(), CodecError> {
        let api = self.api;
        // SAFETY: the block buffer is made with room for the data and filled with it; the sample buffer refers to it;
        // both are released with their Cfs once the frame's decoded (VideoToolbox keeps what it needs).
        unsafe {
            let mut block = Cf::null(api);
            check("Holding a frame", (api.cm_block_create)(std::ptr::null(), std::ptr::null_mut(), data.len(), std::ptr::null(), std::ptr::null(), 0, data.len(), BLOCK_ASSURE_MEMORY_NOW, &mut block.cf))?;
            check("Holding a frame", (api.cm_block_replace)(data.as_ptr().cast(), block.cf, 0, data.len()))?;
            let timing = SampleTimingInfo { duration: NO_TIME, presentation: CmTime { value: tag, timescale: 1, flags: TIME_VALID, epoch: 0 }, decode: NO_TIME };
            let size = data.len();
            let mut sample = Cf::null(api);
            check("Holding a frame", (api.cm_sample_create)(std::ptr::null(), block.cf, self.format.cf, 1, 1, &timing, 1, &size, &mut sample.cf))?;
            // (Decoded now, its picture handed back before this returns)
            check("Decoding", (api.vt_decode_frame)(self.session.cf, sample.cf, 0, std::ptr::null_mut(), std::ptr::null_mut()))?;
            (api.vt_wait_async)(self.session.cf);
        }
        Ok(())
    }

    fn finish(&self) {
        // SAFETY: the session is open.
        unsafe {
            (self.api.vt_finish_delayed)(self.session.cf);
            (self.api.vt_wait_async)(self.session.cf);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the session is invalidated (it calls back no more) before it's released.
        unsafe { (self.api.vt_invalidate)(self.session.cf) };
    }
}

/// A video decoder.
pub struct Video {
    api: &'static Api,
    codec: VideoCodec,
    /// Made from the setup, or from the parameter sets in the stream (Annex B) once they come. (Before `gathering`,
    /// so it's invalidated and released first.)
    session: Option<Session>,
    /// Whether frames come as Annex B, to be turned into units after four-byte lengths.
    annex_b: bool,
    /// Where the callback gathers pictures; boxed, so it stays where the session was told it is.
    gathering: Box<Gathering>,
}

impl Video {
    pub fn open(codec: VideoCodec, config: &[u8]) -> Result<Video, CodecError> {
        Video::open_with(&SYSTEM, codec, config)
    }

    fn open_with(api: &'static Api, codec: VideoCodec, config: &[u8]) -> Result<Video, CodecError> {
        let gathering = Box::new(Gathering { api, pictures: Mutex::new(Vec::new()) });
        let session = if config.is_empty() {
            None
        } else {
            let sets = match codec {
                VideoCodec::H264 => nal::avcc(config),
                VideoCodec::Hevc => nal::hvcc(config),
            }
            .ok_or_else(|| CodecError::Setup(format!("The {} setup is damaged.", codec.name())))?;
            Some(Session::new(api, codec, &sets, &gathering)?)
        };
        Ok(Video { api, codec, session, annex_b: config.is_empty(), gathering })
    }

    pub fn decode(&mut self, data: &[u8], tag: i64) -> Result<Vec<Picture>, CodecError> {
        let frame = if self.annex_b {
            let units = nal::annex_b(data);
            // (A session is made from the first parameter sets the stream carries)
            if self.session.is_none() {
                let is_set = |u: &&&[u8]| match self.codec {
                    VideoCodec::H264 => matches!(nal::h264_type(u), 7 | 8),
                    VideoCodec::Hevc => matches!(nal::hevc_type(u), 32..=34),
                };
                let sets: Vec<Vec<u8>> = units.iter().filter(is_set).map(|u| u.to_vec()).collect();
                if sets.is_empty() {
                    return Ok(Vec::new());
                }
                self.session = Some(Session::new(self.api, self.codec, &ParameterSets { length_size: 4, sets }, &self.gathering)?);
            }
            nal::to_length_prefixed(units)
        } else {
            data.to_vec()
        };
        if let Some(session) = &self.session {
            session.decode(&frame, tag)?;
        }
        Ok(self.take())
    }

    pub fn finish(&mut self) -> Result<Vec<Picture>, CodecError> {
        if let Some(session) = &self.session {
            session.finish();
        }
        Ok(self.take())
    }

    pub fn reset(&mut self) {
        // (VideoToolbox holds nothing back: what's waiting is let go)
        self.take();
    }

    fn take(&self) -> Vec<Picture> {
        self.gathering.pictures.lock().map(|mut list| std::mem::take(&mut *list)).unwrap_or_default()
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct StreamDescription {
    pub(crate) sample_rate: f64,
    pub(crate) format_id: u32,
    pub(crate) format_flags: u32,
    pub(crate) bytes_per_packet: u32,
    pub(crate) frames_per_packet: u32,
    pub(crate) bytes_per_frame: u32,
    pub(crate) channels_per_frame: u32,
    pub(crate) bits_per_channel: u32,
    pub(crate) reserved: u32,
}

#[repr(C)]
pub(crate) struct AudioBuffer {
    pub(crate) channels: u32,
    pub(crate) size: u32,
    pub(crate) data: *mut c_void,
}

#[repr(C)]
pub(crate) struct AudioBufferList {
    pub(crate) count: u32,
    pub(crate) buffers: [AudioBuffer; 1],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PacketDescription {
    pub(crate) start_offset: i64,
    pub(crate) variable_frames: u32,
    pub(crate) size: u32,
}

pub(crate) type InputProc = extern "C" fn(converter: CfRef, packets: *mut u32, data: *mut AudioBufferList, descriptions: *mut *mut PacketDescription, user: *mut c_void) -> OsStatus;

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioFormatGetProperty(property: u32, specifier_size: u32, specifier: *const c_void, size: *mut u32, data: *mut c_void) -> OsStatus;
    pub(crate) fn AudioConverterNew(from: *const StreamDescription, to: *const StreamDescription, out: *mut CfRef) -> OsStatus;
    fn AudioConverterDispose(converter: CfRef) -> OsStatus;
    pub(crate) fn AudioConverterSetProperty(converter: CfRef, property: u32, size: u32, data: *const c_void) -> OsStatus;
    pub(crate) fn AudioConverterGetProperty(converter: CfRef, property: u32, size: *mut u32, data: *mut c_void) -> OsStatus;
    /// (The encoder's: the size of a property, as the magic cookie's)
    pub(crate) fn AudioConverterGetPropertyInfo(converter: CfRef, property: u32, size: *mut u32, writable: *mut u8) -> OsStatus;
    pub(crate) fn AudioConverterFillComplexBuffer(converter: CfRef, input: InputProc, user: *mut c_void, packets: *mut u32, output: *mut AudioBufferList, descriptions: *mut PacketDescription) -> OsStatus;
}

/// 'aac ', 'lpcm', kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked, 'fmti', 'dmgc', 'acod'.
pub(crate) const FORMAT_AAC: u32 = 0x6161_6320;
pub(crate) const FORMAT_LINEAR_PCM: u32 = 0x6C70_636D;
pub(crate) const FLOAT_PACKED: u32 = 1 | 8;
const PROPERTY_FORMAT_INFO: u32 = 0x666D_7469;
const PROPERTY_MAGIC_COOKIE: u32 = 0x646D_6763;
const PROPERTY_OUTPUT_DESCRIPTION: u32 = 0x6163_6F64;
/// What the input callback says when it has no packet now (not an end): the converter stops and gives what it has.
const NO_PACKET_NOW: OsStatus = 1;

/// The packet the converter is given next, and its description.
struct Feeding<'a> {
    packet: Option<&'a [u8]>,
    description: PacketDescription,
    channels: u32,
}

extern "C" fn feed(_converter: CfRef, packets: *mut u32, data: *mut AudioBufferList, descriptions: *mut *mut PacketDescription, user: *mut c_void) -> OsStatus {
    // SAFETY: `user` is the Feeding FillComplexBuffer was given, alive through the call; the converter gives places
    // for the count, one buffer, and the description, which point into the Feeding (and the packet it holds) until
    // the converter's next call.
    unsafe {
        let feeding = &mut *(user as *mut Feeding);
        let Some(packet) = feeding.packet.take() else {
            *packets = 0;
            return NO_PACKET_NOW;
        };
        feeding.description = PacketDescription { start_offset: 0, variable_frames: 0, size: packet.len() as u32 };
        *packets = 1;
        (*data).count = 1;
        (*data).buffers[0] = AudioBuffer { channels: feeding.channels, size: packet.len() as u32, data: packet.as_ptr().cast_mut().cast() };
        if !descriptions.is_null() {
            *descriptions = &mut feeding.description;
        }
        0
    }
}

/// An AudioConverter, disposed of when dropped.
pub(crate) struct Converter {
    api: &'static Api,
    pub(crate) converter: CfRef,
}

impl Converter {
    /// None yet, for AudioConverterNew to give one, disposed of by the frameworks' own AudioConverterDispose.
    pub(crate) fn none() -> Converter {
        Converter { api: &SYSTEM, converter: std::ptr::null() }
    }
}

impl Drop for Converter {
    fn drop(&mut self) {
        if !self.converter.is_null() {
            // SAFETY: the converter was made by AudioConverterNew and is disposed of only here.
            unsafe { (self.api.converter_dispose)(self.converter) };
        }
    }
}

/// AAC decoded by AudioToolbox, every packet, in order.
pub fn decode_aac(config: &[u8], channels: u16, packets: &[&[u8]]) -> Result<Sound, CodecError> {
    decode_aac_with(&SYSTEM, config, channels, packets)
}

fn decode_aac_with(api: &'static Api, config: &[u8], channels: u16, packets: &[&[u8]]) -> Result<Sound, CodecError> {
    let setup = crate::aac::config(config).ok_or_else(|| CodecError::Setup(String::from("The AAC setup is damaged.")))?;
    let cookie = crate::aac::es_descriptor(config);
    let mut from = StreamDescription { sample_rate: f64::from(setup.sample_rate), format_id: FORMAT_AAC, frames_per_packet: setup.frame_length, channels_per_frame: u32::from(channels), ..StreamDescription::default() };
    let mut size = std::mem::size_of::<StreamDescription>() as u32;
    // SAFETY: AudioToolbox reads the cookie and fills in the description, whose size it's told.
    unsafe {
        check("Reading the AAC setup", (api.audio_format_get_property)(PROPERTY_FORMAT_INFO, cookie.len() as u32, cookie.as_ptr().cast(), &mut size, (&mut from as *mut StreamDescription).cast()))?;
    }
    if from.channels_per_frame == 0 || from.sample_rate <= 0.0 {
        return Err(CodecError::Setup(String::from("macOS can't tell this AAC's channels or rate.")));
    }
    let out_channels = from.channels_per_frame;
    let to = StreamDescription { sample_rate: from.sample_rate, format_id: FORMAT_LINEAR_PCM, format_flags: FLOAT_PACKED, bytes_per_packet: 4 * out_channels, frames_per_packet: 1, bytes_per_frame: 4 * out_channels, channels_per_frame: out_channels, bits_per_channel: 32, reserved: 0 };
    let mut converter = Converter { api, converter: std::ptr::null() };
    // SAFETY: the descriptions are filled in; the converter made is disposed of with `converter`; the cookie is read
    // during the call.
    unsafe {
        let status = (api.converter_new)(&from, &to, &mut converter.converter);
        if status != 0 {
            return Err(CodecError::Missing(format!("macOS's AAC decoder didn't open (OSStatus {status}).")));
        }
        check("Giving the AAC setup", (api.converter_set_property)(converter.converter, PROPERTY_MAGIC_COOKIE, cookie.len() as u32, cookie.as_ptr().cast()))?;
    }
    // What it gives: the rate SBR doubles to, when the stream has it
    let mut given = to;
    let mut size = std::mem::size_of::<StreamDescription>() as u32;
    // SAFETY: the converter fills in its output's description, whose size it's told.
    let rate = if unsafe { (api.converter_get_property)(converter.converter, PROPERTY_OUTPUT_DESCRIPTION, &mut size, (&mut given as *mut StreamDescription).cast()) } == 0 { given.sample_rate } else { to.sample_rate };
    let frame_room = (setup.frame_length as usize * 2).max(2048);
    let mut sound = crate::Gathered::default();
    for packet in packets {
        let mut out = vec![0f32; frame_room * out_channels as usize];
        let mut feeding = Feeding { packet: Some(packet), description: PacketDescription { start_offset: 0, variable_frames: 0, size: 0 }, channels: u32::from(channels) };
        let mut list = AudioBufferList { count: 1, buffers: [AudioBuffer { channels: out_channels, size: (out.len() * 4) as u32, data: out.as_mut_ptr().cast() }] };
        let mut frames = frame_room as u32;
        // SAFETY: the output list points into `out`, which has room for `frames` frames; `feeding` lives through the
        // call, which gives the converter one packet.
        let status = unsafe { (api.converter_fill)(converter.converter, feed, (&mut feeding as *mut Feeding).cast(), &mut frames, &mut list, std::ptr::null_mut()) };
        if status != 0 && status != NO_PACKET_NOW {
            sound.add(Err(CodecError::Decode(format!("An AAC packet couldn't be decoded (OSStatus {status})."))));
            continue;
        }
        out.truncate(frames as usize * out_channels as usize);
        sound.add(Ok(if out.is_empty() { Vec::new() } else { vec![Ok((out_channels as u16, out))] }));
    }
    sound.finish(Some(rate.round() as u32).filter(|r| *r > 0))
}

#[cfg(test)]
mod tests {
    //! The module's logic against fakes of the frameworks written in Rust: Core Foundation's objects are values kept
    //! by the test's thread, each with its reference count, so a test sees what was made from what, and that
    //! everything made was released. The fakes are called only on the test's own thread (VideoToolbox's callback
    //! too, before the call that causes it returns).
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// A fake Core Foundation object (or AudioConverter).
    enum Object {
        Format { length_size: i32 },
        Number(i32),
        /// Its values, retained (its keys are constants, never retained or released).
        Dictionary { values: Vec<CfRef> },
        Block(Vec<u8>),
        /// Its block buffer and format, retained.
        Sample { block: CfRef, format: CfRef, presentation: CmTime },
        /// Its format retained, and the pictures it holds back until asked to finish.
        Session { callback: OutputCallback, refcon: *mut c_void, format: CfRef, held: Vec<(CfRef, CmTime)>, invalidated: bool },
        Pixels { width: usize, height: usize, stride: usize, bytes: Vec<u8>, format: u32, locks: i32 },
        Converter { from: StreamDescription, to: StreamDescription, cookie: Vec<u8> },
    }

    struct Fake {
        refs: usize,
        object: Object,
    }

    /// What the fakes hold and were given, on the test's thread.
    #[derive(Default)]
    struct World {
        next: usize,
        objects: HashMap<usize, Fake>,
        /// What the fakes found wrong (an object used after its release, a buffer read unlocked, ...).
        errors: Vec<String>,
        /// Each format description asked for: its codec, parameter sets and NAL length size.
        formats: Vec<(VideoCodec, Vec<Vec<u8>>, i32)>,
        /// Each dictionary's keys and their values, as numbers.
        attributes: Vec<(CfRef, Option<i32>)>,
        sessions: usize,
        refuse_sessions: bool,
        /// Each frame's bytes, as decoded, and the flags it was decoded with.
        frames: Vec<(Vec<u8>, u32)>,
        finishes: usize,
        /// AudioFormatGetProperty's and the converter's cookies.
        format_cookies: Vec<Vec<u8>>,
        converter_cookies: Vec<Vec<u8>>,
        /// What each converter was asked to give.
        outputs: Vec<StreamDescription>,
        refuse_converters: bool,
        /// Each packet the converter was fed: its bytes, its buffer's channels, and its description.
        packets: Vec<(Vec<u8>, u32, PacketDescription)>,
        disposed: usize,
    }

    thread_local! {
        static WORLD: RefCell<World> = RefCell::new(World::default());
    }

    fn with<T>(f: impl FnOnce(&mut World) -> T) -> T {
        WORLD.with(|world| f(&mut world.borrow_mut()))
    }

    /// A test's start: nothing made yet.
    fn begin() {
        with(|world| *world = World::default());
    }

    /// A test's end: the fakes found nothing wrong, and every object made was released.
    fn done() {
        with(|world| {
            assert_eq!(world.errors, Vec::<String>::new());
            assert_eq!(world.objects.len(), 0, "objects left unreleased");
        });
    }

    fn fail(why: String) {
        with(|world| world.errors.push(why));
    }

    /// An object made, with one reference (Create's and New's +1).
    fn make(object: Object) -> CfRef {
        with(|world| {
            world.next += 1;
            world.objects.insert(world.next, Fake { refs: 1, object });
            std::ptr::without_provenance(world.next << 4)
        })
    }

    fn id(cf: CfRef) -> usize {
        cf.addr() >> 4
    }

    /// What `f` reads of the object, when it's there.
    fn read<T>(cf: CfRef, f: impl FnOnce(&mut Object) -> T) -> Option<T> {
        let read = with(|world| world.objects.get_mut(&id(cf)).map(|fake| f(&mut fake.object)));
        if read.is_none() {
            fail(format!("{cf:?} used, but it isn't there"));
        }
        read
    }

    fn retain(cf: CfRef) {
        if with(|world| world.objects.get_mut(&id(cf)).map(|fake| fake.refs += 1)).is_none() {
            fail(format!("{cf:?} retained, but it isn't there"));
        }
    }

    /// CFRelease: one reference given back, and the object freed (releasing what it holds) with its last.
    fn release(cf: CfRef) {
        let freed = with(|world| {
            let fake = world.objects.get_mut(&id(cf))?;
            fake.refs -= 1;
            if fake.refs > 0 { Some(None) } else { Some(world.objects.remove(&id(cf))) }
        });
        match freed {
            None => fail(format!("{cf:?} released, but it isn't there")),
            Some(None) => {}
            Some(Some(fake)) => match fake.object {
                Object::Dictionary { values } => values.into_iter().for_each(release),
                Object::Sample { block, format, .. } => {
                    release(block);
                    release(format);
                }
                Object::Session { format, held, invalidated, .. } => {
                    if !invalidated {
                        fail(String::from("a session released before it was invalidated"));
                    }
                    release(format);
                    held.into_iter().for_each(|(pixels, _)| release(pixels));
                }
                Object::Pixels { locks, .. } if locks != 0 => fail(String::from("a pixel buffer released while locked")),
                Object::Converter { .. } => fail(String::from("a converter given to CFRelease, not disposed of")),
                _ => {}
            },
        }
    }

    // Core Foundation

    static KEY_CALLBACKS: u8 = 1;
    static VALUE_CALLBACKS: u8 = 2;
    /// kCVPixelBufferPixelFormatTypeKey's stand-in: a constant, never retained or released, as Apple's keys are.
    const PIXEL_KEY: CfRef = std::ptr::without_provenance(0xF00D_0000);

    fn dictionary_callbacks() -> (*const Opaque, *const Opaque) {
        ((&raw const KEY_CALLBACKS).cast(), (&raw const VALUE_CALLBACKS).cast())
    }

    fn pixel_format_key() -> CfRef {
        PIXEL_KEY
    }

    unsafe extern "C" fn cf_release(cf: CfRef) {
        release(cf);
    }

    unsafe extern "C" fn cf_number_create(_allocator: CfRef, kind: isize, value: *const c_void) -> CfRef {
        if kind != NUMBER_SINT32 {
            fail(format!("a number of kind {kind}"));
            return std::ptr::null();
        }
        // SAFETY: CFNumberCreate reads one value of the kind it's told, which is an i32.
        make(Object::Number(unsafe { *value.cast::<i32>() }))
    }

    unsafe extern "C" fn cf_dictionary_create(_allocator: CfRef, keys: *const CfRef, values: *const CfRef, count: isize, key_callbacks: *const Opaque, value_callbacks: *const Opaque) -> CfRef {
        if (key_callbacks, value_callbacks) != dictionary_callbacks() {
            fail(String::from("a dictionary without Core Foundation's callbacks"));
        }
        // SAFETY: CFDictionaryCreate reads `count` keys and values.
        let (keys, values) = unsafe { (std::slice::from_raw_parts(keys, count as usize).to_vec(), std::slice::from_raw_parts(values, count as usize).to_vec()) };
        // (kCFTypeDictionaryValueCallBacks retain each value)
        values.iter().for_each(|value| retain(*value));
        for (key, value) in keys.iter().zip(&values) {
            let number = read(*value, |object| if let Object::Number(n) = object { Some(*n) } else { None }).flatten();
            with(|world| world.attributes.push((*key, number)));
        }
        make(Object::Dictionary { values })
    }

    // Core Media

    /// kCMFormatDescriptionError_InvalidParameter.
    const INVALID_PARAMETER: OsStatus = -12710;

    /// A format description from parameter sets, as Core Media makes one: H.264 needs an SPS and a PPS, HEVC a VPS
    /// as well.
    unsafe fn format_from(codec: VideoCodec, count: usize, pointers: *const *const u8, sizes: *const usize, length_size: i32, out: *mut CfRef) -> OsStatus {
        // SAFETY: Core Media reads `count` pointers and sizes, each set's bytes, and writes the description made.
        unsafe {
            let sets: Vec<Vec<u8>> = (0..count).map(|i| std::slice::from_raw_parts(*pointers.add(i), *sizes.add(i)).to_vec()).collect();
            with(|world| world.formats.push((codec, sets, length_size)));
            if count < if codec == VideoCodec::H264 { 2 } else { 3 } || !matches!(length_size, 1 | 2 | 4) {
                return INVALID_PARAMETER;
            }
            *out = make(Object::Format { length_size });
        }
        0
    }

    unsafe extern "C" fn cm_format_h264(_allocator: CfRef, count: usize, pointers: *const *const u8, sizes: *const usize, length_size: i32, out: *mut CfRef) -> OsStatus {
        // SAFETY: as the function's own, which it's given.
        unsafe { format_from(VideoCodec::H264, count, pointers, sizes, length_size, out) }
    }

    unsafe extern "C" fn cm_format_hevc(_allocator: CfRef, count: usize, pointers: *const *const u8, sizes: *const usize, length_size: i32, extensions: CfRef, out: *mut CfRef) -> OsStatus {
        if !extensions.is_null() {
            fail(String::from("HEVC's format given extensions"));
        }
        // SAFETY: as the function's own, which it's given.
        unsafe { format_from(VideoCodec::Hevc, count, pointers, sizes, length_size, out) }
    }

    /// kCMBlockBufferBadLengthParameterErr, kCMBlockBufferBadOffsetParameterErr.
    const BAD_LENGTH: OsStatus = -12704;
    const BAD_OFFSET: OsStatus = -12703;

    #[allow(clippy::too_many_arguments, reason = "CMBlockBufferCreateWithMemoryBlock's own")]
    unsafe extern "C" fn cm_block_create(_structure_allocator: CfRef, memory: *mut c_void, length: usize, _block_allocator: CfRef, custom_source: *const c_void, offset: usize, data_length: usize, flags: u32, out: *mut CfRef) -> OsStatus {
        if !memory.is_null() || !custom_source.is_null() || offset != 0 || flags != BLOCK_ASSURE_MEMORY_NOW {
            fail(String::from("a block buffer not of memory it allocates now"));
        }
        if length == 0 || data_length != length {
            return BAD_LENGTH;
        }
        // SAFETY: Core Media writes the block buffer made.
        unsafe { *out = make(Object::Block(vec![0; length])) };
        0
    }

    unsafe extern "C" fn cm_block_replace(source: *const c_void, destination: CfRef, offset: usize, length: usize) -> OsStatus {
        // SAFETY: Core Media reads `length` bytes from `source`.
        let bytes = unsafe { std::slice::from_raw_parts(source.cast::<u8>(), length) };
        read(destination, |object| match object {
            Object::Block(block) if offset + length <= block.len() => {
                block[offset..offset + length].copy_from_slice(bytes);
                0
            }
            _ => BAD_OFFSET,
        })
        .unwrap_or(BAD_OFFSET)
    }

    #[allow(clippy::too_many_arguments, reason = "CMSampleBufferCreateReady's own")]
    unsafe extern "C" fn cm_sample_create(_allocator: CfRef, data: CfRef, format: CfRef, samples: isize, timings: isize, timing: *const SampleTimingInfo, sizes_count: isize, sizes: *const usize, out: *mut CfRef) -> OsStatus {
        let length = read(data, |object| if let Object::Block(bytes) = object { bytes.len() } else { 0 }).unwrap_or(0);
        let is_format = read(format, |object| matches!(object, Object::Format { .. })) == Some(true);
        // SAFETY: Core Media reads one timing and one size, and writes the sample buffer made.
        unsafe {
            if (samples, timings, sizes_count, *sizes) != (1, 1, 1, length) || !is_format {
                fail(String::from("a sample buffer not of one sample, its block buffer and format"));
                return INVALID_PARAMETER;
            }
            let presentation = (*timing).presentation;
            if (presentation.timescale, presentation.flags) != (1, TIME_VALID) {
                fail(String::from("a sample without a valid time"));
            }
            retain(data);
            retain(format);
            *out = make(Object::Sample { block: data, format, presentation });
        }
        0
    }

    // Core Video

    /// kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange ('420v'), what a picture not asked for as BGRA would be.
    const PIXEL_FORMAT_420V: u32 = 0x3432_3076;
    /// The bytes after each row of a fake picture, as Core Video pads rows.
    const PADDING: usize = 12;

    /// A picture `width` by `height` whose pixel at (x, y) is BGRA (b + x, g + y, r, 0x7F), with padding after each
    /// row that's never a pixel.
    fn pixels(width: usize, height: usize, (b, g, r): (u8, u8, u8), format: u32) -> CfRef {
        let stride = width * 4 + PADDING;
        let mut bytes = vec![0xAB; stride * height];
        for y in 0..height {
            for x in 0..width {
                bytes[y * stride + x * 4..][..4].copy_from_slice(&[b.wrapping_add(x as u8), g.wrapping_add(y as u8), r, 0x7F]);
            }
        }
        make(Object::Pixels { width, height, stride, bytes, format, locks: 0 })
    }

    /// The RGBA the module should make of [`pixels`].
    fn rgba(width: usize, height: usize, (b, g, r): (u8, u8, u8)) -> Vec<u8> {
        (0..height).flat_map(|y| (0..width).flat_map(move |x| [r, g.wrapping_add(y as u8), b.wrapping_add(x as u8), 255])).collect()
    }

    /// A pixel buffer's (width, height, stride, bytes, format, locks), as `f` reads or changes them.
    fn pixels_read<T: Default>(buffer: CfRef, f: impl FnOnce(&mut usize, &mut usize, &mut usize, &mut Vec<u8>, &mut u32, &mut i32) -> T) -> T {
        let read = read(buffer, |object| match object {
            Object::Pixels { width, height, stride, bytes, format, locks } => Some(f(width, height, stride, bytes, format, locks)),
            _ => None,
        });
        read.flatten().unwrap_or_else(|| {
            fail(format!("{buffer:?} isn't a pixel buffer"));
            T::default()
        })
    }

    unsafe extern "C" fn cv_lock(buffer: CfRef, flags: u64) -> i32 {
        if flags != LOCK_READ_ONLY {
            fail(String::from("a pixel buffer locked to be written"));
        }
        pixels_read(buffer, |_, _, _, _, _, locks| *locks += 1);
        0
    }

    unsafe extern "C" fn cv_unlock(buffer: CfRef, flags: u64) -> i32 {
        if flags != LOCK_READ_ONLY {
            fail(String::from("a pixel buffer unlocked with other flags than it was locked with"));
        }
        let was_locked = pixels_read(buffer, |_, _, _, _, _, locks| {
            let was = *locks;
            *locks = (was - 1).max(0);
            was > 0
        });
        if !was_locked {
            fail(String::from("a pixel buffer unlocked that wasn't locked"));
        }
        0
    }

    unsafe extern "C" fn cv_width(buffer: CfRef) -> usize {
        pixels_read(buffer, |width, _, _, _, _, _| *width)
    }

    unsafe extern "C" fn cv_height(buffer: CfRef) -> usize {
        pixels_read(buffer, |_, height, _, _, _, _| *height)
    }

    unsafe extern "C" fn cv_bytes_per_row(buffer: CfRef) -> usize {
        pixels_read(buffer, |_, _, stride, _, _, _| *stride)
    }

    unsafe extern "C" fn cv_base_address(buffer: CfRef) -> *mut c_void {
        // (The bytes stay where they are while the object's kept, wherever the map moves it)
        let base = pixels_read(buffer, |_, _, _, bytes, _, locks| if *locks > 0 { Some(bytes.as_mut_ptr().cast()) } else { None });
        base.unwrap_or_else(|| {
            fail(String::from("a pixel buffer's bytes asked for while it isn't locked"));
            std::ptr::null_mut()
        })
    }

    unsafe extern "C" fn cv_pixel_format(buffer: CfRef) -> u32 {
        pixels_read(buffer, |_, _, _, _, format, _| *format)
    }

    // VideoToolbox

    /// kVTCouldNotFindVideoDecoderErr, kVTVideoDecoderBadDataErr, kVTInvalidSessionErr.
    const NO_DECODER: OsStatus = -12906;
    const BAD_DATA: OsStatus = -12909;
    const INVALID_SESSION: OsStatus = -12903;

    /// What the fake decoder makes of a frame's units: a unit `[kind, width, height, b, g, r]` is a picture of
    /// [`pixels`] (kind 0x65, H.264's key frame slice, or 0x26, HEVC's), one held back until the session finishes
    /// (0xBB), or one not in BGRA (0xCC); a unit starting 0xDD is one VideoToolbox calls back about with an error and
    /// no picture, and one starting 0xEE fails the decode. Anything else (parameter sets, SEI) gives nothing.
    const PICTURE_H264: u8 = 0x65;
    const PICTURE_HEVC: u8 = 0x26;
    const HELD: u8 = 0xBB;
    const NOT_BGRA: u8 = 0xCC;
    const NO_PICTURE: u8 = 0xDD;
    const DAMAGED: u8 = 0xEE;

    unsafe extern "C" fn vt_session_create(_allocator: CfRef, format: CfRef, decoder_specification: CfRef, image_attributes: CfRef, callback: *const OutputCallbackRecord, out: *mut CfRef) -> OsStatus {
        with(|world| world.sessions += 1);
        let is_format = read(format, |object| matches!(object, Object::Format { .. })) == Some(true);
        let is_dictionary = read(image_attributes, |object| matches!(object, Object::Dictionary { .. })) == Some(true);
        if !decoder_specification.is_null() || !is_format || !is_dictionary {
            fail(String::from("a session not made from a format and image attributes"));
            return INVALID_PARAMETER;
        }
        if with(|world| world.refuse_sessions) {
            return NO_DECODER;
        }
        retain(format);
        // SAFETY: VideoToolbox copies the callback record it's given, and writes the session made.
        unsafe {
            let (callback, refcon) = ((*callback).callback, (*callback).refcon);
            *out = make(Object::Session { callback, refcon, format, held: Vec::new(), invalidated: false });
        }
        0
    }

    /// The session's callback and refcon, while it's valid.
    fn session_callback(session: CfRef) -> Option<(OutputCallback, *mut c_void)> {
        read(session, |object| match object {
            Object::Session { callback, refcon, invalidated: false, .. } => Some((*callback, *refcon)),
            _ => None,
        })
        .flatten()
    }

    /// A picture handed to the session's callback, lent for the call as VideoToolbox does, and released after.
    fn hand_back(callback: OutputCallback, refcon: *mut c_void, image: CfRef, presentation: CmTime) {
        callback(refcon, std::ptr::null_mut(), 0, 0, image, presentation, NO_TIME);
        release(image);
    }

    unsafe extern "C" fn vt_decode_frame(session: CfRef, sample: CfRef, flags: u32, frame_refcon: *mut c_void, _info_out: *mut u32) -> OsStatus {
        let Some((callback, refcon)) = session_callback(session) else { return INVALID_SESSION };
        let parts = read(sample, |object| if let Object::Sample { block, format, presentation } = object { Some((*block, *format, *presentation)) } else { None });
        let Some((block, format, presentation)) = parts.flatten() else { return INVALID_PARAMETER };
        let bytes = read(block, |object| if let Object::Block(bytes) = object { bytes.clone() } else { Vec::new() }).unwrap_or_default();
        let length_size = read(format, |object| if let Object::Format { length_size } = object { *length_size } else { 0 }).unwrap_or(0);
        with(|world| world.frames.push((bytes.clone(), flags)));
        let Some(units) = nal::length_prefixed(&bytes, length_size as usize) else { return BAD_DATA };
        for unit in units {
            match *unit {
                [DAMAGED, ..] => return BAD_DATA,
                [NO_PICTURE, ..] => callback(refcon, frame_refcon, BAD_DATA, 0, std::ptr::null(), presentation, NO_TIME),
                [kind @ (PICTURE_H264 | PICTURE_HEVC | NOT_BGRA | HELD), width, height, b, g, r] => {
                    let format = if kind == NOT_BGRA { PIXEL_FORMAT_420V } else { PIXEL_FORMAT_BGRA };
                    let image = pixels(usize::from(width), usize::from(height), (b, g, r), format);
                    if kind == HELD {
                        read(session, |object| {
                            if let Object::Session { held, .. } = object {
                                held.push((image, presentation));
                            }
                        });
                    } else {
                        hand_back(callback, refcon, image, presentation);
                    }
                }
                _ => {}
            }
        }
        0
    }

    unsafe extern "C" fn vt_finish_delayed(session: CfRef) -> OsStatus {
        with(|world| world.finishes += 1);
        let Some((callback, refcon)) = session_callback(session) else { return INVALID_SESSION };
        let held = read(session, |object| if let Object::Session { held, .. } = object { std::mem::take(held) } else { Vec::new() }).unwrap_or_default();
        for (image, presentation) in held {
            hand_back(callback, refcon, image, presentation);
        }
        0
    }

    unsafe extern "C" fn vt_wait_async(session: CfRef) -> OsStatus {
        if session_callback(session).is_none() { INVALID_SESSION } else { 0 }
    }

    unsafe extern "C" fn vt_invalidate(session: CfRef) {
        // (It calls back no more: what it held is let go)
        let held = read(session, |object| match object {
            Object::Session { held, invalidated, .. } => {
                *invalidated = true;
                std::mem::take(held)
            }
            _ => Vec::new(),
        });
        held.unwrap_or_default().into_iter().for_each(|(image, _)| release(image));
    }

    // AudioToolbox

    /// kAudioFormatUnsupportedPropertyError ('prop'), kAudioFormatUnsupportedDataFormatError ('fmt?'), which
    /// AudioConverterNew says of a conversion it can't do too, and what the fake converter says of a damaged packet.
    const UNSUPPORTED_PROPERTY: OsStatus = 0x7072_6F70;
    const UNSUPPORTED_FORMAT: OsStatus = 0x666D_743F;
    const BAD_PACKET: OsStatus = 0x2164_6174;

    /// The AudioSpecificConfig in an ES descriptor (after the decoder specific info's tag and four-byte length).
    fn config_in(cookie: &[u8]) -> Option<crate::aac::AacConfig> {
        let at = cookie.windows(4).position(|w| w == [5, 0x80, 0x80, 0x80])?;
        let length = usize::from(*cookie.get(at + 4)?);
        crate::aac::config(cookie.get(at + 5..at + 5 + length)?)
    }

    unsafe extern "C" fn audio_format_get_property(property: u32, specifier_size: u32, specifier: *const c_void, size: *mut u32, data: *mut c_void) -> OsStatus {
        if property != PROPERTY_FORMAT_INFO {
            return UNSUPPORTED_PROPERTY;
        }
        // SAFETY: AudioToolbox reads the cookie, `specifier_size` bytes, and fills in the description whose size it's
        // told.
        unsafe {
            let cookie = std::slice::from_raw_parts(specifier.cast::<u8>(), specifier_size as usize).to_vec();
            let config = config_in(&cookie);
            with(|world| world.format_cookies.push(cookie));
            if *size as usize != std::mem::size_of::<StreamDescription>() {
                fail(String::from("a description of another size"));
                return INVALID_PARAMETER;
            }
            let Some(config) = config else { return UNSUPPORTED_FORMAT };
            let description = &mut *data.cast::<StreamDescription>();
            description.format_id = FORMAT_AAC;
            description.sample_rate = f64::from(config.sample_rate);
            description.channels_per_frame = u32::from(config.channels);
            description.frames_per_packet = config.frame_length;
        }
        0
    }

    unsafe extern "C" fn converter_new(from: *const StreamDescription, to: *const StreamDescription, out: *mut CfRef) -> OsStatus {
        // SAFETY: AudioToolbox reads both descriptions and writes the converter made.
        unsafe {
            with(|world| world.outputs.push(*to));
            if with(|world| world.refuse_converters) {
                return UNSUPPORTED_FORMAT;
            }
            *out = make(Object::Converter { from: *from, to: *to, cookie: Vec::new() });
        }
        0
    }

    unsafe extern "C" fn converter_dispose(converter: CfRef) -> OsStatus {
        let disposed = with(|world| {
            let is_converter = matches!(world.objects.get(&id(converter)), Some(Fake { object: Object::Converter { .. }, .. }));
            is_converter && world.objects.remove(&id(converter)).is_some()
        });
        if !disposed {
            fail(format!("{converter:?} disposed of, but it isn't a converter"));
            return INVALID_PARAMETER;
        }
        with(|world| world.disposed += 1);
        0
    }

    unsafe extern "C" fn converter_set_property(converter: CfRef, property: u32, size: u32, data: *const c_void) -> OsStatus {
        if property != PROPERTY_MAGIC_COOKIE {
            return UNSUPPORTED_PROPERTY;
        }
        // SAFETY: AudioToolbox reads `size` bytes of the cookie.
        let cookie = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize).to_vec() };
        with(|world| world.converter_cookies.push(cookie.clone()));
        read(converter, |object| {
            if let Object::Converter { cookie: kept, .. } = object {
                *kept = cookie;
            }
        });
        0
    }

    /// The fake converter's input and output descriptions, the output at the rate SBR doubles to when its cookie
    /// says so.
    fn converter_formats(converter: CfRef) -> Option<(StreamDescription, StreamDescription)> {
        read(converter, |object| match object {
            Object::Converter { from, to, cookie } => {
                let rate = config_in(cookie).and_then(|config| config.sbr_rate).map_or(to.sample_rate, f64::from);
                Some((*from, StreamDescription { sample_rate: rate, ..*to }))
            }
            _ => None,
        })
        .flatten()
    }

    unsafe extern "C" fn converter_get_property(converter: CfRef, property: u32, size: *mut u32, data: *mut c_void) -> OsStatus {
        if property != PROPERTY_OUTPUT_DESCRIPTION {
            return UNSUPPORTED_PROPERTY;
        }
        let Some((_, given)) = converter_formats(converter) else { return INVALID_PARAMETER };
        // SAFETY: AudioToolbox fills in the description whose size it's told.
        unsafe {
            if *size as usize != std::mem::size_of::<StreamDescription>() {
                return INVALID_PARAMETER;
            }
            *data.cast::<StreamDescription>() = given;
        }
        0
    }

    /// The fake decoder's sample for a packet starting `first`, of channel `channel`.
    fn sample(first: u8, channel: usize) -> f32 {
        (f32::from(first) - 128.0) / 256.0 * if channel == 0 { 1.0 } else { -1.0 }
    }

    /// AudioConverterFillComplexBuffer as Apple's AAC decoder does it: asking `input` for packets, one at a time,
    /// while the output has room for another's frames, and stopping at an error from either, saying what it gave.
    unsafe extern "C" fn converter_fill(converter: CfRef, input: InputProc, user: *mut c_void, packets: *mut u32, output: *mut AudioBufferList, descriptions: *mut PacketDescription) -> OsStatus {
        let Some((from, to)) = converter_formats(converter) else { return INVALID_PARAMETER };
        if !descriptions.is_null() {
            fail(String::from("packet descriptions asked for of PCM"));
        }
        let channels = to.channels_per_frame as usize;
        let frames_per_packet = (f64::from(from.frames_per_packet) * to.sample_rate / from.sample_rate) as usize;
        // SAFETY: the caller gives the room it has in frames, and a list of one buffer with room for that many; what
        // `input` gives is read before it's called again, as AudioToolbox does.
        unsafe {
            let room = *packets as usize;
            let out = &mut (*output).buffers[0];
            if (*output).count != 1 || (out.size as usize) < room * channels * 4 || out.channels as usize != channels {
                fail(String::from("an output list without room for the frames it says"));
                return INVALID_PARAMETER;
            }
            let samples = out.data.cast::<f32>();
            let mut given = 0;
            let mut status = 0;
            while given + frames_per_packet <= room {
                let mut count = 1u32;
                let mut list = AudioBufferList { count: 1, buffers: [AudioBuffer { channels: 0, size: 0, data: std::ptr::null_mut() }] };
                let mut description: *mut PacketDescription = std::ptr::null_mut();
                status = input(converter, &mut count, &mut list, &mut description, user);
                if status != 0 || count == 0 {
                    break;
                }
                if list.count != 1 || description.is_null() {
                    fail(String::from("an AAC packet given without its buffer and description"));
                    return INVALID_PARAMETER;
                }
                let packet = std::slice::from_raw_parts(list.buffers[0].data.cast::<u8>(), list.buffers[0].size as usize).to_vec();
                let description = *description;
                with(|world| world.packets.push((packet.clone(), list.buffers[0].channels, description)));
                if packet.first() == Some(&0xFF) {
                    status = BAD_PACKET;
                    break;
                }
                for frame in 0..frames_per_packet {
                    for channel in 0..channels {
                        samples.add((given + frame) * channels + channel).write(sample(packet[0], channel));
                    }
                }
                given += frames_per_packet;
            }
            *packets = given as u32;
            out.size = (given * channels * 4) as u32;
            status
        }
    }

    static FAKE: Api = Api {
        cf_release,
        cf_dictionary_create,
        cf_number_create,
        dictionary_callbacks,
        pixel_format_key,
        cm_format_h264,
        cm_format_hevc,
        cm_block_create,
        cm_block_replace,
        cm_sample_create,
        cv_lock,
        cv_unlock,
        cv_width,
        cv_height,
        cv_bytes_per_row,
        cv_base_address,
        cv_pixel_format,
        vt_session_create,
        vt_decode_frame,
        vt_finish_delayed,
        vt_wait_async,
        vt_invalidate,
        audio_format_get_property,
        converter_new,
        converter_dispose,
        converter_set_property,
        converter_get_property,
        converter_fill,
    };

    // Streams

    const SPS: &[u8] = &[0x67, 0x42, 0x00, 0x1E];
    const PPS: &[u8] = &[0x68, 0xCE, 0x38, 0x80];
    const VPS_HEVC: &[u8] = &[0x40, 0x01, 0x0C];
    const SPS_HEVC: &[u8] = &[0x42, 0x01, 0x01];
    const PPS_HEVC: &[u8] = &[0x44, 0x01, 0xC1];
    /// An SEI unit, which isn't a parameter set (in H.264 or HEVC).
    const SEI: &[u8] = &[0x06, 0x05, 0x11];

    /// An `avcC` with units' lengths in `length_size` bytes.
    fn avcc(length_size: u8, sps: &[&[u8]], pps: &[&[u8]]) -> Vec<u8> {
        let mut config = vec![1, 0x42, 0, 0x1E, 0xFC | (length_size - 1), 0xE0 | sps.len() as u8];
        for set in sps {
            config.extend((set.len() as u16).to_be_bytes());
            config.extend_from_slice(set);
        }
        config.push(pps.len() as u8);
        for set in pps {
            config.extend((set.len() as u16).to_be_bytes());
            config.extend_from_slice(set);
        }
        config
    }

    /// An `hvcC` with four-byte lengths, each set an array of its own.
    fn hvcc(sets: &[&[u8]]) -> Vec<u8> {
        let mut config = vec![0; 23];
        config[0] = 1;
        config[21] = 0x0F;
        config[22] = sets.len() as u8;
        for set in sets {
            config.push(0x80 | nal::hevc_type(set));
            config.extend(1u16.to_be_bytes());
            config.extend((set.len() as u16).to_be_bytes());
            config.extend_from_slice(set);
        }
        config
    }

    /// Units each after its length in `length_size` bytes.
    fn prefixed(length_size: usize, units: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        for unit in units {
            out.extend_from_slice(&(unit.len() as u32).to_be_bytes()[4 - length_size..]);
            out.extend_from_slice(unit);
        }
        out
    }

    /// A fake picture unit (see [`PICTURE_H264`]).
    fn picture(kind: u8, width: u8, height: u8, colour: (u8, u8, u8)) -> Vec<u8> {
        vec![kind, width, height, colour.0, colour.1, colour.2]
    }

    /// An avcC's session is made from its parameter sets and NAL length size, asked for pictures as BGRA, and hands
    /// back each frame's picture in RGBA (each row's padding left out) with its tag, in the order frames are decoded.
    #[test]
    fn an_avcc_stream_decodes_to_rgba_pictures_with_their_tags_in_decode_order() {
        begin();
        let mut video = Video::open_with(&FAKE, VideoCodec::H264, &avcc(2, &[SPS], &[PPS])).unwrap();
        with(|world| {
            assert_eq!(world.formats, [(VideoCodec::H264, vec![SPS.to_vec(), PPS.to_vec()], 2)]);
            assert_eq!(world.attributes, [(PIXEL_KEY, Some(PIXEL_FORMAT_BGRA as i32))]);
            assert_eq!(world.sessions, 1);
        });
        let mut tags = Vec::new();
        for (tag, colour) in [(30, (10, 20, 30)), (10, (40, 50, 60)), (20, (70, 80, 90))] {
            let frame = prefixed(2, &[SEI, &picture(PICTURE_H264, 3, 2, colour)]);
            let pictures = video.decode(&frame, tag).unwrap();
            assert_eq!(pictures, [Picture { tag, width: 3, height: 2, rgba: rgba(3, 2, colour) }]);
            tags.push(pictures[0].tag);
            assert_eq!(with(|world| world.frames.last().cloned()), Some((frame, 0)));
        }
        assert_eq!(tags, [30, 10, 20]);
        drop(video);
        done();
    }

    /// A picture not in BGRA, or a callback with an error and no picture, gives nothing; a frame the decoder refuses
    /// says so; and a picture held back comes at the stream's end (or is let go with the decoder).
    #[test]
    fn frames_without_pictures_damaged_frames_and_held_pictures() {
        begin();
        let mut video = Video::open_with(&FAKE, VideoCodec::H264, &avcc(4, &[SPS], &[PPS])).unwrap();
        assert_eq!(video.decode(&prefixed(4, &[&picture(NOT_BGRA, 2, 2, (1, 2, 3))]), 1), Ok(Vec::new()));
        assert_eq!(video.decode(&prefixed(4, &[&[NO_PICTURE, 0]]), 2), Ok(Vec::new()));
        assert_eq!(video.decode(&prefixed(4, &[&[DAMAGED, 0]]), 3), Err(CodecError::Decode(format!("Decoding failed (OSStatus {BAD_DATA})."))));
        assert_eq!(video.decode(&prefixed(4, &[&picture(HELD, 1, 1, (4, 5, 6))]), 4), Ok(Vec::new()));
        assert_eq!(video.finish(), Ok(vec![Picture { tag: 4, width: 1, height: 1, rgba: rgba(1, 1, (4, 5, 6)) }]));
        assert_eq!(with(|world| world.finishes), 1);
        assert_eq!(video.decode(&prefixed(4, &[&picture(HELD, 1, 1, (7, 8, 9))]), 5), Ok(Vec::new()));
        drop(video);
        done();
    }

    /// A picture handed back by a frame whose decode then failed waits for the next decode, unless a reset drops it.
    #[test]
    fn a_reset_drops_the_pictures_waiting() {
        begin();
        let mut video = Video::open_with(&FAKE, VideoCodec::H264, &avcc(4, &[SPS], &[PPS])).unwrap();
        let (first, second) = (picture(PICTURE_H264, 1, 1, (1, 1, 1)), picture(PICTURE_H264, 1, 1, (2, 2, 2)));
        let tags = |pictures: Vec<Picture>| pictures.iter().map(|p| p.tag).collect::<Vec<_>>();
        assert!(video.decode(&prefixed(4, &[&first, &[DAMAGED]]), 1).is_err());
        assert_eq!(tags(video.decode(&prefixed(4, &[&second]), 2).unwrap()), [1, 2]);
        assert!(video.decode(&prefixed(4, &[&first, &[DAMAGED]]), 3).is_err());
        video.reset();
        assert_eq!(tags(video.decode(&prefixed(4, &[&second]), 4).unwrap()), [4]);
        assert_eq!(video.finish(), Ok(Vec::new()));
        drop(video);
        done();
    }

    /// Annex B frames make no session until parameter sets come; then the session is made from them (H.264's SPS and
    /// PPS, HEVC's VPS, SPS and PPS, never an SEI), and each frame's units are decoded after four-byte lengths.
    #[test]
    fn annex_b_frames_make_a_session_from_the_first_parameter_sets() {
        for (codec, sets, kind) in [(VideoCodec::H264, vec![SPS, PPS], PICTURE_H264), (VideoCodec::Hevc, vec![VPS_HEVC, SPS_HEVC, PPS_HEVC], PICTURE_HEVC)] {
            begin();
            let mut video = Video::open_with(&FAKE, codec, &[]).unwrap();
            let slice = picture(kind, 2, 1, (10, 20, 30));
            let expected = |tag| vec![Picture { tag, width: 2, height: 1, rgba: rgba(2, 1, (10, 20, 30)) }];
            assert_eq!(video.decode(&[&[0, 0, 0, 1][..], &slice].concat(), 1), Ok(Vec::new()));
            assert_eq!(with(|world| (world.sessions, world.frames.len())), (0, 0));
            let units: Vec<&[u8]> = sets.iter().copied().chain([SEI, &slice]).collect();
            // (Four- and three-byte start codes in turn)
            let mut frame = Vec::new();
            for (n, unit) in units.iter().enumerate() {
                frame.extend_from_slice(if n % 2 == 0 { &[0, 0, 0, 1] } else { &[0, 0, 1] });
                frame.extend_from_slice(unit);
            }
            assert_eq!(video.decode(&frame, 2), Ok(expected(2)));
            with(|world| {
                assert_eq!(world.formats, [(codec, sets.iter().map(|s| s.to_vec()).collect(), 4)]);
                assert_eq!(world.sessions, 1);
                assert_eq!(world.frames, [(prefixed(4, &units), 0)]);
            });
            assert_eq!(video.decode(&[&[0, 0, 1][..], &slice].concat(), 3), Ok(expected(3)));
            assert_eq!(with(|world| (world.sessions, world.frames.last().map(|f| f.0.clone()))), (1, Some(prefixed(4, &[&slice]))));
            drop(video);
            done();
        }
    }

    /// A damaged setup, or one macOS doesn't take, is the setup's error; a codec with no decoder is missing, saying
    /// why; and what was made on the way is released.
    #[test]
    fn video_setups_that_fail_say_why() {
        begin();
        assert_eq!(Video::open_with(&FAKE, VideoCodec::H264, &[1, 2]).err(), Some(CodecError::Setup(String::from("The H.264 setup is damaged."))));
        assert_eq!(Video::open_with(&FAKE, VideoCodec::H264, &avcc(4, &[], &[])).err(), Some(CodecError::Setup(format!("macOS didn't take the H.264 setup (OSStatus {INVALID_PARAMETER})."))));
        with(|world| world.refuse_sessions = true);
        let hevc = hvcc(&[VPS_HEVC, SPS_HEVC, PPS_HEVC]);
        assert_eq!(Video::open_with(&FAKE, VideoCodec::Hevc, &hevc).err(), Some(CodecError::Missing(format!("HEVC can't be decoded here: this Mac may have no HEVC decoder (OSStatus {NO_DECODER})."))));
        assert_eq!(with(|world| world.formats.last().cloned()), Some((VideoCodec::Hevc, vec![VPS_HEVC.to_vec(), SPS_HEVC.to_vec(), PPS_HEVC.to_vec()], 4)));
        // (An Annex B stream finds out with its first parameter sets)
        let mut video = Video::open_with(&FAKE, VideoCodec::H264, &[]).unwrap();
        let frame = [&[0, 0, 1][..], SPS, &[0, 0, 1], PPS].concat();
        assert_eq!(video.decode(&frame, 1).err(), Some(CodecError::Missing(format!("H.264 can't be decoded here: this Mac's decoder didn't take it (OSStatus {NO_DECODER})."))));
        drop(video);
        done();
    }

    /// AAC's setup goes to AudioToolbox as an ES descriptor; the converter is asked for float samples of the stream's
    /// channels; each packet is fed with its description, its samples gathered in order, and a packet that can't be
    /// decoded becomes a frame's silence; the converter is disposed of.
    #[test]
    fn aac_packets_decode_in_order_and_a_damaged_one_is_silence() {
        begin();
        let config = [0x12, 0x10];
        let packets: [&[u8]; 3] = [&[0x90, 1, 2], &[0xFF, 0xF1], &[0x40, 3]];
        let sound = decode_aac_with(&FAKE, &config, 2, &packets).unwrap();
        let frame = |first: u8| (0..1024).flat_map(|_| [sample(first, 0), sample(first, 1)]).collect::<Vec<f32>>();
        assert_eq!((sound.sample_rate, sound.channels), (44_100, 2));
        assert_eq!(sound.samples, [frame(0x90), vec![0.0; 2048], frame(0x40)].concat());
        let cookie = crate::aac::es_descriptor(&config);
        with(|world| {
            assert_eq!(world.format_cookies, std::slice::from_ref(&cookie));
            assert_eq!(world.converter_cookies, [cookie]);
            let to = StreamDescription { sample_rate: 44_100.0, format_id: FORMAT_LINEAR_PCM, format_flags: FLOAT_PACKED, bytes_per_packet: 8, frames_per_packet: 1, bytes_per_frame: 8, channels_per_frame: 2, bits_per_channel: 32, reserved: 0 };
            assert_eq!(world.outputs, [to]);
            let fed: Vec<(Vec<u8>, u32, PacketDescription)> = packets.iter().map(|p| (p.to_vec(), 2, PacketDescription { start_offset: 0, variable_frames: 0, size: p.len() as u32 })).collect();
            assert_eq!(world.packets, fed);
            assert_eq!(world.disposed, 1);
        });
        done();
    }

    /// The rate the converter says it gives (SBR's, double the core's) is the sound's, with a packet's frames doubled.
    #[test]
    fn aac_with_sbr_takes_the_rate_the_converter_gives() {
        begin();
        // HE-AAC signalled explicitly: 24 kHz, SBR to 48 kHz, stereo
        let sound = decode_aac_with(&FAKE, &[0x2B, 0x11, 0x88, 0x00], 2, &[&[0x10]]).unwrap();
        assert_eq!((sound.sample_rate, sound.channels, sound.samples.len()), (48_000, 2, 2048 * 2));
        assert_eq!(sound.samples[..2], [sample(0x10, 0), sample(0x10, 1)]);
        assert_eq!(with(|world| world.outputs.iter().map(|o| o.sample_rate).collect::<Vec<_>>()), [24_000.0]);
        assert_eq!(with(|world| world.disposed), 1);
        done();
    }

    /// A damaged setup, one whose channels macOS can't tell, and a converter that won't open each say so, with
    /// nothing left made.
    #[test]
    fn aac_setups_that_fail_say_why() {
        begin();
        assert_eq!(decode_aac_with(&FAKE, &[], 2, &[]), Err(CodecError::Setup(String::from("The AAC setup is damaged."))));
        // (Channel configuration 0: its channels are in the stream)
        assert_eq!(decode_aac_with(&FAKE, &[0x12, 0x00], 0, &[]), Err(CodecError::Setup(String::from("macOS can't tell this AAC's channels or rate."))));
        with(|world| world.refuse_converters = true);
        assert_eq!(decode_aac_with(&FAKE, &[0x12, 0x10], 2, &[]), Err(CodecError::Missing(format!("macOS's AAC decoder didn't open (OSStatus {UNSUPPORTED_FORMAT})."))));
        assert_eq!(with(|world| world.disposed), 0);
        done();
    }
}
