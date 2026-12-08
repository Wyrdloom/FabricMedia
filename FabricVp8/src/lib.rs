//! Fabric Media's VP8 decoder (RFC 6386), ported to safe Rust: key and inter frames to YUV 4:2:0 pictures.
//!
//! The decoder is a port of the reference decoder printed in RFC 6386 (section 20, "dixie"), Copyright (c) 2010, 2011
//! Google Inc., under its BSD-style licence and patent grant (`LICENSE-VP8` and `PATENTS-VP8` beside this crate). Where
//! the reference decoder and libvpx differ, it does as libvpx does, since that's what streams are made to play on: a
//! loop filter delta that isn't sent keeps its value, and a segment's quantizer index is clamped before the deltas
//! are added.
//!
//! It decodes everything in the format: the boolean entropy decoder, frame and segment headers, probability updates
//! (kept, or put back after a frame that says not to keep them), intra modes, motion vectors and split motion vectors,
//! one to eight token partitions, dequantization, the inverse DCT and Walsh-Hadamard transforms, intra prediction,
//! inter prediction from the last, golden and alt-ref frames (six-tap or bilinear filters for versions 0 to 3, reading
//! past a frame's edges as if its edge pixels went on), the normal and simple loop filters with their deltas, golden
//! and alt-ref updates with sign bias, frames that aren't shown, and sizes that aren't a multiple of 16.
//!
//! [`Decoder::decode`] takes one compressed frame as WebM or IVF carries it (the [`ivf`] module reads IVF files) and
//! gives the picture to show, if the frame is shown. Decoding is bit-exact with libvpx.

mod bool_decoder;
mod header;
mod idct;
pub mod ivf;
mod loop_filter;
mod modes;
mod picture;
mod predict;
mod tables;
mod tokens;

use std::fmt;

use bool_decoder::BoolDecoder;
use header::{Dequant, FrameProbs, LoopFilter, Probs, Quant, References, Segmentation};
use modes::{MbGrid, ModeContext};
use picture::Frame;
pub use picture::Picture;
use predict::At;
use tokens::Context;

/// The most pixels a frame may have (8192 by 8192): a header can say up to 16383 by 16383, which would ask for
/// gigabytes of reference frames before a single block was read.
pub const MOST_PIXELS: usize = 8192 * 8192;

/// Why a frame couldn't be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Vp8Error {
    /// The frame ends before what it says it holds.
    Truncated,
    /// The first frame given wasn't a key frame, so there's nothing for it to build on.
    NoKeyFrame,
    /// Something this decoder doesn't do: what, in words.
    Unsupported(&'static str),
    /// Something that can't be right: what, in words.
    Corrupt(&'static str),
}

impl fmt::Display for Vp8Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Vp8Error::Truncated => write!(f, "The VP8 video ends in the middle of a frame."),
            Vp8Error::NoKeyFrame => write!(f, "The VP8 video doesn't start with a key frame, so it can't be shown from there."),
            Vp8Error::Unsupported(what) => write!(f, "This VP8 video can't be played: {what}."),
            Vp8Error::Corrupt(what) => write!(f, "The VP8 video is damaged: {what}."),
        }
    }
}

impl std::error::Error for Vp8Error {}

/// Which of the four frame buffers each reference is.
#[derive(Clone, Copy, Debug, Default)]
struct Refs {
    last: usize,
    golden: usize,
    altref: usize,
}

/// Decodes a VP8 stream one frame at a time, keeping the reference frames and probabilities each frame builds on.
pub struct Decoder {
    frames: Vec<Frame>,
    refs: Refs,
    have_key_frame: bool,
    width: usize,
    height: usize,
    scale: (u8, u8),
    version: u8,
    grid: MbGrid,
    above: Vec<Context>,
    segmentation: Segmentation,
    loop_filter: LoopFilter,
    probs: Probs,
}

impl Default for Decoder {
    fn default() -> Decoder {
        Decoder::new()
    }
}

/// What one frame is built with, read from its headers.
struct FrameSetup<'a> {
    key_frame: bool,
    refs: &'a References,
    frame_probs: &'a FrameProbs,
    dequant: &'a [Dequant; 4],
}

impl Decoder {
    /// A decoder waiting for its first key frame.
    pub fn new() -> Decoder {
        Decoder {
            frames: Vec::new(),
            refs: Refs::default(),
            have_key_frame: false,
            width: 0,
            height: 0,
            scale: (0, 0),
            version: 0,
            grid: MbGrid::new(0, 0),
            above: Vec::new(),
            segmentation: Segmentation::default(),
            loop_filter: LoopFilter::default(),
            probs: Probs::default(),
        }
    }

