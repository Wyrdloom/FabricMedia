//! Fabric Media: audio and video made in-house for Fabric apps (Task Proxy, Faryn), each part its own crate behind a
//! feature, as Fabric UI's are. So far:
//!
//! - `wav` ([`fabric_wav`]): WAV files decoded.
//! - `flac` ([`fabric_flac`]): FLAC files decoded.
//! - `ogg` ([`fabric_ogg`]): the Ogg container's streams (FLAC in Ogg decoded with `flac`).
//! - `opus` ([`fabric_opus`]): Opus decoded, in Ogg, MP4, Matroska or WebM.
//! - `vorbis` ([`fabric_vorbis`]): Vorbis (in Ogg, Matroska or WebM) decoded.
//! - `mp3` ([`fabric_mp3`]): MP3 (MPEG audio Layers I, II and III) decoded, alone or in MP4 or Matroska.
//! - `mp4` ([`fabric_mp4`]): MP4 and QuickTime (MOV) tracks and samples (FLAC in MP4 decoded with `flac`).
//! - `matroska` ([`fabric_matroska`]): Matroska and WebM tracks and frames (FLAC and Vorbis in them decoded).
//! - `output` ([`fabric_audio`]): sound played on this computer.
//! - `vp8`, `vp9`, `av1` ([`fabric_vp8`], [`fabric_vp9`], [`fabric_av1`], and [`video`]): video decoded, in WebM,
//!   Matroska, MP4 or IVF, and played frame by frame.
//! - `system-codecs` ([`fabric_system_codecs`]): H.264 and HEVC video (in MP4 or Matroska, played through [`video`])
//!   and AAC sound (in MP4, Matroska or ADTS), decoded by the computer's own decoders, never Fabric Media's (their
//!   patents' licences cover the systems that ship them). Where the computer has none (Linux without FFmpeg), the
//!   error says what to install.
//!
//! [`decode_audio`] decodes a file of any format turned on, by what it starts with.

#[cfg(feature = "output")]
pub use fabric_audio;
#[cfg(feature = "flac")]
pub use fabric_flac;
#[cfg(feature = "matroska")]
pub use fabric_matroska;
#[cfg(feature = "mp3")]
pub use fabric_mp3;
#[cfg(feature = "mp4")]
pub use fabric_mp4;
#[cfg(feature = "ogg")]
pub use fabric_ogg;
#[cfg(feature = "opus")]
pub use fabric_opus;
#[cfg(feature = "vorbis")]
pub use fabric_vorbis;
#[cfg(feature = "av1")]
pub use fabric_av1;
#[cfg(feature = "vp8")]
pub use fabric_vp8;
#[cfg(feature = "vp9")]
pub use fabric_vp9;
#[cfg(feature = "system-codecs")]
pub use fabric_system_codecs;
#[cfg(feature = "wav")]
pub use fabric_wav;

#[cfg(any(feature = "vp8", feature = "vp9", feature = "av1", feature = "system-codecs"))]
pub mod video;

/// What [`decode_audio`] says of a file with no sound at all (a video without a sound track).
pub const NO_SOUND: &str = "This file has no sound.";

