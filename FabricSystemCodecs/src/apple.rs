//! macOS: VideoToolbox for H.264 and HEVC (a `VTDecompressionSession`, its pictures asked for as BGRA so VideoToolbox
//! applies the stream's own colours), and AudioToolbox's `AudioConverter` for AAC (its setup given as the ES
//! descriptor Apple's decoders take for a magic cookie, as FFmpeg's AudioToolbox decoder gives it). Their C functions
//! are declared here, as Fabric Audio's AudioQueue is.
//!
//! VideoToolbox decodes each frame as it's given and hands its picture back at once, in the order frames are decoded
//! (not shown), each with the time it was given, which is its tag.

use crate::nal::{self, ParameterSets};
use crate::{CodecError, Picture, Sound, VideoCodec};
use std::ffi::c_void;
use std::sync::Mutex;

type OsStatus = i32;
type CfRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CmTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

/// kCMTimeFlags_Valid.
const TIME_VALID: u32 = 1;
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
struct Opaque {
    _private: [u8; 0],
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: Opaque;
    static kCFTypeDictionaryValueCallBacks: Opaque;
    fn CFRelease(cf: CfRef);
    fn CFDictionaryCreate(allocator: CfRef, keys: *const CfRef, values: *const CfRef, count: isize, key_callbacks: *const Opaque, value_callbacks: *const Opaque) -> CfRef;
    fn CFNumberCreate(allocator: CfRef, kind: isize, value: *const c_void) -> CfRef;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(allocator: CfRef, count: usize, pointers: *const *const u8, sizes: *const usize, nal_unit_header_length: i32, out: *mut CfRef) -> OsStatus;
    fn CMVideoFormatDescriptionCreateFromHEVCParameterSets(allocator: CfRef, count: usize, pointers: *const *const u8, sizes: *const usize, nal_unit_header_length: i32, extensions: CfRef, out: *mut CfRef) -> OsStatus;
    fn CMBlockBufferCreateWithMemoryBlock(structure_allocator: CfRef, memory: *mut c_void, length: usize, block_allocator: CfRef, custom_source: *const c_void, offset: usize, data_length: usize, flags: u32, out: *mut CfRef) -> OsStatus;
    fn CMBlockBufferReplaceDataBytes(source: *const c_void, destination: CfRef, offset: usize, length: usize) -> OsStatus;
    fn CMSampleBufferCreateReady(allocator: CfRef, data: CfRef, format: CfRef, samples: isize, timings: isize, timing: *const SampleTimingInfo, sizes_count: isize, sizes: *const usize, out: *mut CfRef) -> OsStatus;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: CfRef;
    fn CVPixelBufferLockBaseAddress(buffer: CfRef, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: CfRef, flags: u64) -> i32;
    fn CVPixelBufferGetWidth(buffer: CfRef) -> usize;
    fn CVPixelBufferGetHeight(buffer: CfRef) -> usize;
    fn CVPixelBufferGetBytesPerRow(buffer: CfRef) -> usize;
    fn CVPixelBufferGetBaseAddress(buffer: CfRef) -> *mut c_void;
    fn CVPixelBufferGetPixelFormatType(buffer: CfRef) -> u32;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTDecompressionSessionCreate(allocator: CfRef, format: CfRef, decoder_specification: CfRef, image_attributes: CfRef, callback: *const OutputCallbackRecord, out: *mut CfRef) -> OsStatus;
    fn VTDecompressionSessionDecodeFrame(session: CfRef, sample: CfRef, flags: u32, frame_refcon: *mut c_void, info_out: *mut u32) -> OsStatus;
    fn VTDecompressionSessionFinishDelayedFrames(session: CfRef) -> OsStatus;
    fn VTDecompressionSessionWaitForAsynchronousFrames(session: CfRef) -> OsStatus;
    fn VTDecompressionSessionInvalidate(session: CfRef);
}

/// kCVPixelFormatType_32BGRA ('BGRA'), kCFNumberSInt32Type, kCVPixelBufferLock_ReadOnly,
/// kCMBlockBufferAssureMemoryNowFlag.
const PIXEL_FORMAT_BGRA: u32 = 0x4247_5241;
const NUMBER_SINT32: isize = 3;
const LOCK_READ_ONLY: u64 = 1;
const BLOCK_ASSURE_MEMORY_NOW: u32 = 1;

/// A Core Foundation object, released when dropped.
struct Cf(CfRef);

impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this holds one reference to the object, given back here.
            unsafe { CFRelease(self.0) };
        }
    }
}

