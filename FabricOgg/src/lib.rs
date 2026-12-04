//! Ogg (RFC 3533) read into its streams' packets: each page found by its capture pattern and checked by its CRC, its
//! segments put back together into packets (a packet may run across pages), per stream, in the order they come, with
//! the granule position of the page a packet ends on. What a packet holds is its codec's (Vorbis, Opus, FLAC).

use std::fmt;

/// Why an Ogg stream couldn't be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OggError {
    /// No Ogg page at its start.
    NotOgg,
    /// A page's CRC doesn't match (it's damaged), or it's of a version this doesn't read.
    Corrupt(&'static str),
}

impl fmt::Display for OggError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OggError::NotOgg => write!(f, "This isn't an Ogg file."),
            OggError::Corrupt(what) => write!(f, "The Ogg file is damaged: {what}."),
        }
    }
}

impl std::error::Error for OggError {}

/// One packet of a stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    /// The stream's serial number.
    pub serial: u32,
    pub data: Vec<u8>,
    /// The granule position of the page the packet ends on (its codec says what it counts), when that page gives one.
    pub granule: Option<i64>,
    /// The stream's first packet, and its last.
    pub first: bool,
    pub last: bool,
}

/// The CRC Ogg pages carry (polynomial 0x04c11db7, not reflected, starting at 0).
fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let mut r = (i as u32) << 24;
            for _ in 0..8 {
                r = if r & 0x8000_0000 != 0 { (r << 1) ^ 0x04c1_1db7 } else { r << 1 };
            }
            *slot = r;
        }
        t
    });
    data.iter().fold(0u32, |crc, &b| (crc << 8) ^ table[((crc >> 24) as u8 ^ b) as usize])
}

/// One page, read at the start of `data`: its header fields, its segment lengths, and its length in all.
struct Page<'a> {
    header_type: u8,
    granule: i64,
    serial: u32,
    segments: &'a [u8],
    body: &'a [u8],
    len: usize,
}

fn page(data: &[u8]) -> Result<Option<Page<'_>>, OggError> {
    if data.len() < 27 {
        return Ok(None);
    }
    if &data[0..4] != b"OggS" {
        return Err(OggError::Corrupt("a page doesn't start where one should"));
    }
    if data[4] != 0 {
        return Err(OggError::Corrupt("a page is of a version this doesn't read"));
    }
    let count = usize::from(data[26]);
    let Some(segments) = data.get(27..27 + count) else { return Ok(None) };
    let body_len: usize = segments.iter().map(|&s| usize::from(s)).sum();
    let len = 27 + count + body_len;
    let Some(whole) = data.get(..len) else { return Ok(None) };
    let stored = u32::from_le_bytes([whole[22], whole[23], whole[24], whole[25]]);
    let mut check = whole.to_vec();
    check[22..26].fill(0);
    if crc32(&check) != stored {
        return Err(OggError::Corrupt("a page's CRC doesn't match"));
    }
    Ok(Some(Page {
        header_type: whole[5],
        granule: i64::from_le_bytes(whole[6..14].try_into().unwrap_or_default()),
        serial: u32::from_le_bytes([whole[14], whole[15], whole[16], whole[17]]),
        segments,
        body: &whole[27 + count..],
        len,
    }))
}

/// Every packet of every stream in `data`, in the order they end. A stream cut off mid-packet loses that packet.
pub fn packets(data: &[u8]) -> Result<Vec<Packet>, OggError> {
    if !data.starts_with(b"OggS") {
        return Err(OggError::NotOgg);
    }
    let mut out = Vec::new();
    // A packet not yet ended, per stream: its bytes, and whether it's the stream's first
    let mut open: std::collections::HashMap<u32, (Vec<u8>, bool)> = std::collections::HashMap::new();
    let mut at = 0;
    while let Some(p) = page(&data[at..])? {
        let bos = p.header_type & 0x02 != 0;
        let eos = p.header_type & 0x04 != 0;
        let continued = p.header_type & 0x01 != 0;
        let entry = open.entry(p.serial).or_insert_with(|| (Vec::new(), bos));
        if !continued {
            // (A page that doesn't continue a packet drops one left open)
            entry.0.clear();
        }
        let mut offset = 0;
        let ends: Vec<usize> = p.segments.iter().enumerate().filter(|(_, s)| **s < 255).map(|(i, _)| i).collect();
        for (i, &seg) in p.segments.iter().enumerate() {
            let seg = usize::from(seg);
            entry.0.extend_from_slice(&p.body[offset..offset + seg]);
            offset += seg;
            if seg < 255 {
                let last_on_page = ends.last() == Some(&i);
                let data = std::mem::take(&mut entry.0);
                out.push(Packet {
                    serial: p.serial,
                    data,
                    // (The granule position belongs to the last packet ending on the page)
                    granule: (last_on_page && p.granule != -1).then_some(p.granule),
                    first: entry.1,
                    last: eos && last_on_page,
                });
                entry.1 = false;
            }
        }
        at += p.len;
    }
    Ok(out)
}

