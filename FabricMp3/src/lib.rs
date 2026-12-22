//! MPEG-1, 2 and 2.5 audio, Layers I, II and III (MP3), decoded to `f32` samples: a port of minimp3
//! (<https://github.com/lieff/minimp3>, public domain under CC0 1.0) to safe Rust, its scalar path, with frames found
//! and checked as it finds them, the bit reservoir, joint stereo (mid/side and intensity), and the polyphase
//! synthesis. [`decode`] reads a whole file: an ID3v2 tag skipped, and a LAME/Xing header's encoder delay and padding
//! used to drop what the encoder added, as players do.

mod tables;

use std::fmt;
use tables::*;

/// Why an MP3 stream couldn't be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mp3Error {
    /// No MPEG audio frame was found.
    NotMp3,
    /// It decodes to more sound than is held at once.
    TooLong,
}

impl fmt::Display for Mp3Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Mp3Error::NotMp3 => write!(f, "No MPEG audio frames were found in this file."),
            Mp3Error::TooLong => write!(f, "The MP3 file is too long to decode whole."),
        }
    }
}

impl std::error::Error for Mp3Error {}

/// The most samples (all channels) one frame decodes to.
pub const MAX_SAMPLES_PER_FRAME: usize = 1152 * 2;

const MAX_FREE_FORMAT_FRAME_SIZE: usize = 2304;
const MAX_FRAME_SYNC_MATCHES: usize = 10;
const MAX_L3_FRAME_PAYLOAD_BYTES: usize = MAX_FREE_FORMAT_FRAME_SIZE;
const MAX_BITRESERVOIR_BYTES: usize = 511;
const SHORT_BLOCK_TYPE: u8 = 2;
const STOP_BLOCK_TYPE: u8 = 3;
const MODE_MONO: u8 = 3;
const MODE_JOINT_STEREO: u8 = 1;
const HDR_SIZE: usize = 4;
const BITS_DEQUANTIZER_OUT: i32 = -1;
const MAX_SCF: i32 = 255 + BITS_DEQUANTIZER_OUT * 4 - 210;
const MAX_SCFI: i32 = (MAX_SCF + 3) & !3;

// The frame header's fields
fn is_mono(h: &[u8]) -> bool {
    h[3] & 0xC0 == 0xC0
}
fn is_ms_stereo(h: &[u8]) -> bool {
    h[3] & 0xE0 == 0x60
}
fn is_free_format(h: &[u8]) -> bool {
    h[2] & 0xF0 == 0
}
fn is_crc(h: &[u8]) -> bool {
    h[1] & 1 == 0
}
fn test_padding(h: &[u8]) -> bool {
    h[2] & 0x2 != 0
}
fn test_mpeg1(h: &[u8]) -> bool {
    h[1] & 0x8 != 0
}
fn test_not_mpeg25(h: &[u8]) -> bool {
    h[1] & 0x10 != 0
}
fn test_i_stereo(h: &[u8]) -> bool {
    h[3] & 0x10 != 0
}
fn test_ms_stereo(h: &[u8]) -> bool {
    h[3] & 0x20 != 0
}
fn stereo_mode(h: &[u8]) -> u8 {
    (h[3] >> 6) & 3
}
fn stereo_mode_ext(h: &[u8]) -> u8 {
    (h[3] >> 4) & 3
}
fn layer_bits(h: &[u8]) -> u8 {
    (h[1] >> 1) & 3
}
fn bitrate_index(h: &[u8]) -> u8 {
    h[2] >> 4
}
fn sample_rate_index(h: &[u8]) -> u8 {
    (h[2] >> 2) & 3
}
fn my_sample_rate(h: &[u8]) -> u8 {
    sample_rate_index(h) + (((h[1] >> 3) & 1) + ((h[1] >> 4) & 1)) * 3
}
fn is_frame_576(h: &[u8]) -> bool {
    h[1] & 14 == 2
}
fn is_layer_1(h: &[u8]) -> bool {
    h[1] & 6 == 6
}

fn hdr_valid(h: &[u8]) -> bool {
    h.len() >= HDR_SIZE && h[0] == 0xff && ((h[1] & 0xF0) == 0xf0 || (h[1] & 0xFE) == 0xe2) && layer_bits(h) != 0 && bitrate_index(h) != 15 && sample_rate_index(h) != 3
}

fn hdr_compare(h1: &[u8], h2: &[u8]) -> bool {
    hdr_valid(h2) && ((h1[1] ^ h2[1]) & 0xFE) == 0 && ((h1[2] ^ h2[2]) & 0x0C) == 0 && is_free_format(h1) == is_free_format(h2)
}

fn bitrate_kbps(h: &[u8]) -> u32 {
    2 * u32::from(HALFRATE[usize::from(test_mpeg1(h))][usize::from(layer_bits(h) - 1)][usize::from(bitrate_index(h))])
}

fn sample_rate_hz(h: &[u8]) -> u32 {
    const HZ: [u32; 3] = [44100, 48000, 32000];
    HZ[usize::from(sample_rate_index(h))] >> u32::from(!test_mpeg1(h)) >> u32::from(!test_not_mpeg25(h))
}

/// Samples per channel in one frame.
fn frame_samples(h: &[u8]) -> usize {
    if is_layer_1(h) { 384 } else { 1152 >> usize::from(is_frame_576(h)) }
}

/// A frame's length in bytes, its header included and its padding slot not.
fn frame_bytes(h: &[u8], free_format_size: usize) -> usize {
    let mut bytes = frame_samples(h) * bitrate_kbps(h) as usize * 125 / sample_rate_hz(h) as usize;
    if is_layer_1(h) {
        bytes &= !3;
    }
    if bytes != 0 { bytes } else { free_format_size }
}

fn padding(h: &[u8]) -> usize {
    if test_padding(h) {
        if is_layer_1(h) { 4 } else { 1 }
    } else {
        0
    }
}

/// A bit reader that reads zeros past its end, as minimp3's does.
struct Bits<'a> {
    buf: &'a [u8],
    pos: usize,
    limit: usize,
}

impl<'a> Bits<'a> {
    fn new(buf: &'a [u8], bytes: usize) -> Self {
        Bits { buf, pos: 0, limit: bytes * 8 }
    }

    fn byte(&self, at: usize) -> u32 {
        u32::from(self.buf.get(at).copied().unwrap_or(0))
    }

    fn get(&mut self, n: u32) -> u32 {
        let s = (self.pos & 7) as u32;
        let mut shl = n as i32 + s as i32;
        let mut p = self.pos >> 3;
        self.pos += n as usize;
        if self.pos > self.limit {
            return 0;
        }
        let mut next = self.byte(p) & (255 >> s);
        p += 1;
        let mut cache = 0u32;
        loop {
            shl -= 8;
            if shl <= 0 {
                break;
            }
            cache |= next << shl;
            next = self.byte(p);
            p += 1;
        }
        cache | (next >> -shl)
    }
}

/// Layers I and II: what each subband was given.
struct ScaleInfo {
    scf: [f32; 3 * 64],
    total_bands: usize,
    stereo_bands: usize,
    bitalloc: [u8; 64],
    scfcod: [u8; 64],
}

#[derive(Clone, Copy)]
struct SubbandAlloc {
    tab_offset: usize,
    code_tab_width: u32,
    band_count: usize,
}

const fn alloc(tab_offset: usize, code_tab_width: u32, band_count: usize) -> SubbandAlloc {
    SubbandAlloc { tab_offset, code_tab_width, band_count }
}

/// Layer III: one granule of one channel's side information.
#[derive(Clone, Copy)]
struct GranuleInfo {
    sfbtab: &'static [u8],
    part_23_length: u16,
    big_values: u16,
    scalefac_compress: u16,
    global_gain: u8,
    block_type: u8,
    mixed_block_flag: u8,
    n_long_sfb: u8,
    n_short_sfb: u8,
    table_select: [u8; 3],
    region_count: [u8; 3],
    subblock_gain: [u8; 3],
    preflag: u8,
    scalefac_scale: u8,
    count1_table: u8,
    scfsi: u8,
}

impl Default for GranuleInfo {
    fn default() -> Self {
        GranuleInfo {
            sfbtab: &SCF_LONG[0],
            part_23_length: 0,
            big_values: 0,
            scalefac_compress: 0,
            global_gain: 0,
            block_type: 0,
            mixed_block_flag: 0,
            n_long_sfb: 0,
            n_short_sfb: 0,
            table_select: [0; 3],
            region_count: [0; 3],
            subblock_gain: [0; 3],
            preflag: 0,
            scalefac_scale: 0,
            count1_table: 0,
            scfsi: 0,
        }
    }
}

