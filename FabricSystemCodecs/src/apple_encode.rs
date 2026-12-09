//! macOS: VideoToolbox for H.264 (a `VTCompressionSession`, on the Mac's media engine where it has one, else
//! Apple's encoder on the CPU) and AudioToolbox's `AudioConverter` for AAC-LC, so every Mac records without
//! anything installed. Their C functions are declared in [`crate::apple`], beside the decoders', and shared.
//!
//! VideoToolbox encodes on threads of its own and hands each frame to a callback, which queues it (its units after
//! their lengths, as MP4 keeps them, and the parameter sets once) for the next call here to hand to the [`Packer`].
//! Frame reordering is turned off, so frames come out in the order they went in, with no B-frames. Each frame's
//! number travels with it as its `sourceFrameRefCon`, so it comes back exactly, never rounded through a `CMTime`.
//!
//! AAC is encoded in one go: the whole sound fed to the converter, which pads and flushes its last frame when told
//! the input has ended. Its AudioSpecificConfig comes from the converter's magic cookie (an MPEG-4 ES descriptor,
//! as MP4's `esds` holds one); its priming from `kAudioConverterPrimeInfo`.
//!
//! The logic that needs no framework (the cookie's reading, the planes' copying, times) is apart from the calls, so
//! its tests run anywhere.
//!
//! [`Packer`]: crate::encode::Packer

use crate::aac;

#[cfg(target_os = "macos")]
pub use mac::{Video, encode_aac};

/// A frame's presentation time as a `CMTime`'s value and timescale: `pts` frames of `fps_den` / `fps_num` seconds.
/// None when it doesn't fit (a timescale is an `i32`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn time_of(pts: i64, fps_num: u32, fps_den: u32) -> Option<(i64, i32)> {
    Some((pts.checked_mul(i64::from(fps_den))?, i32::try_from(fps_num).ok().filter(|n| *n > 0)?))
}

/// Copies `rows` rows of `width` bytes, packed in `from`, into `to`, whose rows are `stride` bytes apart (a pixel
/// buffer's plane pads its rows). False, copying nothing, when either is too short.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn copy_plane(from: &[u8], width: usize, rows: usize, to: &mut [u8], stride: usize) -> bool {
    if rows == 0 {
        return true;
    }
    if stride < width || from.len() < width * rows || to.len() < stride * (rows - 1) + width {
        return false;
    }
    for (row, source) in from.chunks_exact(width).take(rows).enumerate() {
        to[row * stride..row * stride + width].copy_from_slice(source);
    }
    true
}

/// An MPEG-4 descriptor at the start of `data` (ISO/IEC 14496-1 8.3.3): its tag, its contents, and what follows
/// it. Its length is in one to four bytes of seven bits, each but the last with its top bit set.
fn descriptor(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, mut rest) = data.split_first()?;
    let mut length = 0usize;
    for at in 0..4 {
        let (&byte, after) = rest.split_first()?;
        rest = after;
        length = (length << 7) | usize::from(byte & 0x7F);
        if byte & 0x80 == 0 {
            break;
        }
        if at == 3 {
            return None;
        }
    }
    Some((tag, rest.get(..length)?, &rest[length..]))
}

/// The contents of the first descriptor tagged `tag` among those in `data`.
fn find(mut data: &[u8], tag: u8) -> Option<&[u8]> {
    while let Some((this, contents, rest)) = descriptor(data) {
        if this == tag {
            return Some(contents);
        }
        data = rest;
    }
    None
}

/// The AudioSpecificConfig in an AAC encoder's magic cookie: the DecoderSpecificInfo (tag 5) in the
/// DecoderConfigDescriptor (tag 4) in the ES descriptor (tag 3), as FFmpeg's AudioToolbox encoder reads it. The
/// cookie is taken as the bare descriptor, or after an `esds` box's version and flags, or as the whole box.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn decoder_specific_info(cookie: &[u8]) -> Option<&[u8]> {
    let start = if cookie.get(4..8) == Some(b"esds") {
        cookie.get(12..)?
    } else if cookie.first() != Some(&3) && cookie.get(..4) == Some(&[0; 4]) {
        &cookie[4..]
    } else {
        cookie
    };
    let (tag, contents, _) = descriptor(start)?;
    let decoder_config = match tag {
        3 => {
            // (ES_ID, then flags saying whether a stream it depends on, a URL, and an OCR stream are given)
            let flags = *contents.get(2)?;
            let mut at = 3;
            if flags & 0x80 != 0 {
                at += 2;
            }
            if flags & 0x40 != 0 {
                at += 1 + usize::from(*contents.get(at)?);
            }
            if flags & 0x20 != 0 {
                at += 2;
            }
            find(contents.get(at..)?, 4)?
        }
        4 => contents,
        _ => return None,
    };
    // (The decoder config's object type, stream type, buffer size and bit rates come first: 13 bytes)
    find(decoder_config.get(13..)?, 5).filter(|config| !config.is_empty())
}