/// The packets of the first stream whose first packet starts with `magic` (a codec's identification: `\x01vorbis`,
/// `OpusHead`, `\x7fFLAC`), in order; empty when there is none.
pub fn stream(packets: &[Packet], magic: &[u8]) -> Vec<Packet> {
    let Some(serial) = packets.iter().find(|p| p.first && p.data.starts_with(magic)).map(|p| p.serial) else { return Vec::new() };
    packets.iter().filter(|p| p.serial == serial).cloned().collect()
}

/// A FLAC stream in Ogg (its mapping: a first packet of `\x7fFLAC`, the version, the header count, `fLaC` and the
/// STREAMINFO block, then a packet per metadata block, then a packet per frame) as a native FLAC stream, for
/// `fabric_flac` to decode.
pub fn flac_stream(packets: &[Packet]) -> Option<Vec<u8>> {
    let flac = stream(packets, b"\x7fFLAC");
    let first = flac.first()?;
    // `\x7fFLAC`, two bytes of version, two of header count, then `fLaC` and STREAMINFO; each packet after is a
    // metadata block (the last flagged so, as in a native stream), then a frame
    let mut out = first.data.get(9..)?.to_vec();
    for p in &flac[1..] {
        out.extend_from_slice(&p.data);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_crc_is_oggs() {
        // (The check value of CRC-32/MPEG-2 with no final XOR and a start of 0, CRC-32/BZIP2's sibling)
        assert_eq!(crc32(b"123456789"), 0x89a1_897f);
    }

    /// A page of `packets` (each under 255 bytes) for stream `serial`, its CRC set.
    fn page_of(serial: u32, header_type: u8, granule: i64, packets: &[&[u8]]) -> Vec<u8> {
        let mut out = b"OggS\0".to_vec();
        out.push(header_type);
        out.extend_from_slice(&granule.to_le_bytes());
        out.extend_from_slice(&serial.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.push(packets.len() as u8);
        for p in packets {
            out.push(p.len() as u8);
        }
        for p in packets {
            out.extend_from_slice(p);
        }
        let crc = crc32(&out);
        out[22..26].copy_from_slice(&crc.to_le_bytes());
        out
    }

    #[test]
    fn packets_come_out_per_stream_with_their_granules_and_damage_is_found() {
        let mut data = page_of(7, 0x02, 0, &[b"\x01ident"]);
        data.extend(page_of(9, 0x02, 0, &[b"OpusHead"]));
        data.extend(page_of(7, 0x04, 480, &[b"a", b"bc"]));
        let all = packets(&data).unwrap();
        assert_eq!(all.len(), 4);
        let seven = stream(&all, b"\x01ident");
        assert_eq!(seven.iter().map(|p| p.data.clone()).collect::<Vec<_>>(), [b"\x01ident".to_vec(), b"a".to_vec(), b"bc".to_vec()]);
        assert!(seven[0].first && !seven[1].first);
        assert_eq!((seven[1].granule, seven[2].granule, seven[2].last), (None, Some(480), true));
        assert_eq!(stream(&all, b"OpusHead").len(), 1);
        data[40] ^= 1;
        assert!(matches!(packets(&data), Err(OggError::Corrupt(_))));
        assert_eq!(packets(b"RIFF"), Err(OggError::NotOgg));
    }
}