/// Decoded sound: its rate, its channels, and its samples interleaved (one of each channel in turn, from -1 to 1).
#[derive(Clone, Debug, PartialEq)]
pub struct Audio {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// Decodes a sound file by what it starts with: WAV, FLAC, MP3, Opus, Vorbis or FLAC in Ogg, FLAC, MP3 or Opus in MP4,
/// or FLAC, Vorbis, MP3 or Opus in Matroska or WebM, as turned on, and AAC (alone as ADTS, or in MP4 or Matroska) with
/// `system-codecs` (a file with video too gives its first sound track). The error says why it couldn't be.
pub fn decode_audio(bytes: &[u8]) -> Result<Audio, String> {
    decode_audio_in(bytes, &Codecs::computer())
}

/// [`decode_audio`], from a file on disk: of a file with video, only its sound is read, however large it is.
pub fn decode_audio_file(file: std::fs::File) -> Result<Audio, String> {
    decode_audio_file_in(file, &Codecs::computer())
}

/// [`decode_audio_file`], AAC by `codecs`.
#[doc(hidden)]
pub fn decode_audio_file_in(mut file: std::fs::File, codecs: &Codecs) -> Result<Audio, String> {
    use std::io::{Read as _, Seek as _};
    let start = start_of(&mut file)?;
    if start.starts_with(b"DKIF") {
        return Err(String::from(NO_SOUND));
    }
    #[cfg(feature = "mp4")]
    if is_mp4(&start) {
        let mut movie = fabric_mp4::read_from(&mut file).map_err(|e| e.to_string())?;
        // (Its sound's bytes, one packet after another, and each placed there)
        movie.tracks.retain(|t| t.kind == fabric_mp4::Kind::Audio);
        movie.tracks.truncate(1);
        let mut data = Vec::new();
        if let Some(track) = movie.tracks.first_mut() {
            let seconds = track.duration / u64::from(track.timescale.max(1));
            let places: Vec<_> = track.samples.iter().map(|s| (s.offset, s.size as usize)).collect();
            data = gathered(&mut file, &places, seconds)?;
            let mut at = 0;
            for s in &mut track.samples {
                s.offset = at;
                at += u64::from(s.size);
            }
        }
        return mp4_audio(&data, &movie, codecs);
    }
    #[cfg(feature = "matroska")]
    if start.starts_with(MATROSKA) {
        let mut read = fabric_matroska::read_from(&mut file).map_err(|e| e.to_string())?;
        let number = read.first(fabric_matroska::Kind::Audio).ok_or(NO_SOUND)?.number;
        read.frames.retain(|f| f.track == number);
        let seconds = read.frames.last().map_or(0, |f| f.time.max(0) as u64 / 1_000_000_000);
        let places: Vec<_> = read.frames.iter().map(|f| (f.range.start as u64, f.range.len())).collect();
        let data = gathered(&mut file, &places, seconds)?;
        let mut at = 0;
        for f in &mut read.frames {
            let end = at + f.range.len();
            f.range = at..end;
            at = end;
        }
        return matroska_audio(&data, &read, codecs);
    }
    file.rewind().map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(MOST_SOUND + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MOST_SOUND {
        return Err(String::from("This sound file is too large to play."));
    }
    decode_audio_in(&bytes, codecs)
}

/// The most of a file's compressed sound read into memory.
const MOST_SOUND: u64 = 1024 * 1024 * 1024;
/// The longest a video's sound may be, in seconds: it's decoded whole, about 1.4 GB an hour of 48 kHz stereo.
#[cfg(any(feature = "mp4", feature = "matroska"))]
const LONGEST_SOUND: u64 = 4 * 60 * 60;

/// The bytes of `file` at each of `places`, one after another, for `seconds` of sound. No more together than the file
/// is long: a crafted table placing thousands of packets on the same megabyte is refused.
#[cfg(any(feature = "mp4", feature = "matroska"))]
fn gathered(file: &mut std::fs::File, places: &[(u64, usize)], seconds: u64) -> Result<Vec<u8>, String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    if seconds > LONGEST_SOUND {
        return Err(format!("This file's sound is longer than the {} hours that can be played.", LONGEST_SOUND / 3600));
    }
    let len = file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    let total = places.iter().fold(0u64, |n, (_, size)| n.saturating_add(*size as u64));
    if total > len.min(MOST_SOUND) {
        return Err(String::from("This file's sound is damaged, or too large to play."));
    }
    let mut data = Vec::with_capacity(total as usize);
    for &(at, size) in places {
        file.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
        let read = file.by_ref().take(size as u64).read_to_end(&mut data).map_err(|e| e.to_string())?;
        if read != size {
            return Err(String::from("This file's sound is cut off."));
        }
    }
    Ok(data)
}

/// What a file starts with, which says its format.
fn start_of(file: &mut std::fs::File) -> Result<Vec<u8>, String> {
    use std::io::{Read as _, Seek as _};
    file.rewind().map_err(|e| e.to_string())?;
    let mut start = Vec::new();
    file.take(16).read_to_end(&mut start).map_err(|e| e.to_string())?;
    Ok(start)
}

/// Whether a file that starts with `bytes` is MP4 or QuickTime.
#[cfg(feature = "mp4")]
fn is_mp4(bytes: &[u8]) -> bool {
    bytes.get(4..8).is_some_and(|b| b == b"ftyp" || b == b"moov")
}

/// What Matroska and WebM files start with.
#[cfg(feature = "matroska")]
const MATROSKA: &[u8] = &[0x1A, 0x45, 0xDF, 0xA3];

/// Where the computer's own decoders (`system-codecs`) come from: the computer, or stand-ins in tests (Fabric Media's
/// and an app's), which then need none installed.
#[doc(hidden)]
#[derive(Clone)]
pub struct Codecs {
    #[cfg(feature = "system-codecs")]
    system: std::sync::Arc<dyn fabric_system_codecs::Decoders>,
}

impl Codecs {
    /// The computer's own decoders, which [`decode_audio`], [`video::read_video`] and [`video::Playback::new`] use.
    pub fn computer() -> Codecs {
        Codecs {
            #[cfg(feature = "system-codecs")]
            system: std::sync::Arc::new(Computer),
        }
    }

    /// Stand-ins for the computer's decoders: an app's tests give their own, so they need no decoder installed.
    #[cfg(feature = "system-codecs")]
    pub fn stand_in(system: std::sync::Arc<dyn fabric_system_codecs::Decoders>) -> Codecs {
        Codecs { system }
    }

