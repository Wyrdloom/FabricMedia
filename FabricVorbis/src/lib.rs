//! Vorbis I audio decoded to samples, with no dependencies: the three headers (identification, comments, setup with
//! its codebooks, floors, residues, mappings and modes), then each audio packet's floor curves, residues, channel
//! decoupling, inverse MDCT and windowed overlap-add. Floor type 1 is decoded (every encoder since libvorbis 1.0
//! writes it); floor type 0 is refused with a message. Packets come from a container (`fabric_ogg`); [`decode_ogg`]
//! decodes a whole Ogg Vorbis file. Samples come out as `f32`, interleaved.

mod mdct;

use std::fmt;

/// Why a stream couldn't be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VorbisError {
    /// The packets aren't Vorbis headers.
    NotVorbis,
    /// A packet ends before what it says it holds.
    Truncated,
    /// Something that can't be right, or isn't decoded here: which, in words.
    Corrupt(&'static str),
    /// It decodes to more sound than is held at once.
    TooLong,
}

impl fmt::Display for VorbisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VorbisError::NotVorbis => write!(f, "This isn't Vorbis audio."),
            VorbisError::Truncated => write!(f, "The Vorbis audio ends early."),
            VorbisError::Corrupt(what) => write!(f, "The Vorbis audio can't be decoded: {what}."),
            VorbisError::TooLong => write!(f, "The Vorbis audio is too long to decode whole."),
        }
    }
}

impl std::error::Error for VorbisError {}

type Result<T> = std::result::Result<T, VorbisError>;

/// Reads bits least significant first, as Vorbis packs them.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Bits<'a> {
        Bits { data, at: 0 }
    }

    /// How many bits are left to read.
    fn left(&self) -> usize {
        (self.data.len() * 8).saturating_sub(self.at)
    }

    fn read(&mut self, n: u32) -> Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        if self.at + n as usize > self.data.len() * 8 {
            return Err(VorbisError::Truncated);
        }
        let mut value = 0u64;
        let mut got = 0;
        while got < n {
            let byte = u64::from(self.data[self.at / 8]);
            let used = (self.at % 8) as u32;
            let take = (8 - used).min(n - got);
            value |= ((byte >> used) & ((1 << take) - 1)) << got;
            got += take;
            self.at += take as usize;
        }
        Ok(value as u32)
    }

    fn bit(&mut self) -> Result<bool> {
        self.read(1).map(|b| b == 1)
    }
}

fn ilog(x: u32) -> u32 {
    32 - x.leading_zeros()
}

/// Vorbis' 32-bit float: a 21-bit mantissa, a sign and a 10-bit exponent biased by 788.
fn float32_unpack(x: u32) -> f32 {
    let mantissa = (x & 0x1f_ffff) as f64;
    let exponent = ((x & 0x7fe0_0000) >> 21) as i32;
    let value = mantissa * 2f64.powi(exponent - 788);
    (if x & 0x8000_0000 != 0 { -value } else { value }) as f32
}

/// The largest `r` with `r^dimensions <= entries`.
fn lookup1_values(entries: u32, dimensions: u32) -> u32 {
    // (No dimensions: every r would do, and the search never ended)
    if dimensions == 0 {
        return 0;
    }
    let mut r = (entries as f64).powf(1.0 / f64::from(dimensions)).floor() as u32;
    while (r + 1).checked_pow(dimensions).is_some_and(|p| p <= entries) {
        r += 1;
    }
    while r > 0 && r.checked_pow(dimensions).is_none_or(|p| p > entries) {
        r -= 1;
    }
    r
}

/// The most entries a setup's codebooks may have together, and the most values their vectors may hold together
/// (entries × dimensions): far past any real encoder's (a few tens of thousands), and a crafted setup of a few
/// kilobytes can't ask for more (256 codebooks of 16 million entries each took gigabytes and minutes).
const MOST_ENTRIES: u64 = 1 << 20;
const MOST_VECTOR_VALUES: u64 = 1 << 22;

/// What's left of [`MOST_ENTRIES`] and [`MOST_VECTOR_VALUES`] for a setup's codebooks yet to be read.
struct Room {
    entries: u64,
    values: u64,
}

impl Room {
    fn new() -> Room {
        Room { entries: MOST_ENTRIES, values: MOST_VECTOR_VALUES }
    }
}

/// A codebook: a Huffman tree over its entries, and their vectors when it has them.
struct Codebook {
    dimensions: usize,
    /// The tree: each node's children, a child a node's index or, negative, an entry (-1 - entry).
    tree: Vec<[i32; 2]>,
    /// The one entry of a codebook with only one, read with one bit.
    single: Option<u32>,
    /// Each entry's vector, `dimensions` values each, when the codebook has a lookup.
    vectors: Option<Vec<f32>>,
}

