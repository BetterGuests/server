use std::num::Wrapping;

use zeroize::Zeroizing;

use super::Error;
use super::picture::{CHANNEL_COUNT, Picture};

const BLOCK_SIDE: usize = 8;
const BLOCK_SIZE: usize = BLOCK_SIDE * BLOCK_SIDE;
const MAX_CODE_LENGTH: usize = 16;
const MAX_BLOCKS_PER_UNIT: usize = 10;

const START_OF_IMAGE: u8 = 0xD8;
const END_OF_IMAGE: u8 = 0xD9;
const START_OF_SCAN: u8 = 0xDA;
const QUANTIZATION_TABLES: u8 = 0xDB;
const HUFFMAN_TABLES: u8 = 0xC4;
const RESTART_INTERVAL: u8 = 0xDD;
const BASELINE_FRAME: u8 = 0xC0;
const EXTENDED_FRAME: u8 = 0xC1;
const PROGRESSIVE_FRAME: u8 = 0xC2;
const FIRST_RESTART: u8 = 0xD0;
const LAST_RESTART: u8 = 0xD7;
const APPLICATION_0: u8 = 0xE0;
const APPLICATION_14: u8 = 0xEE;
const APPLICATION_15: u8 = 0xEF;
const COMMENT: u8 = 0xFE;

const UNZIG: [usize; BLOCK_SIZE] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

type Word = Wrapping<i32>;
type Block = [Word; BLOCK_SIZE];

const COS1: u64 = 1_130_768_441_178_740_757;
const SIN1: u64 = 224_923_827_593_068_887;
const COS3: u64 = 958_619_196_450_722_178;
const SIN3: u64 = 640_528_868_967_736_374;
const SQRT2_INVERSE: u64 = 815_238_614_083_298_888;
const SQRT2_INVERSE_COS6: u64 = 311_978_311_033_955_632;
const SQRT2_INVERSE_SIN6: u64 = 753_182_269_664_427_492;

const fn fixed(value: u64, bits: u32) -> Word {
    Wrapping(((value + (1 << (59 - bits))) >> (60 - bits)) as i32)
}

fn rotate(x0: Word, x1: Word, cosine: Word, sine: Word) -> (Word, Word) {
    let sum = cosine * (x0 + x1);
    (sum + (sine - cosine) * x1, sum - (cosine + sine) * x0)
}

fn butterfly(a: Word, b: Word) -> (Word, Word) {
    (a + b, a - b)
}

fn inverse_rows(block: &mut Block) {
    for row in block.chunks_exact_mut(BLOCK_SIDE) {
        let [x0, x7, x2, x5, x1, x6, x3, x4] = std::array::from_fn(|index| row[index]);
        let (x0, x1) = butterfly(x0 << 17, x1 << 17);
        let (x2, x3) = rotate(
            x2,
            x3,
            fixed(SQRT2_INVERSE_COS6, 18),
            -fixed(SQRT2_INVERSE_SIN6, 18),
        );
        let (x1, x2) = butterfly(x1, x2);
        let (x0, x3) = butterfly(x0, x3);
        let (x7, x4) = butterfly(x7 << 7, x4 << 7);
        let x6 = x6 * fixed(SQRT2_INVERSE, 8);
        let x5 = x5 * fixed(SQRT2_INVERSE, 8);
        let (x7, x5) = butterfly(x7, x5);
        let (x4, x6) = butterfly(x4, x6);
        let (x4, x7) = rotate(x4 >> 2, x7 >> 2, fixed(COS3, 12), -fixed(SIN3, 12));
        let (x5, x6) = rotate(x5 >> 2, x6 >> 2, fixed(COS1, 12), -fixed(SIN1, 12));
        let (x0, x7) = butterfly(x0, x7);
        let (x1, x6) = butterfly(x1, x6);
        let (x2, x5) = butterfly(x2, x5);
        let (x3, x4) = butterfly(x3, x4);
        row.copy_from_slice(&[x0, x1, x2, x3, x4, x5, x6, x7]);
    }
}

