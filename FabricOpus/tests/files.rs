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

/// Samples per channel a packet holds, at 48 kHz.
fn packet_samples(p: &[u8]) -> usize {
    let toc = fabric_opus::Toc::parse(p[0]);
    let frames = match p[0] & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => usize::from(p[1] & 0x3F),
    };
    toc.frame_size * frames
}

/// A fixture's header and audio packets (`OpusTags` left out), and `name.<what>.f32`, libopus's decode of them.
fn fixture(name: &str, what: &str) -> (Vec<u8>, Vec<Vec<u8>>, Vec<f32>) {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(format!("{dir}/{name}.opus")).unwrap();
    let packets = fabric_ogg::stream(&fabric_ogg::packets(&bytes).unwrap(), b"OpusHead");
    let reference = std::fs::read(format!("{dir}/{name}.{what}.f32")).unwrap().as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    (packets[0].data.clone(), packets[2..].iter().map(|p| p.data.clone()).collect(), reference)
}

/// The worst difference and the SNR of `decoded` against `reference`, leaving out the samples `skip` says to.
fn measure(name: &str, decoded: &[f32], reference: &[f32], skip: impl Fn(usize) -> bool) -> (f32, f64) {
    assert_eq!(decoded.len(), reference.len(), "{name}: {} decoded, {} in the reference", decoded.len(), reference.len());
    let pairs = decoded.iter().zip(reference).enumerate().filter(|&(i, _)| !skip(i)).map(|(_, p)| p);
    let worst = pairs.clone().fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
    let noise: f64 = pairs.map(|(&a, &b)| (f64::from(a) - f64::from(b)).powi(2)).sum();
    let signal: f64 = reference.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
    let peak = reference.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.05, "{name}: the reference has sound in it ({peak})");
    let snr_db = 10.0 * (signal / noise.max(1e-30)).log10();
    println!("{name}: worst difference {worst:e}, SNR {snr_db:.1} dB");
    (worst, snr_db)
}

/// Each file decoded at 8, 12, 16 and 24 kHz matches libopus's decode at that rate (`make_rates_fec.py`): SILK exactly,
/// through each way of resampling (a copy, twice the rate, up by the FIR, down by 3/4, 2/3 and 1/2), CELT and hybrid
/// within float rounding, as at 48 kHz.
#[test]
fn other_rates_decode_as_libopus_decodes_them() {
    for (name, rates, max_worst, min_snr) in [
        ("silk_nb_mono", &[8000, 12000, 16000, 24000][..], 0.0, 300.0),
        ("silk_mb_mono_10ms", &[8000, 12000, 16000, 24000], 0.0, 300.0),
        ("silk_stereo_60ms", &[8000, 12000, 16000, 24000], 0.0, 300.0),
        ("hybrid_stereo", &[8000, 24000], 1e-6, 120.0),
        ("celt_stereo", &[12000, 24000], 1e-6, 120.0),
        ("celt_mono_2_5ms", &[8000], 1e-6, 120.0),
        ("switching_mono", &[16000], 1e-6, 120.0),
    ] {
        for &rate in rates {
            let (head, packets, reference) = fixture(name, &rate.to_string());
            let head = fabric_opus::OpusHead::parse(&head).unwrap();
            let mut decoder = fabric_opus::MultistreamDecoder::with_rate(&head, rate).unwrap();
            let mut decoded = Vec::new();
            for p in &packets {
                let pcm = decoder.decode(p).unwrap_or_else(|err| panic!("{name} at {rate}: {err}"));
                assert_eq!(pcm.len(), packet_samples(p) * rate as usize / 48000 * usize::from(head.channels), "{name} at {rate}");
                decoded.extend(pcm);
            }
            // (As at 48 kHz, the switches' concealed stretches differ from libopus's: see `concealed`)
            let all: Vec<&[u8]> = std::iter::once(&b"OpusTags"[..]).chain(packets.iter().map(Vec::as_slice)).collect();
            let gaps: Vec<std::ops::Range<usize>> = concealed(&all[1..]).iter().map(|g| g.start * rate as usize / 48000..g.end * rate as usize / 48000).collect();
            let channels = usize::from(head.channels);
            let (worst, snr) = measure(&format!("{name} at {rate}"), &decoded, &reference, |i| gaps.iter().any(|g| g.contains(&(i / channels))));
            assert!(worst <= max_worst, "{name} at {rate}: off by up to {worst:e}");
            assert!(snr >= min_snr, "{name} at {rate}: SNR only {snr:.1} dB");
        }
    }
}

#[test]
fn rates_opus_does_not_decode_to_are_refused() {
    for rate in [0, 11025, 22050, 32000, 44100, 96000] {
        assert_eq!(fabric_opus::Decoder::with_rate(2, rate).err(), Some(fabric_opus::OpusError::BadRate), "{rate}");
    }
}

