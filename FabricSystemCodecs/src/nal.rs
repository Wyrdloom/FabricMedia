//! H.264's and HEVC's NAL units: the parameter sets their containers' setup holds (`avcC`, `hvcC`), and frames as
//! containers store them (each unit after its length) or as streams carry them (Annex B: each after a start code),
//! turned from one into the other for the decoders that take only one kind.

/// A stream's setup: how many bytes give each unit's length in its frames, and its parameter sets (HEVC's VPS, then
/// SPS and PPS; H.264's SPS, then PPS), each a whole NAL unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParameterSets {
    pub length_size: usize,
    pub sets: Vec<Vec<u8>>,
}

/// A big-endian u16 at `at`.
fn u16_at(data: &[u8], at: usize) -> Option<usize> {
    let b = data.get(at..at + 2)?;
    Some(usize::from(u16::from_be_bytes([b[0], b[1]])))
}

/// `count` units, each after its two-byte length, from `*at` on.
fn sized_units(data: &[u8], at: &mut usize, count: usize, out: &mut Vec<Vec<u8>>) -> Option<()> {
    for _ in 0..count {
        let len = u16_at(data, *at)?;
        out.push(data.get(*at + 2..*at + 2 + len)?.to_vec());
        *at += 2 + len;
    }
    Some(())
}

/// An `avcC` box's contents (AVCDecoderConfigurationRecord, as MP4's `avcC` and Matroska's `V_MPEG4/ISO/AVC` private
/// data hold it): its length size and its SPSs then PPSs.
pub fn avcc(config: &[u8]) -> Option<ParameterSets> {
    if config.first() != Some(&1) || config.len() < 7 {
        return None;
    }
    let length_size = usize::from(config[4] & 3) + 1;
    let mut sets = Vec::new();
    let mut at = 6;
    sized_units(config, &mut at, usize::from(config[5] & 0x1F), &mut sets)?;
    let pps = usize::from(*config.get(at)?);
    at += 1;
    sized_units(config, &mut at, pps, &mut sets)?;
    (length_size != 3).then_some(ParameterSets { length_size, sets })
}

/// An `hvcC` box's contents (HEVCDecoderConfigurationRecord, as MP4's `hvcC` and Matroska's `V_MPEGH/ISO/HEVC` private
/// data hold it): its length size and the units of its arrays (VPS, SPS, PPS, and any SEI), in order.
pub fn hvcc(config: &[u8]) -> Option<ParameterSets> {
    if config.first() != Some(&1) || config.len() < 23 {
        return None;
    }
    let length_size = usize::from(config[21] & 3) + 1;
    let mut sets = Vec::new();
    let mut at = 23;
    for _ in 0..config[22] {
        // (Each array: whether it's complete and its units' type, then how many)
        let count = u16_at(config, at + 1)?;
        at += 3;
        sized_units(config, &mut at, count, &mut sets)?;
    }
    (length_size != 3).then_some(ParameterSets { length_size, sets })
}

/// A frame's units, each after its length of `length_size` bytes (1, 2 or 4), when they fill it exactly.
pub fn length_prefixed(frame: &[u8], length_size: usize) -> Option<Vec<&[u8]>> {
    if !matches!(length_size, 1 | 2 | 4) {
        return None;
    }
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < frame.len() {
        let len = frame.get(at..at + length_size)?.iter().fold(0usize, |n, &b| (n << 8) | usize::from(b));
        let start = at + length_size;
        out.push(frame.get(start..start.checked_add(len)?)?);
        at = start + len;
    }
    Some(out)
}

/// A stream's units, each after a start code (`00 00 01`, or `00 00 00 01`), as Annex B carries them; what comes
/// before the first start code is left off.
pub fn annex_b(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= stream.len() {
        if stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1 {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::new();
    for (n, &(_, data)) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).map_or(stream.len(), |&(code, _)| code);
        // (A four-byte start code's leading zero, and zeros trailing a unit, aren't the unit's)
        while end > data && stream[end - 1] == 0 {
            end -= 1;
        }
        if end > data {
            out.push(&stream[data..end]);
        }
    }
    out
}

/// Whether a stream is Annex B (it starts with a start code) rather than units after their lengths.
pub fn is_annex_b(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
}

/// Units as Annex B, each after a four-byte start code.
pub fn to_annex_b<'a>(units: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    for unit in units {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(unit);
    }
    out
}

/// Units each after its four-byte length, as MP4 stores them.
pub fn to_length_prefixed<'a>(units: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    for unit in units {
        out.extend_from_slice(&(unit.len() as u32).to_be_bytes());
        out.extend_from_slice(unit);
    }
    out
}