impl Codebook {
    fn read(b: &mut Bits, room: &mut Room) -> Result<Codebook> {
        if b.read(24)? != 0x56_4342 {
            return Err(VorbisError::Corrupt("a codebook doesn't start where one should"));
        }
        let dimensions = b.read(16)? as usize;
        let entries = b.read(24)?;
        room.entries = room.entries.checked_sub(u64::from(entries)).ok_or(VorbisError::Corrupt("the codebooks have more entries than any real ones"))?;
        let mut lengths = vec![0u8; entries as usize];
        if b.bit()? {
            // Ordered: runs of entries of each length
            let mut current = 0u32;
            let mut length = b.read(5)? + 1;
            while current < entries {
                let number = b.read(ilog(entries - current))?;
                if current + number > entries || length > 32 {
                    return Err(VorbisError::Corrupt("a codebook's lengths run past its entries"));
                }
                for l in &mut lengths[current as usize..(current + number) as usize] {
                    *l = length as u8;
                }
                current += number;
                length += 1;
            }
        } else {
            let sparse = b.bit()?;
            for l in &mut lengths {
                if !sparse || b.bit()? {
                    *l = (b.read(5)? + 1) as u8;
                }
            }
        }
        let lookup = b.read(4)?;
        let vectors = match lookup {
            0 => None,
            1 | 2 => {
                let minimum = float32_unpack(b.read(32)?);
                let delta = float32_unpack(b.read(32)?);
                let value_bits = b.read(4)? + 1;
                let sequence = b.bit()?;
                // (A crafted codebook can't make a lookup with no dimensions, more values than its packet holds bits
                // for, or vectors past what any real one has)
                if dimensions == 0 {
                    return Err(VorbisError::Corrupt("a codebook's lookup has no dimensions"));
                }
                room.values = room.values.checked_sub(u64::from(entries) * dimensions as u64).ok_or(VorbisError::Corrupt("the codebooks' vectors are larger than any real ones"))?;
                let values = if lookup == 1 { lookup1_values(entries, dimensions as u32) } else { entries * dimensions as u32 };
                if u64::from(values) * u64::from(value_bits) > b.left() as u64 {
                    return Err(VorbisError::Truncated);
                }
                let mut multiplicands = Vec::with_capacity(values as usize);
                for _ in 0..values {
                    multiplicands.push(b.read(value_bits)? as f32);
                }
                let mut vectors = Vec::with_capacity(entries as usize * dimensions);
                for entry in 0..entries {
                    let mut last = 0.0;
                    let mut divisor = 1u64;
                    for i in 0..dimensions {
                        let offset = if lookup == 1 { ((u64::from(entry) / divisor) % u64::from(values.max(1))) as usize } else { entry as usize * dimensions + i };
                        let value = multiplicands.get(offset).copied().unwrap_or(0.0) * delta + minimum + last;
                        if sequence {
                            last = value;
                        }
                        vectors.push(value);
                        // (Past the entries there's nothing more to divide by; and a lookup of type 2 doesn't use it)
                        divisor = divisor.saturating_mul(u64::from(values.max(1)));
                    }
                }
                Some(vectors)
            }
            _ => return Err(VorbisError::Corrupt("a codebook's lookup type is reserved")),
        };
        let (tree, single) = huffman(&lengths)?;
        Ok(Codebook { dimensions, tree, single, vectors })
    }

    /// The next entry.
    fn entry(&self, b: &mut Bits) -> Result<u32> {
        if let Some(entry) = self.single {
            b.read(1)?;
            return Ok(entry);
        }
        let mut node = 0usize;
        loop {
            let child = self.tree.get(node).ok_or(VorbisError::Corrupt("a codebook is used that has no entries"))?[b.read(1)? as usize];
            if child < 0 {
                return Ok((-1 - child) as u32);
            }
            if child == 0 {
                return Err(VorbisError::Corrupt("a codeword isn't in its codebook"));
            }
            node = child as usize;
        }
    }

    /// The next entry's vector.
    fn vector(&self, b: &mut Bits) -> Result<&[f32]> {
        let entry = self.entry(b)? as usize;
        let vectors = self.vectors.as_ref().ok_or(VorbisError::Corrupt("a codebook with no vectors is used for them"))?;
        vectors.get(entry * self.dimensions..(entry + 1) * self.dimensions).ok_or(VorbisError::Corrupt("an entry's vector is missing"))
    }
}

/// A Huffman tree from the entries' codeword lengths, codewords given as Vorbis gives them: each the lowest free one
/// of its length, in the entries' order. A codebook of one entry is that entry alone.
fn huffman(lengths: &[u8]) -> Result<(Vec<[i32; 2]>, Option<u32>)> {
    let used: Vec<(usize, u8)> = lengths.iter().enumerate().filter(|(_, l)| **l > 0).map(|(i, l)| (i, *l)).collect();
    if used.len() == 1 {
        return Ok((Vec::new(), Some(used[0].0 as u32)));
    }
    // `available[len]`: the lowest free codeword of that length, as the top `len` bits of a u32 (0: none)
    let mut available = [0u64; 33];
    let mut tree: Vec<[i32; 2]> = vec![[0, 0]];
    for (k, &(entry, len)) in used.iter().enumerate() {
        let len = usize::from(len);
        let code: u64 = if k == 0 {
            for (i, slot) in available.iter_mut().enumerate().take(len + 1).skip(1) {
                *slot = 1u64 << (32 - i);
            }
            0
        } else {
            let mut z = len;
            while z > 0 && available[z] == 0 {
                z -= 1;
            }
            if z == 0 {
                return Err(VorbisError::Corrupt("a codebook's lengths are more than a tree holds"));
            }
            let res = available[z];
            available[z] = 0;
            for y in (z + 1..=len).rev() {
                available[y] = res + (1u64 << (32 - y));
            }
            res
        };
        // Its path through the tree: the codeword's bits, most significant first
        let mut node = 0usize;
        for depth in 0..len {
            let bit = ((code >> (31 - depth)) & 1) as usize;
            if depth + 1 == len {
                tree[node][bit] = -1 - entry as i32;
            } else {
                if tree[node][bit] <= 0 {
                    tree.push([0, 0]);
                    let at = (tree.len() - 1) as i32;
                    tree[node][bit] = at;
                }
                node = tree[node][bit] as usize;
            }
        }
    }
    Ok((tree, None))
}

/// A floor of type 1: its partitions' classes, the classes' books, and the X positions of its points.
struct Floor {
    partition_classes: Vec<usize>,
    class_dimensions: Vec<usize>,
    class_subclasses: Vec<u32>,
    class_masterbooks: Vec<usize>,
    subclass_books: Vec<Vec<i32>>,
    multiplier: u32,
    xs: Vec<u32>,
    /// The points in order of X, and each point's neighbors below and above (for i from 2).
    sorted: Vec<usize>,
    neighbors: Vec<(usize, usize)>,
}

