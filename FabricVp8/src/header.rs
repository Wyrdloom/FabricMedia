//! A frame's headers (RFC 6386 sections 9 and 19.2): the uncompressed frame tag and key frame start, then, from the
//! first partition, segmentation, the loop filter, token partitions, quantizers, which references to update, and
//! probability updates.

use crate::Vp8Error;
use crate::bool_decoder::BoolDecoder;
use crate::tables;

/// The 3-byte frame tag, and on a key frame the 7 bytes after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameTag {
    pub key_frame: bool,
    /// 0 to 3: which subpixel filter and how chroma motion vectors round.
    pub version: u8,
    pub show: bool,
    /// The first partition's size in bytes.
    pub first_size: usize,
    /// A key frame's size and scaling (0 to 3: none, 5/4, 5/3, 2), or nothing on an inter frame.
    pub size: Option<FrameSize>,
    /// Where the first partition starts.
    pub header_len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameSize {
    pub width: u16,
    pub height: u16,
    pub horizontal_scale: u8,
    pub vertical_scale: u8,
}

/// Reads the frame tag (`vp8_parse_frame_header`).
pub fn frame_tag(data: &[u8]) -> Result<FrameTag, Vp8Error> {
    if data.len() < 3 {
        return Err(Vp8Error::Truncated);
    }
    let raw = u32::from(data[0]) | u32::from(data[1]) << 8 | u32::from(data[2]) << 16;
    let key_frame = raw & 1 == 0;
    let version = ((raw >> 1) & 7) as u8;
    let show = (raw >> 4) & 1 == 1;
    let first_size = (raw >> 5) as usize;
    if version > 3 {
        return Err(Vp8Error::Unsupported("its version is newer than VP8's four"));
    }
    let mut size = None;
    let mut header_len = 3;
    if key_frame {
        if data.len() < 10 {
            return Err(Vp8Error::Truncated);
        }
        if data[3..6] != [0x9d, 0x01, 0x2a] {
            return Err(Vp8Error::Corrupt("a key frame lacks its start code"));
        }
        let w = u16::from_le_bytes([data[6], data[7]]);
        let h = u16::from_le_bytes([data[8], data[9]]);
        let s = FrameSize { width: w & 0x3fff, height: h & 0x3fff, horizontal_scale: (w >> 14) as u8, vertical_scale: (h >> 14) as u8 };
        if s.width == 0 || s.height == 0 {
            return Err(Vp8Error::Corrupt("a key frame has no width or height"));
        }
        size = Some(s);
        header_len = 10;
    }
    if data.len() - header_len < first_size {
        return Err(Vp8Error::Truncated);
    }
    Ok(FrameTag { key_frame, version, show, first_size, size, header_len })
}

/// Segmentation (section 9.3): up to four segments, each with its own quantizer and loop filter level.
#[derive(Clone, Debug, Default)]
pub struct Segmentation {
    pub enabled: bool,
    pub update_map: bool,
    /// Whether `quant` and `filter` replace the frame's values (else they're added to them).
    pub absolute: bool,
    pub quant: [i32; 4],
    pub filter: [i32; 4],
    pub tree_probs: [u8; 3],
}

impl Segmentation {
    pub fn read(&mut self, d: &mut BoolDecoder, key_frame: bool) {
        if key_frame {
            *self = Segmentation::default();
        }
        self.enabled = d.bit();
        self.update_map = false;
        if !self.enabled {
            return;
        }
        self.update_map = d.bit();
        let update_data = d.bit();
        if update_data {
            self.absolute = d.bit();
            for q in &mut self.quant {
                *q = d.maybe_signed(7);
            }
            for f in &mut self.filter {
                *f = d.maybe_signed(6);
            }
        }
        if self.update_map {
            for p in &mut self.tree_probs {
                *p = if d.bit() { d.literal(8) as u8 } else { 255 };
            }
        }
    }
}