/// What one frame's decoding works in.
struct Scratch {
    maindata: Vec<u8>,
    maindata_len: usize,
    pos: usize,
    gr_info: [GranuleInfo; 4],
    grbuf: Vec<f32>,
    scf: [f32; 40],
    syn: Vec<f32>,
    ist_pos: [[u8; 39]; 2],
}

impl Scratch {
    fn new() -> Self {
        Scratch {
            // (Room past the end for the Huffman reader's look-ahead)
            maindata: vec![0; MAX_BITRESERVOIR_BYTES + MAX_L3_FRAME_PAYLOAD_BYTES + 8],
            maindata_len: 0,
            pos: 0,
            gr_info: [GranuleInfo::default(); 4],
            grbuf: vec![0.0; 2 * 576],
            scf: [0.0; 40],
            syn: vec![0.0; (18 + 15) * 2 * 32],
            ist_pos: [[0; 39]; 2],
        }
    }
}

/// What a frame was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameInfo {
    /// Bytes used (or to skip), from the start of what was given.
    pub frame_bytes: usize,
    /// Where the frame started in what was given.
    pub frame_offset: usize,
    pub channels: u16,
    pub hz: u32,
    pub layer: u8,
    pub bitrate_kbps: u32,
}

/// A decoder, which keeps what runs from one frame to the next.
pub struct Decoder {
    mdct_overlap: Vec<f32>,
    qmf_state: [f32; 15 * 2 * 32],
    reserv: usize,
    free_format_bytes: usize,
    header: [u8; 4],
    reserv_buf: [u8; MAX_BITRESERVOIR_BYTES],
    scratch: Scratch,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Self {
        Decoder { mdct_overlap: vec![0.0; 2 * 9 * 32], qmf_state: [0.0; 15 * 2 * 32], reserv: 0, free_format_bytes: 0, header: [0; 4], reserv_buf: [0; MAX_BITRESERVOIR_BYTES], scratch: Scratch::new() }
    }

    fn reset(&mut self) {
        self.mdct_overlap.fill(0.0);
        self.qmf_state = [0.0; 15 * 2 * 32];
        self.reserv = 0;
        self.free_format_bytes = 0;
        self.header = [0; 4];
        self.reserv_buf = [0; MAX_BITRESERVOIR_BYTES];
    }

    /// Decodes the next frame in `mp3` (skipping anything before it) into `pcm` (interleaved, from -1 to 1).
    /// Returns the samples per channel it made (0 when there was no whole frame, or it couldn't be decoded) and what
    /// the frame was; `frame_bytes` is always how far to move on.
    pub fn decode_frame(&mut self, mp3: &[u8], pcm: &mut [f32; MAX_SAMPLES_PER_FRAME]) -> (usize, FrameInfo) {
        let mut info = FrameInfo::default();
        let mp3_bytes = mp3.len();
        let mut i = 0;
        let mut frame_size = 0;
        self.scratch.ist_pos = [[0; 39]; 2];
        if mp3_bytes > 4 && self.header[0] == 0xff && hdr_compare(&self.header, mp3) {
            frame_size = frame_bytes(mp3, self.free_format_bytes) + padding(mp3);
            if frame_size != mp3_bytes && (frame_size + HDR_SIZE > mp3_bytes || !hdr_compare(mp3, &mp3[frame_size..])) {
                frame_size = 0;
            }
        }
        if frame_size == 0 {
            self.reset();
            let (at, size) = find_frame(mp3, &mut self.free_format_bytes);
            i = at;
            frame_size = size;
            if frame_size == 0 || i + frame_size > mp3_bytes {
                info.frame_bytes = i;
                return (0, info);
            }
        }
        let hdr = &mp3[i..i + frame_size];
        self.header.copy_from_slice(&hdr[..4]);
        info.frame_bytes = i + frame_size;
        info.frame_offset = i;
        info.channels = if is_mono(hdr) { 1 } else { 2 };
        info.hz = sample_rate_hz(hdr);
        info.layer = 4 - layer_bits(hdr);
        info.bitrate_kbps = bitrate_kbps(hdr);
        let nch = usize::from(info.channels);
        let body = &hdr[HDR_SIZE..];
        let mut bs = Bits::new(body, frame_size - HDR_SIZE);
        if is_crc(hdr) {
            bs.get(16);
        }
        let mut success = true;
        if info.layer == 3 {
            let Some(main_data_begin) = read_side_info(&mut bs, &mut self.scratch.gr_info, hdr) else {
                self.header[0] = 0;
                return (0, info);
            };
            if bs.pos > bs.limit {
                self.header[0] = 0;
                return (0, info);
            }
            success = self.restore_reservoir(&bs, main_data_begin);
            if success {
                let granules = if test_mpeg1(hdr) { 2 } else { 1 };
                for igr in 0..granules {
                    self.scratch.grbuf.fill(0.0);
                    self.l3_decode(igr * nch, nch);
                    let out = &mut pcm[igr * 576 * nch..];
                    synth_granule(&mut self.qmf_state, &mut self.scratch.grbuf, 18, nch, out, &mut self.scratch.syn);
                }
            }
            self.save_reservoir();
        } else {
            let mut sci = ScaleInfo { scf: [0.0; 192], total_bands: 0, stereo_bands: 0, bitalloc: [0; 64], scfcod: [0; 64] };
            l12_read_scale_info(hdr, &mut bs, &mut sci);
            self.scratch.grbuf.fill(0.0);
            let mut at = 0;
            let mut out = 0;
            for igr in 0..3 {
                at += l12_dequantize_granule(&mut self.scratch.grbuf, at, &mut bs, &sci, usize::from(info.layer | 1));
                if at == 12 {
                    at = 0;
                    l12_apply_scf_384(&sci, igr, &mut self.scratch.grbuf);
                    synth_granule(&mut self.qmf_state, &mut self.scratch.grbuf, 12, nch, &mut pcm[out..], &mut self.scratch.syn);
                    self.scratch.grbuf.fill(0.0);
                    out += 384 * nch;
                }
                if bs.pos > bs.limit {
                    self.header[0] = 0;
                    return (0, info);
                }
            }
        }
        (if success { frame_samples(&self.header) } else { 0 }, info)
    }

    fn restore_reservoir(&mut self, bs: &Bits, main_data_begin: usize) -> bool {
        let frame_bytes = (bs.limit.saturating_sub(bs.pos)) / 8;
        let have = self.reserv.min(main_data_begin);
        let s = &mut self.scratch;
        s.maindata[..have].copy_from_slice(&self.reserv_buf[self.reserv - have..self.reserv]);
        let from = bs.pos / 8;
        let take = frame_bytes.min(bs.buf.len().saturating_sub(from)).min(MAX_L3_FRAME_PAYLOAD_BYTES);
        s.maindata[have..have + take].copy_from_slice(&bs.buf[from..from + take]);
        s.maindata[have + take..].fill(0);
        s.maindata_len = have + take;
        s.pos = 0;
        self.reserv >= main_data_begin
    }

    fn save_reservoir(&mut self) {
        let s = &self.scratch;
        let mut pos = s.pos.div_ceil(8);
        let mut remains = s.maindata_len.saturating_sub(pos);
        if remains > MAX_BITRESERVOIR_BYTES {
            pos += remains - MAX_BITRESERVOIR_BYTES;
            remains = MAX_BITRESERVOIR_BYTES;
        }
        if remains > 0 && pos < s.maindata_len {
            self.reserv_buf[..remains].copy_from_slice(&s.maindata[pos..pos + remains]);
        }
        self.reserv = if pos < s.maindata_len { remains } else { 0 };
    }