impl Floor {
    fn read(b: &mut Bits) -> Result<Floor> {
        let partitions = b.read(5)? as usize;
        let mut partition_classes = Vec::with_capacity(partitions);
        for _ in 0..partitions {
            partition_classes.push(b.read(4)? as usize);
        }
        let classes = partition_classes.iter().max().map_or(0, |m| m + 1);
        let (mut class_dimensions, mut class_subclasses, mut class_masterbooks, mut subclass_books) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for _ in 0..classes {
            class_dimensions.push(b.read(3)? as usize + 1);
            let subclasses = b.read(2)?;
            class_subclasses.push(subclasses);
            class_masterbooks.push(if subclasses > 0 { b.read(8)? as usize } else { 0 });
            let mut books = Vec::new();
            for _ in 0..(1 << subclasses) {
                books.push(b.read(8)? as i32 - 1);
            }
            subclass_books.push(books);
        }
        let multiplier = b.read(2)? + 1;
        let range_bits = b.read(4)?;
        let mut xs = vec![0, 1 << range_bits];
        for &class in &partition_classes {
            for _ in 0..class_dimensions[class] {
                xs.push(b.read(range_bits)?);
            }
        }
        let mut sorted: Vec<usize> = (0..xs.len()).collect();
        sorted.sort_by_key(|&i| xs[i]);
        let mut neighbors = vec![(0, 0); xs.len()];
        for i in 2..xs.len() {
            // The closest X below and above among the points before it
            let (mut low, mut high) = (0usize, 1usize);
            for j in 0..i {
                if xs[j] < xs[i] && xs[j] > xs[low] {
                    low = j;
                }
                if xs[j] > xs[i] && xs[j] < xs[high] {
                    high = j;
                }
            }
            neighbors[i] = (low, high);
        }
        Ok(Floor { partition_classes, class_dimensions, class_subclasses, class_masterbooks, subclass_books, multiplier, xs, sorted, neighbors })
    }

    /// The floor's points for one channel, or None when the channel is silent in this packet.
    fn decode(&self, b: &mut Bits, books: &[Codebook]) -> Result<Option<Vec<i32>>> {
        if !b.bit()? {
            return Ok(None);
        }
        let range = [256, 128, 86, 64][self.multiplier as usize - 1];
        let bits = ilog(range - 1);
        let mut ys = vec![b.read(bits)? as i32, b.read(bits)? as i32];
        for &class in &self.partition_classes {
            let cdim = self.class_dimensions[class];
            let cbits = self.class_subclasses[class];
            let csub = (1u32 << cbits) - 1;
            let mut cval = if cbits > 0 { book(books, self.class_masterbooks[class])?.entry(b)? } else { 0 };
            for _ in 0..cdim {
                let sub = self.subclass_books[class][(cval & csub) as usize];
                cval >>= cbits;
                ys.push(if sub >= 0 { book(books, sub as usize)?.entry(b)? as i32 } else { 0 });
            }
        }
        Ok(Some(ys))
    }

    /// The floor curve for `n` frequencies from a channel's points.
    fn curve(&self, ys: &[i32], n: usize) -> Vec<f32> {
        let range = [256, 128, 86, 64][self.multiplier as usize - 1];
        let count = self.xs.len();
        let mut used = vec![false; count];
        let mut final_y = vec![0i32; count];
        used[0] = true;
        used[1] = true;
        final_y[0] = ys[0];
        final_y[1] = ys[1];
        for i in 2..count {
            let (low, high) = self.neighbors[i];
            let predicted = render_point(self.xs[low] as i32, final_y[low], self.xs[high] as i32, final_y[high], self.xs[i] as i32);
            let val = ys[i];
            let high_room = range - predicted;
            let low_room = predicted;
            let room = if high_room < low_room { high_room * 2 } else { low_room * 2 };
            if val != 0 {
                used[low] = true;
                used[high] = true;
                used[i] = true;
                let y = if val >= room {
                    if high_room > low_room { val - low_room + predicted } else { predicted - val + high_room - 1 }
                } else if val % 2 == 1 {
                    predicted - (val + 1) / 2
                } else {
                    predicted + val / 2
                };
                // (A valid stream's points are within the floor's range; a crafted one's, far outside it, overflowed
                // the lines drawn between them)
                final_y[i] = y.clamp(0, range - 1);
            } else {
                final_y[i] = predicted.clamp(0, range - 1);
            }
        }
        let mut floor = vec![0i32; n];
        let first = self.sorted[0];
        let (mut lx, mut ly) = (0i32, final_y[first] * self.multiplier as i32);
        let mut hy = ly;
        for &i in &self.sorted[1..] {
            if used[i] {
                hy = final_y[i] * self.multiplier as i32;
                let hx = self.xs[i] as i32;
                render_line(lx, ly, hx, hy, &mut floor);
                lx = hx;
                ly = hy;
            }
        }
        if (lx as usize) < n {
            render_line(lx, hy, n as i32, hy, &mut floor);
        }
        floor.iter().map(|&v| inverse_db(v)).collect()
    }
}

fn book(books: &[Codebook], at: usize) -> Result<&Codebook> {
    books.get(at).ok_or(VorbisError::Corrupt("a codebook that isn't there is named"))
}

fn render_point(x0: i32, y0: i32, x1: i32, y1: i32, x: i32) -> i32 {
    let dy = y1 - y0;
    let adx = x1 - x0;
    let err = dy.abs() * (x - x0);
    let off = if adx == 0 { 0 } else { err / adx };
    if dy < 0 { y0 - off } else { y0 + off }
}

/// Draws a floor's line from `(x0, y0)` to `(x1, y1)` into `v`, as far as `v` goes.
fn render_line(x0: i32, y0: i32, x1: i32, y1: i32, v: &mut [i32]) {
    let dy = y1 - y0;
    let adx = x1 - x0;
    if adx <= 0 {
        return;
    }
    let base = dy / adx;
    let sy = if dy < 0 { base - 1 } else { base + 1 };
    let ady = dy.abs() - base.abs() * adx;
    let (mut y, mut err) = (y0, 0);
    if let Some(slot) = v.get_mut(x0 as usize) {
        *slot = y;
    }
    for x in x0 + 1..x1 {
        err += ady;
        if err >= adx {
            err -= adx;
            y += sy;
        } else {
            y += base;
        }
        if let Some(slot) = v.get_mut(x as usize) {
            *slot = y;
        }
    }
}

