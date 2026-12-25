//! Pictures the decoders give (YUV, planar or with U and V interleaved, 8 to 16 bits) turned into RGBA, by the stream's
//! matrix and range, each chroma sample used for the pixels it covers (as Fabric Media's own decoders draw them).

/// The matrix YUV was made with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matrix {
    Bt601,
    Bt709,
    Bt2020,
}

impl Matrix {
    /// The matrix a stream that doesn't say uses, as players take it: BT.709 for HD, BT.601 below it.
    pub fn unspecified(height: u32) -> Matrix {
        if height >= 720 { Matrix::Bt709 } else { Matrix::Bt601 }
    }

    /// Kr and Kb.
    fn weights(self) -> (f64, f64) {
        match self {
            Matrix::Bt601 => (0.299, 0.114),
            Matrix::Bt709 => (0.2126, 0.0722),
            Matrix::Bt2020 => (0.2627, 0.0593),
        }
    }
}

/// How a picture's samples are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// Y, U and V planes, U and V narrower and shorter by these shifts (4:2:0 is 1, 1).
    Planar { x_shift: u8, y_shift: u8 },
    /// A Y plane, then U and V interleaved in one at half the width and height (NV12, P010).
    SemiPlanar,
    /// Y only.
    Gray,
}

/// A decoded picture's samples, as a decoder holds them.
pub struct Yuv<'a> {
    pub width: usize,
    pub height: usize,
    pub layout: Layout,
    /// Bits a sample holds: 8 (a byte each), or more (two bytes each, little-endian, the value in the low bits).
    pub depth: u8,
    /// Whether samples above 8 bits sit in the high bits (P010), rather than the low.
    pub high_bits: bool,
    /// Its planes (Y, then U and V, or the interleaved UV in the second) and each row's length in bytes.
    pub planes: [&'a [u8]; 3],
    pub strides: [usize; 3],
    pub matrix: Matrix,
    /// Whether it uses every value (JPEG's range) rather than 16 to 235 (and 240) at 8 bits.
    pub full_range: bool,
}

/// Fixed-point coefficients for one matrix, range and depth: luma's offset and scale, chroma's middle, and how much
/// each of U and V adds to red, green and blue, all in 16ths of a sixty-thousandth (2^16) of an 8-bit level.
struct Coefficients {
    y_offset: i64,
    y_scale: i64,
    c_middle: i64,
    rv: i64,
    gu: i64,
    gv: i64,
    bu: i64,
}

impl Coefficients {
    fn new(matrix: Matrix, full_range: bool, depth: u8) -> Coefficients {
        let (kr, kb) = matrix.weights();
        let kg = 1.0 - kr - kb;
        let extra = f64::from(1u32 << (depth.saturating_sub(8)));
        let max = f64::from((1u32 << depth) - 1);
        let (y_offset, y_scale, c_scale) = if full_range { (0.0, 255.0 / max, 255.0 / max) } else { (16.0 * extra, 255.0 / (219.0 * extra), 255.0 / (224.0 * extra)) };
        let fixed = |v: f64| (v * 65_536.0).round() as i64;
        Coefficients {
            y_offset: y_offset as i64,
            y_scale: fixed(y_scale),
            c_middle: 128 * extra as i64,
            rv: fixed(c_scale * 2.0 * (1.0 - kr)),
            gu: fixed(c_scale * 2.0 * kb * (1.0 - kb) / kg),
            gv: fixed(c_scale * 2.0 * kr * (1.0 - kr) / kg),
            bu: fixed(c_scale * 2.0 * (1.0 - kb)),
        }
    }

    fn rgba(&self, y: i64, u: i64, v: i64) -> [u8; 4] {
        let l = self.y_scale * (y - self.y_offset) + 32_768;
        let (u, v) = (u - self.c_middle, v - self.c_middle);
        let level = |x: i64| (x >> 16).clamp(0, 255) as u8;
        [level(l + self.rv * v), level(l - self.gu * u - self.gv * v), level(l + self.bu * u), 255]
    }