    /// One granule of Layer III, for every channel: scale factors and Huffman, stereo, reordering, antialiasing and
    /// the inverse MDCT.
    fn l3_decode(&mut self, first: usize, nch: usize) {
        let header = self.header;
        let s = &mut self.scratch;
        for ch in 0..nch {
            let gr = s.gr_info[first + ch];
            let limit = s.pos + usize::from(gr.part_23_length);
            let mut bs = Bits { buf: &s.maindata, pos: s.pos, limit: s.maindata_len * 8 };
            decode_scalefactors(&header, &mut s.ist_pos[ch], &mut bs, &gr, &mut s.scf, ch);
            let base = ch * 576;
            huffman(&mut s.grbuf[base..base + 576], &mut bs, &gr, &s.scf, limit);
            s.pos = limit;
        }
        if test_i_stereo(&header) {
            let (g0, g1) = (s.gr_info[first], s.gr_info[(first + 1).min(3)]);
            intensity_stereo(&mut s.grbuf, &mut s.ist_pos[1], &g0, &g1, &header);
        } else if is_ms_stereo(&header) {
            midside_stereo(&mut s.grbuf, 0, 576);
        }
        for ch in 0..nch {
            let gr = s.gr_info[first + ch];
            let mut aa_bands: i32 = 31;
            let n_long_bands = (if gr.mixed_block_flag != 0 { 2 } else { 0 }) << usize::from(my_sample_rate(&header) == 2);
            let base = ch * 576;
            if gr.n_short_sfb != 0 {
                aa_bands = n_long_bands as i32 - 1;
                reorder(&mut s.grbuf[base + n_long_bands * 18..base + 576], &mut s.syn, &gr.sfbtab[usize::from(gr.n_long_sfb)..]);
            }
            antialias(&mut s.grbuf[base..base + 576], aa_bands);
            imdct_gr(&mut s.grbuf[base..base + 576], &mut self.mdct_overlap[ch * 288..ch * 288 + 288], gr.block_type, n_long_bands);
            change_sign(&mut s.grbuf[base..base + 576]);
        }
    }
}

/// Whether the headers after the one at `h` (the same kind, one after another) agree with it.
fn match_frame(h: &[u8], frame_size: usize) -> bool {
    let mp3_bytes = h.len();
    let mut i = 0;
    for nmatch in 0..MAX_FRAME_SYNC_MATCHES {
        i += frame_bytes(&h[i..], frame_size) + padding(&h[i..]);
        if i + HDR_SIZE > mp3_bytes {
            return nmatch > 0;
        }
        let rest = &h[i..];
        if rest[..4] == [0; 4] || (rest.len() == 128 && rest.starts_with(b"TAG")) {
            return nmatch > 0;
        }
        if !hdr_compare(h, rest) {
            return false;
        }
    }
    true
}

/// Where the first real frame is in `mp3`, and its length with its padding (0 when there is none).
fn find_frame(mp3: &[u8], free_format_bytes: &mut usize) -> (usize, usize) {
    let mp3_bytes = mp3.len();
    let mut i = 0;
    while i + HDR_SIZE < mp3_bytes {
        let h = &mp3[i..];
        if hdr_valid(h) {
            let mut fb = frame_bytes(h, *free_format_bytes);
            let mut frame_and_padding = fb + padding(h);
            let mut k = HDR_SIZE;
            while fb == 0 && k < MAX_FREE_FORMAT_FRAME_SIZE && i + 2 * k < mp3_bytes - HDR_SIZE {
                if hdr_compare(h, &h[k..]) {
                    let this = k - padding(h);
                    let next = this + padding(&h[k..]);
                    if i + k + next + HDR_SIZE > mp3_bytes || !hdr_compare(h, &h[k + next..]) {
                        k += 1;
                        continue;
                    }
                    frame_and_padding = k;
                    fb = this;
                    *free_format_bytes = this;
                }
                k += 1;
            }
            if (fb != 0 && i + frame_and_padding <= mp3_bytes && match_frame(h, fb)) || (i == 0 && frame_and_padding == mp3_bytes) {
                return (i, frame_and_padding);
            }
            *free_format_bytes = 0;
        }
        i += 1;
    }
    (mp3_bytes, 0)
}

fn l12_subband_alloc_table(hdr: &[u8], sci: &mut ScaleInfo) -> &'static [SubbandAlloc] {
    const L1: [SubbandAlloc; 1] = [alloc(76, 4, 32)];
    const L2M2: [SubbandAlloc; 3] = [alloc(60, 4, 4), alloc(44, 3, 7), alloc(44, 2, 19)];
    const L2M1: [SubbandAlloc; 4] = [alloc(0, 4, 3), alloc(16, 4, 8), alloc(32, 3, 12), alloc(40, 2, 7)];
    const L2M1_LOWRATE: [SubbandAlloc; 2] = [alloc(44, 4, 2), alloc(44, 3, 10)];
    let mode = stereo_mode(hdr);
    let stereo_bands = if mode == MODE_MONO {
        0
    } else if mode == MODE_JOINT_STEREO {
        (usize::from(stereo_mode_ext(hdr)) << 2) + 4
    } else {
        32
    };
    let (table, nbands): (&'static [SubbandAlloc], usize) = if is_layer_1(hdr) {
        (&L1, 32)
    } else if !test_mpeg1(hdr) {
        (&L2M2, 30)
    } else {
        let sr = sample_rate_index(hdr);
        let mut kbps = bitrate_kbps(hdr) >> u32::from(mode != MODE_MONO);
        if kbps == 0 {
            kbps = 192;
        }
        if kbps < 56 {
            (&L2M1_LOWRATE, if sr == 2 { 12 } else { 8 })
        } else if kbps >= 96 && sr != 1 {
            (&L2M1, 30)
        } else {
            (&L2M1, 27)
        }
    };
    sci.total_bands = nbands;
    sci.stereo_bands = stereo_bands.min(nbands);
    table
}

fn l12_read_scalefactors(bs: &mut Bits, sci: &mut ScaleInfo, bands: usize) {
    const DQ: [f32; 3] = [9.536_743e-7, 7.569_318e-7, 6.007_772e-7];
    const DIV: [f32; 18] = [3.0, 7.0, 15.0, 31.0, 63.0, 127.0, 255.0, 511.0, 1023.0, 2047.0, 4095.0, 8191.0, 16383.0, 32767.0, 65535.0, 3.0, 5.0, 9.0];
    let mut out = 0;
    for i in 0..bands {
        let mut s = 0.0f32;
        let ba = usize::from(sci.bitalloc[i]);
        let mask = if ba != 0 { 4 + ((19 >> sci.scfcod[i]) & 3) } else { 0 };
        let mut m = 4;
        while m != 0 {
            if mask & m != 0 {
                let b = bs.get(6) as usize;
                s = DQ[b % 3] / DIV[ba.saturating_sub(2).min(17)] * (1i32 << 21 >> (b / 3)) as f32;
            }
            sci.scf[out] = s;
            out += 1;
            m >>= 1;
        }
    }
}

fn l12_read_scale_info(hdr: &[u8], bs: &mut Bits, sci: &mut ScaleInfo) {
    let allocs = l12_subband_alloc_table(hdr, sci);
    let mut next = 0;
    let mut k = 0;
    let mut ba_bits = 0;
    let mut tab = 0;
    for i in 0..sci.total_bands {
        if i == k
            && let Some(a) = allocs.get(next)
        {
            k += a.band_count;
            ba_bits = a.code_tab_width;
            tab = a.tab_offset;
            next += 1;
        }
        let mut ba = BITALLOC_CODE_TAB[(tab + bs.get(ba_bits) as usize).min(BITALLOC_CODE_TAB.len() - 1)];
        sci.bitalloc[2 * i] = ba;
        if i < sci.stereo_bands {
            ba = BITALLOC_CODE_TAB[(tab + bs.get(ba_bits) as usize).min(BITALLOC_CODE_TAB.len() - 1)];
        }
        sci.bitalloc[2 * i + 1] = if sci.stereo_bands != 0 { ba } else { 0 };
    }
    for (cod, &ba) in sci.scfcod.iter_mut().zip(&sci.bitalloc).take(2 * sci.total_bands) {
        *cod = if ba != 0 {
            if is_layer_1(hdr) { 2 } else { bs.get(2) as u8 }
        } else {
            6
        };
    }
    l12_read_scalefactors(bs, sci, sci.total_bands * 2);
    for i in sci.stereo_bands..sci.total_bands {
        sci.bitalloc[2 * i + 1] = 0;
    }
}