fn check(what: &str, status: OsStatus) -> Result<(), CodecError> {
    if status != 0 { Err(CodecError::Decode(format!("{what} failed (OSStatus {status})."))) } else { Ok(()) }
}

/// The pictures VideoToolbox hands back, as its callback gathers them.
type Gathering = Mutex<Vec<Picture>>;

extern "C" fn decoded(refcon: *mut c_void, _frame: *mut c_void, status: OsStatus, _flags: u32, image: CfRef, presentation: CmTime, _duration: CmTime) {
    if status != 0 || image.is_null() {
        return;
    }
    // SAFETY: `refcon` is the session's Gathering, which outlives it (the session is invalidated first); `image` is a
    // CVPixelBuffer in BGRA, as asked for, locked while it's read.
    unsafe {
        let gathering = &*(refcon as *const Gathering);
        if CVPixelBufferGetPixelFormatType(image) != PIXEL_FORMAT_BGRA || CVPixelBufferLockBaseAddress(image, LOCK_READ_ONLY) != 0 {
            return;
        }
        let (width, height, stride) = (CVPixelBufferGetWidth(image), CVPixelBufferGetHeight(image), CVPixelBufferGetBytesPerRow(image));
        let base = CVPixelBufferGetBaseAddress(image) as *const u8;
        if !base.is_null() && width > 0 && height > 0 && stride >= width * 4 {
            let bytes = std::slice::from_raw_parts(base, stride * (height - 1) + width * 4);
            let mut rgba = Vec::with_capacity(width * height * 4);
            for row in bytes.chunks(stride).take(height) {
                for bgra in row[..width * 4].as_chunks::<4>().0 {
                    rgba.extend_from_slice(&[bgra[2], bgra[1], bgra[0], 255]);
                }
            }
            if let Ok(mut list) = gathering.lock() {
                list.push(Picture { tag: presentation.value, width: width as u32, height: height as u32, rgba });
            }
        }
        CVPixelBufferUnlockBaseAddress(image, LOCK_READ_ONLY);
    }
}

/// An open decompression session and what it needs.
struct Session {
    session: Cf,
    format: Cf,
}