    #[cfg(feature = "system-codecs")]
    pub(crate) fn system(&self) -> &dyn fabric_system_codecs::Decoders {
        &*self.system
    }
}

/// The computer's own decoders.
#[cfg(feature = "system-codecs")]
struct Computer;

#[cfg(feature = "system-codecs")]
impl fabric_system_codecs::Decoders for Computer {
    fn video(&self, codec: fabric_system_codecs::VideoCodec, config: &[u8]) -> Result<fabric_system_codecs::VideoDecoder, fabric_system_codecs::CodecError> {
        fabric_system_codecs::computer().video(codec, config)
    }

    fn aac(&self, config: &[u8], channels: u16, packets: &[&[u8]]) -> Result<fabric_system_codecs::Sound, fabric_system_codecs::CodecError> {
        fabric_system_codecs::computer().aac(config, channels, packets)
    }
}

/// [`decode_audio`], AAC by `codecs`.
#[doc(hidden)]
pub fn decode_audio_in(bytes: &[u8], codecs: &Codecs) -> Result<Audio, String> {
    // ADTS (`.aac`), maybe after an ID3 tag; before MP3, whose frames start alike
    #[cfg(feature = "system-codecs")]
    if fabric_system_codecs::aac::is_adts(after_id3(bytes)) {
        let (setup, frames) = fabric_system_codecs::aac::adts(after_id3(bytes)).ok_or("This AAC file is damaged.")?;
        return aac(codecs, &setup, &frames);
    }
    #[cfg(feature = "wav")]
    if bytes.starts_with(b"RIFF") {
        return fabric_wav::decode(bytes).map(|a| Audio { sample_rate: a.sample_rate, channels: a.channels, samples: a.samples }).map_err(|e| e.to_string());
    }
    #[cfg(feature = "flac")]
    if bytes.starts_with(b"fLaC") {
        return fabric_flac::decode(bytes).map(|a| Audio { sample_rate: a.sample_rate, channels: a.channels, samples: a.samples }).map_err(|e| e.to_string());
    }
    #[cfg(feature = "ogg")]
    if bytes.starts_with(b"OggS") {
        let packets = fabric_ogg::packets(bytes).map_err(|e| e.to_string())?;
        #[cfg(feature = "vorbis")]
        {
            let vorbis = fabric_ogg::stream(&packets, b"\x01vorbis");
            if !vorbis.is_empty() {
                let granule = vorbis.iter().rev().find_map(|p| p.granule).and_then(|g| u64::try_from(g).ok());
                let data: Vec<&[u8]> = vorbis.iter().map(|p| p.data.as_slice()).collect();
                return fabric_vorbis::decode_packets(&data, granule).map(|a| Audio { sample_rate: a.sample_rate, channels: a.channels, samples: a.samples }).map_err(|e| e.to_string());
            }
        }
        #[cfg(feature = "flac")]
        if let Some(native) = fabric_ogg::flac_stream(&packets) {
            return fabric_flac::decode(&native).map(|a| Audio { sample_rate: a.sample_rate, channels: a.channels, samples: a.samples }).map_err(|e| e.to_string());
        }
        #[cfg(feature = "opus")]
        {
            let opus = fabric_ogg::stream(&packets, b"OpusHead");
            if let Some((head, rest)) = opus.split_first() {
                let granule = opus.iter().rev().find_map(|p| p.granule).and_then(|g| u64::try_from(g).ok());
                let data: Vec<&[u8]> = rest.iter().map(|p| p.data.as_slice()).collect();
                return opus_audio(&head.data, &data, granule);
            }
        }
        return Err(String::from("This Ogg file's sound can't be played."));
    }
    // (IVF holds only video)
    if bytes.starts_with(b"DKIF") {
        return Err(String::from(NO_SOUND));
    }
    #[cfg(feature = "mp4")]
    if is_mp4(bytes) {
        return mp4_audio(bytes, &fabric_mp4::read(bytes).map_err(|e| e.to_string())?, codecs);
    }
    #[cfg(feature = "matroska")]
    if bytes.starts_with(MATROSKA) {
        return matroska_audio(bytes, &fabric_matroska::read(bytes).map_err(|e| e.to_string())?, codecs);
    }
    #[cfg(feature = "mp3")]
    if bytes.starts_with(b"ID3") || (bytes.len() > 1 && bytes[0] == 0xFF && bytes[1] & 0xE0 == 0xE0) {
        return mp3(bytes);
    }
    // (A build with no sound formats turned on reads nothing of it, and one without `system-codecs` asks none)
    let _ = (bytes, codecs);
    Err(String::from("This sound file's format can't be played."))
}

/// An MP4 file's first sound decoded, its packets where `movie` places them in `bytes`.
#[cfg(feature = "mp4")]
fn mp4_audio(bytes: &[u8], movie: &fabric_mp4::Movie, codecs: &Codecs) -> Result<Audio, String> {
    let _ = (bytes, codecs);
    let track = movie.first(fabric_mp4::Kind::Audio).ok_or(NO_SOUND)?;
    #[cfg(feature = "flac")]
    if let Some(native) = fabric_mp4::flac_stream(bytes, track) {
        return fabric_flac::decode(&native).map(|a| Audio { sample_rate: a.sample_rate, channels: a.channels, samples: a.samples }).map_err(|e| e.to_string());
    }
    #[cfg(feature = "opus")]
    if let Some(dops) = track.config_of(b"dOps") {
        let head = opus_head_of_dops(dops).ok_or("The Opus track's setup is damaged.")?;
        let frames = fabric_mp4::samples_data(bytes, track).ok_or("An Opus packet is cut off.")?;
        // (The track's length, in 48 kHz samples, counts the pre-skip as a granule position does)
        let end = (track.timescale == 48_000 && track.duration > 0).then_some(track.duration);
        return opus_audio(&head, &frames, end);
    }
    #[cfg(feature = "mp3")]
    {
        let mpeg = &track.codec == b".mp3" || track.config_of(b"esds").and_then(fabric_mp4::es_descriptor).is_some_and(|es| matches!(es.object_type, 0x69 | 0x6B));
        if mpeg {
            // (Each sample's own bytes: a table placing them all on the same bytes is refused, not copied out)
            let frames = fabric_mp4::samples_data(bytes, track).ok_or("An MP3 frame is cut off.")?.concat();
            return mp3(&frames);
        }
    }
    // AAC (MPEG-4's, and MPEG-2's three profiles), its delay and padding left off as its edit list says
    #[cfg(feature = "system-codecs")]
    if let Some(es) = track.config_of(b"esds").and_then(fabric_mp4::es_descriptor).filter(|es| matches!(es.object_type, 0x40 | 0x66..=0x68)) {
        let frames = fabric_mp4::samples_data(bytes, track).ok_or("An AAC frame is cut off.")?;
        let mut audio = aac(codecs, &es.specific, &frames)?;
        let start = track.start as f64 / f64::from(track.timescale.max(1));
        let length = track.shown.map(|shown| shown as f64 / f64::from(movie.timescale.max(1)));
        trim(&mut audio, start, length);
        return Ok(audio);
    }
    Err(format!("This file's sound ({}) can't be played yet.", String::from_utf8_lossy(&track.codec).trim()))
}

/// A Matroska file's first sound decoded, its packets where `file` places them in `bytes`.
#[cfg(feature = "matroska")]
fn matroska_audio(bytes: &[u8], file: &fabric_matroska::File, codecs: &Codecs) -> Result<Audio, String> {
    let _ = (bytes, codecs);
    let track = file.first(fabric_matroska::Kind::Audio).ok_or(NO_SOUND)?;
    let audio: Audio = match track.codec.as_str() {
        #[cfg(feature = "flac")]
        "A_FLAC" => {
            let native = fabric_matroska::flac_stream(file, bytes, track).ok_or("The FLAC track is damaged.")?;
            fabric_flac::decode(&native).map(|a| Audio { sample_rate: a.sample_rate, channels: a.channels, samples: a.samples }).map_err(|e| e.to_string())?
        }
        #[cfg(feature = "vorbis")]
        "A_VORBIS" => {
            let mut packets = fabric_matroska::xiph_headers(&track.private).ok_or("The Vorbis track's headers are damaged.")?;
            let frames = file.frames_of(track.number).map(|f| file.frame_data(bytes, f).ok_or("A Vorbis frame is cut off.")).collect::<Result<Vec<_>, _>>()?;
            packets.extend(frames.iter().map(|f| f.as_ref()));
            fabric_vorbis::decode_packets(&packets, None).map(|a| Audio { sample_rate: a.sample_rate, channels: a.channels, samples: a.samples }).map_err(|e| e.to_string())?
        }
        #[cfg(feature = "opus")]
        "A_OPUS" => {
            let frames = file.frames_of(track.number).map(|f| file.frame_data(bytes, f).ok_or("An Opus packet is cut off.")).collect::<Result<Vec<_>, _>>()?;
            let data: Vec<&[u8]> = frames.iter().map(|f| f.as_ref()).collect();
            opus_audio(&track.private, &data, None)?
        }
        #[cfg(feature = "mp3")]
        "A_MPEG/L3" | "A_MPEG/L2" | "A_MPEG/L1" => {
            let mut frames = Vec::new();
            for f in file.frames_of(track.number) {
                frames.extend_from_slice(&file.frame_data(bytes, f).ok_or("An MP3 frame is cut off.")?);
            }
            mp3(&frames)?
        }
        #[cfg(feature = "system-codecs")]
        codec if codec.starts_with("A_AAC") => {
            let frames = file.frames_of(track.number).map(|f| file.frame_data(bytes, f).ok_or("An AAC frame is cut off.")).collect::<Result<Vec<_>, _>>()?;
            let data: Vec<&[u8]> = frames.iter().map(|f| f.as_ref()).collect();
            let setup = if track.private.is_empty() { matroska_aac_setup(codec, track.sample_rate, track.channels).ok_or("The AAC track's setup is missing.")? } else { track.private.clone() };
            let mut audio = aac(codecs, &setup, &data)?;
            // (Its encoder's delay, when the track says)
            trim(&mut audio, track.codec_delay as f64 / 1e9, None);
            audio
        }
        other => return Err(format!("This file's sound ({other}) can't be played yet.")),
    };
    // (Where the sound ends, marked by the last block's discard padding; never reached in a build that decodes no
    // sound Matroska holds)
    #[allow(unreachable_code)]
    let mut audio = audio;
    let padding = file.end_padding(track.number, f64::from(audio.sample_rate));
    drop_from_end(&mut audio, padding);
    Ok(audio)
}

/// Leaves off the last `frames` frames of sound (all of it, when it has no more).
#[cfg(feature = "matroska")]
fn drop_from_end(audio: &mut Audio, frames: usize) {
    let drop = frames.saturating_mul(usize::from(audio.channels));
    audio.samples.truncate(audio.samples.len().saturating_sub(drop));
}

#[cfg(feature = "opus")]
fn opus_audio(head: &[u8], packets: &[&[u8]], end_granule: Option<u64>) -> Result<Audio, String> {
    fabric_opus::decode_packets(head, packets, end_granule).map(|a| Audio { sample_rate: a.sample_rate, channels: a.channels, samples: a.samples }).map_err(|e| e.to_string())
}

/// MP4's Opus setup (`dOps`: the fields of an `OpusHead`, big-endian) as an `OpusHead` packet.
#[cfg(all(feature = "opus", feature = "mp4"))]
fn opus_head_of_dops(dops: &[u8]) -> Option<Vec<u8>> {
    let (&channels, pre_skip, rate, gain, &family) = (dops.get(1)?, dops.get(2..4)?, dops.get(4..8)?, dops.get(8..10)?, dops.get(10)?);
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, channels]);
    head.extend(pre_skip.iter().rev());
    head.extend(rate.iter().rev());
    head.extend(gain.iter().rev());
    head.push(family);
    if family != 0 {
        head.extend_from_slice(dops.get(11..13 + usize::from(channels))?);
    }
    Some(head)
}