/// Reads one group of Layer I or II samples into `grbuf` from `at`; returns how many it read per subband.
fn l12_dequantize_granule(grbuf: &mut [f32], at: usize, bs: &mut Bits, sci: &ScaleInfo, group_size: usize) -> usize {
    for j in 0..4 {
        let mut dst = (at + group_size * j) as isize;
        let mut choff: isize = 576;
        for &ba in sci.bitalloc.iter().take(2 * sci.total_bands) {
            let ba = u32::from(ba);
            if ba != 0 {
                if ba < 17 {
                    let half = (1i32 << (ba - 1)) - 1;
                    for k in 0..group_size {
                        set(grbuf, dst + k as isize, (bs.get(ba) as i32 - half) as f32);
                    }
                } else {
                    let m = (2u32 << (ba - 17)) + 1;
                    let mut code = bs.get(m + 2 - (m >> 3));
                    for k in 0..group_size {
                        set(grbuf, dst + k as isize, (code % m) as i32 as f32 - (m / 2) as f32);
                        code /= m;
                    }
                }
            }
            dst += choff;
            choff = 18 - choff;
        }
    }
    group_size * 4
}

fn set(buf: &mut [f32], at: isize, value: f32) {
    if let Some(slot) = usize::try_from(at).ok().and_then(|i| buf.get_mut(i)) {
        *slot = value;
    }
}

fn l12_apply_scf_384(sci: &ScaleInfo, first: usize, dst: &mut [f32]) {
    let from = sci.stereo_bands * 18;
    let len = (sci.total_bands - sci.stereo_bands) * 18;
    dst.copy_within(from..from + len, 576 + from);
    for i in 0..sci.total_bands {
        let scf = &sci.scf[first + i * 6..];
        for k in 0..12 {
            dst[i * 18 + k] *= scf[0];
            dst[i * 18 + k + 576] *= scf[3];
        }
    }
}

/// Layer III's side information for every granule and channel; returns where the main data begins (bytes back
/// into the reservoir), or `None` when it can't be right.
fn read_side_info(bs: &mut Bits, grs: &mut [GranuleInfo; 4], hdr: &[u8]) -> Option<usize> {
    let mut scfsi: u32 = 0;
    let mut part_23_sum = 0usize;
    let mono = is_mono(hdr);
    let mut gr_count = if mono { 1 } else { 2 };
    let mut sr_idx = usize::from(my_sample_rate(hdr));
    sr_idx -= usize::from(sr_idx != 0);
    let main_data_begin;
    if test_mpeg1(hdr) {
        gr_count *= 2;
        main_data_begin = bs.get(9) as usize;
        scfsi = bs.get(7 + gr_count);
    } else {
        main_data_begin = (bs.get(8 + gr_count) >> gr_count) as usize;
    }
    for gr in grs.iter_mut().take(gr_count as usize) {
        if mono {
            scfsi <<= 4;
        }
        gr.part_23_length = bs.get(12) as u16;
        part_23_sum += usize::from(gr.part_23_length);
        gr.big_values = bs.get(9) as u16;
        if gr.big_values > 288 {
            return None;
        }
        gr.global_gain = bs.get(8) as u8;
        gr.scalefac_compress = bs.get(if test_mpeg1(hdr) { 4 } else { 9 }) as u16;
        gr.sfbtab = &SCF_LONG[sr_idx];
        gr.n_long_sfb = 22;
        gr.n_short_sfb = 0;
        let tables;
        if bs.get(1) != 0 {
            gr.block_type = bs.get(2) as u8;
            if gr.block_type == 0 {
                return None;
            }
            gr.mixed_block_flag = bs.get(1) as u8;
            gr.region_count[0] = 7;
            gr.region_count[1] = 255;
            if gr.block_type == SHORT_BLOCK_TYPE {
                scfsi &= 0x0F0F;
                if gr.mixed_block_flag == 0 {
                    gr.region_count[0] = 8;
                    gr.sfbtab = &SCF_SHORT[sr_idx];
                    gr.n_long_sfb = 0;
                    gr.n_short_sfb = 39;
                } else {
                    gr.sfbtab = &SCF_MIXED[sr_idx];
                    gr.n_long_sfb = if test_mpeg1(hdr) { 8 } else { 6 };
                    gr.n_short_sfb = 30;
                }
            }
            tables = bs.get(10) << 5;
            gr.subblock_gain = [bs.get(3) as u8, bs.get(3) as u8, bs.get(3) as u8];
        } else {
            gr.block_type = 0;
            gr.mixed_block_flag = 0;
            tables = bs.get(15);
            gr.region_count[0] = bs.get(4) as u8;
            gr.region_count[1] = bs.get(3) as u8;
            gr.region_count[2] = 255;
        }
        gr.table_select = [(tables >> 10) as u8, ((tables >> 5) & 31) as u8, (tables & 31) as u8];
        gr.preflag = if test_mpeg1(hdr) { bs.get(1) as u8 } else { u8::from(gr.scalefac_compress >= 500) };
        gr.scalefac_scale = bs.get(1) as u8;
        gr.count1_table = bs.get(1) as u8;
        gr.scfsi = ((scfsi >> 12) & 15) as u8;
        scfsi <<= 4;
    }
    if part_23_sum + bs.pos > bs.limit + main_data_begin * 8 {
        return None;
    }
    Some(main_data_begin)
}

fn read_scalefactors(scf: &mut [u8; 44], ist_pos: &mut [u8; 39], scf_size: &[u8; 4], scf_count: &[u8], bs: &mut Bits, mut scfsi: i32) {
    let mut at = 0usize;
    let mut i = 0;
    while i < 4 && scf_count.get(i).is_some_and(|&c| c != 0) {
        let cnt = usize::from(scf_count[i]);
        let end = (at + cnt).min(39);
        if scfsi & 8 != 0 {
            scf[at..end].copy_from_slice(&ist_pos[at..end]);
        } else {
            let bits = u32::from(scf_size[i]);
            if bits == 0 {
                scf[at..end].fill(0);
                ist_pos[at..end].fill(0);
            } else {
                let max_scf: i64 = if scfsi < 0 { (1i64 << bits) - 1 } else { -1 };
                for k in at..at + cnt {
                    let s = bs.get(bits);
                    if k < 39 {
                        ist_pos[k] = if i64::from(s) == max_scf { 255 } else { s as u8 };
                    }
                    if k < 44 {
                        scf[k] = s as u8;
                    }
                }
            }
        }
        at += cnt;
        i += 1;
        scfsi = scfsi.wrapping_mul(2);
    }
    for slot in scf.iter_mut().skip(at).take(3) {
        *slot = 0;
    }
}

fn ldexp_q2(mut y: f32, mut exp_q2: i32) -> f32 {
    loop {
        let e = exp_q2.min(30 * 4);
        y *= EXPFRAC[(e & 3) as usize] * (1i32 << 30 >> (e >> 2)) as f32;
        exp_q2 -= e;
        if exp_q2 <= 0 {
            return y;
        }
    }
}

fn decode_scalefactors(hdr: &[u8], ist_pos: &mut [u8; 39], bs: &mut Bits, gr: &GranuleInfo, scf: &mut [f32; 40], ch: usize) {
    let row = usize::from(gr.n_short_sfb != 0) + usize::from(gr.n_long_sfb == 0);
    let mut partition: &[u8] = &SCF_PARTITIONS[row];
    let mut scf_size = [0u8; 4];
    let mut iscf = [0u8; 44];
    let scf_shift = i32::from(gr.scalefac_scale) + 1;
    let mut scfsi = i32::from(gr.scfsi);
    if test_mpeg1(hdr) {
        let part = SCFC_DECODE[usize::from(gr.scalefac_compress & 15)];
        scf_size[0] = part >> 2;
        scf_size[1] = part >> 2;
        scf_size[2] = part & 3;
        scf_size[3] = part & 3;
    } else {
        let ist = usize::from(test_i_stereo(hdr) && ch != 0);
        let mut sfc = i32::from(gr.scalefac_compress >> ist);
        let mut k = ist * 3 * 4;
        while sfc >= 0 && k + 4 <= MOD.len() {
            let mut modprod = 1i32;
            for i in (0..4).rev() {
                let m = i32::from(MOD[k + i]);
                scf_size[i] = (sfc / modprod % m) as u8;
                modprod *= m;
            }
            sfc -= modprod;
            k += 4;
        }
        partition = &partition[k.min(partition.len())..];
        scfsi = -16;
    }
    read_scalefactors(&mut iscf, ist_pos, &scf_size, partition, bs, scfsi);
    let n_long = usize::from(gr.n_long_sfb);
    if gr.n_short_sfb != 0 {
        let sh = 3 - scf_shift;
        let mut i = 0;
        while i < usize::from(gr.n_short_sfb) {
            for (b, gain) in gr.subblock_gain.iter().enumerate() {
                if let Some(slot) = iscf.get_mut(n_long + i + b) {
                    *slot = slot.wrapping_add(gain << sh);
                }
            }
            i += 3;
        }
    } else if gr.preflag != 0 {
        for (i, p) in PREAMP.iter().enumerate() {
            iscf[11 + i] = iscf[11 + i].wrapping_add(*p);
        }
    }
    let gain_exp = i32::from(gr.global_gain) + BITS_DEQUANTIZER_OUT * 4 - 210 - if is_ms_stereo(hdr) { 2 } else { 0 };
    let gain = ldexp_q2((1i32 << (MAX_SCFI / 4)) as f32, MAX_SCFI - gain_exp);
    for i in 0..(n_long + usize::from(gr.n_short_sfb)).min(40) {
        scf[i] = ldexp_q2(gain, i32::from(iscf[i]) << scf_shift);
    }
}

