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
#[cfg(feature = "wav")]
pub use fabric_wav;

#[cfg(any(feature = "vp8", feature = "vp9", feature = "av1"))]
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
/// or FLAC, Vorbis, MP3 or Opus in Matroska or WebM, as turned on (a file with video too gives its first sound track). The error says why it couldn't
/// be.
pub fn decode_audio(bytes: &[u8]) -> Result<Audio, String> {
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
    #[cfg(feature = "mp4")]
    if bytes.get(4..8).is_some_and(|b| b == b"ftyp" || b == b"moov") {
        let movie = fabric_mp4::read(bytes).map_err(|e| e.to_string())?;
        let track = movie.first(fabric_mp4::Kind::Audio).ok_or(NO_SOUND)?;
        #[cfg(feature = "flac")]
        if let Some(native) = fabric_mp4::flac_stream(bytes, track) {
            return fabric_flac::decode(&native).map(|a| Audio { sample_rate: a.sample_rate, channels: a.channels, samples: a.samples }).map_err(|e| e.to_string());
        }
        #[cfg(feature = "opus")]
        if let Some(dops) = track.config_of(b"dOps") {
            let head = opus_head_of_dops(dops).ok_or("The Opus track's setup is damaged.")?;
            let mut frames = Vec::new();
            for s in &track.samples {
                frames.push(fabric_mp4::sample_data(bytes, s).ok_or("An Opus packet is cut off.")?);
            }
            // (The track's length, in 48 kHz samples, counts the pre-skip as a granule position does)
            let end = (track.timescale == 48_000 && track.duration > 0).then_some(track.duration);
            return opus_audio(&head, &frames, end);
        }
        #[cfg(feature = "mp3")]
        {
            let mpeg = &track.codec == b".mp3" || track.config_of(b"esds").and_then(fabric_mp4::es_descriptor).is_some_and(|es| matches!(es.object_type, 0x69 | 0x6B));
            if mpeg {
                let mut frames = Vec::new();
                for s in &track.samples {
                    frames.extend_from_slice(fabric_mp4::sample_data(bytes, s).ok_or("An MP3 frame is cut off.")?);
                }
                return mp3(&frames);
            }
        }
        return Err(format!("This file's sound ({}) can't be played yet.", String::from_utf8_lossy(&track.codec).trim()));
    }
    #[cfg(feature = "matroska")]
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        let file = fabric_matroska::read(bytes).map_err(|e| e.to_string())?;
        let track = file.first(fabric_matroska::Kind::Audio).ok_or(NO_SOUND)?;
        let audio = match track.codec.as_str() {
            #[cfg(feature = "flac")]
            "A_FLAC" => {
                let native = fabric_matroska::flac_stream(&file, bytes, track).ok_or("The FLAC track is damaged.")?;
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
            other => return Err(format!("This file's sound ({other}) can't be played yet.")),
        };
        // (Where the sound ends, marked by the last block's discard padding)
        let mut audio = audio;
        let drop = file.end_padding(track.number, f64::from(audio.sample_rate)) * usize::from(audio.channels);
        audio.samples.truncate(audio.samples.len().saturating_sub(drop));
        return Ok(audio);
    }
    #[cfg(feature = "mp3")]
    if bytes.starts_with(b"ID3") || (bytes.len() > 1 && bytes[0] == 0xFF && bytes[1] & 0xE0 == 0xE0) {
        return mp3(bytes);
    }
    Err(String::from("This sound file's format can't be played."))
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

#[cfg(feature = "mp3")]
fn mp3(bytes: &[u8]) -> Result<Audio, String> {
    fabric_mp3::decode(bytes).map(|a| Audio { sample_rate: a.sample_rate, channels: a.channels, samples: a.samples }).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