/// Vorbis' floor 1 inverse dB table: 256 steps over about 139 dB, `1.0649863e-7` to 1.
fn inverse_db(v: i32) -> f32 {
    let i = v.clamp(0, 255) as f64;
    (0.11512925464970228 * 0.546875 * (i - 255.0)).exp() as f32
}

/// A residue: its type, the part of the spectrum it covers, its partitions' size, and its classes' books.
struct Residue {
    kind: u32,
    begin: usize,
    end: usize,
    partition_size: usize,
    classifications: usize,
    classbook: usize,
    books: Vec<[i32; 8]>,
}

impl Residue {
    fn read(b: &mut Bits, kind: u32) -> Result<Residue> {
        let begin = b.read(24)? as usize;
        let end = b.read(24)? as usize;
        let partition_size = b.read(24)? as usize + 1;
        let classifications = b.read(6)? as usize + 1;
        let classbook = b.read(8)? as usize;
        let mut cascades = Vec::with_capacity(classifications);
        for _ in 0..classifications {
            let low = b.read(3)?;
            let high = if b.bit()? { b.read(5)? } else { 0 };
            cascades.push(high * 8 + low);
        }
        let mut books = Vec::with_capacity(classifications);
        for cascade in cascades {
            let mut row = [-1i32; 8];
            for (j, slot) in row.iter_mut().enumerate() {
                if cascade & (1 << j) != 0 {
                    *slot = b.read(8)? as i32;
                }
            }
            books.push(row);
        }
        Ok(Residue { kind, begin, end, partition_size, classifications, classbook, books })
    }

    /// Decodes the residue for `vectors` (each `n` long), leaving those `skip` says alone.
    fn decode(&self, b: &mut Bits, books: &[Codebook], vectors: &mut [Vec<f32>], skip: &[bool], n: usize) -> Result<()> {
        if self.kind == 2 {
            // One vector of every channel interleaved, decoded as type 1
            if skip.iter().all(|s| *s) {
                return Ok(());
            }
            let channels = vectors.len();
            let mut joined = vec![vec![0.0f32; n * channels]];
            end_of_packet_is_the_end(self.decode_vectors(b, books, &mut joined, &[false], n * channels, 1))?;
            for (i, v) in joined[0].iter().enumerate() {
                vectors[i % channels][i / channels] += v;
            }
            return Ok(());
        }
        end_of_packet_is_the_end(self.decode_vectors(b, books, vectors, skip, n, self.kind))
    }

    fn decode_vectors(&self, b: &mut Bits, books: &[Codebook], vectors: &mut [Vec<f32>], skip: &[bool], size: usize, kind: u32) -> Result<()> {
        let begin = self.begin.min(size);
        let end = self.end.min(size);
        if end <= begin {
            return Ok(());
        }
        let classbook = book(books, self.classbook)?;
        let per_word = classbook.dimensions.max(1);
        let partitions = (end - begin) / self.partition_size;
        let mut classes = vec![vec![0usize; partitions + per_word]; vectors.len()];
        for pass in 0..8 {
            let mut partition = 0;
            while partition < partitions {
                if pass == 0 {
                    for (j, class) in classes.iter_mut().enumerate() {
                        if skip[j] {
                            continue;
                        }
                        let mut temp = classbook.entry(b)? as usize;
                        for i in (0..per_word).rev() {
                            class[i + partition] = temp % self.classifications;
                            temp /= self.classifications;
                        }
                    }
                }
                for _ in 0..per_word {
                    if partition >= partitions {
                        break;
                    }
                    for (j, vector) in vectors.iter_mut().enumerate() {
                        if skip[j] {
                            continue;
                        }
                        let class = classes[j][partition];
                        let vq = self.books.get(class).map_or(-1, |row| row[pass]);
                        if vq >= 0 {
                            let codebook = book(books, vq as usize)?;
                            let offset = begin + partition * self.partition_size;
                            let target = &mut vector[offset..offset + self.partition_size];
                            if kind == 0 {
                                let step = self.partition_size / codebook.dimensions.max(1);
                                for i in 0..step {
                                    let v = codebook.vector(b)?;
                                    for (k, value) in v.iter().enumerate() {
                                        if let Some(slot) = target.get_mut(i + k * step) {
                                            *slot += value;
                                        }
                                    }
                                }
                            } else {
                                let mut i = 0;
                                while i < self.partition_size {
                                    for value in codebook.vector(b)? {
                                        if let Some(slot) = target.get_mut(i) {
                                            *slot += value;
                                        }
                                        i += 1;
                                    }
                                }
                            }
                        }
                    }
                    partition += 1;
                }
            }
        }
        Ok(())
    }
}

/// A packet that ends inside its residue is whole: what was read stands, and the rest is nothing (Vorbis I, 8.6.2;
/// encoders cut packets short to keep to a bit rate).
fn end_of_packet_is_the_end(read: Result<()>) -> Result<()> {
    match read {
        Err(VorbisError::Truncated) => Ok(()),
        other => other,
    }
}

/// A mapping: which floor and residue each channel uses (by submap), and the channels coupled.
struct Mapping {
    coupling: Vec<(usize, usize)>,
    mux: Vec<usize>,
    submaps: Vec<(usize, usize)>,
}

struct Mode {
    long: bool,
    mapping: usize,
}