fn pow_43(mut x: i32) -> f32 {
    if x < 129 {
        return POW43[(16 + x) as usize];
    }
    let mut mult = 256.0;
    if x < 1024 {
        mult = 16.0;
        x <<= 3;
    }
    let sign = (2 * x) & 64;
    let frac = ((x & 63) - sign) as f32 / ((x & !63) + sign) as f32;
    POW43[((16 + ((x + sign) >> 6)) as usize).min(POW43.len() - 1)] * (1.0 + frac * ((4.0 / 3.0) + frac * (2.0 / 9.0))) * mult
}

/// Huffman decoding of one granule of one channel, scaled by its scale factors, into `dst` (576 values).
fn huffman(dst: &mut [f32], bs: &mut Bits, gr: &GranuleInfo, scf: &[f32; 40], limit: usize) {
    struct Cache<'a> {
        buf: &'a [u8],
        next: usize,
        cache: u32,
        sh: i32,
    }
    impl Cache<'_> {
        fn peek(&self, n: u32) -> u32 {
            if n == 0 { 0 } else { self.cache >> (32 - n) }
        }
        fn flush(&mut self, n: u32) {
            self.cache = self.cache.checked_shl(n).unwrap_or(0);
            self.sh += n as i32;
        }
        fn check(&mut self) {
            while self.sh >= 0 {
                self.cache |= u32::from(self.buf.get(self.next).copied().unwrap_or(0)) << self.sh;
                self.next += 1;
                self.sh -= 8;
            }
        }
        fn pos(&self) -> i64 {
            self.next as i64 * 8 - 24 + i64::from(self.sh)
        }
    }
    let byte = |i: usize| u32::from(bs.buf.get(i).copied().unwrap_or(0));
    let start = bs.pos / 8;
    let mut c = Cache { buf: bs.buf, next: start + 4, cache: (((byte(start) * 256 + byte(start + 1)) * 256 + byte(start + 2)) * 256 + byte(start + 3)) << (bs.pos & 7), sh: (bs.pos & 7) as i32 - 8 };
    let sfb = gr.sfbtab;
    let mut si = 0usize;
    let mut sc = 0usize;
    let mut d = 0usize;
    let mut one = 0.0f32;
    let mut ireg = 0;
    let mut big_val_cnt = i32::from(gr.big_values);
    'big: while big_val_cnt > 0 {
        let Some(&tab_num) = gr.table_select.get(ireg) else { break };
        let mut sfb_cnt = i32::from(gr.region_count[ireg]);
        ireg += 1;
        let codebook = usize::from(TABINDEX[usize::from(tab_num)]);
        let linbits = u32::from(LINBITS[usize::from(tab_num)]);
        loop {
            let np = i32::from(sfb.get(si).copied().unwrap_or(0)) / 2;
            si += 1;
            let mut pairs = big_val_cnt.min(np);
            if pairs <= 0 {
                break 'big;
            }
            one = scf.get(sc).copied().unwrap_or(0.0);
            sc += 1;
            while pairs > 0 {
                let mut w = 5;
                let Some(mut leaf) = TABS.get(codebook + c.peek(w) as usize).map(|&l| i32::from(l)) else { break 'big };
                while leaf < 0 {
                    c.flush(w);
                    w = (leaf & 7) as u32;
                    let Some(next) = TABS.get((codebook as i64 + i64::from(c.peek(w)) - i64::from(leaf >> 3)) as usize) else { break 'big };
                    leaf = i32::from(*next);
                }
                c.flush((leaf >> 8) as u32);
                for _ in 0..2 {
                    let mut lsb = leaf & 0x0F;
                    let Some(slot) = dst.get_mut(d) else { break 'big };
                    if linbits != 0 && lsb == 15 {
                        lsb += c.peek(linbits) as i32;
                        c.flush(linbits);
                        c.check();
                        *slot = one * pow_43(lsb) * if (c.cache as i32) < 0 { -1.0 } else { 1.0 };
                    } else {
                        *slot = POW43[(16 + lsb - 16 * (c.cache >> 31) as i32) as usize] * one;
                    }
                    c.flush(u32::from(lsb != 0));
                    d += 1;
                    leaf >>= 4;
                }
                c.check();
                pairs -= 1;
            }
            big_val_cnt -= np;
            sfb_cnt -= 1;
            if big_val_cnt <= 0 || sfb_cnt < 0 {
                break;
            }
        }
    }
    let mut np = 1 - big_val_cnt;
    let codebook: &[u8] = if gr.count1_table != 0 { &TAB33 } else { &TAB32 };
    'count1: loop {
        let mut leaf = i32::from(codebook[c.peek(4) as usize]);
        if leaf & 8 == 0 {
            let at = (leaf >> 3) as u32 + (c.cache << 4 >> (32 - (leaf & 3)));
            leaf = i32::from(codebook.get(at as usize).copied().unwrap_or(0));
        }
        c.flush((leaf & 7) as u32);
        if c.pos() > limit as i64 {
            break;
        }
        for pair in 0..2 {
            np -= 1;
            if np == 0 {
                np = i32::from(sfb.get(si).copied().unwrap_or(0)) / 2;
                si += 1;
                if np == 0 {
                    break 'count1;
                }
                one = scf.get(sc).copied().unwrap_or(0.0);
                sc += 1;
            }
            for k in 0..2 {
                let s = pair * 2 + k;
                if leaf & (128 >> s) != 0 {
                    if let Some(slot) = dst.get_mut(d + s) {
                        *slot = if (c.cache as i32) < 0 { -one } else { one };
                    }
                    c.flush(1);
                }
            }
        }
        c.check();
        d += 4;
        if d >= dst.len() {
            break;
        }
    }
    bs.pos = limit;
}

fn midside_stereo(buf: &mut [f32], left: usize, n: usize) {
    for i in left..left + n {
        let (a, b) = (buf[i], buf[i + 576]);
        buf[i] = a + b;
        buf[i + 576] = a - b;
    }
}

fn intensity_stereo_band(buf: &mut [f32], left: usize, n: usize, kl: f32, kr: f32) {
    for i in left..left + n {
        buf[i + 576] = buf[i] * kr;
        buf[i] *= kl;
    }
}

fn stereo_top_band(right: &[f32], sfb: &[u8], nbands: usize, max_band: &mut [i32; 3]) {
    *max_band = [-1; 3];
    let mut at = 0;
    for i in 0..nbands {
        let len = usize::from(sfb[i]);
        let mut k = 0;
        while k < len {
            if right.get(at + k).is_some_and(|v| *v != 0.0) || right.get(at + k + 1).is_some_and(|v| *v != 0.0) {
                max_band[i % 3] = i as i32;
                break;
            }
            k += 2;
        }
        at += len;
    }
}

fn stereo_process(buf: &mut [f32], ist_pos: &[u8; 39], sfb: &[u8], hdr: &[u8], max_band: &[i32; 3], mpeg2_sh: u32) {
    let mpeg1 = test_mpeg1(hdr);
    let max_pos = if mpeg1 { 7 } else { 64 };
    let mut left = 0;
    let mut i = 0;
    while i < sfb.len() && sfb[i] != 0 && i < 39 {
        let len = usize::from(sfb[i]);
        if left + len > 576 {
            break;
        }
        let ipos = u32::from(ist_pos[i]);
        if i as i32 > max_band[i % 3] && ipos < max_pos {
            let s = if test_ms_stereo(hdr) { std::f32::consts::SQRT_2 } else { 1.0 };
            let (kl, kr) = if mpeg1 {
                (PAN[2 * ipos as usize], PAN[2 * ipos as usize + 1])
            } else {
                let kr = ldexp_q2(1.0, (((ipos + 1) >> 1) << mpeg2_sh) as i32);
                if ipos & 1 != 0 { (kr, 1.0) } else { (1.0, kr) }
            };
            intensity_stereo_band(buf, left, len, kl * s, kr * s);
        } else if test_ms_stereo(hdr) {
            midside_stereo(buf, left, len);
        }
        left += len;
        i += 1;
    }
}