/// A two-byte AudioSpecificConfig for AAC-LC at `sample_rate` with `channels`, for when the cookie has none: None
/// for a rate or channel count AAC has no index for.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn lc_config(sample_rate: u32, channels: u16) -> Option<[u8; 2]> {
    const RATES: [u32; 13] = [96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350];
    let rate_index = RATES.iter().position(|r| *r == sample_rate)? as u8;
    // (Channel configurations 1 to 6 are that many channels; 7 is 7.1's eight)
    let configuration = match channels {
        1..=6 => channels as u8,
        8 => 7,
        _ => return None,
    };
    Some(aac::config_bytes(2, rate_index, configuration))
}

/// The packets in the converter's output: each `(offset, size)` described, cut from `buffer`. None when one lies
/// outside it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn packets_in(buffer: &[u8], descriptions: &[(i64, u32)]) -> Option<Vec<Vec<u8>>> {
    descriptions
        .iter()
        .map(|&(offset, size)| {
            let start = usize::try_from(offset).ok()?;
            Some(buffer.get(start..start.checked_add(size as usize)?)?.to_vec())
        })
        .collect()
}

#[cfg(target_os = "macos")]
mod mac {
    //! The calls into VideoToolbox, Core Video, Core Media and AudioToolbox.

    use super::{copy_plane, decoder_specific_info, lc_config, packets_in, time_of};
    use crate::CodecError;
    use crate::apple::*;
    use crate::encode::{AudioSettings, EncodedSound, Packer, VideoSettings};
    use std::ffi::c_void;
    use std::sync::Mutex;

    // The structs' layouts as Apple's headers give them on 64-bit Macs (CMTime.h, CoreAudioBaseTypes.h,
    // AudioConverter.h), checked as this compiles
    const _: () = {
        use std::mem::{align_of, size_of};
        assert!(size_of::<CmTime>() == 24 && align_of::<CmTime>() == 8);
        assert!(size_of::<StreamDescription>() == 40);
        assert!(size_of::<AudioBuffer>() == 16);
        assert!(size_of::<AudioBufferList>() == 24);
        assert!(size_of::<PacketDescription>() == 16);
        assert!(size_of::<PrimeInfo>() == 8);
    };

    /// kCMVideoCodecType_H264 ('avc1', CMFormatDescription.h).
    const CODEC_H264: u32 = 0x6176_6331;
    /// kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange ('420v', CVPixelBuffer.h): NV12, limited range.
    const PIXEL_FORMAT_420V: u32 = 0x3432_3076;
    /// kCFNumberFloat64Type (CFNumber.h).
    const NUMBER_FLOAT64: isize = 6;
    /// kVTEncodeInfo_FrameDropped (VTErrors.h).
    const FRAME_DROPPED: u32 = 1 << 1;

    /// A Core Foundation number holding an `i32`.
    fn number(value: i32) -> Cf {
        // SAFETY: CFNumberCreate copies the value, which lives through the call.
        Cf::owned(unsafe { CFNumberCreate(std::ptr::null(), NUMBER_SINT32, (&value as *const i32).cast()) })
    }

    /// A Core Foundation number holding an `f64`.
    fn number_f64(value: f64) -> Cf {
        // SAFETY: as `number`'s.
        Cf::owned(unsafe { CFNumberCreate(std::ptr::null(), NUMBER_FLOAT64, (&value as *const f64).cast()) })
    }

    /// A Core Foundation dictionary of `keys` and `values` (each retained by it), or why not.
    fn dictionary(keys: &[CfRef], values: &[CfRef]) -> Result<Cf, CodecError> {
        let refused = || CodecError::Missing(String::from("macOS couldn't make the encoder's settings."));
        if keys.len() != values.len() || keys.iter().chain(values).any(|v| v.is_null()) {
            return Err(refused());
        }
        // SAFETY: both arrays hold `keys.len()` live objects; the callbacks are Core Foundation's own, for its types.
        let made = unsafe { CFDictionaryCreate(std::ptr::null(), keys.as_ptr(), values.as_ptr(), keys.len() as isize, &raw const kCFTypeDictionaryKeyCallBacks, &raw const kCFTypeDictionaryValueCallBacks) };
        if made.is_null() {
            return Err(refused());
        }
        Ok(Cf::owned(made))
    }

