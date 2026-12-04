//! VP9 files made by libvpx (`fixtures/make.py`) decode to exactly what libvpx's own decoder makes of them (`.yuv`,
//! or an MD5 a frame in `.md5` for the stream that changes size), frame for frame and byte for byte.

use fabric_vp9::{Decoder, Picture, Samples, ivf};

fn fixture(name: &str) -> Vec<u8> {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(format!("{dir}/{name}")).unwrap()
}

/// Decodes a file, every picture shown in order.
fn decode_all(name: &str) -> Vec<Picture> {
    let file = fixture(&format!("{name}.ivf"));
    let (header, frames) = ivf::read(&file).unwrap();
    assert_eq!(&header.fourcc, b"VP90", "{name}");
    let mut decoder = Decoder::new();
    let mut pictures = Vec::new();
    for (i, frame) in frames.iter().enumerate() {
        pictures.extend(
            decoder
                .decode(frame.data)
                .unwrap_or_else(|err| panic!("{name}, packet {i}: {err}")),
        );
    }
    pictures
}

/// A picture's planes as libvpx writes them: 8-bit samples as bytes, others as 16-bit little-endian.
fn raw(picture: &Picture) -> Vec<u8> {
    let mut out = Vec::new();
    for plane in &picture.planes {
        for y in 0..plane.height {
            let row = y * plane.stride..y * plane.stride + plane.width;
            match &plane.samples {
                Samples::Eight(s) => out.extend_from_slice(&s[row]),
                Samples::High(s) => out.extend(s[row].iter().flat_map(|v| v.to_le_bytes())),
            }
        }
    }
    out
}

fn check(
    name: &str,
    width: usize,
    height: usize,
    bit_depth: u8,
    (ss_x, ss_y): (u8, u8),
    shown: usize,
) {
    let reference = fixture(&format!("{name}.yuv"));
    let pictures = decode_all(name);
    let bytes = if bit_depth > 8 { 2 } else { 1 };
    let (cw, ch) = (
        (width + usize::from(ss_x)) >> ss_x,
        (height + usize::from(ss_y)) >> ss_y,
    );
    let frame_len = (width * height + 2 * cw * ch) * bytes;
    assert_eq!(
        reference.len(),
        frame_len * shown,
        "{name}: the reference's frames"
    );
    assert_eq!(pictures.len(), shown, "{name}: pictures shown");
    for (n, (picture, expect)) in pictures
        .iter()
        .zip(reference.chunks_exact(frame_len))
        .enumerate()
    {
        assert_eq!(
            (picture.width, picture.height, picture.bit_depth),
            (width, height, bit_depth),
            "{name}"
        );
        assert_eq!(
            (picture.subsampling_x, picture.subsampling_y),
            (ss_x, ss_y),
            "{name}"
        );
        let got = raw(picture);
        if let Some(at) = got.iter().zip(expect).position(|(a, b)| a != b) {
            let sample = at / bytes;
            let (plane, offset) = if sample < width * height {
                ("Y", sample)
            } else if sample < width * height + cw * ch {
                ("U", sample - width * height)
            } else {
                ("V", sample - width * height - cw * ch)
            };
            let w = if plane == "Y" { width } else { cw };
            panic!(
                "{name}, shown frame {n}: {plane} differs first at ({}, {})",
                offset % w,
                offset / w
            );
        }
    }
}

const P420: (u8, u8) = (1, 1);

#[test]
fn key_frames_only() {
    check("key_frames", 64, 48, 8, P420, 3);
}

#[test]
fn inter_frames_with_motion() {
    check("inter", 96, 64, 8, P420, 8);
}

#[test]
fn an_odd_size() {
    check("odd_size", 75, 51, 8, P420, 6);
}

#[test]
fn two_tile_columns_and_two_tile_rows() {
    check("tiles", 456, 72, 8, P420, 2);
}

#[test]
fn row_based_multithreaded_encoding() {
    check("row_mt", 96, 64, 8, P420, 4);
}

#[test]
fn lossless() {
    check("lossless", 64, 48, 8, P420, 4);
}

#[test]
fn alt_ref_frames_in_superframes_with_compound_prediction() {
    check("altref", 48, 32, 8, P420, 20);
}

#[test]
fn layers_of_alt_ref_frames_shown_again() {
    check("altref_layers", 48, 32, 8, P420, 20);
}

#[test]
fn frame_parallel_mode() {
    check("frame_parallel", 96, 64, 8, P420, 6);
}