fn intensity_stereo(buf: &mut [f32], ist_pos: &mut [u8; 39], gr: &GranuleInfo, gr_right: &GranuleInfo, hdr: &[u8]) {
    let mut max_band = [-1i32; 3];
    let n_sfb = usize::from(gr.n_long_sfb) + usize::from(gr.n_short_sfb);
    let max_blocks = if gr.n_short_sfb != 0 { 3 } else { 1 };
    stereo_top_band(&buf[576..], gr.sfbtab, n_sfb, &mut max_band);
    if gr.n_long_sfb != 0 {
        let top = max_band[0].max(max_band[1]).max(max_band[2]);
        max_band = [top; 3];
    }
    for (i, &band) in max_band.iter().enumerate().take(max_blocks) {
        let default_pos = if test_mpeg1(hdr) { 3 } else { 0 };
        let itop = n_sfb - max_blocks + i;
        let prev = itop as i32 - max_blocks as i32;
        if itop < 39 {
            ist_pos[itop] = if band >= prev || prev < 0 { default_pos } else { ist_pos[prev as usize] };
        }
    }
    stereo_process(buf, ist_pos, gr.sfbtab, hdr, &max_band, u32::from(gr_right.scalefac_compress & 1));
}

fn reorder(grbuf: &mut [f32], scratch: &mut [f32], sfb: &[u8]) {
    let mut src = 0;
    let mut dst = 0;
    let mut s = 0;
    while let Some(&len) = sfb.get(s) {
        let len = usize::from(len);
        if len == 0 || src + 3 * len > grbuf.len() {
            break;
        }
        for i in 0..len {
            scratch[dst] = grbuf[src + i];
            scratch[dst + 1] = grbuf[src + len + i];
            scratch[dst + 2] = grbuf[src + 2 * len + i];
            dst += 3;
        }
        src += 3 * len;
        s += 3;
    }
    grbuf[..dst].copy_from_slice(&scratch[..dst]);
}

fn antialias(grbuf: &mut [f32], nbands: i32) {
    for band in 0..nbands.max(0) as usize {
        let g = &mut grbuf[band * 18..];
        if g.len() < 26 {
            break;
        }
        for i in 0..8 {
            let u = g[18 + i];
            let d = g[17 - i];
            g[18 + i] = u * AA[0][i] - d * AA[1][i];
            g[17 - i] = u * AA[1][i] + d * AA[0][i];
        }
    }
}

fn dct3_9(y: &mut [f32; 9]) {
    let (mut s0, mut s2, mut s4, mut s6, mut s8) = (y[0], y[2], y[4], y[6], y[8]);
    let mut t0 = s0 + s6 * 0.5;
    s0 -= s6;
    let mut t4 = (s4 + s2) * 0.939_692_6;
    let mut t2 = (s8 + s2) * 0.766_044_4;
    s6 = (s4 - s8) * 0.173_648_18;
    s4 += s8 - s2;
    s2 = s0 - s4 * 0.5;
    y[4] = s4 + s0;
    s8 = t0 - t2 + s6;
    s0 = t0 - t4 + t2;
    s4 = t0 + t4 - s6;
    let (mut s1, mut s3, mut s5, mut s7) = (y[1], y[3], y[5], y[7]);
    s3 *= 0.866_025_4;
    t0 = (s5 + s1) * 0.984_807_7;
    t4 = (s5 - s7) * 0.342_020_14;
    t2 = (s1 + s7) * 0.642_787_6;
    s1 = (s1 - s5 - s7) * 0.866_025_4;
    s5 = t0 - s3 - t2;
    s7 = t4 - s3 - t0;
    s3 = t4 + s3 - t2;
    y[0] = s4 - s7;
    y[1] = s2 + s1;
    y[2] = s0 - s3;
    y[3] = s8 + s5;
    y[5] = s8 - s5;
    y[6] = s0 + s3;
    y[7] = s2 - s1;
    y[8] = s4 + s7;
}

fn imdct36(grbuf: &mut [f32], overlap: &mut [f32], window: &[f32; 18], nbands: usize) {
    for j in 0..nbands {
        let g = &mut grbuf[j * 18..j * 18 + 18];
        let o = &mut overlap[j * 9..j * 9 + 9];
        let mut co = [0.0f32; 9];
        let mut si = [0.0f32; 9];
        co[0] = -g[0];
        si[0] = g[17];
        for i in 0..4 {
            si[8 - 2 * i] = g[4 * i + 1] - g[4 * i + 2];
            co[1 + 2 * i] = g[4 * i + 1] + g[4 * i + 2];
            si[7 - 2 * i] = g[4 * i + 4] - g[4 * i + 3];
            co[2 + 2 * i] = -(g[4 * i + 3] + g[4 * i + 4]);
        }
        dct3_9(&mut co);
        dct3_9(&mut si);
        si[1] = -si[1];
        si[3] = -si[3];
        si[5] = -si[5];
        si[7] = -si[7];
        for i in 0..9 {
            let ovl = o[i];
            let sum = co[i] * TWID9[9 + i] + si[i] * TWID9[i];
            o[i] = co[i] * TWID9[i] - si[i] * TWID9[9 + i];
            g[i] = ovl * window[i] - sum * window[9 + i];
            g[17 - i] = ovl * window[9 + i] + sum * window[i];
        }
    }
}

fn idct3(x0: f32, x1: f32, x2: f32) -> [f32; 3] {
    let m1 = x1 * 0.866_025_4;
    let a1 = x0 - x2 * 0.5;
    [a1 + m1, x0 + x2, a1 - m1]
}

/// One short block's inverse MDCT: `x` read every third value from its first, `dst` six values, `overlap` three.
fn imdct12(x: &[f32], dst: &mut [f32], overlap: &mut [f32]) {
    let co = idct3(-x[0], x[6] + x[3], x[12] + x[9]);
    let mut si = idct3(x[15], x[12] - x[9], x[6] - x[3]);
    si[1] = -si[1];
    for i in 0..3 {
        let ovl = overlap[i];
        let sum = co[i] * TWID3[3 + i] + si[i] * TWID3[i];
        overlap[i] = co[i] * TWID3[i] - si[i] * TWID3[3 + i];
        dst[i] = ovl * TWID3[2 - i] - sum * TWID3[5 - i];
        dst[5 - i] = ovl * TWID3[5 - i] + sum * TWID3[2 - i];
    }
}

fn imdct_short(grbuf: &mut [f32], overlap: &mut [f32], nbands: usize) {
    for band in 0..nbands {
        let g = &mut grbuf[band * 18..band * 18 + 18];
        let o = &mut overlap[band * 9..band * 9 + 9];
        let tmp: [f32; 18] = g.try_into().unwrap_or([0.0; 18]);
        g[..6].copy_from_slice(&o[..6]);
        let (head, tail) = o.split_at_mut(6);
        imdct12(&tmp, &mut g[6..12], tail);
        imdct12(&tmp[1..], &mut g[12..18], tail);
        let mut out = [0.0f32; 6];
        imdct12(&tmp[2..], &mut out, tail);
        head.copy_from_slice(&out);
    }
}

fn change_sign(grbuf: &mut [f32]) {
    let mut at = 18;
    for _ in (0..32).step_by(2) {
        for i in (1..18).step_by(2) {
            grbuf[at + i] = -grbuf[at + i];
        }
        at += 36;
    }
}

fn imdct_gr(grbuf: &mut [f32], overlap: &mut [f32], block_type: u8, n_long_bands: usize) {
    if n_long_bands != 0 {
        imdct36(grbuf, overlap, &MDCT_WINDOW[0], n_long_bands);
    }
    let (g, o) = (&mut grbuf[18 * n_long_bands..], &mut overlap[9 * n_long_bands..]);
    if block_type == SHORT_BLOCK_TYPE {
        imdct_short(g, o, 32 - n_long_bands);
    } else {
        imdct36(g, o, &MDCT_WINDOW[usize::from(block_type == STOP_BLOCK_TYPE)], 32 - n_long_bands);
    }
}