/// A Vorbis stream's setup, from its headers, and what decoding it keeps between packets.
pub struct Decoder {
    pub sample_rate: u32,
    pub channels: u16,
    block_sizes: [usize; 2],
    books: Vec<Codebook>,
    floors: Vec<Floor>,
    residues: Vec<Residue>,
    mappings: Vec<Mapping>,
    modes: Vec<Mode>,
    /// The last block's windowed samples per channel, and its size.
    previous: Option<(Vec<Vec<f32>>, usize)>,
}

impl Decoder {
    /// A decoder from the stream's three header packets.
    pub fn new(identification: &[u8], setup: &[u8]) -> Result<Decoder> {
        if identification.len() < 30 || &identification[..7] != b"\x01vorbis" {
            return Err(VorbisError::NotVorbis);
        }
        let mut b = Bits::new(&identification[7..]);
        if b.read(32)? != 0 {
            return Err(VorbisError::Corrupt("its version isn't 0"));
        }
        let channels = b.read(8)? as u16;
        let sample_rate = b.read(32)?;
        b.read(32)?;
        b.read(32)?;
        b.read(32)?;
        let small = 1usize << b.read(4)?;
        let large = 1usize << b.read(4)?;
        if channels == 0 || sample_rate == 0 || small < 64 || large < small || large > 8192 {
            return Err(VorbisError::Corrupt("its identification header can't be right"));
        }
        if setup.len() < 7 || &setup[..7] != b"\x05vorbis" {
            return Err(VorbisError::NotVorbis);
        }
        let mut b = Bits::new(&setup[7..]);
        let mut books = Vec::new();
        let mut room = Room::new();
        for _ in 0..=b.read(8)? {
            books.push(Codebook::read(&mut b, &mut room)?);
        }
        for _ in 0..=b.read(6)? {
            if b.read(16)? != 0 {
                return Err(VorbisError::Corrupt("a time domain transform is set"));
            }
        }
        let mut floors = Vec::new();
        for _ in 0..=b.read(6)? {
            match b.read(16)? {
                1 => floors.push(Floor::read(&mut b)?),
                0 => return Err(VorbisError::Corrupt("floor type 0 (from encoders before libvorbis 1.0) isn't decoded")),
                _ => return Err(VorbisError::Corrupt("a floor type is reserved")),
            }
        }
        let mut residues = Vec::new();
        for _ in 0..=b.read(6)? {
            let kind = b.read(16)?;
            if kind > 2 {
                return Err(VorbisError::Corrupt("a residue type is reserved"));
            }
            residues.push(Residue::read(&mut b, kind)?);
        }
        let mut mappings = Vec::new();
        for _ in 0..=b.read(6)? {
            if b.read(16)? != 0 {
                return Err(VorbisError::Corrupt("a mapping type is reserved"));
            }
            let submap_count = if b.bit()? { b.read(4)? as usize + 1 } else { 1 };
            let mut coupling = Vec::new();
            if b.bit()? {
                let bits = ilog(u32::from(channels) - 1);
                for _ in 0..=b.read(8)? {
                    let (magnitude, angle) = (b.read(bits)? as usize, b.read(bits)? as usize);
                    if magnitude == angle || magnitude >= usize::from(channels) || angle >= usize::from(channels) {
                        return Err(VorbisError::Corrupt("a mapping couples channels that aren't there"));
                    }
                    coupling.push((magnitude, angle));
                }
            }
            if b.read(2)? != 0 {
                return Err(VorbisError::Corrupt("a mapping's reserved bits are set"));
            }
            let mut mux = vec![0usize; usize::from(channels)];
            if submap_count > 1 {
                for m in &mut mux {
                    *m = b.read(4)? as usize;
                }
            }
            let mut submaps = Vec::new();
            for _ in 0..submap_count {
                b.read(8)?;
                submaps.push((b.read(8)? as usize, b.read(8)? as usize));
            }
            mappings.push(Mapping { coupling, mux, submaps });
        }
        let mut modes = Vec::new();
        for _ in 0..=b.read(6)? {
            let long = b.bit()?;
            b.read(16)?;
            b.read(16)?;
            let mapping = b.read(8)? as usize;
            if mapping >= mappings.len() {
                return Err(VorbisError::Corrupt("a mode names a mapping that isn't there"));
            }
            modes.push(Mode { long, mapping });
        }
        if !b.bit()? {
            return Err(VorbisError::Corrupt("the setup header's framing bit isn't set"));
        }
        Ok(Decoder { sample_rate, channels, block_sizes: [small, large], books, floors, residues, mappings, modes, previous: None })
    }

