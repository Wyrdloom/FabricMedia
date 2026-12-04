//! IVF files: the simple container libaom's tools and ffmpeg write AV1 (and VP8 and VP9) into. A 32-byte file header (`DKIF`, its
//! version and length, the codec's fourcc, the size, the frame rate and the frame count), then each frame as its
//! length (4 bytes), its time (8 bytes) and its data, all little-endian.

use crate::Av1Error;

/// An IVF file's header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// The codec, `AV01` for AV1.
    pub fourcc: [u8; 4],
    pub width: u16,
    pub height: u16,
    /// Frames per `rate_scale` seconds.
    pub rate: u32,
    pub rate_scale: u32,
    /// The frame count the file says it has (the frames read may differ).
    pub frame_count: u32,
}

/// One frame (for AV1, one temporal unit): when it's shown, in the file's time units, and its compressed data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    pub time: u64,
    pub data: &'a [u8],
}

/// Reads an IVF file's header and frames. A last frame cut short is left out.
pub fn read(file: &[u8]) -> Result<(Header, Vec<Frame<'_>>), Av1Error> {
    if file.len() < 32 || &file[..4] != b"DKIF" {
        return Err(Av1Error::Corrupt("this isn't an IVF file"));
    }
    let u16_at = |i: usize| u16::from_le_bytes([file[i], file[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([file[i], file[i + 1], file[i + 2], file[i + 3]]);
    let header_len = usize::from(u16_at(6)).clamp(32, file.len());
    let header = Header {
        fourcc: [file[8], file[9], file[10], file[11]],
        width: u16_at(12),
        height: u16_at(14),
        rate: u32_at(16),
        rate_scale: u32_at(20),
        frame_count: u32_at(24),
    };
    let mut frames = Vec::new();
    let mut at = header_len;
    while file.len() - at >= 12 {
        let size = u32_at(at) as usize;
        let time = u64::from(u32_at(at + 4)) | u64::from(u32_at(at + 8)) << 32;
        at += 12;
        if file.len() - at < size {
            break;
        }
        frames.push(Frame {
            time,
            data: &file[at..at + size],
        });
        at += size;
    }
    Ok((header, frames))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_read_after_the_header() {
        let mut file = b"DKIF".to_vec();
        file.extend_from_slice(&0u16.to_le_bytes());
        file.extend_from_slice(&32u16.to_le_bytes());
        file.extend_from_slice(b"AV01");
        file.extend_from_slice(&176u16.to_le_bytes());
        file.extend_from_slice(&144u16.to_le_bytes());
        file.extend_from_slice(&30u32.to_le_bytes());
        file.extend_from_slice(&1u32.to_le_bytes());
        file.extend_from_slice(&2u32.to_le_bytes());
        file.extend_from_slice(&[0; 4]);
        for (time, data) in [(0u64, &[1u8, 2, 3][..]), (1, &[4][..])] {
            file.extend_from_slice(&(data.len() as u32).to_le_bytes());
            file.extend_from_slice(&time.to_le_bytes());
            file.extend_from_slice(data);
        }
        // A third frame cut short
        file.extend_from_slice(&10u32.to_le_bytes());
        file.extend_from_slice(&2u64.to_le_bytes());
        file.push(9);
        let (header, frames) = read(&file).unwrap();
        assert_eq!(
            header,
            Header {
                fourcc: *b"AV01",
                width: 176,
                height: 144,
                rate: 30,
                rate_scale: 1,
                frame_count: 2
            }
        );
        assert_eq!(
            frames,
            vec![
                Frame {
                    time: 0,
                    data: &[1, 2, 3]
                },
                Frame {
                    time: 1,
                    data: &[4]
                }
            ]
        );
    }

    #[test]
    fn other_files_are_refused() {
        assert!(read(b"RIFF....").is_err());
        assert!(read(&[0; 40]).is_err());
    }
}