/// The polyphase filterbank's DCT, on `n` columns of one channel's 32 subbands of 18.
fn dct_ii(grbuf: &mut [f32], n: usize) {
    for k in 0..n {
        let y = &mut grbuf[k..];
        let mut t = [[0.0f32; 8]; 4];
        for i in 0..8 {
            let x0 = y[i * 18];
            let x1 = y[(15 - i) * 18];
            let x2 = y[(16 + i) * 18];
            let x3 = y[(31 - i) * 18];
            let t0 = x0 + x3;
            let t1 = x1 + x2;
            let t2 = (x1 - x2) * SEC[3 * i];
            let t3 = (x0 - x3) * SEC[3 * i + 1];
            t[0][i] = t0 + t1;
            t[1][i] = (t0 - t1) * SEC[3 * i + 2];
            t[2][i] = t3 + t2;
            t[3][i] = (t3 - t2) * SEC[3 * i + 2];
        }
        for x in t.iter_mut() {
            let (mut x0, mut x1, mut x2, mut x3, mut x4, mut x5, mut x6, mut x7) = (x[0], x[1], x[2], x[3], x[4], x[5], x[6], x[7]);
            let mut xt = x0 - x7;
            x0 += x7;
            x7 = x1 - x6;
            x1 += x6;
            x6 = x2 - x5;
            x2 += x5;
            x5 = x3 - x4;
            x3 += x4;
            x4 = x0 - x3;
            x0 += x3;
            x3 = x1 - x2;
            x1 += x2;
            x[0] = x0 + x1;
            x[4] = (x0 - x1) * 0.707_106_77;
            x5 += x6;
            x6 = (x6 + x7) * 0.707_106_77;
            x7 += xt;
            x3 = (x3 + x4) * 0.707_106_77;
            x5 -= x7 * 0.198_912_37;
            x7 += x5 * 0.382_683_43;
            x5 -= x7 * 0.198_912_37;
            x0 = xt - x6;
            xt += x6;
            x[1] = (xt + x7) * 0.509_795_6;
            x[2] = (x4 + x3) * 0.541_196_1;
            x[3] = (x0 - x5) * 0.601_344_9;
            x[5] = (x0 + x5) * 0.899_976_2;
            x[6] = (x4 - x3) * 1.306_563;
            x[7] = (xt - x7) * 2.562_915_6;
        }
        let mut at = 0;
        for i in 0..7 {
            y[at] = t[0][i];
            y[at + 18] = t[2][i] + t[3][i] + t[3][i + 1];
            y[at + 2 * 18] = t[1][i] + t[1][i + 1];
            y[at + 3 * 18] = t[2][i + 1] + t[3][i] + t[3][i + 1];
            at += 4 * 18;
        }
        y[at] = t[0][7];
        y[at + 18] = t[2][7] + t[3][7];
        y[at + 2 * 18] = t[1][7];
        y[at + 3 * 18] = t[3][7];
    }
}

fn scale_pcm(sample: f32) -> f32 {
    sample * (1.0 / 32768.0)
}

fn synth_pair(pcm: &mut [f32], at: usize, nch: usize, lins: &[f32], z: usize) {
    let zz = |k: usize| lins[z + k];
    let mut a = (zz(14 * 64) - zz(0)) * 29.0;
    a += (zz(64) + zz(13 * 64)) * 213.0;
    a += (zz(12 * 64) - zz(2 * 64)) * 459.0;
    a += (zz(3 * 64) + zz(11 * 64)) * 2037.0;
    a += (zz(10 * 64) - zz(4 * 64)) * 5153.0;
    a += (zz(5 * 64) + zz(9 * 64)) * 6574.0;
    a += (zz(8 * 64) - zz(6 * 64)) * 37489.0;
    a += zz(7 * 64) * 75038.0;
    pcm[at] = scale_pcm(a);
    let z = z + 2;
    let zz = |k: usize| lins[z + k];
    let mut a = zz(14 * 64) * 104.0;
    a += zz(12 * 64) * 1567.0;
    a += zz(10 * 64) * 9727.0;
    a += zz(8 * 64) * 64019.0;
    a += zz(6 * 64) * -9975.0;
    a += zz(4 * 64) * -45.0;
    a += zz(2 * 64) * 146.0;
    a += zz(0) * -5.0;
    pcm[at + 16 * nch] = scale_pcm(a);
}

/// 64 samples per channel from two columns of subbands: `xl` is where the left channel's are in `grbuf`, `dst` where
/// they go in `pcm`, `lins` where the filter's state starts in `syn`.
fn synth(grbuf: &[f32], xl: usize, pcm: &mut [f32], dst: usize, nch: usize, syn: &mut [f32], lins: usize) {
    let xr = xl + 576 * (nch - 1);
    let dstl = dst;
    let dstr = dst + (nch - 1);
    let zlin = lins + 15 * 64;
    syn[zlin + 4 * 15] = grbuf[xl + 18 * 16];
    syn[zlin + 4 * 15 + 1] = grbuf[xr + 18 * 16];
    syn[zlin + 4 * 15 + 2] = grbuf[xl];
    syn[zlin + 4 * 15 + 3] = grbuf[xr];
    syn[zlin + 4 * 31] = grbuf[xl + 1 + 18 * 16];
    syn[zlin + 4 * 31 + 1] = grbuf[xr + 1 + 18 * 16];
    syn[zlin + 4 * 31 + 2] = grbuf[xl + 1];
    syn[zlin + 4 * 31 + 3] = grbuf[xr + 1];
    synth_pair(pcm, dstr, nch, syn, lins + 4 * 15 + 1);
    synth_pair(pcm, dstr + 32 * nch, nch, syn, lins + 4 * 15 + 64 + 1);
    synth_pair(pcm, dstl, nch, syn, lins + 4 * 15);
    synth_pair(pcm, dstl + 32 * nch, nch, syn, lins + 4 * 15 + 64);
    let mut w = 0;
    for i in (0..15usize).rev() {
        syn[zlin + 4 * i] = grbuf[xl + 18 * (31 - i)];
        syn[zlin + 4 * i + 1] = grbuf[xr + 18 * (31 - i)];
        syn[zlin + 4 * i + 2] = grbuf[xl + 1 + 18 * (31 - i)];
        syn[zlin + 4 * i + 3] = grbuf[xr + 1 + 18 * (31 - i)];
        syn[zlin + 4 * (i + 16)] = grbuf[xl + 1 + 18 * (1 + i)];
        syn[zlin + 4 * (i + 16) + 1] = grbuf[xr + 1 + 18 * (1 + i)];
        syn[zlin + 4 * i - 64 + 2] = grbuf[xl + 18 * (1 + i)];
        syn[zlin + 4 * i - 64 + 3] = grbuf[xr + 18 * (1 + i)];
        let mut a = [0.0f32; 4];
        let mut b = [0.0f32; 4];
        // S0(0) S2(1) S1(2) S2(3) S1(4) S2(5) S1(6) S2(7)
        for k in 0..8usize {
            let (w0, w1) = (WIN[w], WIN[w + 1]);
            w += 2;
            let vz = zlin + 4 * i - k * 64;
            let vy = zlin + 4 * i - (15 - k) * 64;
            for j in 0..4 {
                let (z, y) = (syn[vz + j], syn[vy + j]);
                if k == 0 {
                    b[j] = z * w1 + y * w0;
                    a[j] = z * w0 - y * w1;
                } else if k % 2 == 1 {
                    b[j] += z * w1 + y * w0;
                    a[j] += y * w1 - z * w0;
                } else {
                    b[j] += z * w1 + y * w0;
                    a[j] += z * w0 - y * w1;
                }
            }
        }
        pcm[dstr + (15 - i) * nch] = scale_pcm(a[1]);
        pcm[dstr + (17 + i) * nch] = scale_pcm(b[1]);
        pcm[dstl + (15 - i) * nch] = scale_pcm(a[0]);
        pcm[dstl + (17 + i) * nch] = scale_pcm(b[0]);
        pcm[dstr + (47 - i) * nch] = scale_pcm(a[3]);
        pcm[dstr + (49 + i) * nch] = scale_pcm(b[3]);
        pcm[dstl + (47 - i) * nch] = scale_pcm(a[2]);
        pcm[dstl + (49 + i) * nch] = scale_pcm(b[2]);
    }
}