    /// Decodes an audio packet: the samples it finishes, interleaved (none from the first).
    pub fn packet(&mut self, packet: &[u8]) -> Result<Vec<f32>> {
        let mut b = Bits::new(packet);
        if b.bit()? {
            return Err(VorbisError::Corrupt("an audio packet is marked as a header"));
        }
        let mode = self.modes.get(b.read(ilog(self.modes.len() as u32 - 1))? as usize).ok_or(VorbisError::Corrupt("a packet names a mode that isn't there"))?;
        let n = self.block_sizes[usize::from(mode.long)];
        let (previous_long, next_long) = if mode.long { (b.bit()?, b.bit()?) } else { (false, false) };
        let mapping = &self.mappings[mode.mapping];
        let channels = usize::from(self.channels);
        let half = n / 2;
        // Each channel's floor
        let mut floors: Vec<Option<Vec<i32>>> = Vec::with_capacity(channels);
        for c in 0..channels {
            let floor = &self.floors[mapping.submaps.get(mapping.mux[c]).ok_or(VorbisError::Corrupt("a channel's submap isn't there"))?.0.min(self.floors.len() - 1)];
            floors.push(floor.decode(&mut b, &self.books)?);
        }
        let mut no_residue: Vec<bool> = floors.iter().map(Option::is_none).collect();
        for &(m, a) in &mapping.coupling {
            if !no_residue[m] || !no_residue[a] {
                no_residue[m] = false;
                no_residue[a] = false;
            }
        }
        // Each submap's residue, for its channels
        let mut spectra = vec![vec![0.0f32; half]; channels];
        for (s, &(_, residue)) in mapping.submaps.iter().enumerate() {
            let members: Vec<usize> = (0..channels).filter(|&c| mapping.mux[c] == s).collect();
            let mut vectors: Vec<Vec<f32>> = members.iter().map(|_| vec![0.0; half]).collect();
            let skip: Vec<bool> = members.iter().map(|&c| no_residue[c]).collect();
            self.residues.get(residue).ok_or(VorbisError::Corrupt("a residue that isn't there is named"))?.decode(&mut b, &self.books, &mut vectors, &skip, half)?;
            for (v, &c) in vectors.into_iter().zip(&members) {
                spectra[c] = v;
            }
        }
        // Coupled channels back to their own
        for &(m, a) in mapping.coupling.iter().rev() {
            for i in 0..half {
                let (mag, ang) = (spectra[m][i], spectra[a][i]);
                let (new_m, new_a) = if mag > 0.0 {
                    if ang > 0.0 { (mag, mag - ang) } else { (mag + ang, mag) }
                } else if ang > 0.0 {
                    (mag, mag + ang)
                } else {
                    (mag - ang, mag)
                };
                spectra[m][i] = new_m;
                spectra[a][i] = new_a;
            }
        }
        // Each channel's floor times its residue, back from frequencies, windowed
        let window = self.window(n, mode.long, previous_long, next_long);
        let mut blocks = Vec::with_capacity(channels);
        for c in 0..channels {
            let mut block = vec![0.0f32; n];
            if let Some(ys) = &floors[c] {
                let floor = &self.floors[mapping.submaps[mapping.mux[c]].0.min(self.floors.len() - 1)];
                let curve = floor.curve(ys, half);
                let spectrum: Vec<f32> = spectra[c].iter().zip(&curve).map(|(r, f)| r * f).collect();
                mdct::inverse(&spectrum, &mut block);
                for (s, w) in block.iter_mut().zip(&window) {
                    *s *= w;
                }
            }
            blocks.push(block);
        }
        // What's finished: from the previous block's center to this one's
        let mut out = Vec::new();
        if let Some((prev, prev_n)) = &self.previous {
            let count = prev_n / 4 + n / 4;
            out.reserve(count * channels);
            for k in 0..count {
                for c in 0..channels {
                    let p = prev_n / 2 + k;
                    let from_prev = prev[c].get(p).copied().unwrap_or(0.0);
                    let at = (k + n / 4) as isize - (prev_n / 4) as isize;
                    let from_cur = if at >= 0 { blocks[c].get(at as usize).copied().unwrap_or(0.0) } else { 0.0 };
                    out.push(from_prev + from_cur);
                }
            }
        }
        self.previous = Some((blocks, n));
        Ok(out)
    }

    /// The window for a block of `n`: its left slope as long as the previous block's overlap, its right as the next's.
    fn window(&self, n: usize, long: bool, previous_long: bool, next_long: bool) -> Vec<f32> {
        let small = self.block_sizes[0];
        let (left_start, left_n) = if long && !previous_long { (n / 4 - small / 4, small / 2) } else { (0, n / 2) };
        let (right_start, right_n) = if long && !next_long { (n * 3 / 4 - small / 4, small / 2) } else { (n / 2, n / 2) };
        let slope = |x: f64| ((std::f64::consts::FRAC_PI_2) * (x * std::f64::consts::FRAC_PI_2).sin().powi(2)).sin() as f32;
        (0..n)
            .map(|i| {
                if i < left_start {
                    0.0
                } else if i < left_start + left_n {
                    slope(((i - left_start) as f64 + 0.5) / left_n as f64)
                } else if i < right_start {
                    1.0
                } else if i < right_start + right_n {
                    slope(((i - right_start) as f64 + 0.5) / right_n as f64 + 1.0)
                } else {
                    0.0
                }
            })
            .collect()
    }
}

/// Decoded sound: its rate, its channels, and its samples interleaved.
#[derive(Clone, Debug, PartialEq)]
pub struct Audio {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// The most samples a whole sound decodes to (all channels: 4 GB of them, about three hours of 48 kHz stereo). A few
/// kilobytes of a crafted file can ask for far more than any computer holds, and running out ends the whole program.
const MOST_SAMPLES: usize = 1 << 30;

/// Adds `more` to the sound decoded, or says it's too long: past `most`, or more than there's memory for.
fn add(samples: &mut Vec<f32>, more: &[f32], most: usize) -> Result<()> {
    if samples.len().saturating_add(more.len()) > most || samples.try_reserve(more.len()).is_err() {
        return Err(VorbisError::TooLong);
    }
    samples.extend_from_slice(more);
    Ok(())
}

/// Decodes a stream from its packets: the three headers, then audio. `last_granule`, when known (the Ogg page's), is
/// how many frames the stream has, and what's decoded past it is dropped.
pub fn decode_packets(packets: &[&[u8]], last_granule: Option<u64>) -> Result<Audio> {
    decode_within(packets, last_granule, MOST_SAMPLES)
}

fn decode_within(packets: &[&[u8]], last_granule: Option<u64>, most: usize) -> Result<Audio> {
    if packets.len() < 3 {
        return Err(VorbisError::NotVorbis);
    }
    let mut decoder = Decoder::new(packets[0], packets[2])?;
    let mut samples = Vec::new();
    for p in &packets[3..] {
        add(&mut samples, &decoder.packet(p)?, most)?;
    }
    let channels = usize::from(decoder.channels);
    if let Some(total) = last_granule {
        samples.truncate((total as usize).saturating_mul(channels));
    }
    Ok(Audio { sample_rate: decoder.sample_rate, channels: decoder.channels, samples })
}

#[cfg(test)]
mod tests {

