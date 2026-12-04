//! Opus packets (RFC 6716 section 3): the TOC byte (mode, bandwidth, frame size, stereo) and how its frames are
//! packed (code 0: one frame; 1: two of the same size; 2: two of different sizes; 3: up to 48, the same size or
//! each given, with optional padding). Self-delimited packets (every stream but the last in a multistream packet)
//! also give the last frame's size. With RFC 8251's fix to reading the padding length.

use crate::OpusError;

/// Which codec a packet's frames use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Silk,
    Hybrid,
    Celt,
}

/// The audio bandwidth a packet is coded at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Bandwidth {
    /// 4 kHz
    Narrow,
    /// 6 kHz
    Medium,
    /// 8 kHz
    Wide,
    /// 12 kHz
    SuperWide,
    /// 20 kHz
    Full,
}

/// What a packet's first byte says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Toc {
    pub mode: Mode,
    pub bandwidth: Bandwidth,
    /// Samples per frame at 48 kHz (120 to 2880).
    pub frame_size: usize,
    pub stereo: bool,
}

impl Toc {
    pub fn parse(toc: u8) -> Toc {
        let config = toc >> 3;
        let (mode, bandwidth, frame_size) = if toc & 0x80 != 0 {
            let bw = match (toc >> 5) & 3 {
                0 => Bandwidth::Narrow,
                1 => Bandwidth::Wide,
                2 => Bandwidth::SuperWide,
                _ => Bandwidth::Full,
            };
            (Mode::Celt, bw, 120 << ((toc >> 3) & 3))
        } else if toc & 0x60 == 0x60 {
            let bw = if toc & 0x10 != 0 { Bandwidth::Full } else { Bandwidth::SuperWide };
            (Mode::Hybrid, bw, if toc & 0x08 != 0 { 960 } else { 480 })
        } else {
            let bw = match (toc >> 5) & 3 {
                0 => Bandwidth::Narrow,
                1 => Bandwidth::Medium,
                _ => Bandwidth::Wide,
            };
            let size = match config & 3 {
                0 => 480,
                1 => 960,
                2 => 1920,
                _ => 2880,
            };
            (Mode::Silk, bw, size)
        };
        Toc { mode, bandwidth, frame_size, stereo: toc & 0x04 != 0 }
    }
}

/// A packet's frames, as ranges of the packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub toc: Toc,
    pub frames: Vec<std::ops::Range<usize>>,
    /// The bytes the packet took (all of it, unless self-delimited).
    pub len: usize,
}

/// A frame size: one byte below 252, otherwise two.
fn parse_size(data: &[u8]) -> Option<(usize, usize)> {
    let b0 = usize::from(*data.first()?);
    if b0 < 252 {
        Some((b0, 1))
    } else {
        Some((4 * usize::from(*data.get(1)?) + b0, 2))
    }
}