    /// A row of bytes with a chroma sample (U and V) to two pixels. As `rgba` works them out, in 32 bits, which 8-bit
    /// samples' always fit.
    fn pairs(&self, y_row: &[u8], chroma: impl Iterator<Item = (u8, u8)>, out: &mut [u8]) {
        let [y_offset, y_scale, c_middle, rv, gu, gv, bu] = [self.y_offset, self.y_scale, self.c_middle, self.rv, self.gu, self.gv, self.bu].map(|v| v as i32);
        let level = |x: i32| (x >> 16).clamp(0, 255) as u8;
        for ((ys, out), (u, v)) in y_row.chunks(2).zip(out.chunks_mut(8)).zip(chroma) {
            let (u, v) = (i32::from(u) - c_middle, i32::from(v) - c_middle);
            let (red, green, blue) = (rv * v, gu * u + gv * v, bu * u);
            for (y, pixel) in ys.iter().zip(out.as_chunks_mut::<4>().0) {
                let l = y_scale * (i32::from(*y) - y_offset) + 32_768;
                *pixel = [level(l + red), level(l - green), level(l + blue), 255];
            }
        }
    }
}

/// The sample at `index` of a row (a byte, or two little-endian bytes), 0 past its end.
fn sample(row: &[u8], index: usize, wide: bool, high_bits: bool, depth: u8) -> i64 {
    if wide {
        let v = row.get(index * 2..index * 2 + 2).map_or(0, |b| i64::from(u16::from_le_bytes([b[0], b[1]])));
        if high_bits { v >> (16 - u32::from(depth)) } else { v }
    } else {
        row.get(index).map_or(0, |&b| i64::from(b))
    }
}

/// Row `r` of a plane (empty past its end).
fn row(plane: &[u8], stride: usize, r: usize) -> &[u8] {
    plane.get(r * stride..).unwrap_or_default()
}

/// How many pixels a thread converts at least: a large picture is shared among a few, a small one isn't.
const PIXELS_A_THREAD: usize = 500_000;

/// The picture as RGBA, a row of `width` pixels after another.
pub fn to_rgba(picture: &Yuv) -> Vec<u8> {
    let row_bytes = picture.width * 4;
    let mut out = vec![0; row_bytes * picture.height];
    if out.is_empty() {
        return out;
    }
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4).min(picture.width * picture.height / PIXELS_A_THREAD).max(1);
    if threads == 1 {
        rows_to_rgba(picture, 0, &mut out);
        return out;
    }
    let rows = picture.height.div_ceil(threads);
    std::thread::scope(|scope| {
        let mut parts = out.chunks_mut(rows * row_bytes).enumerate();
        let first = parts.next();
        for (n, part) in parts {
            scope.spawn(move || rows_to_rgba(picture, n * rows, part));
        }
        // (This thread does the first)
        if let Some((_, part)) = first {
            rows_to_rgba(picture, 0, part);
        }
    });
    out
}

/// The picture's rows from `first` on, as many as `out` holds.
fn rows_to_rgba(picture: &Yuv, first: usize, out: &mut [u8]) {
    let depth = picture.depth.clamp(8, 16);
    let c = Coefficients::new(picture.matrix, picture.full_range, depth);
    let wide = depth > 8;
    let half = picture.width.div_ceil(2);
    for (n, out) in out.chunks_exact_mut(picture.width * 4).enumerate() {
        let r = first + n;
        let y_row = row(picture.planes[0], picture.strides[0], r);
        // Bytes with a chroma sample to two pixels (4:2:0, 4:2:2 and NV12, nearly every video) take a shorter way:
        // each chroma sample's part worked out once, and no sample looked up by itself
        if let Some(y_row) = y_row.get(..picture.width).filter(|_| !wide) {
            match picture.layout {
                Layout::Planar { x_shift: 1, y_shift } => {
                    let at = |p: usize| row(picture.planes[p], picture.strides[p], r >> y_shift).get(..half);
                    if let (Some(u), Some(v)) = (at(1), at(2)) {
                        c.pairs(y_row, u.iter().zip(v).map(|(u, v)| (*u, *v)), out);
                        continue;
                    }
                }
                Layout::SemiPlanar => {
                    if let Some(uv) = row(picture.planes[1], picture.strides[1], r >> 1).get(..half * 2) {
                        c.pairs(y_row, uv.as_chunks::<2>().0.iter().map(|uv| (uv[0], uv[1])), out);
                        continue;
                    }
                }
                _ => {}
            }
        }
        let mut pixels = out.as_chunks_mut::<4>().0.iter_mut();
        let mut put = |rgba: [u8; 4]| {
            if let Some(pixel) = pixels.next() {
                *pixel = rgba;
            }
        };
        match picture.layout {
            Layout::Planar { x_shift, y_shift } => {
                let (u_row, v_row) = (row(picture.planes[1], picture.strides[1], r >> y_shift), row(picture.planes[2], picture.strides[2], r >> y_shift));
                for x in 0..picture.width {
                    let cx = x >> x_shift;
                    let y = sample(y_row, x, wide, picture.high_bits, depth);
                    put(c.rgba(y, sample(u_row, cx, wide, picture.high_bits, depth), sample(v_row, cx, wide, picture.high_bits, depth)));
                }
            }
            Layout::SemiPlanar => {
                let uv_row = row(picture.planes[1], picture.strides[1], r >> 1);
                for x in 0..picture.width {
                    let cx = (x >> 1) * 2;
                    let y = sample(y_row, x, wide, picture.high_bits, depth);
                    put(c.rgba(y, sample(uv_row, cx, wide, picture.high_bits, depth), sample(uv_row, cx + 1, wide, picture.high_bits, depth)));
                }
            }
            Layout::Gray => {
                for x in 0..picture.width {
                    put(c.rgba(sample(y_row, x, wide, picture.high_bits, depth), c.c_middle, c.c_middle));
                }
            }
        }
    }
}

