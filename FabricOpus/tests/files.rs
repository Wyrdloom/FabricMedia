//! Ogg Opus files made by libopus (`fixtures/make.py`) decode to what libopus's own decoder makes of them (`.f32`),
//! to as many samples as their last granule position says, less the pre-skip.

/// ffmpeg gives 5.1 in its own channel order (FL FR FC LFE BL BR); Opus's (Vorbis's) is FL FC FR BL BR LFE. For each
/// of ffmpeg's channels, the Opus channel it is.
const FFMPEG_51: [usize; 6] = [0, 2, 1, 5, 3, 4];

struct Compared {
    worst: f32,
    snr_db: f64,
    /// Outside the concealed stretches (see `concealed`), and in them
    worst_concealed: f32,
}

/// Where a switch between CELT and SILK comes without a redundant frame (as when packets of two encodes are spliced,
/// as `switching_mono`'s are), the decoder bridges it with 2.5 ms of concealment and a 2.5 ms cross-fade (RFC 6716
/// section 4.5.2). Concealment isn't part of the standard, and libopus 1.6's isn't RFC 6716's (which this ports): its
/// CELT concealment works differently, and its SILK comfort noise is scaled differently. So those 5 ms are compared
/// apart. The ranges are in samples per channel, from the start of the decoded (not pre-skipped) audio.
fn concealed(packets: &[&[u8]]) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut at = 0;
    let mut prev = None;
    for p in packets {
        let toc = fabric_opus::Toc::parse(p[0]);
        let frames = match p[0] & 3 {
            0 => 1,
            1 | 2 => 2,
            _ => usize::from(p[1] & 0x3F),
        };
        use fabric_opus::Mode::{Celt, Silk};
        if matches!((prev, toc.mode), (Some(Celt), Silk) | (Some(Silk), Celt)) {
            out.push(at..at + 240);
        }
        prev = Some(toc.mode);
        at += toc.frame_size * frames;
    }
    out
}

fn compare(name: &str) -> Compared {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(format!("{dir}/{name}.opus")).unwrap();
    let packets = fabric_ogg::stream(&fabric_ogg::packets(&bytes).unwrap(), b"OpusHead");
    let granule = packets.iter().rev().find_map(|p| p.granule).map(|g| g as u64);
    let data: Vec<&[u8]> = packets[1..].iter().map(|p| p.data.as_slice()).collect();
    let audio = fabric_opus::decode_packets(&packets[0].data, &data, granule).unwrap_or_else(|err| panic!("{name}: {err}"));
    let head = fabric_opus::OpusHead::parse(&packets[0].data).unwrap();
    let channels = usize::from(audio.channels);
    assert_eq!(audio.sample_rate, 48_000, "{name}");
    assert_eq!(audio.samples.len() as u64, (granule.unwrap() - u64::from(head.pre_skip)) * channels as u64, "{name}: its length");
    let mut reference: Vec<f32> = std::fs::read(format!("{dir}/{name}.f32")).unwrap().as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    if channels == 6 {
        // into Opus's order
        let ffmpeg = reference.clone();
        for (frame, out) in ffmpeg.chunks(6).zip(reference.chunks_mut(6)) {
            for (k, &opus) in FFMPEG_51.iter().enumerate() {
                out[opus] = frame[k];
            }
        }
    }
    assert_eq!(audio.samples.len(), reference.len(), "{name}: {} decoded, {} in the reference", audio.samples.len(), reference.len());
    let skip = usize::from(head.pre_skip);
    let gaps = concealed(&data[1..]);
    let in_gap = |i: usize| gaps.iter().any(|g| g.contains(&(i / channels + skip)));
    let diffs = audio.samples.iter().zip(&reference).map(|(a, b)| (a - b).abs()).enumerate();
    let worst = diffs.clone().filter(|&(i, _)| !in_gap(i)).fold(0.0f32, |m, (_, d)| m.max(d));
    let worst_concealed = diffs.filter(|&(i, _)| in_gap(i)).fold(0.0f32, |m, (_, d)| m.max(d));
    let signal: f64 = reference.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
    let noise: f64 = audio.samples.iter().zip(&reference).enumerate().filter(|&(i, _)| !in_gap(i)).map(|(_, (&a, &b))| (f64::from(a) - f64::from(b)).powi(2)).sum();
    let peak = reference.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.05, "{name}: the reference has sound in it ({peak})");
    let snr_db = 10.0 * (signal / noise.max(1e-30)).log10();
    println!("{name}: worst difference {worst:e}, SNR {snr_db:.1} dB");
    if !gaps.is_empty() {
        println!("{name}: in the {} concealed stretches, worst difference {worst_concealed:e}", gaps.len());
    }
    Compared { worst, snr_db, worst_concealed }
}