/// What follows an ID3v2 tag at the start (its header, size, and a footer when it has one), or all of it.
#[cfg(feature = "system-codecs")]
fn after_id3(bytes: &[u8]) -> &[u8] {
    match bytes.get(..10) {
        Some(h) if h.starts_with(b"ID3") && h[6..10].iter().all(|b| b & 0x80 == 0) => {
            let size = h[6..10].iter().fold(0usize, |n, &b| (n << 7) | usize::from(b));
            let footer = if h[5] & 0x10 != 0 { 10 } else { 0 };
            bytes.get(10 + size + footer..).unwrap_or_default()
        }
        _ => bytes,
    }
}

/// AAC by the computer's own decoder, from its AudioSpecificConfig and raw frames.
#[cfg(feature = "system-codecs")]
fn aac(codecs: &Codecs, setup: &[u8], frames: &[&[u8]]) -> Result<Audio, String> {
    fabric_system_codecs::decode_aac_in(codecs.system(), setup, frames).map(|a| Audio { sample_rate: a.sample_rate, channels: a.channels, samples: a.samples }).map_err(|e| e.to_string())
}

/// Leaves off the first `start` seconds of sound, and keeps `length` seconds of what follows when it's given.
#[cfg(all(feature = "system-codecs", any(feature = "mp4", feature = "matroska")))]
fn trim(audio: &mut Audio, start: f64, length: Option<f64>) {
    let channels = usize::from(audio.channels.max(1));
    let rate = f64::from(audio.sample_rate);
    let skip = ((start * rate).round().max(0.0) as usize).saturating_mul(channels).min(audio.samples.len());
    audio.samples.drain(..skip);
    if let Some(length) = length {
        audio.samples.truncate(((length * rate).round().max(0.0) as usize).saturating_mul(channels));
    }
}