/// The loop filter (section 9.6): its type, level and sharpness, and level adjustments by reference and mode.
#[derive(Clone, Debug, Default)]
pub struct LoopFilter {
    pub simple: bool,
    pub level: i32,
    pub sharpness: i32,
    pub deltas_enabled: bool,
    /// By reference frame: intra, last, golden, alt-ref.
    pub ref_deltas: [i32; 4],
    /// By mode: B_PRED, ZEROMV, other inter modes, SPLITMV.
    pub mode_deltas: [i32; 4],
}

impl LoopFilter {
    pub fn read(&mut self, d: &mut BoolDecoder, key_frame: bool) {
        if key_frame {
            *self = LoopFilter::default();
        }
        self.simple = d.bit();
        self.level = d.literal(6) as i32;
        self.sharpness = d.literal(3) as i32;
        self.deltas_enabled = d.bit();
        if self.deltas_enabled && d.bit() {
            // A delta that isn't sent keeps its value, as libvpx keeps it
            for delta in self.ref_deltas.iter_mut().chain(self.mode_deltas.iter_mut()) {
                if d.bit() {
                    *delta = d.signed(6);
                }
            }
        }
    }
}

/// Quantizer indices (section 9.6): the base, and the deltas for each kind of coefficient.
#[derive(Clone, Debug, Default)]
pub struct Quant {
    pub index: i32,
    pub y1_dc: i32,
    pub y2_dc: i32,
    pub y2_ac: i32,
    pub uv_dc: i32,
    pub uv_ac: i32,
}

impl Quant {
    pub fn read(d: &mut BoolDecoder) -> Quant {
        Quant {
            index: d.literal(7) as i32,
            y1_dc: d.maybe_signed(4),
            y2_dc: d.maybe_signed(4),
            y2_ac: d.maybe_signed(4),
            uv_dc: d.maybe_signed(4),
            uv_ac: d.maybe_signed(4),
        }
    }
}

/// Dequantization factors for one segment: DC and AC for luma, the second-order luma block, and chroma.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dequant {
    pub y1: [i32; 2],
    pub y2: [i32; 2],
    pub uv: [i32; 2],
}

impl Dequant {
    /// The factors for each segment (`dequant_init`), with the segment's index clamped before the deltas are added, as
    /// libvpx clamps it.
    pub fn for_segments(q: &Quant, seg: &Segmentation) -> [Dequant; 4] {
        let mut out = [Dequant::default(); 4];
        for (i, dq) in out.iter_mut().enumerate() {
            let mut index = q.index;
            if seg.enabled {
                index = if seg.absolute { seg.quant[i] } else { index + seg.quant[i] };
            }
            let index = index.clamp(0, 127);
            let dc = |delta: i32| tables::DC_Q[(index + delta).clamp(0, 127) as usize];
            let ac = |delta: i32| tables::AC_Q[(index + delta).clamp(0, 127) as usize];
            *dq = Dequant {
                y1: [dc(q.y1_dc), ac(0)],
                y2: [dc(q.y2_dc) * 2, (ac(q.y2_ac) * 155 / 100).max(8)],
                uv: [dc(q.uv_dc).min(132), ac(q.uv_ac)],
            };
        }
        out
    }
}

/// Which references the frame updates (section 9.7 and 9.8).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct References {
    pub refresh_golden: bool,
    pub refresh_altref: bool,
    /// 0: no copy, 1: the last frame, 2: the alt-ref frame (to golden) or the golden frame (to alt-ref).
    pub copy_to_golden: u8,
    pub copy_to_altref: u8,
    /// Whether golden's and alt-ref's motion vectors point the other way, by reference frame.
    pub sign_bias: [bool; 4],
    pub refresh_entropy: bool,
    pub refresh_last: bool,
}

impl References {
    pub fn read(d: &mut BoolDecoder, key_frame: bool) -> References {
        if key_frame {
            let refresh_entropy = d.bit();
            return References {
                refresh_golden: true,
                refresh_altref: true,
                refresh_entropy,
                refresh_last: true,
                ..References::default()
            };
        }
        let refresh_golden = d.bit();
        let refresh_altref = d.bit();
        let copy_to_golden = if refresh_golden { 0 } else { d.literal(2) as u8 };
        let copy_to_altref = if refresh_altref { 0 } else { d.literal(2) as u8 };
        let golden_bias = d.bit();
        let altref_bias = d.bit();
        let refresh_entropy = d.bit();
        let refresh_last = d.bit();
        References {
            refresh_golden,
            refresh_altref,
            copy_to_golden,
            copy_to_altref,
            sign_bias: [false, false, golden_bias, altref_bias],
            refresh_entropy,
            refresh_last,
        }
    }
}

