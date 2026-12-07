//! Fabric Media's AAC and H.264 and HEVC playback by this computer's FFmpeg, as `make.py`'s ffmpeg decoded them (the
//! crate's own tests check the same against stand-ins). They need FFmpeg's libavcodec, and fail without it:
//! end-to-end tests, run only on a developer's computer.
#![cfg(target_os = "linux")]

use fabric_media::decode_audio;
use fabric_media::video::{Codec, Playback, Video, read_video};
use fabric_media_e2e::{f32s, fixture};
use std::sync::Arc;

/// AAC alone (ADTS, after an ID3 tag too, and copied into M4A) every sample; in MP4 its encoder's delay and padding
/// left off as the edit list says, and in Matroska as its codec delay and padding say: as ffmpeg's own decode gives it.
#[test]
fn aac_decodes_alone_and_in_mp4_and_matroska() {
    let whole = f32s("aac.f32");
    let edited = f32s("h264_aac.f32");
    let mut tagged = b"ID3\x04\0\0\0\0\0\x05hello".to_vec();
    tagged.extend(fixture("aac.aac"));
    for (name, bytes, reference) in [("aac.aac", fixture("aac.aac"), &whole), ("tagged", tagged, &whole), ("aac.m4a", fixture("aac.m4a"), &whole), ("h264_aac.mp4", fixture("h264_aac.mp4"), &edited), ("h264_aac.mkv", fixture("h264_aac.mkv"), &edited)] {
        let audio = decode_audio(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((audio.sample_rate, audio.channels, audio.samples.len()), (44_100, 2, reference.len()), "{name}");
        let worst = audio.samples.iter().zip(reference).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst < 1e-6, "{name}: off by up to {worst}");
    }
    // A damaged ADTS stream says so
    assert!(decode_audio(&[0xFF, 0xF1, 0x50, 0x80, 0, 0x1F, 0xFC]).is_err());
}

/// Every frame's picture, by frame, as the computer's decoder gives them decoding straight through.
fn pictures(video: &Video) -> Vec<Option<Vec<u8>>> {
    let codec = if video.codec == Codec::H264 { fabric_system_codecs::VideoCodec::H264 } else { fabric_system_codecs::VideoCodec::Hevc };
    let mut decoder = fabric_system_codecs::VideoDecoder::new(codec, &video.config).unwrap();
    let mut out = vec![None; video.frames.len()];
    let mut all: Vec<_> = video.frames.iter().enumerate().flat_map(|(i, f)| decoder.decode(&f.data, i as i64).unwrap_or_default()).collect();
    all.extend(decoder.finish().unwrap());
    for p in all {
        out[p.tag as usize].get_or_insert(p.rgba);
    }
    out
}

/// Each moment's frame, in the order they're shown, as decoding straight through gives it: forward, then back, jumps,
/// and the last (which the decoder gives only at the end).
#[test]
fn h264_and_hevc_play_each_moments_frame_in_the_order_shown() {
    for (file, codec) in [("h264_aac.mp4", Codec::H264), ("h264_aac.mkv", Codec::H264), ("hevc.mp4", Codec::Hevc)] {
        let video = Arc::new(read_video(&fixture(file)).unwrap_or_else(|e| panic!("{file}: {e}")));
        assert_eq!((video.codec, video.width, video.height, video.frames.len()), (codec, 96, 72, 20), "{file}");
        let expected = pictures(&video);
        assert!(expected.iter().all(Option::is_some), "{file}: every frame decodes");
        let mut playback = Playback::new(video.clone());
        for (n, &i) in video.order.iter().enumerate() {
            let shown = playback.frame_at(n as f64 / 10.0 + 0.01).unwrap_or_else(|| panic!("{file}: nothing new at {n}")).clone();
            assert_eq!(shown.index, i, "{file}: shown {n}");
            assert!(Some(&shown.rgba) == expected[i].as_ref(), "{file}: shown {n}'s picture");
            assert!(playback.frame_at(n as f64 / 10.0 + 0.05).is_none(), "{file}: nothing new within a frame");
        }
        for n in [3, 0, 17, 9, 10, 19, 1, 8] {
            let i = video.order[n];
            let shown = playback.frame_at(n as f64 / 10.0).unwrap_or_else(|| panic!("{file}: nothing at {n}")).clone();
            assert_eq!(shown.index, i, "{file}: shown {n}");
            assert!(Some(&shown.rgba) == expected[i].as_ref(), "{file}: shown {n}'s picture, after a jump");
        }
    }
}

/// A frame FFmpeg can't make a picture of is passed over: the picture before it shows on, and the frames after it come
/// as decoding straight through gives them.
#[test]
fn a_damaged_frame_is_passed_over() {
    let mut video = read_video(&fixture("h264_aac.mp4")).unwrap();
    // (A frame's data a unit of no type the decoder reads)
    let damaged = video.order[6];
    video.frames[damaged].data = vec![0, 0, 0, 2, 0xFF, 0xFF];
    let expected = pictures(&video);
    assert!(expected[damaged].is_none());
    let video = Arc::new(video);
    let mut playback = Playback::new(video.clone());
    for (n, &i) in video.order.iter().enumerate().take(10) {
        let shown = playback.frame_at(n as f64 / 10.0 + 0.01).map(|s| (s.index, s.rgba.clone()));
        if i == damaged {
            assert!(shown.is_none(), "the frame before it shows on");
        } else {
            let (index, rgba) = shown.unwrap_or_else(|| panic!("nothing new at {n}"));
            assert_eq!(index, i);
            assert!(Some(&rgba) == expected[i].as_ref(), "shown {n}");
        }
    }
}