    /// Decodes one compressed frame, and gives the picture to show: `None` when the frame isn't shown (an alt-ref
    /// frame, say), or is empty (a dropped frame, which shows nothing new). A damaged frame gives an error or a
    /// damaged picture, never a panic; after an error, decoding goes on from the next frame as well as it can.
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Picture>, Vp8Error> {
        if data.is_empty() {
            return Ok(None);
        }
        let tag = header::frame_tag(data)?;
        if let Some(size) = tag.size {
            let (w, h) = (usize::from(size.width), usize::from(size.height));
            if w * h > MOST_PIXELS {
                return Err(Vp8Error::Unsupported("frames larger than 8192 by 8192 pixels"));
            }
            if !self.have_key_frame || (w, h) != (self.width, self.height) {
                self.resize(w, h);
            }
            self.scale = (size.horizontal_scale, size.vertical_scale);
            self.version = tag.version;
            self.have_key_frame = true;
        } else if !self.have_key_frame {
            return Err(Vp8Error::NoKeyFrame);
        }
        let key_frame = tag.key_frame;
        let first = &data[tag.header_len..tag.header_len + tag.first_size];
        let rest = &data[tag.header_len + tag.first_size..];
        let mut d = BoolDecoder::new(first);
        if key_frame {
            // The colour space (always YUV) and whether pixels need clamping (they're clamped anyway)
            d.literal(2);
        }
        self.segmentation.read(&mut d, key_frame);
        self.loop_filter.read(&mut d, key_frame);
        let partitions = header::token_partitions(&mut d, rest)?;
        let quant = Quant::read(&mut d);
        let refs = References::read(&mut d, key_frame);
        if key_frame {
            self.probs = Probs::default();
        }
        let saved = (!refs.refresh_entropy).then(|| self.probs.clone());
        let frame_probs = header::read_probs(&mut d, &mut self.probs, key_frame);
        let dequant = Dequant::for_segments(&quant, &self.segmentation);

        let slot = (0..4).find(|s| ![self.refs.last, self.refs.golden, self.refs.altref].contains(s)).unwrap_or(0);
        let mut current = std::mem::take(&mut self.frames[slot]);
        let setup = FrameSetup { key_frame, refs: &refs, frame_probs: &frame_probs, dequant: &dequant };
        self.build(&mut current, &mut d, &partitions, &setup);
        if self.loop_filter.level != 0 {
            loop_filter::filter_frame(&mut current, &self.grid, &self.loop_filter, &self.segmentation, key_frame);
        }
        self.frames[slot] = current;
        if let Some(saved) = saved {
            self.probs = saved;
        }

        // The references, in libvpx's order: copies to alt-ref, then to golden, then refreshes
        match refs.copy_to_altref {
            1 => self.refs.altref = self.refs.last,
            2 => self.refs.altref = self.refs.golden,
            _ => {}
        }
        match refs.copy_to_golden {
            1 => self.refs.golden = self.refs.last,
            2 => self.refs.golden = self.refs.altref,
            _ => {}
        }
        if refs.refresh_golden {
            self.refs.golden = slot;
        }
        if refs.refresh_altref {
            self.refs.altref = slot;
        }
        if refs.refresh_last {
            self.refs.last = slot;
        }
        Ok(tag.show.then(|| Picture::from_frame(&self.frames[slot], self.width, self.height, self.scale)))
    }

    /// Starts again at a new size: new frame buffers and macroblock info.
    fn resize(&mut self, width: usize, height: usize) {
        let (cols, rows) = (width.div_ceil(16), height.div_ceil(16));
        self.width = width;
        self.height = height;
        self.frames = (0..4).map(|_| Frame::new(cols, rows)).collect();
        self.refs = Refs::default();
        self.grid = MbGrid::new(cols, rows);
        self.above = vec![[false; 9]; cols];
    }