    /// A frame the callback was given: its units after their lengths of `length_size` bytes, and its number.
    struct Frame {
        data: Vec<u8>,
        length_size: usize,
        pts: i64,
    }

    /// What the callback gathers for the next call to hand on.
    #[derive(Default)]
    struct Output {
        frames: Vec<Frame>,
        /// The SPS and PPS, read once, until handed on.
        sets: Vec<Vec<u8>>,
        sets_read: bool,
        /// The units' length size, as the format description says (VideoToolbox's is 4).
        length_size: usize,
        /// The first error a frame was given, until it's said.
        failed: Option<OsStatus>,
    }

    /// The parameter sets and NAL length size of a sample's H.264 format description, when it says them.
    ///
    /// # Safety
    /// `format` is a live CMVideoFormatDescription, or null.
    unsafe fn parameter_sets(format: CfRef) -> Option<(Vec<Vec<u8>>, usize)> {
        if format.is_null() {
            return None;
        }
        let (mut count, mut length) = (0usize, 0i32);
        // SAFETY: the format is live; the pointers given are null (not wanted: the header allows it) or point at
        // locals; the sets it lends point into the format, copied before this returns.
        unsafe {
            if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, 0, std::ptr::null_mut(), std::ptr::null_mut(), &mut count, &mut length) != 0 {
                return None;
            }
            let mut sets = Vec::with_capacity(count);
            for index in 0..count {
                let (mut set, mut size) = (std::ptr::null(), 0usize);
                if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, index, &mut set, &mut size, std::ptr::null_mut(), std::ptr::null_mut()) != 0 || set.is_null() {
                    return None;
                }
                sets.push(std::slice::from_raw_parts(set, size).to_vec());
            }
            Some((sets, usize::try_from(length).ok().filter(|l| *l > 0).unwrap_or(4)))
        }
    }

    /// VideoToolbox's output callback: the frame's bytes (and, the first time, the parameter sets) queued, its number
    /// being the refcon it was encoded with. A frame that failed is dropped, its status kept to be said; one dropped
    /// by the encoder (to keep its rate) is dropped quietly.
    extern "C" fn encoded(refcon: *mut c_void, frame_refcon: *mut c_void, status: OsStatus, flags: u32, sample: CfRef) {
        // SAFETY: `refcon` is the Video's Output, boxed, which outlives the session (invalidated first); `sample` is
        // lent for the call, never released here.
        unsafe {
            let Ok(mut output) = (*(refcon as *const Mutex<Output>)).lock() else { return };
            if status != 0 {
                output.failed.get_or_insert(status);
                return;
            }
            if flags & FRAME_DROPPED != 0 || sample.is_null() {
                return;
            }
            if !output.sets_read
                && let Some((sets, length_size)) = parameter_sets(CMSampleBufferGetFormatDescription(sample))
            {
                output.sets = sets;
                output.length_size = length_size;
                output.sets_read = true;
            }
            let block = CMSampleBufferGetDataBuffer(sample);
            if block.is_null() {
                return;
            }
            let length = CMBlockBufferGetDataLength(block);
            let mut data = vec![0u8; length];
            let copied = CMBlockBufferCopyDataBytes(block, 0, length, data.as_mut_ptr().cast());
            if copied != 0 {
                output.failed.get_or_insert(copied);
                return;
            }
            let length_size = if output.length_size > 0 { output.length_size } else { 4 };
            output.frames.push(Frame { data, length_size, pts: frame_refcon.addr() as i64 });
        }
    }

    /// An H.264 encoder: a VideoToolbox compression session.
    pub struct Video {
        /// (Invalidated in `drop`, then released before the Output it calls back into goes)
        session: Cf,
        /// Where the callback queues frames; boxed, so it stays where the session was told it is.
        output: Box<Mutex<Output>>,
        /// The source pictures' attributes, for a pixel buffer made when the session's pool can't give one.
        attributes: Cf,
        settings: VideoSettings,
        hardware: bool,
        name: String,
    }

    // SAFETY: a compression session may be used from any thread (one at a time, as `&mut self` makes it); the
    // callback's Output is behind its Mutex.
    unsafe impl Send for Video {}

    impl Video {
        pub fn open(settings: &VideoSettings) -> Result<Video, CodecError> {
            let (Ok(width), Ok(height)) = (i32::try_from(settings.width), i32::try_from(settings.height)) else {
                return Err(CodecError::Setup(String::from("The picture is too large for VideoToolbox.")));
            };
            if time_of(0, settings.fps_num, settings.fps_den).is_none() {
                return Err(CodecError::Setup(String::from("The frame rate is too fine for VideoToolbox's times.")));
            }
            // SAFETY: every key and value is a live Core Foundation object (the frameworks' constants, or made here and
            // released with its Cf after the dictionaries and session retain it); the session made is invalidated and
            // released by the Video, which owns the Output it calls back into.
            unsafe {
                // (Hardware asked for, not required, so a Mac without a media engine encodes on the CPU)
                let specification = dictionary(&[kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder], &[kCFBooleanTrue])?;
                let (format, w, h) = (number(PIXEL_FORMAT_420V as i32), number(width), number(height));
                let surface = dictionary(&[], &[])?;
                let attributes = dictionary(&[kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, kCVPixelBufferHeightKey, kCVPixelBufferIOSurfacePropertiesKey], &[format.cf, w.cf, h.cf, surface.cf])?;
                let output = Box::new(Mutex::new(Output::default()));
                let mut session = Cf::owned(std::ptr::null());
                let refcon = (&*output as *const Mutex<Output>).cast_mut().cast();
                let status = VTCompressionSessionCreate(std::ptr::null(), width, height, CODEC_H264, specification.cf, attributes.cf, std::ptr::null(), Some(encoded), refcon, &mut session.cf);
                if status != 0 || session.cf.is_null() {
                    return Err(CodecError::Missing(format!("This Mac's H.264 encoder didn't open for {}x{} (OSStatus {status}).", settings.width, settings.height)));
                }
                let mut video = Video { session, output, attributes, settings: *settings, hardware: false, name: String::new() };
                let s = video.session.cf;
                // (Each a wish the encoder may not grant, but frame order, which the frames' packing relies on)
                let bit_rate = number(i32::try_from(settings.bit_rate).unwrap_or(i32::MAX));
                let key_interval = number(i32::try_from(settings.key_interval.max(1)).unwrap_or(i32::MAX));
                let rate = number_f64(f64::from(settings.fps_num) / f64::from(settings.fps_den));
                for (key, value) in [
                    (kVTCompressionPropertyKey_RealTime, kCFBooleanTrue),
                    (kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_High_AutoLevel),
                    (kVTCompressionPropertyKey_AverageBitRate, bit_rate.cf),
                    (kVTCompressionPropertyKey_MaxKeyFrameInterval, key_interval.cf),
                    (kVTCompressionPropertyKey_ExpectedFrameRate, rate.cf),
                    (kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2),
                    (kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2),
                    (kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2),
                ] {
                    if !value.is_null() {
                        VTSessionSetProperty(s, key, value);
                    }
                }
                let status = VTSessionSetProperty(s, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse);
                if status != 0 {
                    return Err(CodecError::Missing(format!("This Mac's H.264 encoder won't keep frames in order (OSStatus {status}).")));
                }
                let status = VTCompressionSessionPrepareToEncodeFrames(s);
                if status != 0 {
                    return Err(CodecError::Missing(format!("This Mac's H.264 encoder didn't get ready (OSStatus {status}).")));
                }
                // Whether it's on the media engine: a CFBoolean, copied (so released here)
                let mut using: CfRef = std::ptr::null();
                if VTSessionCopyProperty(s, kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, std::ptr::null(), (&mut using as *mut CfRef).cast()) == 0 && !using.is_null() {
                    let using = Cf::owned(using);
                    video.hardware = CFGetTypeID(using.cf) == CFBooleanGetTypeID() && CFBooleanGetValue(using.cf) != 0;
                }
                video.name = format!("VideoToolbox ({})", if video.hardware { "hardware" } else { "software" });
                Ok(video)
            }
        }

        pub fn name(&self) -> &str {
            &self.name
        }

        pub fn hardware(&self) -> bool {
            self.hardware
        }

        pub fn encode(&mut self, nv12: &[u8], pts: i64, out: &mut Packer) -> Result<(), CodecError> {
            let VideoSettings { width, height, fps_num, fps_den, .. } = self.settings;
            let (value, timescale) = time_of(pts, fps_num, fps_den).ok_or_else(|| CodecError::Setup(format!("Frame {pts} is too far on for VideoToolbox's times.")))?;
            let (width, height) = (width as usize, height as usize);
            if nv12.len() < width * height * 3 / 2 {
                return Err(CodecError::Setup(String::from("The NV12 picture is too short.")));
            }
            let pixels = self.pixel_buffer()?;
            // SAFETY: the pixel buffer is live, locked while its planes are written, each within its rows' bytes as
            // Core Video gives them; the frame's number is carried as a pointer-sized integer, never dereferenced.
            unsafe {
                check("Locking a picture", CVPixelBufferLockBaseAddress(pixels.cf, 0))?;
                let mut filled = CVPixelBufferGetPlaneCount(pixels.cf) == 2;
                // Luma's rows, then chroma's (Cb and Cr in turn, half as many rows, as wide in bytes)
                let planes = [(&nv12[..width * height], height), (&nv12[width * height..], height / 2)];
                for (plane, (from, rows)) in planes.into_iter().enumerate() {
                    if !filled {
                        break;
                    }
                    let base = CVPixelBufferGetBaseAddressOfPlane(pixels.cf, plane).cast::<u8>();
                    let stride = CVPixelBufferGetBytesPerRowOfPlane(pixels.cf, plane);
                    filled = !base.is_null() && stride >= width && CVPixelBufferGetHeightOfPlane(pixels.cf, plane) >= rows && CVPixelBufferGetWidthOfPlane(pixels.cf, plane) * 2 >= width;
                    if filled && rows > 0 {
                        let to = std::slice::from_raw_parts_mut(base, stride * (rows - 1) + width);
                        filled = copy_plane(from, width, rows, to, stride);
                    }
                }
                CVPixelBufferUnlockBaseAddress(pixels.cf, 0);
                if !filled {
                    return Err(CodecError::Decode(String::from("VideoToolbox gave a picture buffer that isn't NV12 of this size.")));
                }
                let presentation = CmTime { value, timescale, flags: TIME_VALID, epoch: 0 };
                let duration = CmTime { value: i64::from(fps_den), timescale, flags: TIME_VALID, epoch: 0 };
                let status = VTCompressionSessionEncodeFrame(self.session.cf, pixels.cf, presentation, duration, std::ptr::null(), std::ptr::without_provenance_mut(pts as usize), std::ptr::null_mut());
                // (What's ready is handed on even when this frame failed)
                let drained = self.drain(out);
                check("Encoding a frame", status)?;
                drained
            }
        }

        pub fn finish(&mut self, out: &mut Packer) -> Result<(), CodecError> {
            // SAFETY: the session is open; kCMTimeInvalid (not numeric) asks for every frame.
            let status = unsafe { VTCompressionSessionCompleteFrames(self.session.cf, kCMTimeInvalid) };
            let drained = self.drain(out);
            check("Finishing the video", status)?;
            drained
        }

        /// A pixel buffer for the next picture: from the session's pool, or made when it has none.
        fn pixel_buffer(&self) -> Result<Cf, CodecError> {
            let mut pixels = Cf::owned(std::ptr::null());
            // SAFETY: the pool is the session's (lent, never released here); the buffer made is released with its Cf.
            let status = unsafe {
                let pool = VTCompressionSessionGetPixelBufferPool(self.session.cf);
                if pool.is_null() {
                    CVPixelBufferCreate(std::ptr::null(), self.settings.width as usize, self.settings.height as usize, PIXEL_FORMAT_420V, self.attributes.cf, &mut pixels.cf)
                } else {
                    CVPixelBufferPoolCreatePixelBuffer(std::ptr::null(), pool, &mut pixels.cf)
                }
            };
            if status != 0 || pixels.cf.is_null() {
                return Err(CodecError::Decode(format!("macOS didn't give a picture buffer to encode (CVReturn {status}).")));
            }
            Ok(pixels)
        }

        /// The frames the callback queued, and the parameter sets once, handed to `out`; then the first error a frame
        /// was given since, if any.
        fn drain(&self, out: &mut Packer) -> Result<(), CodecError> {
            let (frames, sets, failed) = match self.output.lock() {
                Ok(mut output) => (std::mem::take(&mut output.frames), std::mem::take(&mut output.sets), output.failed.take()),
                Err(_) => return Err(CodecError::Decode(String::from("VideoToolbox's frames were lost."))),
            };
            out.parameter_sets(sets.iter().map(Vec::as_slice));
            for frame in frames {
                out.length_prefixed(&frame.data, frame.length_size, frame.pts)?;
            }
            match failed {
                Some(status) => Err(CodecError::Decode(format!("VideoToolbox couldn't encode a frame (OSStatus {status})."))),
                None => Ok(()),
            }
        }
    }

    impl Drop for Video {
        fn drop(&mut self) {
            if !self.session.cf.is_null() {
                // SAFETY: the session is invalidated (it calls back no more) before its Cf releases it and the Output
                // goes.
                unsafe { VTCompressionSessionInvalidate(self.session.cf) };
            }
        }
    }

    /// kMPEG4Object_AAC_LC (CoreAudioBaseTypes.h), the format flags of AAC-LC.
    const MPEG4_OBJECT_AAC_LC: u32 = 2;
    /// kAudioConverterEncodeBitRate ('brat'), kAudioConverterCompressionMagicCookie ('cmgc'),
    /// kAudioConverterPrimeInfo ('prim'), kAudioConverterPropertyMaximumOutputPacketSize ('xops'), all
    /// AudioConverter.h's.
    const PROPERTY_BIT_RATE: u32 = 0x6272_6174;
    const PROPERTY_COMPRESSION_COOKIE: u32 = 0x636D_6763;
    const PROPERTY_PRIME_INFO: u32 = 0x7072_696D;
    const PROPERTY_MAX_OUTPUT_PACKET: u32 = 0x786F_7073;
    /// AAC frames a call to the converter has room for.
    const PACKETS_A_CALL: usize = 16;
    /// The priming Apple's AAC encoder puts before the sound (Technical Note TN2258), for when it doesn't say.
    const APPLE_PRIMING: u32 = 2112;

    /// AudioConverterPrimeInfo (AudioConverter.h).
    #[repr(C)]
    #[derive(Default)]
    struct PrimeInfo {
        leading_frames: u32,
        trailing_frames: u32,
    }

    /// The samples the converter is fed from: interleaved, `at` frames of them given so far.
    struct Pcm<'a> {
        samples: &'a [f32],
        channels: usize,
        at: usize,
    }

    /// The converter's input callback: the frames it asks for, as many as are left; none, with no error, at the
    /// end, which tells it the input has ended (AudioConverter.h), so it flushes its last frame.
    extern "C" fn feed(_converter: CfRef, packets: *mut u32, data: *mut AudioBufferList, descriptions: *mut *mut PacketDescription, user: *mut c_void) -> OsStatus {
        // SAFETY: `user` is the Pcm FillComplexBuffer was given, alive through the call, its samples through every
        // call; the converter gives places for the count and one buffer (interleaved), which point into the samples.
        unsafe {
            let pcm = &mut *(user as *mut Pcm);
            let left = pcm.samples.len() / pcm.channels - pcm.at;
            let given = (*packets as usize).min(left);
            *packets = given as u32;
            let start = pcm.at * pcm.channels;
            (*data).count = 1;
            (*data).buffers[0] = AudioBuffer { channels: pcm.channels as u32, size: (given * pcm.channels * 4) as u32, data: pcm.samples[start..].as_ptr().cast_mut().cast() };
            // (Linear PCM's packets need no descriptions)
            if !descriptions.is_null() {
                *descriptions = std::ptr::null_mut();
            }
            pcm.at += given;
        }
        0
    }

    pub fn encode_aac(settings: &AudioSettings, samples: &[f32]) -> Result<EncodedSound, CodecError> {
        let channels = u32::from(settings.channels);
        let rate = f64::from(settings.sample_rate);
        let from = StreamDescription { sample_rate: rate, format_id: FORMAT_LINEAR_PCM, format_flags: FLOAT_PACKED, bytes_per_packet: 4 * channels, frames_per_packet: 1, bytes_per_frame: 4 * channels, channels_per_frame: channels, bits_per_channel: 32, reserved: 0 };
        let to = StreamDescription { sample_rate: rate, format_id: FORMAT_AAC, format_flags: MPEG4_OBJECT_AAC_LC, frames_per_packet: 1024, channels_per_frame: channels, ..StreamDescription::default() };
        let mut converter = Converter::none();
        // SAFETY: the descriptions are filled in; the converter made is disposed of with `converter`; each property
        // is read from or written to a local of the size given.
        let (priming, max_packet) = unsafe {
            let status = AudioConverterNew(&from, &to, &mut converter.converter);
            if status != 0 || converter.converter.is_null() {
                return Err(CodecError::Missing(format!("macOS's AAC encoder didn't open for {} Hz and {channels} channels (OSStatus {status}).", settings.sample_rate)));
            }
            // (A bit rate the encoder doesn't offer leaves its own)
            let bit_rate = settings.bit_rate;
            AudioConverterSetProperty(converter.converter, PROPERTY_BIT_RATE, 4, (&bit_rate as *const u32).cast());
            let mut prime = PrimeInfo::default();
            let mut size = size_of::<PrimeInfo>() as u32;
            let priming = if AudioConverterGetProperty(converter.converter, PROPERTY_PRIME_INFO, &mut size, (&mut prime as *mut PrimeInfo).cast()) == 0 { prime.leading_frames } else { APPLE_PRIMING };
            let mut max_packet = 0u32;
            let mut size = 4u32;
            AudioConverterGetProperty(converter.converter, PROPERTY_MAX_OUTPUT_PACKET, &mut size, (&mut max_packet as *mut u32).cast());
            // (AAC's largest frame: 6144 bits a channel)
            (priming, if max_packet > 0 { max_packet as usize } else { 768 * channels as usize })
        };
        let mut pcm = Pcm { samples, channels: usize::from(settings.channels), at: 0 };
        let most = samples.len() / pcm.channels / 1024 + 16;
        let mut buffer = vec![0u8; max_packet * PACKETS_A_CALL];
        let mut descriptions = [PacketDescription { start_offset: 0, variable_frames: 0, size: 0 }; PACKETS_A_CALL];
        let mut packets = Vec::new();
        loop {
            let mut list = AudioBufferList { count: 1, buffers: [AudioBuffer { channels, size: buffer.len() as u32, data: buffer.as_mut_ptr().cast() }] };
            let mut given = PACKETS_A_CALL as u32;
            // SAFETY: the output list points into `buffer`, with room for `given` packets of the largest size, and
            // `descriptions` for as many; `pcm` lives through the call.
            let status = unsafe { AudioConverterFillComplexBuffer(converter.converter, feed, (&mut pcm as *mut Pcm).cast(), &mut given, &mut list, descriptions.as_mut_ptr()) };
            if status != 0 {
                return Err(CodecError::Decode(format!("macOS's AAC encoder failed (OSStatus {status}).")));
            }
            if given == 0 {
                break;
            }
            let used = (list.buffers[0].size as usize).min(buffer.len());
            let described: Vec<(i64, u32)> = descriptions[..(given as usize).min(PACKETS_A_CALL)].iter().map(|d| (d.start_offset, d.size)).collect();
            packets.extend(packets_in(&buffer[..used], &described).ok_or_else(|| CodecError::Decode(String::from("macOS's AAC encoder gave a damaged packet.")))?);
            if packets.len() > most {
                return Err(CodecError::Decode(String::from("macOS's AAC encoder gave more frames than the sound has.")));
            }
        }
        // The AudioSpecificConfig, from the cookie (an ES descriptor), or made when it has none
        let mut cookie = Vec::new();
        let mut size = 0u32;
        // SAFETY: the cookie's size is asked first, then it's read into room of that size.
        unsafe {
            if AudioConverterGetPropertyInfo(converter.converter, PROPERTY_COMPRESSION_COOKIE, &mut size, std::ptr::null_mut()) == 0 && size > 0 {
                cookie = vec![0u8; size as usize];
                if AudioConverterGetProperty(converter.converter, PROPERTY_COMPRESSION_COOKIE, &mut size, cookie.as_mut_ptr().cast()) != 0 {
                    size = 0;
                }
                cookie.truncate(size as usize);
            }
        }
        let config = match decoder_specific_info(&cookie).filter(|c| crate::aac::config(c).is_some()) {
            Some(config) => config.to_vec(),
            None => lc_config(settings.sample_rate, settings.channels).ok_or_else(|| CodecError::Setup(format!("AAC has no setup for {} Hz with {channels} channels.", settings.sample_rate)))?.to_vec(),
        };
        Ok(EncodedSound { config, packets, frame_length: 1024, priming, sample_rate: settings.sample_rate, channels: settings.channels })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cookie's config is found however the ES descriptor comes: bare, after an `esds` box's version and flags,
    /// as the whole box, with one-byte lengths, or with a URL; a damaged one gives none and never panics.
    #[test]
    fn the_magic_cookie_gives_the_audio_specific_config() {
        let config = [0x11, 0x90];
        let cookie = aac::es_descriptor(&config);
        assert_eq!(decoder_specific_info(&cookie), Some(&config[..]));
        let mut versioned = vec![0, 0, 0, 0];
        versioned.extend(&cookie);
        assert_eq!(decoder_specific_info(&versioned), Some(&config[..]));
        let mut boxed = ((cookie.len() + 12) as u32).to_be_bytes().to_vec();
        boxed.extend(b"esds\0\0\0\0");
        boxed.extend(&cookie);
        assert_eq!(decoder_specific_info(&boxed), Some(&config[..]));
        // One-byte lengths and a URL (flag 0x40) before the decoder config, as other muxers write them
        let mut decoder = vec![4, 13 + 4, 0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        decoder.extend([5, 2, 0x12, 0x10]);
        let mut es = vec![3, (3 + 4 + decoder.len() + 3) as u8, 0, 1, 0x40, 3, b'a', b'b', b'c'];
        es.extend(&decoder);
        es.extend([6, 1, 2]);
        assert_eq!(decoder_specific_info(&es), Some(&[0x12, 0x10][..]));
        assert_eq!(decoder_specific_info(&cookie[..cookie.len() - 10]), None, "cut short");
        assert_eq!(decoder_specific_info(&[]), None);
        assert_eq!(decoder_specific_info(&[3, 0xFF, 0xFF, 0xFF, 0xFF, 1]), None, "a length of five bytes");
        let mut seed = 0x2545_F491_u32;
        for _ in 0..20_000 {
            let mut bytes = cookie.clone();
            for byte in bytes.iter_mut() {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                if seed.is_multiple_of(7) {
                    *byte = seed as u8;
                }
            }
            let _ = decoder_specific_info(&bytes[..(seed as usize) % (bytes.len() + 1)]);
        }
    }

    /// Without a cookie, AAC-LC's config is made from the rate's index and the channels' configuration.
    #[test]
    fn a_config_is_made_without_a_cookie() {
        assert_eq!(lc_config(48_000, 2), Some([0x11, 0x90]));
        assert_eq!(lc_config(44_100, 2), Some([0x12, 0x10]));
        assert_eq!(lc_config(48_000, 8).map(|c| aac::config(&c).unwrap().channels), Some(8));
        assert_eq!(lc_config(44_000, 2), None);
        assert_eq!(lc_config(48_000, 7), None);
    }

    /// Frames' times are their numbers in frames of the rate, as a CMTime's value and timescale.
    #[test]
    fn frame_times_are_cm_times() {
        assert_eq!(time_of(3, 60, 1), Some((3, 60)));
        assert_eq!(time_of(10, 60_000, 1001), Some((10_010, 60_000)));
        assert_eq!(time_of(i64::MAX, 60, 2), None);
        assert_eq!(time_of(0, u32::MAX, 1), None);
    }

    /// A plane's rows land at the buffer's row stride; buffers too short take nothing.
    #[test]
    fn planes_are_copied_row_by_row_at_the_stride() {
        let from = [1, 2, 3, 4, 5, 6];
        let mut to = [0u8; 10];
        assert!(copy_plane(&from, 2, 3, &mut to, 4));
        assert_eq!(to, [1, 2, 0, 0, 3, 4, 0, 0, 5, 6]);
        assert!(!copy_plane(&from, 2, 3, &mut [0u8; 9], 4));
        assert!(!copy_plane(&from, 4, 2, &mut [0u8; 12], 3), "a stride narrower than a row");
        assert!(!copy_plane(&from[..5], 2, 3, &mut [0u8; 10], 4));
    }

    /// Packets are cut from the output where their descriptions say; one outside it is refused.
    #[test]
    fn packets_are_cut_where_described() {
        let buffer = [9, 8, 7, 6, 5];
        assert_eq!(packets_in(&buffer, &[(0, 2), (2, 3)]), Some(vec![vec![9, 8], vec![7, 6, 5]]));
        assert_eq!(packets_in(&buffer, &[(4, 2)]), None);
        assert_eq!(packets_in(&buffer, &[(-1, 1)]), None);
    }
}