/// Splits `data` into its frames. A self-delimited packet gives the last frame's size too.
pub fn parse(data: &[u8], self_delimited: bool) -> Result<Packet, OpusError> {
    let bad = OpusError::InvalidPacket;
    let toc_byte = *data.first().ok_or(bad.clone())?;
    let toc = Toc::parse(toc_byte);
    let mut pos = 1usize;
    let mut len = data.len() as isize - 1;
    let mut sizes: Vec<usize> = Vec::new();
    let count;
    let mut cbr = false;
    let mut last_size: isize = len;
    match toc_byte & 3 {
        0 => count = 1,
        1 => {
            count = 2;
            cbr = true;
            if !self_delimited {
                if len & 1 != 0 {
                    return Err(bad);
                }
                last_size = len / 2;
                sizes.push(last_size as usize);
            }
        }
        2 => {
            count = 2;
            let (size, bytes) = parse_size(&data[pos..]).ok_or(bad.clone())?;
            len -= bytes as isize;
            if size as isize > len {
                return Err(bad);
            }
            pos += bytes;
            sizes.push(size);
            last_size = len - size as isize;
        }
        _ => {
            if len < 1 {
                return Err(bad);
            }
            let ch = data[pos];
            pos += 1;
            count = usize::from(ch & 0x3F);
            if count == 0 || toc.frame_size * count > 5760 {
                return Err(bad);
            }
            len -= 1;
            if ch & 0x40 != 0 {
                loop {
                    if len <= 0 {
                        return Err(bad);
                    }
                    let p = data[pos];
                    pos += 1;
                    len -= 1;
                    len -= if p == 255 { 254 } else { isize::from(p) };
                    if p != 255 {
                        break;
                    }
                }
            }
            if len < 0 {
                return Err(bad);
            }
            cbr = ch & 0x80 == 0;
            if !cbr {
                last_size = len;
                for _ in 0..count - 1 {
                    let (size, bytes) = parse_size(data.get(pos..).unwrap_or(&[])).ok_or(bad.clone())?;
                    len -= bytes as isize;
                    if size as isize > len {
                        return Err(bad);
                    }
                    pos += bytes;
                    sizes.push(size);
                    last_size -= (bytes + size) as isize;
                }
                if last_size < 0 {
                    return Err(bad);
                }
            } else if !self_delimited {
                last_size = len / count as isize;
                if last_size * count as isize != len {
                    return Err(bad);
                }
                for _ in 0..count - 1 {
                    sizes.push(last_size as usize);
                }
            }
        }
    }
    if self_delimited {
        let (size, bytes) = parse_size(data.get(pos..).unwrap_or(&[])).ok_or(bad.clone())?;
        len -= bytes as isize;
        if size as isize > len {
            return Err(bad);
        }
        pos += bytes;
        if cbr {
            if (size * count) as isize > len {
                return Err(bad);
            }
            sizes = vec![size; count];
        } else {
            if size as isize > last_size {
                return Err(bad);
            }
            sizes.push(size);
        }
    } else {
        if last_size > 1275 {
            return Err(bad);
        }
        sizes.push(last_size as usize);
    }
    let mut frames = Vec::with_capacity(count);
    for &size in sizes.iter().take(count) {
        if size > 1275 || pos + size > data.len() {
            return Err(bad);
        }
        frames.push(pos..pos + size);
        pos += size;
    }
    if frames.len() != count {
        return Err(bad);
    }
    // (padding, when there is any, follows the frames: a self-delimited packet ends where its last frame does)
    let used = if self_delimited { pos } else { data.len() };
    Ok(Packet { toc, frames, len: used })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_toc_says_mode_bandwidth_size_and_channels() {
        // config 0: SILK NB 10 ms; 12: hybrid SWB 10 ms; 15: hybrid FB 20 ms; 16: CELT NB 2.5 ms; 31: CELT FB 20 ms
        assert_eq!(Toc::parse(0 << 3), Toc { mode: Mode::Silk, bandwidth: Bandwidth::Narrow, frame_size: 480, stereo: false });
        assert_eq!(Toc::parse((11 << 3) | 4), Toc { mode: Mode::Silk, bandwidth: Bandwidth::Wide, frame_size: 2880, stereo: true });
        assert_eq!(Toc::parse(12 << 3), Toc { mode: Mode::Hybrid, bandwidth: Bandwidth::SuperWide, frame_size: 480, stereo: false });
        assert_eq!(Toc::parse(15 << 3), Toc { mode: Mode::Hybrid, bandwidth: Bandwidth::Full, frame_size: 960, stereo: false });
        assert_eq!(Toc::parse(16 << 3), Toc { mode: Mode::Celt, bandwidth: Bandwidth::Narrow, frame_size: 120, stereo: false });
        assert_eq!(Toc::parse(31 << 3), Toc { mode: Mode::Celt, bandwidth: Bandwidth::Full, frame_size: 960, stereo: false });
        assert_eq!(Toc::parse(20 << 3).bandwidth, Bandwidth::Wide);
    }

    #[test]
    fn code_0_is_one_frame() {
        let p = parse(&[0xF8, 1, 2, 3], false).unwrap();
        assert_eq!(p.frames, vec![1..4]);
        // an empty frame too
        assert_eq!(parse(&[0xF8], false).unwrap().frames, vec![1..1]);
    }

    #[test]
    fn code_1_is_two_equal_frames() {
        let p = parse(&[0xF9, 1, 2, 3, 4], false).unwrap();
        assert_eq!(p.frames, vec![1..3, 3..5]);
        assert_eq!(parse(&[0xF9, 1, 2, 3], false), Err(OpusError::InvalidPacket));
    }

    #[test]
    fn code_2_gives_the_first_size() {
        let p = parse(&[0xFA, 1, 9, 7, 7], false).unwrap();
        assert_eq!(p.frames, vec![2..3, 3..5]);
        // a two-byte size: 252 + 4 * 1 = 256
        let mut data = vec![0xFA, 252, 1];
        data.extend(std::iter::repeat_n(0, 300));
        let p = parse(&data, false).unwrap();
        assert_eq!(p.frames, vec![3..259, 259..303]);
        // a size past the end
        assert_eq!(parse(&[0xFA, 5, 1], false), Err(OpusError::InvalidPacket));
    }

    #[test]
    fn code_3_packs_many_frames_with_padding() {
        // CBR, 3 frames of 2 bytes, padding of 3 (the byte 3, then 3 bytes)
        let p = parse(&[0xFB, 0x43, 3, 1, 1, 2, 2, 3, 3, 0, 0, 0], false).unwrap();
        assert_eq!(p.frames, vec![3..5, 5..7, 7..9]);
        // VBR, 2 frames: sizes 1 then the rest
        let p = parse(&[0xFB, 0x82, 1, 9, 8, 8], false).unwrap();
        assert_eq!(p.frames, vec![3..4, 4..6]);
        // padding of 254 + 1 bytes (255 then 1)
        let mut data = vec![0xFB, 0x41, 255, 1, 7];
        data.extend(std::iter::repeat_n(0, 255));
        assert_eq!(parse(&data, false).unwrap().frames, vec![4..5]);
        // no frames, too many (more than 120 ms), or CBR that doesn't divide
        assert_eq!(parse(&[0xFB, 0x00], false), Err(OpusError::InvalidPacket));
        assert_eq!(parse(&[0xFB, 49], false), Err(OpusError::InvalidPacket));
        assert_eq!(parse(&[0xFB, 0x02, 1, 2, 3], false), Err(OpusError::InvalidPacket));
        // padding longer than the packet
        assert_eq!(parse(&[0xFB, 0x41, 200, 1], false), Err(OpusError::InvalidPacket));
    }

    #[test]
    fn bad_packets_are_refused() {
        assert_eq!(parse(&[], false), Err(OpusError::InvalidPacket));
        // a frame over 1275 bytes
        let mut data = vec![0xF8];
        data.extend(std::iter::repeat_n(0, 1276));
        assert_eq!(parse(&data, false), Err(OpusError::InvalidPacket));
        // code 3 with no count byte
        assert_eq!(parse(&[0xFB], false), Err(OpusError::InvalidPacket));
    }

    #[test]
    fn self_delimited_packets_give_the_last_size() {
        // code 0, size 2, then two bytes, then the next stream's packet
        let p = parse(&[0xF8, 2, 5, 6, 0xF8, 1], true).unwrap();
        assert_eq!(p.frames, vec![2..4]);
        assert_eq!(p.len, 4);
        // code 1 (CBR): the size applies to both frames
        let p = parse(&[0xF9, 1, 5, 6, 0xFF], true).unwrap();
        assert_eq!(p.frames, vec![2..3, 3..4]);
        assert_eq!(p.len, 4);
        assert_eq!(parse(&[0xF8, 9, 1], true), Err(OpusError::InvalidPacket));
    }

    #[test]
    fn random_bytes_never_panic() {
        let mut seed = 1u32;
        for _ in 0..20000 {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            let len = (seed >> 24) as usize % 12;
            let data: Vec<u8> = (0..len).map(|i| (seed.rotate_left(i as u32 * 5) >> 3) as u8).collect();
            if let Ok(p) = parse(&data, seed & 1 == 0) {
                assert!(p.frames.iter().all(|f| f.end <= data.len()));
            }
        }
    }
}
