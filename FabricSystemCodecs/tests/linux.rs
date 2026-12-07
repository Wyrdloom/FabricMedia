//! H.264, HEVC and AAC decoded by this computer's FFmpeg, as `make.py`'s ffmpeg decoded them: each picture the same
//! (its YUV exactly, so its RGBA as this crate draws it; within a few levels of ffmpeg's own RGBA), in the order
//! they're shown, from the start or a key frame; each sample the same, and as many. Damaged frames and packets are
//! refused or passed over, never a panic. (The tests need ffmpeg installed, as it is where they run.)
#![cfg(target_os = "linux")]

use fabric_system_codecs::{CodecError, Picture, VideoCodec, VideoDecoder, aac, nal, yuv};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// A file's video track: its setup, its frames in the order they're stored, and when each is shown.
struct Track {
    config: Vec<u8>,
    frames: Vec<Vec<u8>>,
    times: Vec<i64>,
    keys: Vec<bool>,
    width: usize,
    height: usize,
}

fn track(name: &str, config: &[u8; 4]) -> Track {
    let bytes = fixture(name);
    let movie = fabric_mp4::read(&bytes).unwrap();
    let t = movie.first(fabric_mp4::Kind::Video).unwrap();
    Track {
        config: t.config_of(config).unwrap().to_vec(),
        frames: t.samples.iter().map(|s| fabric_mp4::sample_data(&bytes, s).unwrap().to_vec()).collect(),
        times: t.samples.iter().map(|s| s.time as i64 + i64::from(s.composition)).collect(),
        keys: t.samples.iter().map(|s| s.sync).collect(),
        width: usize::from(t.width),
        height: usize::from(t.height),
    }
}

/// Every picture of `frames` (tagged by index), from the start, as it comes out.
fn decode_all(decoder: &mut VideoDecoder, frames: &[Vec<u8>], first: usize) -> Vec<Picture> {
    let mut out = Vec::new();
    for (i, f) in frames.iter().enumerate().skip(first) {
        out.extend(decoder.decode(f, i as i64).unwrap());
    }
    out.extend(decoder.finish().unwrap());
    out
}

/// ffmpeg's frame `n` (yuv420p, as `make.py` writes it) as this crate draws it.
fn reference_rgba(yuv: &[u8], width: usize, height: usize, n: usize) -> Vec<u8> {
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    let size = width * height + 2 * cw * ch;
    let frame = &yuv[n * size..(n + 1) * size];
    let (y, rest) = frame.split_at(width * height);
    let (u, v) = rest.split_at(cw * ch);
    yuv::to_rgba(&yuv::Yuv { width, height, layout: yuv::Layout::Planar { x_shift: 1, y_shift: 1 }, depth: 8, high_bits: false, planes: [y, u, v], strides: [width, cw, cw], matrix: yuv::Matrix::Bt601, full_range: false })
}

/// The tags of `frames` in the order they're shown.
fn shown_order(times: &[i64]) -> Vec<i64> {
    let mut order: Vec<i64> = (0..times.len() as i64).collect();
    order.sort_by_key(|&i| times[i as usize]);
    order
}

fn check_video(file: &str, codec: VideoCodec, config: &[u8; 4], reference: &str) {
    let t = track(file, config);
    let (yuv, rgba) = (fixture(&format!("{reference}.yuv")), fixture(&format!("{reference}.rgba")));
    let mut decoder = VideoDecoder::new(codec, &t.config).unwrap();
    let pictures = decode_all(&mut decoder, &t.frames, 0);
    // Every frame, in the order they're shown (the frames are stored out of it: B-frames)
    let order = shown_order(&t.times);
    assert_ne!(order, (0..t.frames.len() as i64).collect::<Vec<_>>(), "{file}: its frames are stored out of order");
    assert_eq!(pictures.iter().map(|p| p.tag).collect::<Vec<_>>(), order, "{file}");
    let mut worst = 0;
    for (n, p) in pictures.iter().enumerate() {
        assert_eq!((p.width as usize, p.height as usize), (t.width, t.height), "{file}: cropped to the picture");
        assert!(p.rgba == reference_rgba(&yuv, t.width, t.height, n), "{file}: picture {n} isn't ffmpeg's");
        let theirs = &rgba[n * t.width * t.height * 4..][..t.width * t.height * 4];
        worst = worst.max(p.rgba.iter().zip(theirs).map(|(a, b)| a.abs_diff(*b)).max().unwrap());
    }
    // (ffmpeg's RGBA, from its own conversion, rounds a little differently)
    assert!(worst <= 3, "{file}: off ffmpeg's RGBA by up to {worst} levels");

    // From the second key frame, after a reset (a seek): the same pictures as straight through
    let key = t.keys.iter().enumerate().skip(1).find(|(_, k)| **k).map(|(i, _)| i).unwrap();
    decoder.reset();
    let from_key = decode_all(&mut decoder, &t.frames, key);
    let expected: Vec<&Picture> = pictures.iter().filter(|p| p.tag as usize >= key).collect();
    assert_eq!(from_key.iter().collect::<Vec<_>>(), expected, "{file}: from its key frame {key}");
}

#[test]
fn h264_decodes_as_ffmpeg_does_in_the_order_shown() {
    check_video("h264_aac.mp4", VideoCodec::H264, b"avcC", "h264");
}

