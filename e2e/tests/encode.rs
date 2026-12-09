//! H.264 and AAC encoded by this computer's own encoders (`fabric_system_codecs::encode`, as Fabric Recorder records
//! without the ffmpeg program: Media Foundation, VideoToolbox, or FFmpeg 9's libavcodec), decoded back by its own
//! decoders: every frame, in order, its first a key frame, its pictures what went in; the sound as long and as loud;
//! and the two written to an MP4 by `fabric_mp4`, which ffmpeg plays without a word where it's installed (always on
//! Linux, where the rest needs it). They fail without the encoders: end-to-end tests, run only on a developer's
//! computer.

use fabric_mp4::{AudioTrack, Colour, Mp4Writer, VideoTrack};
use fabric_system_codecs::{AudioSettings, VideoCodec, VideoDecoder, VideoEncoder, VideoSettings, encode_aac, decode_aac};

const W: u32 = 320;
const H: u32 = 180;
const FRAMES: i64 = 90;

/// Frame `n`: gray, a little lighter each frame (luma 40 up), its chroma neutral.
fn gray(n: i64) -> Vec<u8> {
    let mut nv12 = vec![(40 + n) as u8; (W * H) as usize];
    nv12.resize((W * H * 3 / 2) as usize, 128);
    nv12
}

/// The level a luma of `y` (limited range) shows as.
fn shown(y: i64) -> f64 {
    (y as f64 - 16.0) * 255.0 / 219.0
}

#[test]
fn h264_and_aac_encode_decode_and_play_from_an_mp4() {
    let settings = VideoSettings { width: W, height: H, fps_num: 60, fps_den: 1, bit_rate: VideoSettings::bit_rate_for(W, H, 60.0), key_interval: 30 };
    let mut encoder = VideoEncoder::new(settings).unwrap();
    eprintln!("Encoding with {} (hardware: {})", encoder.name(), encoder.hardware());
    let mut packets = Vec::new();
    for n in 0..FRAMES {
        packets.extend(encoder.encode(&gray(n), n).unwrap());
    }
    packets.extend(encoder.finish().unwrap());
    let config = encoder.config().expect("its avcC");
    assert_eq!(packets.len(), FRAMES as usize);
    assert!(packets[0].key, "the first frame is a key frame");
    assert!(packets.iter().enumerate().all(|(n, p)| p.pts == n as i64), "in order");
    assert!(packets.iter().filter(|p| p.key).count() >= 3, "a key frame every 30 or sooner");
    let mut decoder = VideoDecoder::new(VideoCodec::H264, &config).unwrap();
    let mut pictures = Vec::new();
    for p in &packets {
        pictures.extend(decoder.decode(&p.data, p.pts).unwrap());
    }
    pictures.extend(decoder.finish().unwrap());
    assert_eq!(pictures.len(), FRAMES as usize);
    for picture in &pictures {
        assert_eq!((picture.width, picture.height), (W, H));
        let middle = ((H / 2 * W + W / 2) * 4) as usize;
        let level = f64::from(picture.rgba[middle]);
        assert!((level - shown(40 + picture.tag)).abs() < 6.0, "frame {} shows {level}", picture.tag);
    }

    // A second's tone, as loud as it went in
    let rate = 48_000;
    let samples: Vec<f32> = (0..rate).flat_map(|i| { let s = 0.5 * (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin(); [s, s] }).collect();
    let sound = encode_aac(&AudioSettings { sample_rate: rate, channels: 2, bit_rate: 192_000 }, &samples).unwrap();
    assert_eq!((sound.frame_length, sound.channels), (1024, 2));
    assert!(sound.priming > 0);
    let packet_refs: Vec<&[u8]> = sound.packets.iter().map(Vec::as_slice).collect();
    let back = decode_aac(&sound.config, &packet_refs).unwrap();
    let frames = back.samples.len() / 2;
    assert!(frames >= rate as usize && frames < rate as usize + 3 * 1024, "{frames}");
    let middle = &back.samples[rate as usize / 2..rate as usize];
    let rms = (middle.iter().map(|s| s * s).sum::<f32>() / middle.len() as f32).sqrt();
    assert!((rms - 0.354).abs() < 0.03, "rms {rms}");

    // Both in an MP4 that ffmpeg plays without a word
    let path = std::env::temp_dir().join(format!("fabric-encode-{}.mp4", std::process::id()));
    let mut mp4 = Mp4Writer::create(&path).unwrap();
    let video = mp4.add_video(VideoTrack { width: W, height: H, timescale: 60, avcc: config, colour: Some(Colour::BT709) });
    for p in &packets {
        mp4.write(video, &p.data, 1, p.key).unwrap();
    }
    let audio = mp4.add_audio(AudioTrack { sample_rate: rate, channels: 2, config: sound.config.clone(), priming: sound.priming, bit_rate: 192_000 });
    for p in &sound.packets {
        mp4.write(audio, p, 1024, true).unwrap();
    }
    mp4.finish(true).unwrap();
    let played = std::process::Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(&path).args(["-f", "null", "-"]).output();
    let _ = std::fs::remove_file(&path);
    match played {
        Ok(played) => assert!(played.status.success() && played.stderr.is_empty(), "{}", String::from_utf8_lossy(&played.stderr)),
        // (Windows and macOS needn't have ffmpeg; Linux's encoders are FFmpeg's, so it's there)
        Err(_) if !cfg!(target_os = "linux") => eprintln!("No ffmpeg to play the MP4 with: not checked"),
        Err(e) => panic!("ffmpeg, to play it: {e}"),
    }
}
