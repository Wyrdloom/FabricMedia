//! H.264, HEVC and AAC by Windows' and macOS's own decoders, which aren't FFmpeg's, so pictures and samples are
//! checked to be close to what `make.py`'s ffmpeg decoded rather than the same: every frame, its size, in a place by
//! its tag, and every sample. (Linux's, FFmpeg's own, is checked exactly in `linux.rs`.)
#![cfg(any(windows, target_os = "macos"))]

use fabric_system_codecs::{VideoCodec, VideoDecoder, aac};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// Every frame of a file's video track decoded, each tagged by its place in the order shown, as a player tags them;
/// the pictures by that place.
fn decode(name: &str, codec: VideoCodec, config: &[u8; 4]) -> (usize, usize, Vec<Option<Vec<u8>>>) {
    let bytes = fixture(name);
    let movie = fabric_mp4::read(&bytes).unwrap();
    let t = movie.first(fabric_mp4::Kind::Video).unwrap();
    let times: Vec<i64> = t.samples.iter().map(|s| s.time as i64 + i64::from(s.composition)).collect();
    let mut order: Vec<usize> = (0..times.len()).collect();
    order.sort_by_key(|&i| times[i]);
    let mut rank = vec![0; times.len()];
    for (place, &i) in order.iter().enumerate() {
        rank[i] = place;
    }
    let mut decoder = VideoDecoder::new(codec, t.config_of(config).unwrap()).unwrap_or_else(|e| panic!("{name}: {e}"));
    let mut pictures = Vec::new();
    for (i, s) in t.samples.iter().enumerate() {
        pictures.extend(decoder.decode(fabric_mp4::sample_data(&bytes, s).unwrap(), rank[i] as i64).unwrap_or_else(|e| panic!("{name}, frame {i}: {e}")));
    }
    pictures.extend(decoder.finish().unwrap());
    let mut shown = vec![None; times.len()];
    for p in pictures {
        assert_eq!((p.width, p.height), (u32::from(t.width), u32::from(t.height)), "{name}: cropped to the picture");
        shown[p.tag as usize] = Some(p.rgba);
    }
    (usize::from(t.width), usize::from(t.height), shown)
}

#[test]
fn h264_and_hevc_decode_close_to_ffmpeg() {
    for (name, codec, config, reference) in [("h264_aac.mp4", VideoCodec::H264, b"avcC", "h264.rgba"), ("hevc.mp4", VideoCodec::Hevc, b"hvcC", "hevc.rgba")] {
        let (width, height, shown) = decode(name, codec, config);
        let reference = fixture(reference);
        for (n, picture) in shown.iter().enumerate() {
            let picture = picture.as_ref().unwrap_or_else(|| panic!("{name}: no picture for frame {n}"));
            let theirs = &reference[n * width * height * 4..][..width * height * 4];
            let mean = picture.iter().zip(theirs).map(|(a, b)| f64::from(a.abs_diff(*b))).sum::<f64>() / picture.len() as f64;
            assert!(mean < 4.0, "{name}: frame {n} off ffmpeg's by {mean} levels on average");
        }
    }
}

#[test]
fn aac_decodes_close_to_ffmpeg() {
    let stream = fixture("aac.aac");
    let (setup, frames) = aac::adts(&stream).unwrap();
    let sound = fabric_system_codecs::decode_aac(&setup, &frames).unwrap();
    let reference: Vec<f32> = fixture("aac.f32").as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    assert_eq!((sound.sample_rate, sound.channels), (44_100, 2));
    // (Each decoder delays by its own amount: the tone is found within a frame of where ffmpeg's is)
    let shift = (0..=2048 * 2).step_by(2).min_by_key(|&shift| {
        let off: f32 = sound.samples.iter().skip(shift).zip(&reference).take(20_000).map(|(a, b)| (a - b).abs()).sum();
        (off * 1000.0) as u64
    });
    let shift = shift.unwrap();
    let worst = sound.samples.iter().skip(shift).zip(&reference).skip(4096).take(150_000).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    assert!(worst < 0.01, "off ffmpeg's by up to {worst}, {shift} samples later");
    assert!(sound.samples.len().abs_diff(reference.len()) <= 4096, "{} samples, ffmpeg's {}", sound.samples.len(), reference.len());
}