/// An AudioSpecificConfig for an old Matroska AAC track that has none (`A_AAC/MPEG4/LC`, `A_AAC/MPEG2/MAIN`, ...),
/// from its codec ID's profile and the track's rate and channels.
#[cfg(all(feature = "system-codecs", feature = "matroska"))]
fn matroska_aac_setup(codec: &str, rate: f64, channels: u64) -> Option<Vec<u8>> {
    const RATES: [u32; 12] = [96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000];
    let profile = codec.rsplit('/').find(|part| matches!(*part, "MAIN" | "LC" | "SSR" | "LTP"))?;
    let object_type = match profile {
        "MAIN" => 1,
        "LC" => 2,
        "SSR" => 3,
        _ => 4,
    };
    let index = RATES.iter().position(|&r| f64::from(r) == rate)? as u8;
    Some(fabric_system_codecs::aac::config_bytes(object_type, index, u8::try_from(channels).ok().filter(|c| (1..=7).contains(c))?).to_vec())
}

#[cfg(feature = "mp3")]
fn mp3(bytes: &[u8]) -> Result<Audio, String> {
    fabric_mp3::decode(bytes).map(|a| Audio { sample_rate: a.sample_rate, channels: a.channels, samples: a.samples }).map_err(|e| e.to_string())
}