#[test]
fn hevc_decodes_as_ffmpeg_does_in_the_order_shown() {
    check_video("hevc.mp4", VideoCodec::Hevc, b"hvcC", "hevc");
}

/// The same H.264 as Annex B, its parameter sets in the stream rather than a setup, gives the same pictures.
#[test]
fn h264_as_annex_b_decodes_the_same() {
    let t = track("h264_aac.mp4", b"avcC");
    let sets = nal::avcc(&t.config).unwrap();
    let frames: Vec<Vec<u8>> = t
        .frames
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let units = nal::length_prefixed(f, sets.length_size).unwrap();
            let setup: Vec<&[u8]> = if i == 0 { sets.sets.iter().map(Vec::as_slice).collect() } else { Vec::new() };
            nal::to_annex_b(setup.into_iter().chain(units))
        })
        .collect();
    let with_setup = decode_all(&mut VideoDecoder::new(VideoCodec::H264, &t.config).unwrap(), &t.frames, 0);
    let annex_b = decode_all(&mut VideoDecoder::new(VideoCodec::H264, &[]).unwrap(), &frames, 0);
    assert_eq!(annex_b, with_setup);
}

fn f32s(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

/// ADTS's AAC, every frame, as ffmpeg decodes it: as many samples, the same to within float rounding.
#[test]
fn aac_decodes_as_ffmpeg_does() {
    let stream = fixture("aac.aac");
    let (setup, frames) = aac::adts(&stream).unwrap();
    let sound = fabric_system_codecs::decode_aac(&setup, &frames).unwrap();
    let reference = f32s(&fixture("aac.f32"));
    assert_eq!((sound.sample_rate, sound.channels, sound.samples.len()), (44_100, 2, reference.len()));
    let worst = sound.samples.iter().zip(&reference).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    assert!(worst < 1e-6, "off by up to {worst}");
    assert!(sound.samples.iter().any(|s| s.abs() > 0.05), "a tone (ffmpeg's sine is an eighth of full scale), not silence");
}

/// Small changes and noise, as damaged files give: a fuzz of each decoder, which refuses or passes them over and
/// never panics, and keeps decoding what follows.
#[test]
fn damaged_frames_and_packets_never_panic() {
    let mut seed = 0x1234_5678_u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for (file, codec, config) in [("h264_aac.mp4", VideoCodec::H264, b"avcC"), ("hevc.mp4", VideoCodec::Hevc, b"hvcC")] {
        let t = track(file, config);
        for round in 0..20 {
            let mut decoder = VideoDecoder::new(codec, &t.config).unwrap();
            for (i, f) in t.frames.iter().enumerate() {
                let mut f = f.clone();
                match round % 3 {
                    // A few bytes changed
                    0 => {
                        for _ in 0..3 {
                            let at = next() as usize % f.len();
                            f[at] ^= next() as u8 | 1;
                        }
                    }
                    // Cut short
                    1 => f.truncate(next() as usize % f.len()),
                    // Noise
                    _ => f = (0..next() % 200).map(|_| next() as u8).collect(),
                }
                let _ = decoder.decode(&f, i as i64);
            }
            let _ = decoder.finish();
            // (Then the stream as it should be decodes again from its start)
            decoder.reset();
            let pictures = decode_all(&mut decoder, &t.frames, 0);
            assert_eq!(pictures.len(), t.frames.len(), "{file}, round {round}");
        }
        // A damaged setup is refused, or decodes nothing, without a panic
        for _ in 0..50 {
            let mut setup = t.config.clone();
            let at = next() as usize % setup.len();
            setup[at] ^= next() as u8 | 1;
            if let Ok(mut decoder) = VideoDecoder::new(codec, &setup) {
                for (i, f) in t.frames.iter().take(4).enumerate() {
                    let _ = decoder.decode(f, i as i64);
                }
                let _ = decoder.finish();
            }
        }
    }
    let stream = fixture("aac.aac");
    let (setup, frames) = aac::adts(&stream).unwrap();
    for round in 0..20 {
        let damaged: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| {
                let mut f = f.to_vec();
                if next() % 4 == 0 {
                    let at = next() as usize % f.len();
                    f[at] ^= next() as u8 | 1;
                }
                if round % 2 == 1 && next() % 8 == 0 {
                    f.truncate(next() as usize % f.len());
                }
                f
            })
            .collect();
        let refs: Vec<&[u8]> = damaged.iter().map(Vec::as_slice).collect();
        // (Whatever it gives, a lost frame keeps its place: never more than ffmpeg's whole decode)
        if let Ok(sound) = fabric_system_codecs::decode_aac(&setup, &refs) {
            assert!(sound.samples.len() <= f32s(&fixture("aac.f32")).len() + 2048 * 2, "round {round}");
        }
    }
    let noise: Vec<Vec<u8>> = (0..30).map(|_| (0..next() % 300).map(|_| next() as u8).collect()).collect();
    let refs: Vec<&[u8]> = noise.iter().map(Vec::as_slice).collect();
    assert!(matches!(fabric_system_codecs::decode_aac(&setup, &refs), Err(CodecError::Decode(_)) | Ok(_)));
    assert!(matches!(fabric_system_codecs::decode_aac(&[0xF8, 0, 0], &refs[..1]), Err(CodecError::Setup(_))));
}