/// FFmpeg's name for a pixel format as its layout, its depth, whether its samples sit in the high bits, and whether
/// it's JPEG's full range by its name (`yuvj420p`): those this turns into RGBA.
pub fn ffmpeg_format(name: &str) -> Option<(Layout, u8, bool, bool)> {
    match name {
        "nv12" => return Some((Layout::SemiPlanar, 8, false, false)),
        "p010le" => return Some((Layout::SemiPlanar, 10, true, false)),
        "gray" => return Some((Layout::Gray, 8, false, false)),
        _ => {}
    }
    let (full, rest) = match name.strip_prefix("yuvj") {
        Some(rest) => (true, rest),
        None => (false, name.strip_prefix("yuv")?),
    };
    let (shifts, rest) = rest.split_at_checked(3)?;
    let (x_shift, y_shift) = match shifts {
        "420" => (1, 1),
        "422" => (1, 0),
        "440" => (0, 1),
        "444" => (0, 0),
        _ => return None,
    };
    let rest = rest.strip_prefix('p')?;
    let depth = if rest.is_empty() { 8 } else { rest.strip_suffix("le")?.parse::<u8>().ok().filter(|d| (9..=16).contains(d))? };
    Some((Layout::Planar { x_shift, y_shift }, depth, false, full))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(y: &[u8], u: &[u8], v: &[u8], matrix: Matrix, full_range: bool, depth: u8) -> [u8; 4] {
        let picture = Yuv { width: 1, height: 1, layout: Layout::Planar { x_shift: 0, y_shift: 0 }, depth, high_bits: false, planes: [y, u, v], strides: [y.len(), u.len(), v.len()], matrix, full_range };
        to_rgba(&picture).try_into().unwrap()
    }

    /// Black, white and grey at every depth and range, and BT.601's limited range as Fabric Media's VP8 draws it.
    #[test]
    fn levels_follow_each_matrix_range_and_depth() {
        assert_eq!(one(&[16], &[128], &[128], Matrix::Bt601, false, 8), [0, 0, 0, 255]);
        assert_eq!(one(&[235], &[128], &[128], Matrix::Bt709, false, 8), [255, 255, 255, 255]);
        assert_eq!(one(&[255], &[128], &[128], Matrix::Bt2020, true, 8), [255, 255, 255, 255]);
        // 10 bits: 64 is black, 940 white, 512 the chroma middle (little-endian pairs)
        assert_eq!(one(&[64, 0], &[0, 2], &[0, 2], Matrix::Bt709, false, 10), [0, 0, 0, 255]);
        assert_eq!(one(&[0xAC, 3], &[0, 2], &[0, 2], Matrix::Bt709, false, 10), [255, 255, 255, 255]);
        // Pure red in BT.601's limited range (81, 90, 240, rounded), and VP8's formula for a colour, to within a level
        let red = one(&[81], &[90], &[240], Matrix::Bt601, false, 8);
        assert!(red[0] >= 254 && red[1] <= 1 && red[2] <= 1, "{red:?}");
        let vp8 = |y: i32, u: i32, v: i32| {
            let (c, d, e) = (298 * (y - 16), u - 128, v - 128);
            [(c + 409 * e + 128) >> 8, (c - 100 * d - 208 * e + 128) >> 8, (c + 516 * d + 128) >> 8].map(|x| x.clamp(0, 255) as u8)
        };
        for (y, u, v) in [(100, 60, 200), (50, 170, 90), (200, 128, 140)] {
            let ours = one(&[y], &[u], &[v], Matrix::Bt601, false, 8);
            let theirs = vp8(i32::from(y), i32::from(u), i32::from(v));
            assert!(ours[..3].iter().zip(theirs).all(|(a, b)| a.abs_diff(b) <= 1), "{ours:?} {theirs:?}");
        }
    }

    /// 4:2:0 planes and NV12 give the same picture, each chroma sample covering two by two pixels, rows read by stride.
    #[test]
    fn planar_and_interleaved_chroma_agree() {
        let y = [16, 60, 100, 140, 0, 0, 180, 220, 235, 80, 0, 0];
        let (u, v) = ([90, 200, 0], [240, 50, 0]);
        let planar = Yuv { width: 4, height: 2, layout: Layout::Planar { x_shift: 1, y_shift: 1 }, depth: 8, high_bits: false, planes: [&y, &u, &v], strides: [6, 3, 3], matrix: Matrix::Bt601, full_range: false };
        let uv = [90, 240, 200, 50];
        let nv12 = Yuv { layout: Layout::SemiPlanar, planes: [&y, &uv, &[]], strides: [6, 4, 0], ..planar };
        let rgba = to_rgba(&planar);
        assert_eq!(rgba.len(), 4 * 2 * 4);
        assert_eq!(rgba, to_rgba(&nv12));
        assert_eq!(rgba[..4], one(&[16], &[90], &[240], Matrix::Bt601, false, 8));
        assert_eq!(rgba[4 * 7..], one(&[80], &[200], &[50], Matrix::Bt601, false, 8));
        // Planes shorter than the picture give black rather than reading past them
        let short = Yuv { planes: [&y[..3], &u[..1], &v[..1]], ..planar };
        assert_eq!(to_rgba(&short).len(), rgba.len());
    }

    /// Large pictures (shared among threads) and small, odd sizes included, in every layout with a chroma sample to
    /// two pixels, are what each pixel's own samples give.
    #[test]
    fn every_pixel_is_its_own_samples_however_its_converted() {
        for (width, height) in [(1usize, 1usize), (7, 5), (1301, 1203)] {
            let plane = |seed: usize, len: usize| (0..len).map(|i| ((i * 31 + i / 97 * 7 + seed) % 256) as u8).collect::<Vec<_>>();
            let half = width.div_ceil(2);
            let (y, u, v) = (plane(3, width * height), plane(50, half * height), plane(120, half * height));
            let uv: Vec<u8> = u.iter().zip(&v).flat_map(|(u, v)| [*u, *v]).collect();
            for (matrix, full_range) in [(Matrix::Bt601, false), (Matrix::Bt709, true), (Matrix::Bt2020, false)] {
                let c = Coefficients::new(matrix, full_range, 8);
                let planar = |y_shift| Yuv { width, height, layout: Layout::Planar { x_shift: 1, y_shift }, depth: 8, high_bits: false, planes: [&y, &u, &v], strides: [width, half, half], matrix, full_range };
                let nv12 = Yuv { layout: Layout::SemiPlanar, planes: [&y, &uv, &[]], strides: [width, half * 2, 0], ..planar(1) };
                for (picture, y_shift) in [(planar(1), 1), (planar(0), 0), (nv12, 1)] {
                    let expected: Vec<u8> = (0..width * height)
                        .flat_map(|i| {
                            let chroma = ((i / width) >> y_shift) * half + i % width / 2;
                            c.rgba(i64::from(y[i]), i64::from(u[chroma]), i64::from(v[chroma]))
                        })
                        .collect();
                    assert!(to_rgba(&picture) == expected, "{width} by {height}, {:?}, {matrix:?}", picture.layout);
                }
            }
        }
    }

    #[test]
    fn ffmpegs_format_names_give_their_layouts() {
        assert_eq!(ffmpeg_format("yuv420p"), Some((Layout::Planar { x_shift: 1, y_shift: 1 }, 8, false, false)));
        assert_eq!(ffmpeg_format("yuvj422p"), Some((Layout::Planar { x_shift: 1, y_shift: 0 }, 8, false, true)));
        assert_eq!(ffmpeg_format("yuv444p10le"), Some((Layout::Planar { x_shift: 0, y_shift: 0 }, 10, false, false)));
        assert_eq!(ffmpeg_format("nv12"), Some((Layout::SemiPlanar, 8, false, false)));
        assert_eq!(ffmpeg_format("p010le"), Some((Layout::SemiPlanar, 10, true, false)));
        for other in ["yuv420p10be", "rgb24", "yuv411p", "yuv420p99le", "yuv", ""] {
            assert_eq!(ffmpeg_format(other), None, "{other}");
        }
    }
}