fn synth_granule(qmf_state: &mut [f32; 960], grbuf: &mut [f32], nbands: usize, nch: usize, pcm: &mut [f32], syn: &mut [f32]) {
    for ch in 0..nch {
        dct_ii(&mut grbuf[576 * ch..576 * ch + 576], nbands);
    }
    syn[..15 * 64].copy_from_slice(qmf_state);
    syn[15 * 64..15 * 64 + 64 * nbands].fill(0.0);
    for i in (0..nbands).step_by(2) {
        synth(grbuf, i, pcm, 32 * nch * i, nch, syn, i * 64);
    }
    if nch == 1 {
        for i in (0..15 * 64).step_by(2) {
            qmf_state[i] = syn[nbands * 64 + i];
        }
    } else {
        qmf_state.copy_from_slice(&syn[nbands * 64..nbands * 64 + 15 * 64]);
    }
}

/// Decoded sound: its rate, its channels, and its samples interleaved.
#[derive(Clone, Debug, PartialEq)]
pub struct Audio {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// How long an ID3v2 tag at the start of `data` is (0 when there is none).
pub fn id3v2_len(data: &[u8]) -> usize {
    if data.len() < 10 || !data.starts_with(b"ID3") {
        return 0;
    }
    let size = data[6..10].iter().fold(0usize, |v, &b| (v << 7) | usize::from(b & 0x7f));
    10 + size + if data[5] & 0x10 != 0 { 10 } else { 0 }
}

/// What a Xing or Info frame (the first frame of most MP3 files, with no sound in it) says: the frames that follow,
/// and from its LAME tag, the samples the encoder put before and after the sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gapless {
    pub frames: Option<u32>,
    pub delay: u32,
    pub padding: u32,
}

/// The Xing or Info header in `frame` (a whole frame), when it has one.
pub fn xing(frame: &[u8]) -> Option<Gapless> {
    if !hdr_valid(frame) || layer_bits(frame) != 1 {
        return None;
    }
    let side = match (test_mpeg1(frame), is_mono(frame)) {
        (true, true) => 17,
        (true, false) => 32,
        (false, true) => 9,
        (false, false) => 17,
    };
    let at = HDR_SIZE + side + if is_crc(frame) { 2 } else { 0 };
    let tag = frame.get(at..at + 8)?;
    if &tag[..4] != b"Xing" && &tag[..4] != b"Info" {
        return None;
    }
    let flags = u32::from_be_bytes(tag[4..8].try_into().ok()?);
    let mut p = at + 8;
    let mut g = Gapless::default();
    if flags & 1 != 0 {
        g.frames = Some(u32::from_be_bytes(frame.get(p..p + 4)?.try_into().ok()?));
        p += 4;
    }
    if flags & 2 != 0 {
        p += 4;
    }
    if flags & 4 != 0 {
        p += 100;
    }
    if flags & 8 != 0 {
        p += 4;
    }
    // The LAME tag: its encoder's name, then (21 bytes in) 12 bits of delay and 12 of padding
    if let Some(lame) = frame.get(p..p + 24)
        && lame[0].is_ascii_alphabetic()
    {
        g.delay = (u32::from(lame[21]) << 4) | (u32::from(lame[22]) >> 4);
        g.padding = (u32::from(lame[22] & 0x0F) << 8) | u32::from(lame[23]);
    }
    Some(g)
}

/// The samples a decoder puts before the sound it decodes (its filterbank's delay), which players drop with the
/// encoder's own delay.
pub const DECODER_DELAY: u32 = 529;

/// The most samples a whole sound decodes to (all channels: 4 GB of them, about three hours of 48 kHz stereo). A few
/// kilobytes of a crafted file can ask for far more than any computer holds, and running out ends the whole program.
const MOST_SAMPLES: usize = 1 << 30;

/// Adds `more` to the sound decoded, or says it's too long: past `most`, or more than there's memory for.
fn add(samples: &mut Vec<f32>, more: &[f32], most: usize) -> Result<(), Mp3Error> {
    if samples.len().saturating_add(more.len()) > most || samples.try_reserve(more.len()).is_err() {
        return Err(Mp3Error::TooLong);
    }
    samples.extend_from_slice(more);
    Ok(())
}

/// Decodes a whole MP3 file (or any MPEG audio): an ID3v2 tag at its start skipped, and with a LAME tag, the encoder's
/// delay and padding dropped, as players do.
pub fn decode(data: &[u8]) -> Result<Audio, Mp3Error> {
    decode_within(data, MOST_SAMPLES)
}

fn decode_within(data: &[u8], most: usize) -> Result<Audio, Mp3Error> {
    let mut at = id3v2_len(data).min(data.len());
    let mut decoder = Decoder::new();
    let mut pcm = [0.0f32; MAX_SAMPLES_PER_FRAME];
    let mut samples = Vec::new();
    let (mut sample_rate, mut channels) = (0, 0);
    let mut gapless = None;
    let mut first = true;
    while at < data.len() {
        let (n, info) = decoder.decode_frame(&data[at..], &mut pcm);
        if info.frame_bytes == 0 {
            break;
        }
        if first && info.channels != 0 {
            first = false;
            let frame = &data[at + info.frame_offset..at + info.frame_bytes];
            if let Some(g) = xing(frame) {
                // (The Xing frame carries no sound)
                gapless = Some(g);
                at += info.frame_bytes;
                continue;
            }
        }
        if n > 0 {
            if sample_rate == 0 {
                (sample_rate, channels) = (info.hz, info.channels);
            }
            add(&mut samples, &pcm[..n * usize::from(info.channels)], most)?;
        }
        at += info.frame_bytes;
    }
    if sample_rate == 0 {
        return Err(Mp3Error::NotMp3);
    }
    if let Some(g) = gapless.filter(|g| g.delay != 0 || g.padding != 0) {
        let ch = usize::from(channels);
        let frames = samples.len() / ch;
        let start = (g.delay + DECODER_DELAY) as usize;
        let end = frames.saturating_sub(g.padding.saturating_sub(DECODER_DELAY) as usize);
        samples = samples.get(start.min(end) * ch..end * ch).map(<[f32]>::to_vec).unwrap_or_default();
    }
    Ok(Audio { sample_rate, channels, samples })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_read_most_significant_first_and_zeros_past_the_end() {
        let data = [0b1011_0010, 0b0111_0000];
        let mut b = Bits::new(&data, 2);
        assert_eq!((b.get(3), b.get(6), b.get(4)), (0b101, 0b10_0100, 0b1110));
        assert_eq!(b.get(8), 0);
    }

    #[test]
    fn headers_give_their_rates_lengths_and_samples() {
        // MPEG-1 Layer III, 128 kb/s, 44.1 kHz, stereo, no padding
        let h = [0xFF, 0xFB, 0x90, 0x00];
        assert!(hdr_valid(&h));
        assert_eq!((bitrate_kbps(&h), sample_rate_hz(&h), frame_samples(&h), frame_bytes(&h, 0)), (128, 44_100, 1152, 417));
        // MPEG-2 Layer III, 64 kb/s, 22.05 kHz, mono, padded
        let h = [0xFF, 0xF3, 0x82, 0xC0];
        assert_eq!((bitrate_kbps(&h), sample_rate_hz(&h), frame_samples(&h), padding(&h), is_mono(&h)), (64, 22_050, 576, 1, true));
        assert!(!hdr_valid(&[0xFF, 0xFB, 0xF0, 0x00]) && !hdr_valid(&[0xFF, 0xF9, 0x90, 0x00]));
    }

    #[test]
    fn id3_tags_are_skipped_by_their_length() {
        assert_eq!(id3v2_len(b"ID3\x04\x00\x00\x00\x00\x01\x7f...."), 10 + 255);
        assert_eq!(id3v2_len(b"\xFF\xFB\x90\x00"), 0);
    }

    #[test]
    fn noise_is_not_mp3_and_damage_does_not_panic() {
        assert_eq!(decode(b"not an mp3 file at all"), Err(Mp3Error::NotMp3));
        let mut rng = 0x1234_5678u32;
        let mut noise: Vec<u8> = (0..20_000)
            .map(|_| {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                rng as u8
            })
            .collect();
        // Valid headers every 417 bytes over noise: each frame decodes to something, or nothing, but never panics
        for at in (0..noise.len() - 4).step_by(417) {
            noise[at..at + 4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        }
        let _ = decode(&noise);
    }

    /// A sound past the most kept is an error, not all the memory there is.
    #[test]
    fn a_sound_too_long_is_refused() {
        let data = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mono22.mp3")).unwrap();
        assert!(decode(&data).is_ok());
        assert_eq!(decode_within(&data, 1000).map(|a| a.samples.len()), Err(Mp3Error::TooLong));
    }
}