/// Decodes a FEC fixture at `rate` as `make_rates_fec.py` had libopus decode it: each packet in its `.lost` list lost,
/// and decoded from the next packet's forward error correction data before that packet is decoded. Gives the decoded
/// samples and, for each lost packet, where its samples are (per channel).
fn decode_with_losses(name: &str, rate: u32) -> (Vec<f32>, Vec<f32>, Vec<std::ops::Range<usize>>, usize) {
    let (head, packets, reference) = fixture(name, &rate.to_string());
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let lost: Vec<usize> = std::fs::read_to_string(format!("{dir}/{name}.lost")).unwrap().lines().map(|l| l.parse().unwrap()).collect();
    let channels = usize::from(fabric_opus::OpusHead::parse(&head).unwrap().channels);
    let mut d = fabric_opus::Decoder::with_rate(channels, rate).unwrap();
    let mut out = Vec::new();
    let mut recovered = Vec::new();
    for (i, p) in packets.iter().enumerate() {
        if lost.contains(&i) {
            continue;
        }
        if i > 0 && lost.contains(&(i - 1)) {
            let samples = packet_samples(&packets[i - 1]) * rate as usize / 48000;
            let at = out.len() / channels;
            let pcm = d.decode_fec(p, samples).unwrap_or_else(|err| panic!("{name}: {err}"));
            assert_eq!(pcm.len(), samples * channels, "{name}: as long as the lost packet");
            out.extend(pcm);
            recovered.push(at..at + samples);
        }
        out.extend(d.decode(p).unwrap_or_else(|err| panic!("{name}: {err}")));
    }
    (out, reference, recovered, channels)
}

/// SILK's copies of lost packets (LBRR), one SILK frame or two to a packet, mono or stereo, decode exactly as
/// libopus's (`make_rates_fec.py`), and so does everything after them.
#[test]
fn silk_fec_decodes_as_libopus_decodes_it() {
    for (name, rate) in [("fec_silk_mono", 16000), ("fec_silk_stereo_40ms", 12000)] {
        let (decoded, reference, recovered, _) = decode_with_losses(name, rate);
        assert!(recovered.len() >= 4, "{name}");
        let (worst, snr) = measure(name, &decoded, &reference, |_| false);
        assert!(worst == 0.0 && snr >= 300.0, "{name}: off by up to {worst:e}, SNR {snr:.1} dB");
    }
}

/// A hybrid packet's copy has SILK's band only, so CELT's band above it is concealed, which libopus does its own way:
/// SILK's band comes out as libopus's, CELT's close to it (about 2e-4 at worst in this file), and the stream goes on
/// to match again. A wrong SILK copy would be off by far more.
#[test]
fn hybrid_fec_decodes_close_to_libopus() {
    let (decoded, reference, recovered, _) = decode_with_losses("fec_hybrid_mono", 24000);
    assert!(recovered.len() >= 5);
    let (worst, snr) = measure("fec_hybrid_mono", &decoded, &reference, |_| false);
    assert!(worst <= 1e-3 && snr >= 60.0, "off by up to {worst:e}, SNR {snr:.1} dB");
    // After the last copy (and the concealment's fading out), within float rounding
    let last = recovered.last().unwrap().end + 2400;
    let (worst, _) = measure("fec_hybrid_mono after its last loss", &decoded[last..], &reference[last..], |_| false);
    assert!(worst <= 1e-6, "off by up to {worst:e} after the last loss");
}

/// A packet that can't be decoded in a stream is made up from the next packet's copy of it, which is far closer to
/// what was lost than concealing it is.
#[test]
fn a_damaged_packet_is_made_up_from_the_next_packets_copy() {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(format!("{dir}/fec_silk_mono.opus")).unwrap();
    let packets = fabric_ogg::stream(&fabric_ogg::packets(&bytes).unwrap(), b"OpusHead");
    let data: Vec<&[u8]> = packets[1..].iter().map(|p| p.data.as_slice()).collect();
    let whole = fabric_opus::decode_packets(&packets[0].data, &data, None).unwrap();
    // The fourth audio packet (one `make_rates_fec.py` found a copy of in the next) made undecodable: a code 3
    // packet of no frames
    let lost = 4;
    let mut damaged = data.clone();
    let bad = [data[lost][0] | 3, 0];
    damaged[lost] = &bad;
    let made_up = fabric_opus::decode_packets(&packets[0].data, &damaged, None).unwrap();
    // The same, with nothing after it to copy from: concealed
    let concealed = fabric_opus::decode_packets(&packets[0].data, &damaged[..=lost], None).unwrap();
    assert_eq!(made_up.samples.len(), whole.samples.len());
    let head = fabric_opus::OpusHead::parse(&packets[0].data).unwrap();
    let at = (3 * 960 - usize::from(head.pre_skip))..(4 * 960 - usize::from(head.pre_skip));
    let error = |a: &[f32]| -> f64 { at.clone().map(|i| (f64::from(a[i]) - f64::from(whole.samples[i])).powi(2)).sum() };
    let (from_copy, from_concealing) = (error(&made_up.samples), error(&concealed.samples));
    assert!(from_copy * 10.0 < from_concealing, "copy {from_copy:e}, concealed {from_concealing:e}");
    // and the packets after it decode as they would have
    let after = 6 * 960;
    let rest = made_up.samples[after..].iter().zip(&whole.samples[after..]).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
    assert!(rest < 0.05, "{rest}");
}

/// A mono decoder mixes stereo packets down, so, as libopus's does, it never inverts a band's side (which the encoder
/// may do in the bands it codes as one: the mix of the two would cancel there).
#[test]
fn a_mono_decoder_mixes_stereo_down_as_libopus_does() {
    for name in ["celt_stereo", "hybrid_stereo"] {
        let (_, packets, reference) = fixture(name, "mono");
        let mut d = fabric_opus::Decoder::new(1).unwrap();
        let mut decoded = Vec::new();
        for p in &packets {
            decoded.extend(d.decode(p).unwrap_or_else(|err| panic!("{name}: {err}")));
        }
        let (worst, snr) = measure(&format!("{name} as mono"), &decoded, &reference, |_| false);
        assert!(worst <= 1e-6 && snr >= 120.0, "{name} as mono: off by up to {worst:e}, SNR {snr:.1} dB");
    }
}
