//! FLAC in MP4 (made by ffmpeg, from `fixtures/make.py`): its track read from the sample tables, and its samples put
//! back together as a native FLAC stream, decode to exactly the samples it was made from.

fn sample(n: i64, c: i64) -> i64 {
    (n * 37 + c * 500).rem_euclid(2000) - 1000 + n.rem_euclid(97) * (c + 1)
}

#[test]
fn flac_in_mp4_decodes_to_the_samples_it_was_made_from() {
    let bytes = std::fs::read(format!("{}/tests/fixtures/flac.mp4", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let movie = fabric_mp4::read(&bytes).unwrap();
    let track = movie.first(fabric_mp4::Kind::Audio).expect("a sound track");
    assert_eq!((&track.codec, track.channels, track.timescale), (b"fLaC", 2, 44_100));
    assert!(track.samples.len() > 1 && track.samples.iter().all(|s| s.sync));
    let native = fabric_mp4::flac_stream(&bytes, track).expect("a FLAC stream");
    let audio = fabric_flac::decode(&native).unwrap();
    assert_eq!((audio.sample_rate, audio.channels, audio.frames()), (44_100, 2, 22_050));
    for n in 0..22_050usize {
        for c in 0..2usize {
            assert_eq!(audio.samples[n * 2 + c] * 32_768.0, sample(n as i64, c as i64) as f32, "frame {n}, channel {c}");
        }
    }
}