#[test]
fn error_resilient_mode() {
    check("error_resilient", 96, 64, 8, P420, 6);
}

#[test]
fn segments_from_cyclic_refresh() {
    check("segments_cyclic", 96, 64, 8, P420, 8);
}

#[test]
fn segments_with_their_own_quantizers() {
    check("segments_variance", 96, 64, 8, P420, 4);
}

#[test]
fn high_quality() {
    check("high_quality", 64, 48, 8, P420, 4);
}

#[test]
fn low_quality_with_sharpness() {
    check("low_quality", 96, 64, 8, P420, 6);
}

#[test]
fn profile_1_444_at_an_odd_size() {
    check("profile1_444", 75, 51, 8, (0, 0), 6);
}

#[test]
fn profile_1_422() {
    check("profile1_422", 64, 48, 8, (1, 0), 4);
}

#[test]
fn profile_1_440() {
    check("profile1_440", 64, 48, 8, (0, 1), 4);
}

#[test]
fn profile_2_10_bits() {
    check("profile2_10bit", 64, 48, 10, P420, 6);
}

#[test]
fn profile_2_12_bits() {
    check("profile2_12bit", 64, 48, 12, P420, 4);
}

#[test]
fn profile_3_444_10_bits() {
    check("profile3_444_10bit", 64, 48, 10, (0, 0), 4);
}

#[test]
fn a_size_change_with_scaled_references() {
    let expect = String::from_utf8(fixture("resize.md5")).unwrap();
    let pictures = decode_all("resize");
    let lines: Vec<&str> = expect.lines().collect();
    assert_eq!(pictures.len(), lines.len());
    for (n, (picture, line)) in pictures.iter().zip(lines).enumerate() {
        let mut parts = line.split(' ');
        let w: usize = parts.next().unwrap().parse().unwrap();
        let h: usize = parts.next().unwrap().parse().unwrap();
        assert_eq!((picture.width, picture.height), (w, h), "frame {n}");
        assert_eq!(md5::hex(&raw(picture)), parts.next().unwrap(), "frame {n}");
    }
}

#[test]
fn damaged_files_never_panic() {
    for name in ["inter", "altref", "tiles", "profile2_10bit"] {
        let file = fixture(&format!("{name}.ivf"));
        let (_, frames) = ivf::read(&file).unwrap();
        let mut seed = 0x9e37_79b9u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for round in 0..24 {
            let mut decoder = Decoder::new();
            for frame in &frames {
                let mut data = frame.data.to_vec();
                match round % 3 {
                    // Bytes changed here and there
                    0 => {
                        for _ in 0..1 + next() % 8 {
                            let at = next() as usize % data.len();
                            data[at] = next() as u8;
                        }
                    }
                    // Cut short
                    1 => data.truncate(next() as usize % data.len()),
                    // Random bytes after the uncompressed header
                    _ => {
                        let keep = 20.min(data.len());
                        for b in &mut data[keep..] {
                            *b = next() as u8;
                        }
                    }
                }
                let _ = decoder.decode(&data);
            }
        }
    }
}

/// MD5 (RFC 1321), to check the frames of the stream that changes size against libvpx's.
mod md5 {
    pub fn hex(data: &[u8]) -> String {
        let s: [u32; 64] = [
            7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20,
            5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
            6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
        ];
        let k: Vec<u32> = (0..64)
            .map(|i| ((i as f64 + 1.0).sin().abs() * 4_294_967_296.0) as u32)
            .collect();
        let mut msg = data.to_vec();
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_le_bytes());
        let mut h = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
        for chunk in msg.as_chunks::<64>().0 {
            let m: Vec<u32> = chunk
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&w| u32::from_le_bytes(w))
                .collect();
            let [mut a, mut b, mut c, mut d] = h;
            for i in 0..64 {
                let (f, g) = match i / 16 {
                    0 => ((b & c) | (!b & d), i),
                    1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                    2 => (b ^ c ^ d, (3 * i + 5) % 16),
                    _ => (c ^ (b | !d), (7 * i) % 16),
                };
                let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
                a = d;
                d = c;
                c = b;
                b = b.wrapping_add(f.rotate_left(s[i]));
            }
            h = [
                h[0].wrapping_add(a),
                h[1].wrapping_add(b),
                h[2].wrapping_add(c),
                h[3].wrapping_add(d),
            ];
        }
        h.iter()
            .flat_map(|v| v.to_le_bytes())
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    #[test]
    fn known_digests() {
        assert_eq!(hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(
            hex(b"The quick brown fox jumps over the lazy dog"),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
    }
}
