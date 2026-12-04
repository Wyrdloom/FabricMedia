//! Ogg Vorbis files made by libvorbis (`fixtures/make.py`) decode to what ffmpeg's decoder makes of them (`.f32`),
//! within rounding, and to as many frames as their last granule position says.

fn check(name: &str, rate: u32, channels: u16) {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(format!("{dir}/{name}.ogg")).unwrap();
    let packets = fabric_ogg::stream(&fabric_ogg::packets(&bytes).unwrap(), b"\x01vorbis");
    let granule = packets.iter().rev().find_map(|p| p.granule).map(|g| g as u64);
    let data: Vec<&[u8]> = packets.iter().map(|p| p.data.as_slice()).collect();
    let audio = fabric_vorbis::decode_packets(&data, granule).unwrap_or_else(|err| panic!("{name}: {err}"));
    assert_eq!((audio.sample_rate, audio.channels), (rate, channels), "{name}");
    assert_eq!(audio.samples.len() as u64, granule.unwrap() * u64::from(channels), "{name}: its length");
    let reference: Vec<f32> = std::fs::read(format!("{dir}/{name}.f32")).unwrap().as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let n = audio.samples.len().min(reference.len());
    assert!(n > audio.samples.len() * 9 / 10, "{name}: {} decoded, {} in the reference", audio.samples.len(), reference.len());
    let worst = audio.samples[..n].iter().zip(&reference[..n]).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    let peak = reference[..n].iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.3, "{name}: the reference has sound in it ({peak})");
    assert!(worst < 1e-4, "{name}: off by up to {worst}");
}

#[test]
fn vorbis_files_decode_as_ffmpeg_decodes_them() {
    check("stereo44", 44_100, 2);
    check("mono22", 22_050, 1);
    check("stereo48_high", 48_000, 2);
}