fn inverse_columns(block: &mut Block) {
    for column in 0..BLOCK_SIDE {
        let [x0, x7, x2, x5, x1, x6, x3, x4] =
            std::array::from_fn(|row| block[row * BLOCK_SIDE + column]);
        let x0 = x0 + Wrapping(1 << 19);
        let (x0, x1) = ((x0 + x1) >> 2, (x0 - x1) >> 2);
        let (x2, x3) = rotate(
            x2 >> 13,
            x3 >> 13,
            fixed(SQRT2_INVERSE_COS6, 12),
            -fixed(SQRT2_INVERSE_SIN6, 12),
        );
        let (x1, x2) = butterfly(x1, x2);
        let (x0, x3) = butterfly(x0, x3);
        let (x7, x4) = butterfly(x7, x4);
        let x5 = (x5 >> 13) * fixed(SQRT2_INVERSE, 14);
        let x6 = (x6 >> 13) * fixed(SQRT2_INVERSE, 14);
        let (x7, x5) = butterfly(x7, x5);
        let (x4, x6) = butterfly(x4, x6);
        let (x4, x7) = rotate(x4 >> 14, x7 >> 14, fixed(COS3, 12), -fixed(SIN3, 12));
        let (x5, x6) = rotate(x5 >> 14, x6 >> 14, fixed(COS1, 12), -fixed(SIN1, 12));
        let (x0, x7) = butterfly(x0, x7);
        let (x1, x6) = butterfly(x1, x6);
        let (x2, x5) = butterfly(x2, x5);
        let (x3, x4) = butterfly(x3, x4);
        for (row, value) in [x0, x1, x2, x3, x4, x5, x6, x7].into_iter().enumerate() {
            block[row * BLOCK_SIDE + column] = value >> 18;
        }
    }
}

#[derive(Default)]
struct Huffman {
    counts: [u16; MAX_CODE_LENGTH],
    values: Vec<u8>,
}

#[derive(Clone, Copy)]
struct Component {
    id: u8,
    across: usize,
    down: usize,
    table: usize,
}

struct Plane {
    stride: usize,
    samples: Zeroizing<Vec<u8>>,
}

struct Frame {
    width: usize,
    height: usize,
    units_across: usize,
    units_down: usize,
    components: Vec<Component>,
    planes: Vec<Plane>,
}

struct Scanned {
    component: usize,
    dc: usize,
    ac: usize,
}

