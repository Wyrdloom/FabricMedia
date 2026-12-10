//! AV1 files made by libaom, SVT-AV1 and rav1e (`fixtures/make.py`) decode to exactly what dav1d makes of them
//! (`.yuv`, which libaom's decoder agrees with), frame for frame and byte for byte.

use fabric_av1::{Decoder, Picture, Samples};

/// The reference's samples for one plane, as numbers whatever the bit depth.
fn plane(data: &[u8], high: bool) -> Vec<u16> {
    if high {
        data.as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect()
    } else {
        data.iter().map(|&b| u16::from(b)).collect()
    }
}

fn compare(
    name: &str,
    n: usize,
    label: &str,
    got: &Samples,
    stride: usize,
    want: &[u16],
    w: usize,
) {
    for (row, want_row) in want.chunks_exact(w.max(1)).enumerate() {
        for (x, &v) in want_row.iter().enumerate() {
            let g = got.get(row * stride + x);
            if g != v {
                panic!(
                    "{name}, shown frame {n}: {label} differs first at ({x}, {row}): {g} where dav1d has {v}"
                );
            }
        }
    }
}

fn check(name: &str, width: usize, height: usize, shown: usize) {
    let pictures = decode(name, shown);
    for p in &pictures {
        assert_eq!((p.width, p.height), (width, height), "{name}");
    }
    compare_all(name, &pictures);
}

fn decode(name: &str, shown: usize) -> Vec<Picture> {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let file = std::fs::read(format!("{dir}/{name}.ivf")).unwrap();
    let (header, units) = fabric_av1::ivf::read(&file).unwrap();
    assert_eq!(&header.fourcc, b"AV01", "{name}");
    let mut decoder = Decoder::new();
    let mut pictures: Vec<Picture> = Vec::new();
    for (i, unit) in units.iter().enumerate() {
        pictures.extend(
            decoder
                .decode(unit.data)
                .unwrap_or_else(|err| panic!("{name}, unit {i}: {err}")),
        );
    }
    assert_eq!(pictures.len(), shown, "{name}: frames shown");
    pictures
}

/// Compares each picture with the next frame of the reference, whatever its size.
fn compare_all(name: &str, pictures: &[Picture]) {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let reference = std::fs::read(format!("{dir}/{name}.yuv")).unwrap();
    let mut at = 0;
    for (n, p) in pictures.iter().enumerate() {
        let high = p.bit_depth > 8;
        let bytes = if high { 2 } else { 1 };
        let (w, h, cw, ch) = (p.width, p.height, p.chroma_width(), p.chroma_height());
        let frame_len = (w * h + 2 * cw * ch) * bytes;
        assert!(
            reference.len() >= at + frame_len,
            "{name}: the reference ends at frame {n}"
        );
        let expect = &reference[at..at + frame_len];
        at += frame_len;
        let (y, rest) = expect.split_at(w * h * bytes);
        let (u, v) = rest.split_at(cw * ch * bytes);
        compare(name, n, "Y", &p.y, p.y_stride, &plane(y, high), w);
        if !p.monochrome {
            compare(name, n, "U", &p.u, p.uv_stride, &plane(u, high), cw);
            compare(name, n, "V", &p.v, p.uv_stride, &plane(v, high), cw);
        }
        assert_eq!(p.to_rgba().len(), w * h * 4);
    }
    assert_eq!(at, reference.len(), "{name}: the reference has more frames");
}

#[test]
fn key_frames_only() {
    check("intra", 64, 48, 3);
}

#[test]
fn inter_frames_with_motion_and_hidden_frames() {
    check("inter", 96, 64, 10);
}

#[test]
fn an_odd_size() {
    check("odd_size", 75, 51, 6);
}

#[test]
fn four_tiles() {
    check("tiles", 160, 96, 4);
}

#[test]
fn lossless() {
    check("lossless", 64, 48, 3);
}

#[test]
fn ten_bit() {
    check("ten_bit", 96, 64, 6);
}

#[test]
fn monochrome() {
    check("monochrome", 64, 48, 4);
}

#[test]
fn four_four_four() {
    check("four_four_four", 64, 48, 3);
}

#[test]
fn screen_content_with_palettes() {
    check("screen", 96, 64, 3);
}

#[test]
fn cdef_and_loop_restoration_on() {
    check("filters_on", 96, 64, 4);
}

#[test]
fn cdef_and_loop_restoration_off() {
    check("filters_off", 96, 64, 4);
}

#[test]
fn super_resolution() {
    check("superres", 128, 96, 4);
}

#[test]
fn film_grain() {
    check("film_grain", 96, 64, 4);
}

#[test]
fn big_superblocks_and_quantizer_matrices() {
    check("big_superblocks", 160, 128, 3);
}

#[test]
fn compound_tools_obmc_and_local_warp() {
    check("compound_tools", 128, 96, 10);
}

#[test]
fn global_motion() {
    check("zoom", 96, 64, 8);
}

#[test]
fn intra_block_copy() {
    check("intrabc", 320, 128, 1);
}

#[test]
fn frames_of_different_sizes() {
    let pictures = decode("resize", 8);
    assert!(
        pictures
            .iter()
            .any(|p| (p.width, p.height) != (pictures[0].width, pictures[0].height))
    );
    compare_all("resize", &pictures);
}