/// The probabilities that carry from frame to frame (unless a frame says not to keep its updates).
#[derive(Clone, Debug)]
pub struct Probs {
    pub coeff: [[[[u8; 11]; 3]; 8]; 4],
    pub mv: [[u8; 19]; 2],
    pub y_mode: [u8; 4],
    pub uv_mode: [u8; 3],
}

impl Default for Probs {
    fn default() -> Probs {
        Probs {
            coeff: tables::DEFAULT_COEFF_PROBS,
            mv: tables::DEFAULT_MV_PROBS,
            y_mode: tables::DEFAULT_Y_MODE_PROBS,
            uv_mode: tables::DEFAULT_UV_MODE_PROBS,
        }
    }
}

/// The probabilities that last only one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameProbs {
    /// The chance a macroblock has coefficients, when the frame says which have none.
    pub skip: Option<u8>,
    pub intra: u8,
    pub last: u8,
    pub golden: u8,
}

/// Reads the probability updates (`decode_entropy_header`).
pub fn read_probs(d: &mut BoolDecoder, probs: &mut Probs, key_frame: bool) -> FrameProbs {
    for (i, types) in probs.coeff.iter_mut().enumerate() {
        for (j, bands) in types.iter_mut().enumerate() {
            for (k, contexts) in bands.iter_mut().enumerate() {
                for (l, p) in contexts.iter_mut().enumerate() {
                    if d.read(tables::COEFF_UPDATE_PROBS[i][j][k][l]) {
                        *p = d.literal(8) as u8;
                    }
                }
            }
        }
    }
    let mut fp = FrameProbs { skip: if d.bit() { Some(d.literal(8) as u8) } else { None }, ..FrameProbs::default() };
    if !key_frame {
        fp.intra = d.literal(8) as u8;
        fp.last = d.literal(8) as u8;
        fp.golden = d.literal(8) as u8;
        if d.bit() {
            for p in &mut probs.y_mode {
                *p = d.literal(8) as u8;
            }
        }
        if d.bit() {
            for p in &mut probs.uv_mode {
                *p = d.literal(8) as u8;
            }
        }
        for (i, component) in probs.mv.iter_mut().enumerate() {
            for (j, p) in component.iter_mut().enumerate() {
                if d.read(tables::MV_UPDATE_PROBS[i][j]) {
                    let x = d.literal(7) as u8;
                    *p = if x == 0 { 1 } else { x << 1 };
                }
            }
        }
    }
    fp
}

