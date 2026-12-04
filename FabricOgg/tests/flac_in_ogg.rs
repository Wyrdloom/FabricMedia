//! FLAC in Ogg (made by `flac --ogg`, from FabricFlac's `make.py`): its packets put back together as a native FLAC
//! stream decode to exactly the samples it was made from.

fn sample(n: i64, channel: i64, bits: u32) -> i64 {
    let top = (1i64 << (bits - 1)) - 1;
    let v = (n * (37 + channel * 11)).rem_euclid(2000) - 1000 + (n * n * 13 + channel * 7).rem_euclid(301) - 150 + n.rem_euclid(97) * (channel + 1);
    (v * (top / 3000)).clamp(-top - 1, top)
}

#[test]
fn flac_in_ogg_decodes_to_the_samples_it_was_made_from() {
    let bytes = std::fs::read(format!("{}/tests/fixtures/ogg_stereo16.oga", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let packets = fabric_ogg::packets(&bytes).unwrap();
    let native = fabric_ogg::flac_stream(&packets).expect("a FLAC stream");
    let audio = fabric_flac::decode(&native).unwrap();
    assert_eq!((audio.sample_rate, audio.channels, audio.frames()), (44_100, 2, 11_025));
    for n in 0..11_025usize {
        for c in 0..2usize {
            assert_eq!(audio.samples[n * 2 + c] * 32_768.0, sample(n as i64, c as i64, 16) as f32, "frame {n}, channel {c}");
        }
    }
}