#[test]
fn low_quality() {
    check("low_quality", 96, 64, 8);
}

#[test]
fn high_quality() {
    check("high_quality", 64, 48, 3);
}

#[test]
fn svt_av1() {
    check("svt", 96, 64, 8);
}

#[test]
fn rav1e() {
    check("rav1e", 64, 48, 6);
}

#[test]
fn damaged_files_never_panic() {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let mut seed = 0x9e37_79b9u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for name in [
        "inter",
        "screen",
        "ten_bit",
        "tiles",
        "film_grain",
        "superres",
        "compound_tools",
        "intrabc",
        "resize",
    ] {
        let file = std::fs::read(format!("{dir}/{name}.ivf")).unwrap();
        let (_, units) = fabric_av1::ivf::read(&file).unwrap();
        for round in 0..12 {
            let mut decoder = Decoder::new();
            for unit in &units {
                let mut data = unit.data.to_vec();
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
                    // Random bytes after the first few
                    _ => {
                        let keep = (next() as usize % 40).min(data.len());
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

/// Splits a temporal unit into its OBUs (each with its header and size).
fn obus(mut data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let ext = usize::from(data[0] & 4 != 0);
        let (mut size, mut i) = (0usize, 1 + ext);
        loop {
            let b = data[i];
            size |= usize::from(b & 0x7f) << (7 * (i - 1 - ext));
            i += 1;
            if b & 0x80 == 0 {
                break;
            }
        }
        out.push(&data[..i + size]);
        data = &data[i + size..];
    }
    out
}

#[test]
fn a_configuration_record_sets_up_the_decoder() {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let file = std::fs::read(format!("{dir}/ten_bit.ivf")).unwrap();
    let (_, units) = fabric_av1::ivf::read(&file).unwrap();
    let first = obus(units[0].data);
    let seq = first
        .iter()
        .find(|o| (o[0] >> 3) & 15 == 1)
        .expect("a sequence header");
    // Main profile, level 31, 10-bit 4:2:0
    let mut record = vec![0x81, 31, 0x4c, 0];
    record.extend_from_slice(seq);
    let config = fabric_av1::read_av1c(&record).unwrap();
    assert_eq!(
        (config.profile, config.bit_depth, config.config_obus.len()),
        (0, 10, seq.len())
    );
    let mut decoder = Decoder::from_av1c(&record).unwrap();
    // The first unit without its sequence header decodes as it would with it
    let rest: Vec<u8> = first
        .iter()
        .filter(|o| (o[0] >> 3) & 15 != 1)
        .flat_map(|o| o.iter().copied())
        .collect();
    let pictures = decoder.decode(&rest).unwrap();
    assert_eq!(pictures.len(), 1);
    assert_eq!(pictures[0].bit_depth, 10);
    let mut plain = Decoder::new();
    assert_eq!(plain.decode(units[0].data).unwrap(), pictures);
}

/// A frame header that only shows a decoded frame again is three bytes: a unit of them gives a picture each up
/// to as many as a unit can show, and is refused past that, rather than giving a picture for every three bytes.
#[test]
fn a_unit_showing_frames_without_end_is_refused() {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let file = std::fs::read(format!("{dir}/intra.ivf")).unwrap();
    let (_, units) = fabric_av1::ivf::read(&file).unwrap();
    let mut decoder = Decoder::new();
    assert_eq!(decoder.decode(units[0].data).unwrap().len(), 1);
    // A frame header OBU (with its size, one byte): show_existing_frame, slot 0
    let again = [0x1a, 0x01, 0x80];
    assert_eq!(decoder.decode(&again.repeat(8)).unwrap().len(), 8);
    assert_eq!(
        decoder.decode(&again.repeat(9)),
        Err(fabric_av1::Av1Error::Corrupt(
            "a temporal unit shows more frames than it can"
        ))
    );
    assert_eq!(decoder.decode(&again).unwrap().len(), 1);
}

#[test]
fn units_cut_short_give_errors_not_panics() {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let file = std::fs::read(format!("{dir}/intra.ivf")).unwrap();
    let (_, units) = fabric_av1::ivf::read(&file).unwrap();
    let data = units[0].data;
    for n in 0..data.len() {
        let mut decoder = Decoder::new();
        // A unit cut anywhere gives an error, or (cut in its trailing bits) still a picture
        if let Ok(pictures) = decoder.decode(&data[..n]) {
            assert!(pictures.len() <= 1);
        }
    }
    // Inter frames before any key frame have nothing to build on
    let mut decoder = Decoder::new();
    let file = std::fs::read(format!("{dir}/inter.ivf")).unwrap();
    let (_, units) = fabric_av1::ivf::read(&file).unwrap();
    let seq = obus(units[0].data)
        .into_iter()
        .find(|o| (o[0] >> 3) & 15 == 1)
        .unwrap();
    assert_eq!(decoder.decode(seq).map(|p| p.len()), Ok(0));
    assert_eq!(
        decoder.decode(units[1].data).map(|p| p.len()),
        Err(fabric_av1::Av1Error::NoKeyFrame)
    );
}