/// Splits the data after the first partition into the token partitions: their count is read from the first partition,
/// then each one's size but the last's is three bytes, little-endian.
pub fn token_partitions<'a>(d: &mut BoolDecoder, data: &'a [u8]) -> Result<Vec<&'a [u8]>, Vp8Error> {
    let count = 1usize << d.literal(2);
    let sizes_len = 3 * (count - 1);
    if data.len() < sizes_len {
        return Err(Vp8Error::Truncated);
    }
    let (sizes, mut rest) = data.split_at(sizes_len);
    let mut parts = Vec::with_capacity(count);
    for i in 0..count {
        let size = if i + 1 < count {
            let s = &sizes[i * 3..i * 3 + 3];
            usize::from(s[0]) | usize::from(s[1]) << 8 | usize::from(s[2]) << 16
        } else {
            rest.len()
        };
        if size > rest.len() {
            return Err(Vp8Error::Truncated);
        }
        let (part, after) = rest.split_at(size);
        parts.push(part);
        rest = after;
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_frame_tag_gives_its_size_and_scaling() {
        // Key frame, version 1, shown, first partition of 0x123 bytes; 640 wide scaled by 5/4, 480 high
        let raw: u32 = (0x123 << 5) | (1 << 4) | (1 << 1);
        let mut data = vec![raw as u8, (raw >> 8) as u8, (raw >> 16) as u8, 0x9d, 0x01, 0x2a];
        data.extend_from_slice(&(640u16 | 1 << 14).to_le_bytes());
        data.extend_from_slice(&480u16.to_le_bytes());
        data.resize(10 + 0x123, 0);
        let tag = frame_tag(&data).unwrap();
        assert_eq!(
            tag,
            FrameTag {
                key_frame: true,
                version: 1,
                show: true,
                first_size: 0x123,
                size: Some(FrameSize { width: 640, height: 480, horizontal_scale: 1, vertical_scale: 0 }),
                header_len: 10,
            }
        );
        // An inter frame that isn't shown
        let raw: u32 = (5 << 5) | 1;
        let tag = frame_tag(&[raw as u8, (raw >> 8) as u8, (raw >> 16) as u8, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!((tag.key_frame, tag.show, tag.first_size, tag.size, tag.header_len), (false, false, 5, None, 3));
    }

    #[test]
    fn bad_frame_tags_are_refused() {
        assert_eq!(frame_tag(&[0, 0]), Err(Vp8Error::Truncated));
        // A key frame without the start code
        assert!(matches!(frame_tag(&[0x10, 0, 0, 1, 2, 3, 16, 0, 16, 0]), Err(Vp8Error::Corrupt(_))));
        // A first partition longer than the frame
        let raw: u32 = (100 << 5) | 1;
        assert_eq!(frame_tag(&[raw as u8, (raw >> 8) as u8, 0, 0]), Err(Vp8Error::Truncated));
        // Version 4
        assert!(matches!(frame_tag(&[1 | 4 << 1, 0, 0]), Err(Vp8Error::Unsupported(_))));
        // No width
        assert!(matches!(frame_tag(&[0x10, 0, 0, 0x9d, 1, 0x2a, 0, 0, 16, 0]), Err(Vp8Error::Corrupt(_))));
    }

    #[test]
    fn dequantization_follows_the_rfc() {
        let q = Quant { index: 10, y2_ac: -10, uv_dc: 117, ..Quant::default() };
        let seg = Segmentation::default();
        let dq = Dequant::for_segments(&q, &seg)[0];
        assert_eq!(dq.y1, [tables::DC_Q[10], tables::AC_Q[10]]);
        // Y2's DC doubled, its AC times 155/100 but at least 8, chroma's DC at most 132
        assert_eq!(dq.y2, [tables::DC_Q[10] * 2, 8]);
        assert_eq!(dq.uv, [132, tables::AC_Q[10]]);
        // A segment's index is clamped before the deltas are added
        let seg = Segmentation { enabled: true, quant: [120, 0, 0, 0], ..Segmentation::default() };
        let q = Quant { index: 10, y1_dc: -5, ..Quant::default() };
        assert_eq!(Dequant::for_segments(&q, &seg)[0].y1[0], tables::DC_Q[122]);
    }

    #[test]
    fn token_partitions_split_by_their_sizes() {
        // The partition count is read as two bits: zero bytes read 1 partition
        let mut d = BoolDecoder::new(&[0, 0]);
        let parts = token_partitions(&mut d, &[1, 2, 3]).unwrap();
        assert_eq!(parts, vec![&[1u8, 2, 3][..]]);
        // 0xff... reads 3: 8 partitions, 7 sizes first
        let mut data = Vec::new();
        for i in 0..7u8 {
            data.extend_from_slice(&[1, 0, 0]);
            let _ = i;
        }
        data.extend_from_slice(&[10, 11, 12, 13, 14, 15, 16, 17, 18]);
        let mut d = BoolDecoder::new(&[0xff, 0xff]);
        let parts = token_partitions(&mut d, &data).unwrap();
        assert_eq!(parts.len(), 8);
        assert_eq!(parts[6], &[16]);
        assert_eq!(parts[7], &[17, 18]);
        // A size past the end
        data[0] = 200;
        let mut d = BoolDecoder::new(&[0xff, 0xff]);
        assert_eq!(token_partitions(&mut d, &data), Err(Vp8Error::Truncated));
    }
}