/// Stand-ins for the computer's own decoders, for the tests: no decoder needs to be installed.
#[cfg(all(test, feature = "system-codecs"))]
pub(crate) mod stand_in {
    use fabric_system_codecs::{CodecError, Picture, Sound, VideoBackend, VideoCodec, VideoDecoder};
    use std::sync::Mutex;

    /// How a stand-in video decoder gives its pictures back, as the computers' decoders do.
    #[derive(Clone, Copy, Debug, Default)]
    pub enum Order {
        /// Held back (as many as FFmpeg's frame threads and B-frames hold), then in the order shown: by their tags,
        /// which a player gives as their places in that order.
        #[default]
        Shown,
        /// At once, in the order decoded (VideoToolbox's).
        Decoded,
    }

    /// The computer's decoders' stand-ins. Each video frame's picture is its own bytes (so a test knows which frame
    /// a picture is of), one pixel high; a frame of a unit no decoder reads (`0, 0, 0, 2, 0xFF, 0xFF`) gives none.
    /// AAC gives 1,024 frames of two channels a packet, at 44.1 kHz, every sample the packet's number; when every
    /// packet is empty, it says it couldn't be decoded.
    #[derive(Default)]
    pub struct Decoders {
        pub order: Order,
        refused: Mutex<Option<String>>,
        packets: Mutex<usize>,
    }

    /// A frame no decoder can make a picture of.
    pub const DAMAGED: [u8; 6] = [0, 0, 0, 2, 0xFF, 0xFF];
    /// How many frames the stand-in holds back, in the order shown.
    const HOLDS: usize = 4;

    impl Decoders {
        /// Stand-ins whose video decoders give pictures in `order`.
        pub fn giving(order: Order) -> Decoders {
            Decoders { order, ..Decoders::default() }
        }

        /// From now on, every decoder is refused, the error saying `why` (no decoder on this computer).
        pub fn refuse(&self, why: &str) {
            *self.refused.lock().unwrap() = Some(why.to_string());
        }

        /// How many packets the last AAC had.
        pub fn last_packets(&self) -> usize {
            *self.packets.lock().unwrap()
        }

        fn refused(&self) -> Result<(), CodecError> {
            self.refused.lock().unwrap().clone().map_or(Ok(()), |why| Err(CodecError::Missing(why)))
        }
    }

    struct Video {
        order: Order,
        held: Vec<Picture>,
    }

    impl Video {
        fn next_shown(&mut self) -> Option<Picture> {
            let at = (0..self.held.len()).min_by_key(|&i| self.held[i].tag)?;
            Some(self.held.remove(at))
        }
    }

    impl VideoBackend for Video {
        fn decode(&mut self, frame: &[u8], tag: i64) -> Result<Vec<Picture>, CodecError> {
            if frame == DAMAGED {
                return Err(CodecError::Decode(String::from("Invalid data found when processing input")));
            }
            self.held.push(Picture { tag, width: frame.len() as u32, height: 1, rgba: frame.to_vec() });
            let mut out = Vec::new();
            match self.order {
                Order::Decoded => out.append(&mut self.held),
                Order::Shown => {
                    while self.held.len() > HOLDS {
                        out.extend(self.next_shown());
                    }
                }
            }
            Ok(out)
        }

        fn finish(&mut self) -> Result<Vec<Picture>, CodecError> {
            Ok(std::iter::from_fn(|| self.next_shown()).collect())
        }

        fn reset(&mut self) {
            self.held.clear();
        }
    }

    impl fabric_system_codecs::Decoders for Decoders {
        fn video(&self, _codec: VideoCodec, _config: &[u8]) -> Result<VideoDecoder, CodecError> {
            self.refused()?;
            Ok(VideoDecoder::from_backend(Box::new(Video { order: self.order, held: Vec::new() })))
        }

        fn aac(&self, _config: &[u8], _channels: u16, packets: &[&[u8]]) -> Result<Sound, CodecError> {
            self.refused()?;
            *self.packets.lock().unwrap() = packets.len();
            if packets.iter().all(|p| p.is_empty()) {
                return Err(CodecError::Decode(String::from("This AAC sound couldn't be decoded.")));
            }
            Ok(Sound { sample_rate: 44_100, channels: 2, samples: (0..packets.len()).flat_map(|n| std::iter::repeat_n(n as f32, 2048)).collect() })
        }
    }
}

