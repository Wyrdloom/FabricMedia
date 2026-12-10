//! MP3s made by LAME and MP2s (Layer II) made by ffmpeg (`fixtures/make.py`), and MP1s (Layer I) made by our own
//! encoder (`fixtures/make_layer1.py`), decode to what ffmpeg's decoder makes of them (`.f32`), within what two
//! floating-point decoders differ by, sample for sample, and to as many frames as their LAME tags say (the encoder's
//! delay and padding dropped). (ffmpeg's muxer writes MPEG-2 files' tags 529 frames long, so those are too.)

fn check(file: &str, rate: u32, channels: u16, frames: usize) {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(format!("{dir}/{file}")).unwrap();
    let name = file.split('.').next().unwrap();
    let audio = fabric_mp3::decode(&bytes).unwrap_or_else(|err| panic!("{name}: {err}"));
    assert_eq!((audio.sample_rate, audio.channels), (rate, channels), "{name}");
    let ch = usize::from(channels);
    assert_eq!(audio.samples.len() / ch, frames, "{name}: its length");
    let reference: Vec<f32> = std::fs::read(format!("{dir}/{name}.f32")).unwrap().as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    assert_eq!(audio.samples.len(), reference.len(), "{name}: the same length as ffmpeg's");
    let worst = audio.samples.iter().zip(&reference).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    let peak = reference.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.1, "{name}: the reference has sound in it ({peak})");
    assert!(worst < 2e-4, "{name}: off by up to {worst}");
}

#[test]
fn mp3s_decode_as_ffmpeg_decodes_them() {
    check("stereo44_cbr.mp3", 44_100, 2, 22_050);
    check("joint44_vbr.mp3", 44_100, 2, 22_050);
    check("mono22.mp3", 22_050, 1, 11_554);
    check("mono8.mp3", 8_000, 1, 4_529);
}

#[test]
fn layer_ii_decodes_as_ffmpeg_decodes_it() {
    // (No LAME tag: every frame's samples, as ffmpeg gives them)
    check("layer2_stereo48.mp2", 48_000, 2, 24_192);
    check("layer2_mono24.mp2", 24_000, 1, 12_672);
}

#[test]
fn layer_i_decodes_as_ffmpeg_decodes_it() {
    // (Our own encoder's files, `make_layer1.py`: stereo, joint stereo with shared subbands above the bound and padded
    // frames, and mono; every frame's samples, as ffmpeg gives them)
    check("layer1_stereo48.mp1", 48_000, 2, 20 * 384);
    check("layer1_joint44.mp1", 44_100, 2, 20 * 384);
    check("layer1_mono32.mp1", 32_000, 1, 20 * 384);
}
