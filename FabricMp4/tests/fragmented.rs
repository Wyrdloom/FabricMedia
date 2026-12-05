//! A fragmented file (ffmpeg's `frag_keyframe+empty_moov+default_base_moof`, as `fixtures/make.py` writes them) reads
//! as the same samples as the file it was made from: the same bytes, times and sync samples, in the same order.

fn samples(name: &str) -> Vec<(Vec<u8>, u64, u32, bool)> {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(&path).unwrap();
    let movie = fabric_mp4::read(&bytes).unwrap();
    let track = &movie.tracks[0];
    assert!(!track.samples.is_empty(), "{name} has samples");
    track
        .samples
        .iter()
        .map(|s| (fabric_mp4::sample_data(&bytes, s).unwrap().to_vec(), s.time, s.duration, s.sync))
        .collect()
}

#[test]
fn fragmented_video_and_sound_read_as_the_files_they_were_made_from() {
    for name in ["vp9", "opus"] {
        let (plain, fragmented) = (samples(&format!("{name}.mp4")), samples(&format!("{name}_fragmented.mp4")));
        assert_eq!(plain.len(), fragmented.len(), "{name}: as many samples");
        assert!(plain == fragmented, "{name}: the same samples");
    }
}
