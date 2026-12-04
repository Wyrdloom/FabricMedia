//! Frames as the decoder keeps them (whole macroblocks), and pictures as it hands them out (cropped to the frame's
//! size), with a conversion to RGBA for drawing.

/// One plane of a frame, a whole number of macroblocks wide and high.
#[derive(Clone, Debug, Default)]
pub struct Plane {
    pub data: Vec<u8>,
    pub width: usize,
    pub height: usize,
}

impl Plane {
    fn new(width: usize, height: usize) -> Plane {
        Plane { data: vec![0; width * height], width, height }
    }
}

/// A decoded frame: Y, U and V planes, 4:2:0.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub y: Plane,
    pub u: Plane,
    pub v: Plane,
}

impl Frame {
    pub fn new(mb_cols: usize, mb_rows: usize) -> Frame {
        Frame {
            y: Plane::new(mb_cols * 16, mb_rows * 16),
            u: Plane::new(mb_cols * 8, mb_rows * 8),
            v: Plane::new(mb_cols * 8, mb_rows * 8),
        }
    }
}

/// A decoded picture: 8-bit Y, U and V planes, 4:2:0 (U and V are half the width and height, rounded up).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    /// The size in pixels, as the stream's last key frame gives it.
    pub width: usize,
    pub height: usize,
    /// `y_stride` bytes per row, `height` rows.
    pub y: Vec<u8>,
    /// `uv_stride` bytes per row, `(height + 1) / 2` rows each.
    pub u: Vec<u8>,
    pub v: Vec<u8>,
    pub y_stride: usize,
    pub uv_stride: usize,
    /// How the stream asks for the picture to be scaled when shown, across and down: 0 for not at all, 1 for 5/4,
    /// 2 for 5/3 and 3 for twice. Only a hint: the picture is never scaled here.
    pub horizontal_scale: u8,
    pub vertical_scale: u8,
}

fn crop(p: &Plane, width: usize, height: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(width * height);
    for row in p.data.chunks_exact(p.width.max(1)).take(height) {
        out.extend_from_slice(&row[..width.min(row.len())]);
    }
    out
}

impl Picture {
    pub(crate) fn from_frame(f: &Frame, width: usize, height: usize, scale: (u8, u8)) -> Picture {
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        Picture {
            width,
            height,
            y: crop(&f.y, width, height),
            u: crop(&f.u, cw, ch),
            v: crop(&f.v, cw, ch),
            y_stride: width,
            uv_stride: cw,
            horizontal_scale: scale.0,
            vertical_scale: scale.1,
        }
    }

    /// The picture as RGBA, 4 bytes a pixel, row after row, converted as BT.601 with limited range (Y from 16 to 235),
    /// as VP8 video is normally shown. Each chroma sample covers 2x2 pixels.
    pub fn to_rgba(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.width * self.height * 4);
        for row in 0..self.height {
            let y_row = &self.y[row * self.y_stride..][..self.width];
            let c = (row / 2) * self.uv_stride;
            let (u_row, v_row) = (&self.u[c..], &self.v[c..]);
            for (x, &y) in y_row.iter().enumerate() {
                let c = 298 * (i32::from(y) - 16);
                let d = i32::from(u_row[x / 2]) - 128;
                let e = i32::from(v_row[x / 2]) - 128;
                let r = (c + 409 * e + 128) >> 8;
                let g = (c - 100 * d - 208 * e + 128) >> 8;
                let b = (c + 516 * d + 128) >> 8;
                out.extend_from_slice(&[r.clamp(0, 255) as u8, g.clamp(0, 255) as u8, b.clamp(0, 255) as u8, 255]);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_cropped_to_the_picture() {
        let mut f = Frame::new(1, 1);
        for (i, p) in f.y.data.iter_mut().enumerate() {
            *p = i as u8;
        }
        f.u.data.fill(7);
        let pic = Picture::from_frame(&f, 5, 3, (1, 2));
        assert_eq!((pic.y_stride, pic.uv_stride, pic.horizontal_scale, pic.vertical_scale), (5, 3, 1, 2));
        assert_eq!(pic.y, vec![0, 1, 2, 3, 4, 16, 17, 18, 19, 20, 32, 33, 34, 35, 36]);
        assert_eq!(pic.u, vec![7; 6]);
        assert_eq!(pic.v.len(), 6);
    }

    #[test]
    fn rgba_follows_bt601_limited_range() {
        let pic = |y: u8, u: u8, v: u8| Picture {
            width: 1,
            height: 1,
            y: vec![y],
            u: vec![u],
            v: vec![v],
            y_stride: 1,
            uv_stride: 1,
            horizontal_scale: 0,
            vertical_scale: 0,
        };
        assert_eq!(pic(16, 128, 128).to_rgba(), vec![0, 0, 0, 255]);
        assert_eq!(pic(235, 128, 128).to_rgba(), vec![255, 255, 255, 255]);
        assert_eq!(pic(126, 128, 128).to_rgba(), vec![128, 128, 128, 255]);
        // Pure red in BT.601 limited range is about Y 81, U 90, V 240
        let red = pic(81, 90, 240).to_rgba();
        assert!(red[0] > 250 && red[1] < 5 && red[2] < 5, "{red:?}");
    }
}