impl Session {
    fn new(codec: VideoCodec, sets: &ParameterSets, gathering: &Gathering) -> Result<Session, CodecError> {
        let pointers: Vec<*const u8> = sets.sets.iter().map(|s| s.as_ptr()).collect();
        let sizes: Vec<usize> = sets.sets.iter().map(Vec::len).collect();
        let mut format = Cf(std::ptr::null());
        // SAFETY: the parameter sets are each a pointer and size of bytes that live through the call; the
        // description made is released with `format`.
        let status = unsafe {
            match codec {
                VideoCodec::H264 => CMVideoFormatDescriptionCreateFromH264ParameterSets(std::ptr::null(), pointers.len(), pointers.as_ptr(), sizes.as_ptr(), sets.length_size as i32, &mut format.0),
                VideoCodec::Hevc => CMVideoFormatDescriptionCreateFromHEVCParameterSets(std::ptr::null(), pointers.len(), pointers.as_ptr(), sizes.as_ptr(), sets.length_size as i32, std::ptr::null(), &mut format.0),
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
            let number = Cf(CFNumberCreate(std::ptr::null(), NUMBER_SINT32, (&bgra as *const i32).cast()));
            let keys = [kCVPixelBufferPixelFormatTypeKey];
            let values = [number.0];
            let attributes = Cf(CFDictionaryCreate(std::ptr::null(), keys.as_ptr(), values.as_ptr(), 1, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks));
            let record = OutputCallbackRecord { callback: decoded, refcon: (gathering as *const Gathering).cast_mut().cast() };
            let mut session = Cf(std::ptr::null());
            let status = VTDecompressionSessionCreate(std::ptr::null(), format.0, std::ptr::null(), attributes.0, &record, &mut session.0);
            if status != 0 {
                let why = if codec == VideoCodec::Hevc { "this Mac may have no HEVC decoder" } else { "this Mac's decoder didn't take it" };
                return Err(CodecError::Missing(format!("{} can't be decoded here: {why} (OSStatus {status}).", codec.name())));
            }
            Ok(Session { session, format })
        }
    }

    /// Decodes one frame (its units after their lengths, as the session's setup says), tagged.
    fn decode(&self, data: &[u8], tag: i64) -> Result<(), CodecError> {
        // SAFETY: the block buffer is made with room for the data and filled with it; the sample buffer refers to it;
        // both are released with their Cfs once the frame's decoded (VideoToolbox keeps what it needs).
        unsafe {
            let mut block = Cf(std::ptr::null());
            check("Holding a frame", CMBlockBufferCreateWithMemoryBlock(std::ptr::null(), std::ptr::null_mut(), data.len(), std::ptr::null(), std::ptr::null(), 0, data.len(), BLOCK_ASSURE_MEMORY_NOW, &mut block.0))?;
            check("Holding a frame", CMBlockBufferReplaceDataBytes(data.as_ptr().cast(), block.0, 0, data.len()))?;
            let timing = SampleTimingInfo { duration: NO_TIME, presentation: CmTime { value: tag, timescale: 1, flags: TIME_VALID, epoch: 0 }, decode: NO_TIME };
            let size = data.len();
            let mut sample = Cf(std::ptr::null());
            check("Holding a frame", CMSampleBufferCreateReady(std::ptr::null(), block.0, self.format.0, 1, 1, &timing, 1, &size, &mut sample.0))?;
            // (Decoded now, its picture handed back before this returns)
            check("Decoding", VTDecompressionSessionDecodeFrame(self.session.0, sample.0, 0, std::ptr::null_mut(), std::ptr::null_mut()))?;
            VTDecompressionSessionWaitForAsynchronousFrames(self.session.0);
        }
        Ok(())
    }

    fn finish(&self) {
        // SAFETY: the session is open.
        unsafe {
            VTDecompressionSessionFinishDelayedFrames(self.session.0);
            VTDecompressionSessionWaitForAsynchronousFrames(self.session.0);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the session is invalidated (it calls back no more) before it's released.
        unsafe { VTDecompressionSessionInvalidate(self.session.0) };
    }
}

/// A video decoder.
pub struct Video {
    codec: VideoCodec,
    /// Made from the setup, or from the parameter sets in the stream (Annex B) once they come.
    session: Option<Session>,
    /// Whether frames come as Annex B, to be turned into units after four-byte lengths.
    annex_b: bool,
    /// Where the callback gathers pictures; boxed, so it stays where the session was told it is.
    gathering: Box<Gathering>,
}

impl Video {
    pub fn open(codec: VideoCodec, config: &[u8]) -> Result<Video, CodecError> {
        let gathering = Box::new(Mutex::new(Vec::new()));
        let session = if config.is_empty() {
            None
        } else {
            let sets = match codec {
                VideoCodec::H264 => nal::avcc(config),
                VideoCodec::Hevc => nal::hvcc(config),
            }
            .ok_or_else(|| CodecError::Setup(format!("The {} setup is damaged.", codec.name())))?;
            Some(Session::new(codec, &sets, &gathering)?)
        };
        Ok(Video { codec, session, annex_b: config.is_empty(), gathering })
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
                self.session = Some(Session::new(self.codec, &ParameterSets { length_size: 4, sets }, &self.gathering)?);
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
        self.gathering.lock().map(|mut list| std::mem::take(&mut *list)).unwrap_or_default()
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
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
struct AudioBuffer {
    channels: u32,
    size: u32,
    data: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    count: u32,
    buffers: [AudioBuffer; 1],
}

#[repr(C)]
struct PacketDescription {
    start_offset: i64,
    variable_frames: u32,
    size: u32,
}

type InputProc = extern "C" fn(converter: CfRef, packets: *mut u32, data: *mut AudioBufferList, descriptions: *mut *mut PacketDescription, user: *mut c_void) -> OsStatus;

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioFormatGetProperty(property: u32, specifier_size: u32, specifier: *const c_void, size: *mut u32, data: *mut c_void) -> OsStatus;
    fn AudioConverterNew(from: *const StreamDescription, to: *const StreamDescription, out: *mut CfRef) -> OsStatus;
    fn AudioConverterDispose(converter: CfRef) -> OsStatus;
    fn AudioConverterSetProperty(converter: CfRef, property: u32, size: u32, data: *const c_void) -> OsStatus;
    fn AudioConverterGetProperty(converter: CfRef, property: u32, size: *mut u32, data: *mut c_void) -> OsStatus;
    fn AudioConverterFillComplexBuffer(converter: CfRef, input: InputProc, user: *mut c_void, packets: *mut u32, output: *mut AudioBufferList, descriptions: *mut PacketDescription) -> OsStatus;
}

/// 'aac ', 'lpcm', kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked, 'fmti', 'dmgc', 'acod'.
const FORMAT_AAC: u32 = 0x6161_6320;
const FORMAT_LINEAR_PCM: u32 = 0x6C70_636D;
const FLOAT_PACKED: u32 = 1 | 8;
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
struct Converter(CfRef);

impl Drop for Converter {
    fn drop(&mut self) {
        // SAFETY: the converter was made by AudioConverterNew and is disposed of only here.
        unsafe { AudioConverterDispose(self.0) };
    }
}

/// AAC decoded by AudioToolbox, every packet, in order.
pub fn decode_aac(config: &[u8], channels: u16, packets: &[&[u8]]) -> Result<Sound, CodecError> {
    let setup = crate::aac::config(config).ok_or_else(|| CodecError::Setup(String::from("The AAC setup is damaged.")))?;
    let cookie = crate::aac::es_descriptor(config);
    let mut from = StreamDescription { sample_rate: f64::from(setup.sample_rate), format_id: FORMAT_AAC, frames_per_packet: setup.frame_length, channels_per_frame: u32::from(channels), ..StreamDescription::default() };
    let mut size = std::mem::size_of::<StreamDescription>() as u32;
    // SAFETY: AudioToolbox reads the cookie and fills in the description, whose size it's told.
    unsafe {
        check("Reading the AAC setup", AudioFormatGetProperty(PROPERTY_FORMAT_INFO, cookie.len() as u32, cookie.as_ptr().cast(), &mut size, (&mut from as *mut StreamDescription).cast()))?;
    }
    if from.channels_per_frame == 0 || from.sample_rate <= 0.0 {
        return Err(CodecError::Setup(String::from("macOS can't tell this AAC's channels or rate.")));
    }
    let out_channels = from.channels_per_frame;
    let to = StreamDescription { sample_rate: from.sample_rate, format_id: FORMAT_LINEAR_PCM, format_flags: FLOAT_PACKED, bytes_per_packet: 4 * out_channels, frames_per_packet: 1, bytes_per_frame: 4 * out_channels, channels_per_frame: out_channels, bits_per_channel: 32, reserved: 0 };
    let mut converter = Converter(std::ptr::null());
    // SAFETY: the descriptions are filled in; the converter made is disposed of with `converter`; the cookie is read
    // during the call.
    unsafe {
        let status = AudioConverterNew(&from, &to, &mut converter.0);
        if status != 0 {
            return Err(CodecError::Missing(format!("macOS's AAC decoder didn't open (OSStatus {status}).")));
        }
        check("Giving the AAC setup", AudioConverterSetProperty(converter.0, PROPERTY_MAGIC_COOKIE, cookie.len() as u32, cookie.as_ptr().cast()))?;
    }
    // What it gives: the rate SBR doubles to, when the stream has it
    let mut given = to;
    let mut size = std::mem::size_of::<StreamDescription>() as u32;
    // SAFETY: the converter fills in its output's description, whose size it's told.
    let rate = if unsafe { AudioConverterGetProperty(converter.0, PROPERTY_OUTPUT_DESCRIPTION, &mut size, (&mut given as *mut StreamDescription).cast()) } == 0 { given.sample_rate } else { to.sample_rate };
    let frame_room = (setup.frame_length as usize * 2).max(2048);
    let mut sound = crate::Gathered::default();
    for packet in packets {
        let mut out = vec![0f32; frame_room * out_channels as usize];
        let mut feeding = Feeding { packet: Some(packet), description: PacketDescription { start_offset: 0, variable_frames: 0, size: 0 }, channels: u32::from(channels) };
        let mut list = AudioBufferList { count: 1, buffers: [AudioBuffer { channels: out_channels, size: (out.len() * 4) as u32, data: out.as_mut_ptr().cast() }] };
        let mut frames = frame_room as u32;
        // SAFETY: the output list points into `out`, which has room for `frames` frames; `feeding` lives through the
        // call, which gives the converter one packet.
        let status = unsafe { AudioConverterFillComplexBuffer(converter.0, feed, (&mut feeding as *mut Feeding).cast(), &mut frames, &mut list, std::ptr::null_mut()) };
        if status != 0 && status != NO_PACKET_NOW {
            sound.add(Err(CodecError::Decode(format!("An AAC packet couldn't be decoded (OSStatus {status})."))));
            continue;
        }
        out.truncate(frames as usize * out_channels as usize);
        sound.add(Ok(if out.is_empty() { Vec::new() } else { vec![Ok((out_channels as u16, out))] }));
    }
    sound.finish(Some(rate.round() as u32).filter(|r| *r > 0))
}