    /// A crafted codebook ends with an error, not a hang (no dimensions with a lookup), an overflow, or an
    /// allocation of terabytes.
    #[test]
    fn crafted_codebooks_are_errors() {
        assert_eq!(lookup1_values(10, 0), 0, "no dimensions: no endless search");
        // Sync, dimensions, entries, unordered and not sparse, one length of 1 each, then lookup `kind`
        let book = |dimensions: u64, entries: u64, kind: u64| {
            let mut fields = vec![(0x56_4342, 24), (dimensions, 16), (entries, 24), (0, 1), (0, 1)];
            fields.extend(std::iter::repeat_n((0, 5), entries as usize));
            fields.extend([(kind, 4), (0, 32), (0, 32), (0, 4), (0, 1)]);
            bits(&fields)
        };
        assert!(Codebook::read(&mut Bits::new(&book(0, 4, 1)), &mut Room::new()).is_err(), "no dimensions");
        assert!(Codebook::read(&mut Bits::new(&book(65535, 70_000, 2)), &mut Room::new()).is_err(), "terabytes of vectors");
        assert!(Codebook::read(&mut Bits::new(&book(2, 4, 2)), &mut Room::new()).is_err(), "values past its bits");
    }

    use super::*;

    /// Writes bits little-end first, as Vorbis reads them.
    fn bits(fields: &[(u64, u32)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut at = 0usize;
        for &(value, n) in fields {
            for i in 0..n {
                if at / 8 >= out.len() {
                    out.push(0);
                }
                if value >> i & 1 == 1 {
                    out[at / 8] |= 1 << (at % 8);
                }
                at += 1;
            }
        }
        out
    }

    /// A codebook whose `entries` codewords are all `length` bits long, given in order (a dozen bytes, however many).
    fn ordered_book(entries: u64, length: u64) -> Vec<u8> {
        bits(&[(0x56_4342, 24), (1, 16), (entries, 24), (1, 1), (length - 1, 5), (entries, ilog(entries as u32)), (0, 4)])
    }

    /// A setup's codebooks can't have more entries together than any real ones: one of 16 million entries in a dozen
    /// bytes took a second and hundreds of megabytes to read, and a setup may hold 256 of them.
    #[test]
    fn codebooks_of_millions_of_entries_are_refused() {
        assert!(Codebook::read(&mut Bits::new(&ordered_book((1 << 24) - 1, 24)), &mut Room::new()).is_err(), "one, too large");
        let mut room = Room::new();
        let book = ordered_book(600_000, 20);
        assert!(Codebook::read(&mut Bits::new(&book), &mut room).is_ok(), "within what's allowed");
        assert!(Codebook::read(&mut Bits::new(&book), &mut room).is_err(), "too large with the one before it");
        // Vectors too: each book's fit, but not together
        let vectors = bits(&[(0x56_4342, 24), (3000, 16), (1024, 24), (1, 1), (9, 5), (1024, 11), (1, 4), (0, 32), (0, 32), (0, 4), (0, 1), (0, 8)]);
        let mut room = Room::new();
        assert!(Codebook::read(&mut Bits::new(&vectors), &mut room).is_ok());
        assert!(Codebook::read(&mut Bits::new(&vectors), &mut room).is_err(), "more vector values than any real setup's");
    }

    /// A lookup of type 2 with several dimensions reads without overflowing the divisor type 1 uses.
    #[test]
    fn a_wide_lookup_of_type_2_reads() {
        let mut fields = vec![(0x56_4342, 24), (5, 16), (1500, 24), (0, 1), (0, 1)];
        fields.extend(std::iter::repeat_n((10, 5), 1500));
        fields.extend([(2, 4), (0, 32), (0, 32), (0, 4), (0, 1)]);
        fields.extend(std::iter::repeat_n((1, 1), 7500));
        let book = Codebook::read(&mut Bits::new(&bits(&fields)), &mut Room::new()).unwrap();
        assert_eq!(book.vectors.unwrap().len(), 7500);
    }

    /// An identification header for `channels` (blocks of 64), and a setup header of one codebook, floor, residue and
    /// mapping (coupling `coupled`'s channels, when given) and `modes` modes.
    fn headers(channels: u64, coupled: Option<(u64, u64)>, modes: u64) -> (Vec<u8>, Vec<u8>) {
        let mut identification = b"\x01vorbis".to_vec();
        identification.extend(bits(&[(0, 32), (channels, 8), (44_100, 32), (0, 32), (0, 32), (0, 32), (6, 4), (6, 4), (1, 8)]));
        // One codebook of two entries (a bit each), with no vectors; no time transforms
        let mut fields = vec![(0, 8), (0x56_4342, 24), (1, 16), (2, 24), (0, 1), (0, 1), (0, 5), (0, 5), (0, 4), (0, 6), (0, 16)];
        // One floor (type 1, no partitions), one residue (type 0, covering nothing)
        fields.extend([(0, 6), (1, 16), (0, 5), (0, 2), (0, 4)]);
        fields.extend([(0, 6), (0, 16), (0, 24), (0, 24), (0, 24), (0, 6), (0, 8), (0, 3), (0, 1)]);
        // One mapping of one submap
        fields.extend([(0, 6), (0, 16), (0, 1)]);
        match coupled {
            Some((magnitude, angle)) => {
                let width = ilog(channels as u32 - 1);
                fields.extend([(1, 1), (0, 8), (magnitude, width), (angle, width)]);
            }
            None => fields.push((0, 1)),
        }
        fields.extend([(0, 2), (0, 8), (0, 8), (0, 8)]);
        fields.push((modes - 1, 6));
        fields.extend(std::iter::repeat_n([(0, 1), (0, 16), (0, 16), (0, 8)], modes as usize).flatten());
        fields.push((1, 1));
        let mut setup = b"\x05vorbis".to_vec();
        setup.extend(bits(&fields));
        (identification, setup)
    }

    /// A mapping that couples a channel the stream doesn't have (three channels' numbers are two bits, which also say
    /// a fourth), or a channel with itself, is refused with the setup: its first packet panicked.
    #[test]
    fn a_mapping_coupling_channels_that_arent_there_is_refused() {
        let (identification, setup) = headers(3, Some((0, 1)), 1);
        let mut decoder = Decoder::new(&identification, &setup).unwrap_or_else(|e| panic!("{e}"));
        assert!(decoder.packet(&[0]).is_ok(), "a setup that's right decodes");
        for coupled in [(3, 0), (0, 3), (1, 1)] {
            let (identification, setup) = headers(3, Some(coupled), 1);
            assert!(matches!(Decoder::new(&identification, &setup), Err(VorbisError::Corrupt(_))), "{coupled:?}");
        }
    }

    /// A packet naming a mode the setup doesn't have (three modes' numbers are two bits, which also say a fourth) is
    /// damaged, not a panic.
    #[test]
    fn a_packet_naming_a_mode_that_isnt_there_is_damaged() {
        let (identification, setup) = headers(1, None, 3);
        let mut decoder = Decoder::new(&identification, &setup).unwrap_or_else(|e| panic!("{e}"));
        assert!(decoder.packet(&[0b100]).is_ok(), "the third mode");
        assert!(matches!(decoder.packet(&[0b110]), Err(VorbisError::Corrupt(_))), "a fourth");
    }

    /// A floor's points far outside its range (a crafted stream's) are kept to it, rather than overflowing the lines
    /// drawn between them.
    #[test]
    fn a_floors_points_are_kept_within_its_range() {
        let floor = Floor {
            partition_classes: Vec::new(),
            class_dimensions: Vec::new(),
            class_subclasses: Vec::new(),
            class_masterbooks: Vec::new(),
            subclass_books: Vec::new(),
            multiplier: 1,
            xs: vec![0, 32_768, 16_384, 8_192],
            sorted: vec![0, 3, 2, 1],
            neighbors: vec![(0, 0), (0, 0), (0, 1), (0, 2)],
        };
        let curve = floor.curve(&[0, 0, 1 << 23, 5], 64);
        assert_eq!(curve.len(), 64);
        assert!(curve.iter().all(|v| v.is_finite() && *v <= 1.0));
    }

    /// A packet that ends inside its residue is whole: what was read of it stands.
    #[test]
    fn a_packet_ending_inside_its_residue_keeps_what_was_read() {
        // A classification book and a book of one vector, (1, 2), each read with a bit
        let books = [Codebook { dimensions: 1, tree: Vec::new(), single: Some(0), vectors: None }, Codebook { dimensions: 2, tree: Vec::new(), single: Some(0), vectors: Some(vec![1.0, 2.0]) }];
        let residue = Residue { kind: 1, begin: 0, end: 16, partition_size: 4, classifications: 1, classbook: 0, books: vec![[1, -1, -1, -1, -1, -1, -1, -1]] };
        // Four partitions of three bits each, from a packet of eight bits: two whole, and half of the third
        let mut vectors = vec![vec![0.0f32; 16]];
        assert_eq!(residue.decode(&mut Bits::new(&[0]), &books, &mut vectors, &[false], 16), Ok(()));
        assert_eq!(vectors[0], [1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn bits_are_read_least_significant_first() {
        let mut b = Bits::new(&[0b1010_0110, 0b0000_0001]);
        assert_eq!(b.read(3).unwrap(), 0b110);
        assert_eq!(b.read(6).unwrap(), 0b1_10100);
        assert_eq!(b.read(8), Err(VorbisError::Truncated));
    }

    #[test]
    fn vorbis_numbers_unpack_as_the_spec_has_them() {
        assert_eq!(ilog(0), 0);
        assert_eq!(ilog(7), 3);
        assert_eq!(ilog(8), 4);
        assert_eq!(lookup1_values(81, 4), 3);
        assert_eq!(lookup1_values(80, 4), 2);
        // 1.0: a mantissa of 2^20 at an exponent of 768 (788 - 20)
        assert_eq!(float32_unpack((768 << 21) | (1 << 20)), 1.0);
        assert_eq!(float32_unpack(0x8000_0000 | (768 << 21) | (1 << 20)), -1.0);
        assert!((inverse_db(0) - 1.064_986_3e-7).abs() < 1e-11);
        assert_eq!(inverse_db(255), 1.0);
    }

    #[test]
    fn codewords_are_assigned_as_vorbis_assigns_them() {
        // Lengths 2, 4, 4, 4, 4, 2, 3, 3 (the spec's example): codewords 00, 0100, 0101, 0110, 0111, 10, 110, 111
        let (tree, single) = huffman(&[2, 4, 4, 4, 4, 2, 3, 3]).unwrap();
        assert!(single.is_none());
        let book = Codebook { dimensions: 1, tree, single: None, vectors: None };
        // Bits read least significant first: each codeword's bits laid out in reading order
        let read = |bits: &[u8]| {
            let mut byte = 0u8;
            for (i, b) in bits.iter().enumerate() {
                byte |= b << i;
            }
            book.entry(&mut Bits::new(&[byte])).unwrap()
        };
        assert_eq!(read(&[0, 0]), 0);
        assert_eq!(read(&[0, 1, 0, 0]), 1);
        assert_eq!(read(&[0, 1, 1, 1]), 4);
        assert_eq!(read(&[1, 0]), 5);
        assert_eq!(read(&[1, 1, 0]), 6);
        assert_eq!(read(&[1, 1, 1]), 7);
    }

    /// A sound past the most kept is an error, not all the memory there is.
    #[test]
    fn a_sound_too_long_is_refused() {
        let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mono22.ogg")).unwrap();
        let packets = fabric_ogg::stream(&fabric_ogg::packets(&bytes).unwrap(), b"\x01vorbis");
        let packets: Vec<&[u8]> = packets.iter().map(|p| p.data.as_slice()).collect();
        assert!(decode_packets(&packets, None).is_ok());
        assert_eq!(decode_within(&packets, None, 1000), Err(VorbisError::TooLong));
    }
}