/// SILK decodes in fixed point to 16-bit samples as libopus does, so it matches exactly. CELT is floating point, and
/// libopus 1.6 orders its float steps differently from RFC 6716's code (its inverse MDCT runs a forward FFT on swapped
/// halves, with its rotations folded in), so the two differ in the last bits of a float: about 2e-7 at worst in these
/// files (a few units in the last place at their level), about 137 dB SNR. 1e-6 and 120 dB leave room for louder
/// files and are still far from anything a decoding mistake gives (one wrong bit puts a frame off by 1e-3 or more).
/// (Before this used exact rotations in the MDCT, its RFC 6716 small-angle approximation put it 1e-5 off.)
fn check(name: &str, max_worst: f32, min_snr_db: f64) {
    let c = compare(name);
    assert!(c.worst <= max_worst, "{name}: off by up to {:e}", c.worst);
    assert!(c.snr_db >= min_snr_db, "{name}: SNR only {:.1} dB", c.snr_db);
    // Concealment differs, but stays a continuation of the sound, not a burst
    assert!(c.worst_concealed <= 0.25, "{name}: concealment off by up to {:e}", c.worst_concealed);
}

#[test]
fn silk_files_decode_as_libopus_decodes_them() {
    check("silk_nb_mono", 0.0, 300.0);
    check("silk_mb_mono_10ms", 0.0, 300.0);
    check("silk_stereo_60ms", 0.0, 300.0);
}

#[test]
fn hybrid_files_decode_as_libopus_decodes_them() {
    check("hybrid_stereo", 1e-6, 120.0);
}

#[test]
fn celt_files_decode_as_libopus_decodes_them() {
    check("celt_stereo", 1e-6, 120.0);
    check("celt_mono_2_5ms", 1e-6, 120.0);
    check("celt_mono_60ms", 1e-6, 120.0);
}

#[test]
fn mode_switches_decode_as_libopus_decodes_them() {
    check("switching_mono", 1e-6, 120.0);
}

#[test]
fn surround_files_decode_as_libopus_decodes_them() {
    check("surround51", 1e-6, 120.0);
}

#[test]
fn damaged_files_decode_without_panicking() {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let mut seed = 0x1234_5678u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for name in ["silk_nb_mono", "silk_stereo_60ms", "hybrid_stereo", "celt_stereo", "celt_mono_60ms", "switching_mono", "surround51"] {
        let bytes = std::fs::read(format!("{dir}/{name}.opus")).unwrap();
        let packets = fabric_ogg::stream(&fabric_ogg::packets(&bytes).unwrap(), b"OpusHead");
        for round in 0..20 {
            // Flip bits, cut packets short, or drop them
            let damaged: Vec<Vec<u8>> = packets[1..]
                .iter()
                .filter_map(|p| {
                    let mut d = p.data.clone();
                    match next() % 8 {
                        0 => None,
                        1 => {
                            d.truncate(next() as usize % (d.len() + 1));
                            Some(d)
                        }
                        2..=5 if !d.is_empty() => {
                            for _ in 0..1 + round % 4 {
                                let at = next() as usize % d.len();
                                d[at] ^= 1 << (next() % 8);
                            }
                            Some(d)
                        }
                        _ => Some(d),
                    }
                })
                .collect();
            let refs: Vec<&[u8]> = damaged.iter().map(Vec::as_slice).collect();
            if let Ok(audio) = fabric_opus::decode_packets(&packets[0].data, &refs, None) {
                assert!(audio.samples.iter().all(|v| v.is_finite()), "{name} round {round}");
            }
        }
    }
}