struct Reader<'a> {
    data: &'a [u8],
    position: usize,
    current: u8,
    bits_left: u32,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], Error> {
        let end = self.position.checked_add(count).ok_or(Error::Picture)?;
        let taken = self.data.get(self.position..end).ok_or(Error::Picture)?;
        self.position = end;
        Ok(taken)
    }

    fn byte(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    fn marker(&mut self) -> Result<u8, Error> {
        loop {
            let mut previous = self.byte()?;
            let mut next = self.byte()?;
            while previous != 0xFF {
                previous = next;
                next = self.byte()?;
            }
            if next == 0 {
                continue;
            }
            while next == 0xFF {
                next = self.byte()?;
            }
            return Ok(next);
        }
    }

    fn bit(&mut self) -> Result<u32, Error> {
        if self.bits_left == 0 {
            let byte = self.byte()?;
            if byte == 0xFF && self.byte()? != 0 {
                return Err(Error::Picture);
            }
            self.current = byte;
            self.bits_left = 8;
        }
        self.bits_left -= 1;
        Ok(u32::from(self.current >> self.bits_left) & 1)
    }

    fn symbol(&mut self, table: &Huffman) -> Result<u8, Error> {
        let (mut code, mut first, mut index) = (0u32, 0u32, 0usize);
        for &count in &table.counts {
            code |= self.bit()?;
            let count = u32::from(count);
            if code >= first && code - first < count {
                let at = index + (code - first) as usize;
                return table.values.get(at).copied().ok_or(Error::Picture);
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(Error::Picture)
    }

    fn signed(&mut self, length: u8) -> Result<i32, Error> {
        if length > 16 {
            return Err(Error::Picture);
        }
        let mut value = 0i32;
        for _ in 0..length {
            value = value << 1 | self.bit()? as i32;
        }
        let range = 1i32 << length;
        if value < range >> 1 {
            value += 1 - range;
        }
        Ok(value)
    }
}

struct Decoder {
    quantization: [[i32; BLOCK_SIZE]; 4],
    dc: [Huffman; 4],
    ac: [Huffman; 4],
    restart_interval: usize,
    jfif: bool,
    adobe_transform: Option<u8>,
    frame: Option<Frame>,
    scanned: bool,
}

impl Decoder {
    fn new() -> Self {
        Self {
            quantization: [[0; BLOCK_SIZE]; 4],
            dc: Default::default(),
            ac: Default::default(),
            restart_interval: 0,
            jfif: false,
            adobe_transform: None,
            frame: None,
            scanned: false,
        }
    }
}

pub(super) fn decode_sequential(data: &[u8]) -> Result<Option<Picture>, Error> {
    let mut reader = Reader {
        data,
        position: 0,
        current: 0,
        bits_left: 0,
    };
    if reader.take(2)? != [0xFF, START_OF_IMAGE] {
        return Err(Error::Picture);
    }
    let mut decoder = Decoder::new();
    loop {
        let marker = reader.marker()?;
        if marker == END_OF_IMAGE {
            break;
        }
        if (FIRST_RESTART..=LAST_RESTART).contains(&marker) {
            continue;
        }
        let length = reader.take(2)?;
        let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
        let segment = reader.take(length.checked_sub(2).ok_or(Error::Picture)?)?;
        match marker {
            BASELINE_FRAME | EXTENDED_FRAME => {
                if !decoder.start_frame(segment)? {
                    return Ok(None);
                }
            }
            PROGRESSIVE_FRAME => return Ok(None),
            HUFFMAN_TABLES => decoder.huffman_tables(segment)?,
            QUANTIZATION_TABLES => decoder.quantization_tables(segment)?,
            START_OF_SCAN => decoder.scan(&mut reader, segment)?,
            RESTART_INTERVAL => {
                let &[high, low] = segment else {
                    return Err(Error::Picture);
                };
                decoder.restart_interval = usize::from(u16::from_be_bytes([high, low]));
            }
            APPLICATION_0 => decoder.jfif |= segment.starts_with(b"JFIF\0"),
            APPLICATION_14 => {
                if segment.len() >= 12 && segment.starts_with(b"Adobe") {
                    decoder.adobe_transform = Some(segment[11]);
                }
            }
            APPLICATION_0..=APPLICATION_15 | COMMENT => {}
            _ => return Err(Error::Picture),
        }
    }
    decoder.picture()
}

impl Decoder {
    fn start_frame(&mut self, segment: &[u8]) -> Result<bool, Error> {
        if self.frame.is_some() {
            return Err(Error::Picture);
        }
        let count = match segment.len() {
            9 => 1,
            15 => 3,
            _ => return Ok(false),
        };
        if segment[0] != 8 || usize::from(segment[5]) != count {
            return Err(Error::Picture);
        }
        let height = usize::from(u16::from_be_bytes([segment[1], segment[2]]));
        let width = usize::from(u16::from_be_bytes([segment[3], segment[4]]));
        if width == 0 || height == 0 {
            return Err(Error::Picture);
        }
        let mut components: Vec<Component> = Vec::with_capacity(count);
        for entry in segment[6..].chunks_exact(3) {
            let (mut across, mut down) = (usize::from(entry[1] >> 4), usize::from(entry[1] & 0x0F));
            let table = usize::from(entry[2]);
            let allowed = |factor: usize| matches!(factor, 1 | 2 | 4);
            if !allowed(across) || !allowed(down) || table > 3 {
                return Err(Error::Picture);
            }
            if components.iter().any(|other| other.id == entry[0]) {
                return Err(Error::Picture);
            }
            if count == 1 {
                (across, down) = (1, 1);
            }
            components.push(Component {
                id: entry[0],
                across,
                down,
                table,
            });
        }
        let luma = components[0];
        if let [_, blue, red] = components.as_slice() {
            let uneven = !luma.across.is_multiple_of(blue.across)
                || !luma.down.is_multiple_of(blue.down)
                || blue.across != red.across
                || blue.down != red.down;
            if uneven || luma.down / blue.down > 2 {
                return Ok(false);
            }
        }
        let units_across = width.div_ceil(BLOCK_SIDE * luma.across);
        let units_down = height.div_ceil(BLOCK_SIDE * luma.down);
        let planes = components
            .iter()
            .map(|component| {
                let stride = BLOCK_SIDE * component.across * units_across;
                let rows = BLOCK_SIDE * component.down * units_down;
                Plane {
                    stride,
                    samples: Zeroizing::new(vec![0; stride * rows]),
                }
            })
            .collect();
        self.frame = Some(Frame {
            width,
            height,
            units_across,
            units_down,
            components,
            planes,
        });
        Ok(true)
    }

    fn huffman_tables(&mut self, mut segment: &[u8]) -> Result<(), Error> {
        while !segment.is_empty() {
            let header = segment.get(..1 + MAX_CODE_LENGTH).ok_or(Error::Picture)?;
            let (class, slot) = (header[0] >> 4, usize::from(header[0] & 0x0F));
            if class > 1 || slot > 3 {
                return Err(Error::Picture);
            }
            let counts: [u16; MAX_CODE_LENGTH] =
                std::array::from_fn(|index| u16::from(header[1 + index]));
            let total: usize = counts.iter().map(|&count| usize::from(count)).sum();
            if total == 0 || total > 256 {
                return Err(Error::Picture);
            }
            let values = segment
                .get(header.len()..header.len() + total)
                .ok_or(Error::Picture)?
                .to_vec();
            let tables = if class == 0 {
                &mut self.dc
            } else {
                &mut self.ac
            };
            tables[slot] = Huffman { counts, values };
            segment = &segment[1 + MAX_CODE_LENGTH + total..];
        }
        Ok(())
    }

    fn quantization_tables(&mut self, mut segment: &[u8]) -> Result<(), Error> {
        while let Some((&header, rest)) = segment.split_first() {
            let (precision, slot) = (header >> 4, usize::from(header & 0x0F));
            if precision > 1 || slot > 3 {
                return Err(Error::Picture);
            }
            let width = usize::from(precision) + 1;
            let entries = rest.get(..width * BLOCK_SIZE).ok_or(Error::Picture)?;
            for (value, bytes) in self.quantization[slot]
                .iter_mut()
                .zip(entries.chunks_exact(width))
            {
                *value = bytes
                    .iter()
                    .fold(0, |sum, &byte| sum << 8 | i32::from(byte));
            }
            segment = &rest[entries.len()..];
        }
        Ok(())
    }

    fn scan(&mut self, reader: &mut Reader<'_>, segment: &[u8]) -> Result<(), Error> {
        let frame = self.frame.as_mut().ok_or(Error::Picture)?;
        let count = usize::from(*segment.first().ok_or(Error::Picture)?);
        if count == 0 || count > frame.components.len() || segment.len() != 4 + 2 * count {
            return Err(Error::Picture);
        }
        let mut selected: Vec<Scanned> = Vec::with_capacity(count);
        let mut blocks_per_unit = 0;
        for entry in segment[1..1 + 2 * count].chunks_exact(2) {
            let component = frame
                .components
                .iter()
                .position(|component| component.id == entry[0])
                .ok_or(Error::Picture)?;
            let (dc, ac) = (usize::from(entry[1] >> 4), usize::from(entry[1] & 0x0F));
            if dc > 3 || ac > 3 || selected.iter().any(|other| other.component == component) {
                return Err(Error::Picture);
            }
            blocks_per_unit +=
                frame.components[component].across * frame.components[component].down;
            selected.push(Scanned { component, dc, ac });
        }
        if frame.components.len() > 1 && blocks_per_unit > MAX_BLOCKS_PER_UNIT {
            return Err(Error::Picture);
        }
        reader.bits_left = 0;
        let units = frame.units_across * frame.units_down;
        let mut predictions = [Wrapping(0i32); 3];
        let mut expected_restart = FIRST_RESTART;
        let mut blocks_alone = 0;
        for unit in 0..units {
            for scanned in &selected {
                let component = frame.components[scanned.component];
                for index in 0..component.across * component.down {
                    let (column, row) = if count != 1 {
                        (
                            component.across * (unit % frame.units_across)
                                + index % component.across,
                            component.down * (unit / frame.units_across) + index / component.across,
                        )
                    } else {
                        let per_row = frame.units_across * component.across;
                        let position = (blocks_alone % per_row, blocks_alone / per_row);
                        blocks_alone += 1;
                        if position.0 * BLOCK_SIDE >= frame.width
                            || position.1 * BLOCK_SIDE >= frame.height
                        {
                            continue;
                        }
                        position
                    };
                    let mut block = read_block(
                        reader,
                        &self.dc[scanned.dc],
                        &self.ac[scanned.ac],
                        &mut predictions[scanned.component],
                    )?;
                    let quantization = &self.quantization[component.table];
                    for (zig, &factor) in quantization.iter().enumerate() {
                        block[UNZIG[zig]] *= Wrapping(factor);
                    }
                    inverse_rows(&mut block);
                    inverse_columns(&mut block);
                    store(&mut frame.planes[scanned.component], &block, column, row)?;
                }
            }
            let done = unit + 1;
            if self.restart_interval > 0
                && done.is_multiple_of(self.restart_interval)
                && done < units
            {
                if reader.take(2)? != [0xFF, expected_restart] {
                    return Err(Error::Picture);
                }
                expected_restart = if expected_restart == LAST_RESTART {
                    FIRST_RESTART
                } else {
                    expected_restart + 1
                };
                reader.bits_left = 0;
                predictions = [Wrapping(0); 3];
            }
        }
        self.scanned = true;
        Ok(())
    }

    fn picture(self) -> Result<Option<Picture>, Error> {
        let frame = self.frame.filter(|_| self.scanned).ok_or(Error::Picture)?;
        let mut picture = Picture::new(frame.width, frame.height);
        let pixels = picture.pixels.chunks_exact_mut(CHANNEL_COUNT).enumerate();
        let luma = &frame.planes[0];
        if let [first, blue, red] = frame.components.as_slice() {
            let named_rgb = [first.id, blue.id, red.id] == *b"RGB";
            if !self.jfif && (self.adobe_transform == Some(0) || named_rgb) {
                return Ok(None);
            }
            let (across, down) = (first.across / blue.across, first.down / blue.down);
            let (blue, red) = (&frame.planes[1], &frame.planes[2]);
            for (index, pixel) in pixels {
                let (x, y) = (index % frame.width, index / frame.width);
                let chroma = y / down * blue.stride + x / across;
                pixel.copy_from_slice(&to_rgb(
                    luma.samples[y * luma.stride + x],
                    blue.samples[chroma],
                    red.samples[chroma],
                ));
            }
        } else {
            for (index, pixel) in pixels {
                let (x, y) = (index % frame.width, index / frame.width);
                pixel.fill(luma.samples[y * luma.stride + x]);
            }
        }
        Ok(Some(picture))
    }
}

fn read_block(
    reader: &mut Reader<'_>,
    dc: &Huffman,
    ac: &Huffman,
    prediction: &mut Word,
) -> Result<Block, Error> {
    let mut block = [Wrapping(0); BLOCK_SIZE];
    let length = reader.symbol(dc)?;
    *prediction += Wrapping(reader.signed(length)?);
    block[0] = *prediction;
    let mut zig = 1;
    while zig < BLOCK_SIZE {
        let symbol = reader.symbol(ac)?;
        let (run, length) = (usize::from(symbol >> 4), symbol & 0x0F);
        if length != 0 {
            zig += run;
            if zig >= BLOCK_SIZE {
                break;
            }
            block[UNZIG[zig]] = Wrapping(reader.signed(length)?);
        } else if run != 0x0F {
            break;
        } else {
            zig += run;
        }
        zig += 1;
    }
    Ok(block)
}

fn store(plane: &mut Plane, block: &Block, column: usize, row: usize) -> Result<(), Error> {
    for (y, line) in block.chunks_exact(BLOCK_SIDE).enumerate() {
        let start = (row * BLOCK_SIDE + y) * plane.stride + column * BLOCK_SIDE;
        let target = plane
            .samples
            .get_mut(start..start + BLOCK_SIDE)
            .ok_or(Error::Picture)?;
        for (sample, value) in target.iter_mut().zip(line) {
            *sample = (value.0.clamp(-128, 127) + 128) as u8;
        }
    }
    Ok(())
}

fn to_rgb(luma: u8, blue: u8, red: u8) -> [u8; CHANNEL_COUNT] {
    let base = i32::from(luma) * 0x10101;
    let (blue, red) = (i32::from(blue) - 128, i32::from(red) - 128);
    [
        base + 91881 * red,
        base - 22554 * blue - 46802 * red,
        base + 116_130 * blue,
    ]
    .map(|value| (value >> 16).clamp(0, 255) as u8)
}