/// Crafted files, for the tests.
#[cfg(all(test, feature = "mp4"))]
pub(crate) mod crafted {
    fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&((body.len() + 8) as u32).to_be_bytes()[..], kind, body].concat()
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    /// An MP4 file of one track (`handler`: `soun` or `vide`; `entry`: its sample entry's type), whose sample table
    /// places 200 samples of 1,000 bytes each on the file's first 1,000 bytes.
    pub fn mp4_of_samples_sharing_bytes(handler: &[u8; 4], entry: &[u8; 4]) -> Vec<u8> {
        let count = 200;
        // (A sample entry's 8 bytes, then a video's 70 or a sound's 20)
        let stsd = atom(b"stsd", &[words(&[0, 1]), atom(entry, &[0; 78])].concat());
        let stsz = atom(b"stsz", &[words(&[0, 0, count]), words(&[1000; 200])].concat());
        let stco = atom(b"stco", &[words(&[0, count]), words(&[0; 200])].concat());
        let stsc = atom(b"stsc", &words(&[0, 1, 1, 1, 1]));
        let minf = atom(b"minf", &atom(b"stbl", &[stsd, stsz, stco, stsc].concat()));
        let mdia = [atom(b"mdhd", &words(&[0, 0, 0, 1000, 0, 0])), atom(b"hdlr", &[&[0; 8][..], handler].concat()), minf].concat();
        let trak = [atom(b"tkhd", &words(&[0, 0, 0, 1])), atom(b"mdia", &mdia)].concat();
        let moov = atom(b"moov", &[atom(b"mvhd", &words(&[0, 0, 0, 1000, 0])), atom(b"trak", &trak)].concat());
        [atom(b"ftyp", b"isom"), moov].concat()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An MP4 whose sample table places every MP3 frame on the same bytes is damaged, not 200 copies of them to decode.
    #[test]
    fn an_mp4_whose_samples_share_their_bytes_is_damaged() {
        let file = crafted::mp4_of_samples_sharing_bytes(b"soun", b".mp3");
        assert!(file.len() > 1000);
        assert_eq!(fabric_mp4::read(&file).unwrap().tracks[0].samples.len(), 200);
        assert_eq!(decode_audio(&file).unwrap_err(), "An MP3 frame is cut off.");
    }

    /// Padding to leave off the end, however much a file says there is (a crafted Matroska file's, at a crafted rate:
    /// more frames than can be counted), leaves off what there is.
    #[test]
    fn padding_past_all_the_sound_leaves_none() {
        let mut audio = Audio { sample_rate: 48_000, channels: 2, samples: vec![0.5; 10] };
        drop_from_end(&mut audio, 2);
        assert_eq!(audio.samples.len(), 6);
        drop_from_end(&mut audio, usize::MAX);
        assert!(audio.samples.is_empty());
    }

    #[test]
    fn a_file_is_decoded_by_its_format() {
        let wav = fabric_wav::encode_f32(8_000, 1, &[0.5, -0.5]);
        assert_eq!(decode_audio(&wav).unwrap().samples, [0.5, -0.5]);
        let flac = std::fs::read(format!("{}/FabricFlac/tests/fixtures/six16.flac", env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert_eq!(decode_audio(&flac).unwrap().channels, 6);
        let ogg = std::fs::read(format!("{}/FabricOgg/tests/fixtures/ogg_stereo16.oga", env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert_eq!(decode_audio(&ogg).unwrap().sample_rate, 44_100);
        let vorbis = std::fs::read(format!("{}/FabricVorbis/tests/fixtures/mono22.ogg", env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert_eq!(decode_audio(&vorbis).unwrap().sample_rate, 22_050);
        let mp4 = std::fs::read(format!("{}/FabricMp4/tests/fixtures/flac.mp4", env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert_eq!(decode_audio(&mp4).unwrap().samples.len(), 44_100);
        let mkv = std::fs::read(format!("{}/FabricMatroska/tests/fixtures/flac.mkv", env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert_eq!(decode_audio(&mkv).unwrap().samples.len(), 44_100);
        let webm = std::fs::read(format!("{}/FabricMatroska/tests/fixtures/vorbis.webm", env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert_eq!(decode_audio(&webm).unwrap().samples.len(), 44_100);
        let mp3 = std::fs::read(format!("{}/FabricMp3/tests/fixtures/stereo44_cbr.mp3", env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert_eq!(decode_audio(&mp3).unwrap().samples.len(), 44_100);
        // (MP3 copied into MP4 and Matroska, by `ffmpeg -c:a copy`: their frames, without the LAME tag, so longer)
        for file in ["FabricMp4/tests/fixtures/mp3.mp4", "FabricMatroska/tests/fixtures/mp3.mka"] {
            let bytes = std::fs::read(format!("{}/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
            let audio = decode_audio(&bytes).unwrap_or_else(|e| panic!("{file}: {e}"));
            assert_eq!((audio.sample_rate, audio.channels), (44_100, 2), "{file}");
            assert!(audio.samples.len() >= 44_100, "{file}: {}", audio.samples.len());
        }
        // Opus in Ogg, and copied into WebM and MP4, decode alike, as libopus does (`celt_stereo.f32`)
        let reference: Vec<f32> = std::fs::read(format!("{}/FabricOpus/tests/fixtures/celt_stereo.f32", env!("CARGO_MANIFEST_DIR"))).unwrap().as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
        for file in ["FabricOpus/tests/fixtures/celt_stereo.opus", "FabricMatroska/tests/fixtures/opus.webm", "FabricMp4/tests/fixtures/opus.mp4"] {
            let bytes = std::fs::read(format!("{}/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
            let audio = decode_audio(&bytes).unwrap_or_else(|e| panic!("{file}: {e}"));
            assert_eq!((audio.sample_rate, audio.channels, audio.samples.len()), (48_000, 2, reference.len()), "{file}");
            let worst = audio.samples.iter().zip(&reference).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
            assert!(worst < 1e-5, "{file}: off by up to {worst}");
        }
        assert!(decode_audio(b"ID3....").is_err());
    }

    /// AAC by stand-ins for the computer's decoder (each packet 1,024 frames of two channels, every sample the
    /// packet's number, as an AAC-LC decoder gives as many), as ffmpeg gives it: alone (ADTS, after an ID3 tag too,
    /// and copied into M4A) every frame; in MP4 its encoder's delay and padding left off as the edit list says, and
    /// in Matroska as its codec delay and padding say; as many samples as ffmpeg's decode of each file
    /// (`make.py`'s `.f32`), the first left the packet's they're of. The decoder's error is passed on.
    #[cfg(feature = "system-codecs")]
    #[test]
    fn aac_decodes_alone_and_in_mp4_and_matroska() {
        let fixture = |name: &str| std::fs::read(format!("{}/FabricSystemCodecs/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let samples_in = |name: &str| fixture(name).len() / 4;
        let stand_in = std::sync::Arc::new(stand_in::Decoders::default());
        let codecs = Codecs::stand_in(stand_in.clone());
        let mut tagged = b"ID3\x04\0\0\0\0\0\x05hello".to_vec();
        tagged.extend(fixture("aac.aac"));
        let (whole, edited) = (samples_in("aac.f32"), samples_in("h264_aac.f32"));
        for (name, bytes, length) in [("aac.aac", fixture("aac.aac"), whole), ("tagged", tagged, whole), ("aac.m4a", fixture("aac.m4a"), whole), ("h264_aac.mp4", fixture("h264_aac.mp4"), edited), ("h264_aac.mkv", fixture("h264_aac.mkv"), edited)] {
            let audio = decode_audio_in(&bytes, &codecs).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!((audio.sample_rate, audio.channels, audio.samples.len()), (44_100, 2, length), "{name}");
            // (The encoder's delay, a packet's frames, is left off the start; the padding, off the end)
            let delay = if name.starts_with("h264") { 1.0 } else { 0.0 };
            assert_eq!(audio.samples[0], delay, "{name}: its first sample");
            assert!(stand_in.last_packets() * 2048 >= length, "{name}");
            assert!(audio.samples.windows(2).all(|w| w[0] <= w[1]), "{name}: in order");
        }
        // A damaged ADTS stream says so
        assert!(decode_audio_in(&[0xFF, 0xF1, 0x50, 0x80, 0, 0x1F, 0xFC], &codecs).is_err());
        stand_in.refuse("AAC needs a decoder");
        assert_eq!(decode_audio_in(&fixture("aac.aac"), &codecs).unwrap_err(), "AAC needs a decoder");
    }

    /// A file's sound read from disk is what it is read whole; a file of only video says it has none.
    #[test]
    fn sound_on_disk_decodes_as_in_memory() {
        let root = env!("CARGO_MANIFEST_DIR");
        let mut decoded = 0;
        for dir in ["FabricMatroska", "FabricMp4", "FabricMp3", "FabricOgg", "FabricVp8"] {
            for entry in std::fs::read_dir(format!("{root}/{dir}/tests/fixtures")).unwrap().flatten() {
                let name = entry.path();
                if name.extension().is_none_or(|e| !["webm", "mkv", "mka", "mp4", "m4a", "mp3", "ogg", "opus", "ivf"].iter().any(|k| e == *k)) {
                    continue;
                }
                #[cfg(feature = "system-codecs")]
                let codecs = Codecs::stand_in(std::sync::Arc::new(stand_in::Decoders::default()));
                #[cfg(not(feature = "system-codecs"))]
                let codecs = Codecs::computer();
                let whole = decode_audio_in(&std::fs::read(&name).unwrap(), &codecs);
                assert!(decode_audio_file_in(std::fs::File::open(&name).unwrap(), &codecs) == whole, "{name:?}");
                if name.extension().is_some_and(|e| e == "ivf") {
                    assert_eq!(whole, Err(String::from(NO_SOUND)));
                }
                decoded += usize::from(whole.is_ok());
            }
        }
        assert!(decoded > 5, "{decoded} decoded");
    }
}
