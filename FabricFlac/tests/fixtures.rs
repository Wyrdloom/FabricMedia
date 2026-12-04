//! Files made by the `flac` tool at several settings (`fixtures/make.py`), each decoded to exactly the samples it was
//! made from (`sample`, as `make.py` works them out).

/// The made-up sample `make.py` writes: frame `n`, channel `channel`, within `bits`.
fn sample(n: i64, channel: i64, bits: u32) -> i64 {
    let top = (1i64 << (bits - 1)) - 1;
    let v = (n * (37 + channel * 11)).rem_euclid(2000) - 1000 + (n * n * 13 + channel * 7).rem_euclid(301) - 150 + n.rem_euclid(97) * (channel + 1);
    (v * (top / 3000)).clamp(-top - 1, top)
}

fn check(file: &str, rate: u32, channels: u16, bits: u32, frames: usize) {
    let bytes = std::fs::read(format!("{}/tests/fixtures/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let audio = fabric_flac::decode(&bytes).unwrap_or_else(|err| panic!("{file}: {err}"));
    assert_eq!((audio.sample_rate, audio.channels, audio.frames()), (rate, channels, frames), "{file}");
    let scale = (1u64 << (bits - 1)) as f32;
    for n in 0..frames {
        for c in 0..usize::from(channels) {
            let got = audio.samples[n * usize::from(channels) + c] * scale;
            let want = sample(n as i64, c as i64, bits) as f32;
            assert_eq!(got, want, "{file}: frame {n}, channel {c}");
        }
    }
}

#[test]
fn files_of_every_setting_decode_to_the_samples_they_were_made_from() {
    check("stereo16_fixed.flac", 44_100, 2, 16, 11_025);
    check("stereo16_lpc.flac", 44_100, 2, 16, 11_025);
    check("stereo16_small_blocks.flac", 22_050, 2, 16, 5_000);
    check("mono24.flac", 48_000, 1, 24, 6_000);
    check("six16.flac", 16_000, 6, 16, 2_000);
}

#[test]
fn a_damaged_frame_is_found_by_its_crc() {
    let mut bytes = std::fs::read(format!("{}/tests/fixtures/stereo16_lpc.flac", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let at = bytes.len() - 500;
    bytes[at] ^= 0x10;
    assert!(matches!(fabric_flac::decode(&bytes), Err(fabric_flac::FlacError::Corrupt(_) | fabric_flac::FlacError::Truncated)));
}
