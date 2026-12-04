//! Matroska and WebM made by ffmpeg (`fixtures/make.py`): FLAC in Matroska decodes to exactly the samples it was made
//! from, and Vorbis in WebM to what ffmpeg's decoder makes of it.

fn sample(n: i64, c: i64) -> i64 {
    (n * 37 + c * 500).rem_euclid(2000) - 1000 + n.rem_euclid(97) * (c + 1)
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

#[test]
fn flac_in_matroska_decodes_to_the_samples_it_was_made_from() {
    let bytes = fixture("flac.mkv");
    let file = fabric_matroska::read(&bytes).unwrap();
    assert_eq!(file.doc_type, "matroska");
    let track = file.first(fabric_matroska::Kind::Audio).expect("a sound track");
    assert_eq!((track.codec.as_str(), track.channels, track.sample_rate), ("A_FLAC", 2, 44_100.0));
    let audio = fabric_flac::decode(&fabric_matroska::flac_stream(&file, &bytes, track).expect("a FLAC stream")).unwrap();
    assert_eq!((audio.sample_rate, audio.channels, audio.frames()), (44_100, 2, 22_050));
    for n in 0..22_050usize {
        for c in 0..2usize {
            assert_eq!(audio.samples[n * 2 + c] * 32_768.0, sample(n as i64, c as i64) as f32, "frame {n}, channel {c}");
        }
    }
}

#[test]
fn vorbis_in_webm_decodes_as_ffmpeg_decodes_it() {
    let bytes = fixture("vorbis.webm");
    let file = fabric_matroska::read(&bytes).unwrap();
    assert_eq!(file.doc_type, "webm");
    let track = file.first(fabric_matroska::Kind::Audio).expect("a sound track");
    assert_eq!(track.codec, "A_VORBIS");
    let mut packets = fabric_matroska::xiph_headers(&track.private).expect("Vorbis's three headers");
    assert_eq!(packets.len(), 3);
    let frames: Vec<_> = file.frames_of(track.number).map(|f| file.frame_data(&bytes, f).unwrap()).collect();
    packets.extend(frames.iter().map(|f| f.as_ref()));
    // (WebM has no granule position: the last block's discard padding says where the sound ends)
    let mut audio = fabric_vorbis::decode_packets(&packets, None).unwrap();
    let padding = file.end_padding(track.number, track.sample_rate);
    assert_eq!(padding, 94);
    audio.samples.truncate(audio.samples.len() - padding * 2);
    let reference: Vec<f32> = fixture("vorbis.f32").as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    assert_eq!(audio.samples.len(), reference.len(), "its length");
    let worst = audio.samples.iter().zip(&reference).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    let peak = reference.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.01, "the reference has sound in it ({peak})");
    assert!(worst < 1e-4, "off by up to {worst}");
}