    /// Reads the macroblocks' modes and coefficients and builds them into `current`, row by row.
    fn build(&mut self, current: &mut Frame, d: &mut BoolDecoder, partitions: &[&[u8]], setup: &FrameSetup) {
        let mut tokens: Vec<BoolDecoder> = partitions.iter().map(|p| BoolDecoder::new(p)).collect();
        let (cols, rows) = (self.grid.cols, self.grid.rows);
        self.above.iter_mut().for_each(|a| *a = [false; 9]);
        let filters = if self.version == 0 { &tables::SIXTAP_FILTERS } else { &tables::BILINEAR_FILTERS };
        let full_pixel = self.version == 3;
        let mut coeffs = [0i16; 400];
        let mut dc = [0i16; 16];
        for row in 0..rows {
            let ctx = ModeContext {
                key_frame: setup.key_frame,
                segmentation: &self.segmentation,
                probs: &self.probs,
                frame_probs: setup.frame_probs,
                sign_bias: setup.refs.sign_bias,
            };
            modes::read_row(d, &ctx, &mut self.grid, row);
            let t = &mut tokens[row % partitions.len()];
            let mut left: Context = [false; 9];
            for col in 0..cols {
                let mut mb = *self.grid.get(row, col);
                let has_y2 = mb.y_mode != modes::B_PRED && mb.y_mode != modes::SPLITMV;
                let above = &mut self.above[col];
                mb.has_coeffs = if mb.skip {
                    tokens::skip_macroblock(&mut left, above, has_y2);
                    coeffs.fill(0);
                    false
                } else {
                    let segment = if self.segmentation.enabled { usize::from(mb.segment & 3) } else { 0 };
                    tokens::read_macroblock(t, &self.probs.coeff, &mut left, above, has_y2, &setup.dequant[segment], &mut coeffs)
                };
                if has_y2 && mb.has_coeffs {
                    idct::iwht(&coeffs[384..400], &mut dc);
                    for (b, &v) in dc.iter().enumerate() {
                        coeffs[b * 16] = v;
                    }
                }
                self.grid.set_has_coeffs(row, col, mb.has_coeffs);
                let at = At { row, col, cols };
                if mb.ref_frame == modes::INTRA_FRAME {
                    predict::intra(current, &mb, &coeffs, at);
                } else {
                    let slot = match mb.ref_frame {
                        modes::GOLDEN_FRAME => self.refs.golden,
                        modes::ALTREF_FRAME => self.refs.altref,
                        _ => self.refs.last,
                    };
                    predict::inter(current, &self.frames[slot], &mb, &coeffs, at, filters, full_pixel);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny key frame: 16x16, made by hand.
    fn tiny_key_frame() -> Vec<u8> {
        // An all-zero first partition reads: no segmentation, normal filter at level 0, one partition, quantizer 0,
        // no entropy refresh, no probability updates and no skip flag, then for the macroblock B_PRED with every
        // subblock B_DC_PRED and DC chroma, and its tokens (from an empty partition) are all end of block.
        let first = [0u8; 8];
        let raw: u32 = (first.len() as u32) << 5 | 1 << 4;
        let mut data = vec![raw as u8, (raw >> 8) as u8, (raw >> 16) as u8, 0x9d, 0x01, 0x2a, 16, 0, 16, 0];
        data.extend_from_slice(&first);
        data
    }

    #[test]
    fn a_frame_too_large_to_make_is_refused_before_anything_is_made() {
        let mut data = tiny_key_frame();
        data[6..10].copy_from_slice(&[0xff, 0x3f, 0xff, 0x3f]);
        let mut dec = Decoder::new();
        assert_eq!(dec.decode(&data), Err(Vp8Error::Unsupported("frames larger than 8192 by 8192 pixels")));
        assert!(dec.decode(&tiny_key_frame()).unwrap().is_some(), "and what comes next still decodes");
    }

    #[test]
    fn a_hand_made_key_frame_decodes() {
        let mut dec = Decoder::new();
        let pic = dec.decode(&tiny_key_frame()).unwrap().unwrap();
        assert_eq!((pic.width, pic.height), (16, 16));
        // B_DC_PRED in the top-left subblock: four 127s above and four 129s left average to 128
        assert_eq!(pic.y[0], 128);
        // Chroma DC with no edges inside the frame: 128
        assert!(pic.u.iter().all(|&p| p == 128));
        assert_eq!(pic.to_rgba().len(), 16 * 16 * 4);
    }

    #[test]
    fn inter_frames_need_a_key_frame_first() {
        let mut dec = Decoder::new();
        assert_eq!(dec.decode(&[1, 0, 0, 0, 0]), Err(Vp8Error::NoKeyFrame));
        assert_eq!(dec.decode(&[]), Ok(None));
    }

    #[test]
    fn errors_read_as_sentences() {
        assert_eq!(Vp8Error::Truncated.to_string(), "The VP8 video ends in the middle of a frame.");
        assert_eq!(
            Vp8Error::Corrupt("a key frame lacks its start code").to_string(),
            "The VP8 video is damaged: a key frame lacks its start code."
        );
    }

    /// A small pseudo-random generator for damaging frames the same way each run.
    fn noise(seed: &mut u32) -> u8 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        (*seed >> 24) as u8
    }

    #[test]
    fn random_bytes_after_a_key_frame_header_never_panic() {
        let mut seed = 0x1234_5678;
        for len in [10usize, 11, 12, 16, 40, 200, 3000] {
            for _ in 0..40 {
                let mut data = tiny_key_frame();
                data.truncate(10);
                // A random size, and a first partition of a random length that fits
                let w = 1 + u16::from(noise(&mut seed)) * 2;
                let h = 1 + u16::from(noise(&mut seed));
                data[6..8].copy_from_slice(&w.to_le_bytes());
                data[8..10].copy_from_slice(&h.to_le_bytes());
                let first = usize::from(noise(&mut seed)) % (len - 9);
                let raw: u32 = (first as u32) << 5 | 1 << 4 | u32::from(noise(&mut seed) & 6);
                data[..3].copy_from_slice(&[raw as u8, (raw >> 8) as u8, (raw >> 16) as u8]);
                while data.len() < len {
                    data.push(noise(&mut seed));
                }
                let mut dec = Decoder::new();
                let _ = dec.decode(&data);
                // And inter frames of random bytes after it
                for _ in 0..3 {
                    let mut inter: Vec<u8> = (0..len).map(|_| noise(&mut seed)).collect();
                    inter[0] |= 1;
                    let _ = dec.decode(&inter);
                }
            }
        }
    }

    #[test]
    fn truncated_frames_give_errors() {
        let data = tiny_key_frame();
        let mut dec = Decoder::new();
        for n in 1..data.len() {
            assert!(dec.decode(&data[..n]).is_err(), "{n} bytes");
        }
    }
}
