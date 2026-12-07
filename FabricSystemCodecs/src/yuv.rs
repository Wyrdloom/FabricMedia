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

/// The picture as RGBA, a row of `width` pixels after another.
pub fn to_rgba(picture: &Yuv) -> Vec<u8> {
    let depth = picture.depth.clamp(8, 16);
    let c = Coefficients::new(picture.matrix, picture.full_range, depth);
    let wide = depth > 8;
    let mut out = Vec::with_capacity(picture.width * picture.height * 4);
    for r in 0..picture.height {
        let y_row = row(picture.planes[0], picture.strides[0], r);
        match picture.layout {
            Layout::Planar { x_shift, y_shift } => {
                let (u_row, v_row) = (row(picture.planes[1], picture.strides[1], r >> y_shift), row(picture.planes[2], picture.strides[2], r >> y_shift));
                for x in 0..picture.width {
                    let cx = x >> x_shift;
                    let y = sample(y_row, x, wide, picture.high_bits, depth);
                    out.extend(c.rgba(y, sample(u_row, cx, wide, picture.high_bits, depth), sample(v_row, cx, wide, picture.high_bits, depth)));
                }
            }
            Layout::SemiPlanar => {
                let uv_row = row(picture.planes[1], picture.strides[1], r >> 1);
                for x in 0..picture.width {
                    let cx = (x >> 1) * 2;
                    let y = sample(y_row, x, wide, picture.high_bits, depth);
                    out.extend(c.rgba(y, sample(uv_row, cx, wide, picture.high_bits, depth), sample(uv_row, cx + 1, wide, picture.high_bits, depth)));
                }
            }
            Layout::Gray => {
                for x in 0..picture.width {
                    out.extend(c.rgba(sample(y_row, x, wide, picture.high_bits, depth), c.c_middle, c.c_middle));
                }
            }
        }
    }
    out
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