/// An `avcC` box's contents (AVCDecoderConfigurationRecord) for an SPS and a PPS, its frames' lengths four bytes:
/// its profile, compatibility and level read from the SPS.
pub fn avc_config(sps: &[u8], pps: &[u8]) -> Vec<u8> {
    let at = |i: usize| sps.get(i).copied().unwrap_or(0);
    let mut out = vec![1, at(1), at(2), at(3), 0xFF, 0xE1];
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1);
    out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    out.extend_from_slice(pps);
    // (High profiles and above carry their chroma format and bit depths: 4:2:0, 8 bits, no SPS extensions)
    if matches!(at(1), 100 | 110 | 122 | 144) {
        out.extend_from_slice(&[0xFD, 0xF8, 0xF8, 0]);
    }
    out
}

/// An H.264 unit's type (5 bits of its first byte: 7 SPS, 8 PPS, 5 an IDR slice).
pub fn h264_type(unit: &[u8]) -> u8 {
    unit.first().map_or(0, |b| b & 0x1F)
}

/// An HEVC unit's type (6 bits of its first byte: 32 VPS, 33 SPS, 34 PPS, 16 to 21 a key frame's slices).
pub fn hevc_type(unit: &[u8]) -> u8 {
    unit.first().map_or(0, |b| (b >> 1) & 0x3F)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avcc_gives_its_parameter_sets_and_length_size() {
        // Version 1, High profile, length size 4, one SPS (3 bytes), one PPS (2 bytes)
        let config = [1, 100, 0, 30, 0xFF, 0xE1, 0, 3, 0x67, 1, 2, 1, 0, 2, 0x68, 9];
        assert_eq!(avcc(&config), Some(ParameterSets { length_size: 4, sets: vec![vec![0x67, 1, 2], vec![0x68, 9]] }));
        assert_eq!(avcc(&config[..12]), None, "cut short");
        assert_eq!(avcc(&[0; 16]), None, "not version 1");
    }

    #[test]
    fn hvcc_gives_its_arrays_units_in_order() {
        let mut config = vec![1; 21];
        config.extend([0xF3, 2]);
        // A VPS array of one unit, then an SPS array of two
        config.extend([0xA0, 0, 1, 0, 2, 0x40, 1, 0xA1, 0, 2, 0, 1, 0x42, 0, 1, 0x43]);
        let sets = hvcc(&config).unwrap();
        assert_eq!((sets.length_size, sets.sets), (4, vec![vec![0x40, 1], vec![0x42], vec![0x43]]));
        assert_eq!(hvcc(&config[..config.len() - 1]), None, "cut short");
    }

    #[test]
    fn units_go_between_lengths_and_start_codes_and_back() {
        let units: [&[u8]; 3] = [&[0x67, 1], &[0x68], &[0x65, 0, 0, 7]];
        let annex = to_annex_b(units);
        assert!(is_annex_b(&annex));
        assert_eq!(annex_b(&annex), units);
        let prefixed = to_length_prefixed(units);
        assert!(!is_annex_b(&prefixed));
        assert_eq!(length_prefixed(&prefixed, 4).unwrap(), units);
        // Three-byte start codes, trailing zeros, and something before the first
        assert_eq!(annex_b(&[9, 0, 0, 1, 0x67, 0, 0, 0, 1, 0x68, 0, 0]), [&[0x67][..], &[0x68]]);
        // Two-byte lengths; lengths that run over refuse
        assert_eq!(length_prefixed(&[0, 1, 5, 0, 2, 6, 7], 2).unwrap(), [&[5][..], &[6, 7]]);
        assert_eq!(length_prefixed(&[0, 0, 0, 9, 1], 4), None);
        assert_eq!(length_prefixed(&[1], 3), None);
        assert_eq!((h264_type(&[0x65]), hevc_type(&[0x40, 1]), hevc_type(&[0x26, 1])), (5, 32, 19));
    }

    /// An `avcC` made from an SPS and PPS reads back as them, with its profile and level from the SPS.
    #[test]
    fn avc_config_holds_its_parameter_sets() {
        let (sps, pps) = ([0x67, 0x4D, 0x40, 0x1F, 0xAB], [0x68, 0xCE]);
        let config = avc_config(&sps, &pps);
        assert_eq!(&config[..4], [1, 0x4D, 0x40, 0x1F]);
        assert_eq!(avcc(&config), Some(ParameterSets { length_size: 4, sets: vec![sps.to_vec(), pps.to_vec()] }));
        let high = avc_config(&[0x67, 100, 0, 40], &pps);
        assert_eq!(&high[high.len() - 4..], [0xFD, 0xF8, 0xF8, 0]);
        assert_eq!(avcc(&high).unwrap().sets.len(), 2);
    }

    /// Damaged setups and frames refuse rather than panic, whatever their bytes.
    #[test]
    fn damaged_bytes_never_panic() {
        let mut seed = 0x2545_f491_u32;
        for _ in 0..20_000 {
            let len = (seed % 40) as usize;
            let bytes: Vec<u8> = (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    (seed >> 3) as u8 & if seed & 1 == 0 { 0x03 } else { 0xFF }
                })
                .collect();
            let _ = (avcc(&bytes), hvcc(&bytes), annex_b(&bytes), length_prefixed(&bytes, 1), length_prefixed(&bytes, 2), length_prefixed(&bytes, 4));
        }
    }
}
