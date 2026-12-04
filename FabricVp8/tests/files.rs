//! VP8 files made by libvpx (`fixtures/make.py`) decode to exactly what libvpx's own decoder makes of them (`.yuv`),
//! frame for frame and byte for byte.

fn check(name: &str, width: usize, height: usize, shown: usize, hidden: usize) {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let file = std::fs::read(format!("{dir}/{name}.ivf")).unwrap();
    let reference = std::fs::read(format!("{dir}/{name}.yuv")).unwrap();
    let (header, frames) = fabric_vp8::ivf::read(&file).unwrap();
    assert_eq!((&header.fourcc, usize::from(header.width), usize::from(header.height)), (b"VP80", width, height), "{name}");
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    let frame_len = width * height + 2 * cw * ch;
    assert_eq!(reference.len(), frame_len * shown, "{name}: the reference's frames");
    let mut decoder = fabric_vp8::Decoder::new();
    let mut pictures = Vec::new();
    let mut not_shown = 0;
    for (i, frame) in frames.iter().enumerate() {
        match decoder.decode(frame.data).unwrap_or_else(|err| panic!("{name}, frame {i}: {err}")) {
            Some(picture) => pictures.push(picture),
            None => not_shown += 1,
        }
    }
    assert_eq!((pictures.len(), not_shown), (shown, hidden), "{name}: frames shown and not");
    for (n, (picture, expect)) in pictures.iter().zip(reference.chunks_exact(frame_len)).enumerate() {
        assert_eq!((picture.width, picture.height), (width, height), "{name}");
        let (y, rest) = expect.split_at(width * height);
        let (u, v) = rest.split_at(cw * ch);
        for (plane, got, stride, want, w) in [("Y", &picture.y, picture.y_stride, y, width), ("U", &picture.u, picture.uv_stride, u, cw), ("V", &picture.v, picture.uv_stride, v, cw)] {
            for (row, want_row) in want.chunks_exact(w).enumerate() {
                let got_row = &got[row * stride..row * stride + w];
                if let Some(x) = got_row.iter().zip(want_row).position(|(a, b)| a != b) {
                    panic!("{name}, shown frame {n}: {plane} differs first at ({x}, {row}): {} where libvpx has {}", got_row[x], want_row[x]);
                }
            }
        }
    }
}

#[test]
fn key_frames_only() {
    check("key_frames", 64, 48, 3, 0);
}

#[test]
fn inter_frames_with_motion() {
    check("inter", 96, 64, 10, 0);
}

#[test]
fn eight_token_partitions() {
    check("partitions", 80, 64, 6, 0);
}

#[test]
fn realtime_with_segments_and_two_partitions() {
    check("realtime", 112, 80, 8, 0);
}

#[test]
fn alt_ref_frames_not_shown() {
    check("altref", 64, 48, 20, 1);
}

#[test]
fn profile_1_bilinear_and_simple_filter_at_an_odd_size() {
    check("profile1", 75, 51, 8, 0);
}

#[test]
fn profile_2_at_an_odd_size() {
    check("profile2", 75, 51, 6, 0);
}

#[test]
fn profile_3_full_pixel_at_an_odd_size() {
    check("profile3", 75, 51, 6, 0);
}

#[test]
fn high_quality() {
    check("high_quality", 64, 48, 4, 0);
}

#[test]
fn low_quality_with_sharpness() {
    check("low_quality", 96, 64, 10, 0);
}

#[test]
fn damaged_files_never_panic() {
    let dir = format!("{}/tests/fixtures", env!("CARGO_MANIFEST_DIR"));
    let file = std::fs::read(format!("{dir}/inter.ivf")).unwrap();
    let (_, frames) = fabric_vp8::ivf::read(&file).unwrap();
    let mut seed = 0x9e37_79b9u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for round in 0..30 {
        let mut decoder = fabric_vp8::Decoder::new();
        for frame in &frames {
            let mut data = frame.data.to_vec();
            match round % 3 {
                // Bytes changed here and there (the key frame's start code left alone half the time)
                0 => {
                    for _ in 0..1 + next() % 8 {
                        let at = next() as usize % data.len();
                        data[at] = next() as u8;
                    }
                }
                // Cut short
                1 => data.truncate(next() as usize % data.len()),
                // Random bytes after the frame's header
                _ => {
                    let keep = if data[0] & 1 == 0 { 10 } else { 3 };
                    for b in &mut data[keep..] {
                        *b = next() as u8;
                    }
                }
            }
            let _ = decoder.decode(&data);
        }
    }
}
