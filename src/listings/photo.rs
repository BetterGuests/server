use std::sync::LazyLock;

use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use tokio::sync::Semaphore;
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

const CARD_EDGE: usize = 960;
const CARD_QUALITY: u8 = 80;
const MAX_RESIZED_PIXELS: usize = 40_000_000;
const MAX_PARALLEL_RESIZES: usize = 2;
const LARGEST_JPEG_EDGE: usize = 65_535;
const MAX_FINGERPRINTED_PIXELS: usize = 120_000_000;

const SEGMENT_EXIF: u8 = 0xe1;
const SEGMENT_PROFILE: u8 = 0xe2;
const START_OF_SCAN: u8 = 0xda;
pub(super) const JPEG_START_BYTES: usize = 2;
pub(super) const EXIF_ORIENTATION_TAG: u16 = 0x0112;
pub(super) const EXIF_SHORT_TYPE: u16 = 3;
const EXIF_UPRIGHT: u16 = 1;
const TIFF_HEADER_BYTES: usize = 8;
const TIFF_ENTRY_BYTES: usize = 12;
const EXIF_HEADER: &[u8] = b"Exif\x00\x00";
const PROFILE_HEADER: &[u8] = b"ICC_PROFILE\x00";
const END_OF_IMAGE: &[u8] = &[0xff, 0xd9];

static RESIZE_SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(MAX_PARALLEL_RESIZES));

struct JpegMetadata {
    colour_profile: Vec<u8>,
    upright: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Colour {
    Grey,
    YCbCr,
    Rgb,
}

pub(super) struct Decoded {
    pub width: usize,
    pub height: usize,
    pub colour: Colour,
    pub pixels: Vec<u8>,
}

struct Header {
    width: usize,
    height: usize,
    colour: Option<Colour>,
}

fn options() -> DecoderOptions {
    DecoderOptions::default()
        .set_max_width(LARGEST_JPEG_EDGE)
        .set_max_height(LARGEST_JPEG_EDGE)
        .set_strict_mode(true)
}

fn header_of(data: &[u8]) -> Option<Header> {
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(data), options());
    decoder.decode_headers().ok()?;
    let (width, height) = decoder.dimensions()?;
    let colour = match decoder.input_colorspace()? {
        ColorSpace::Luma => Some(Colour::Grey),
        ColorSpace::YCbCr => Some(Colour::YCbCr),
        ColorSpace::RGB => Some(Colour::Rgb),
        _ => None,
    };
    Some(Header {
        width,
        height,
        colour,
    })
}

fn decode_as(data: &[u8], output: ColorSpace) -> Option<Vec<u8>> {
    if !ends_after_its_scan(data) {
        return None;
    }
    let options = options().jpeg_set_out_colorspace(output);
    JpegDecoder::new_with_options(ZCursor::new(data), options)
        .decode()
        .ok()
}

fn ends_after_its_scan(data: &[u8]) -> bool {
    let mut at = JPEG_START_BYTES;
    while at + 4 <= data.len() && data[at] == 0xff {
        match data[at + 1] {
            0xff => at += 1,
            START_OF_SCAN => return data[at..].windows(2).any(|pair| pair == END_OF_IMAGE),
            _ => at += 2 + big_endian(&data[at + 2..]),
        }
    }
    false
}

pub(super) fn decode_jpeg(data: &[u8]) -> Option<Decoded> {
    let header = header_of(data)?;
    let colour = header.colour.unwrap_or(Colour::Rgb);
    if header.width * header.height > MAX_FINGERPRINTED_PIXELS {
        return None;
    }
    let output = match colour {
        Colour::Grey => ColorSpace::Luma,
        Colour::YCbCr => ColorSpace::YCbCr,
        Colour::Rgb => ColorSpace::RGB,
    };
    Some(Decoded {
        width: header.width,
        height: header.height,
        colour,
        pixels: decode_as(data, output)?,
    })
}

fn big_endian(bytes: &[u8]) -> usize {
    usize::from(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn metadata_of(data: &[u8]) -> Option<JpegMetadata> {
    let mut metadata = JpegMetadata {
        colour_profile: Vec::new(),
        upright: true,
    };
    let mut at = JPEG_START_BYTES;
    while at + 1 < data.len() && data[at] == 0xff {
        let marker = data[at + 1];
        if marker == 0xff {
            at += 1;
            continue;
        }
        if marker == START_OF_SCAN {
            return Some(metadata);
        }
        if at + 4 > data.len() {
            break;
        }
        let end = at + 2 + big_endian(&data[at + 2..]);
        if end < at + 4 || end > data.len() {
            break;
        }
        let body = &data[at + 4..end];
        if marker == SEGMENT_EXIF
            && let Some(tiff) = body.strip_prefix(EXIF_HEADER)
        {
            metadata.upright = metadata.upright && exif_says_upright(tiff);
        }
        if marker == SEGMENT_PROFILE && body.starts_with(PROFILE_HEADER) {
            metadata.colour_profile.extend_from_slice(&data[at..end]);
        }
        at = end;
    }
    None
}

fn exif_says_upright(tiff: &[u8]) -> bool {
    if tiff.len() < TIFF_HEADER_BYTES {
        return false;
    }
    let little = match &tiff[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return false,
    };
    let short = |bytes: &[u8]| {
        let bytes = [bytes[0], bytes[1]];
        if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        }
    };
    let offset = [tiff[4], tiff[5], tiff[6], tiff[7]];
    let directory = if little {
        u32::from_le_bytes(offset)
    } else {
        u32::from_be_bytes(offset)
    } as usize;
    if directory < TIFF_HEADER_BYTES || directory > tiff.len() - 2 {
        return false;
    }
    let entries = &tiff[directory + 2..];
    let count = usize::from(short(&tiff[directory..]));
    if count * TIFF_ENTRY_BYTES > entries.len() {
        return false;
    }
    entries
        .chunks_exact(TIFF_ENTRY_BYTES)
        .take(count)
        .find(|entry| short(entry) == EXIF_ORIENTATION_TAG)
        .is_none_or(|entry| {
            short(&entry[2..]) == EXIF_SHORT_TYPE && short(&entry[8..]) == EXIF_UPRIGHT
        })
}

pub(super) fn card_version_of(data: &[u8]) -> Option<Vec<u8>> {
    if !data.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let header = header_of(data)?;
    if !matches!(header.colour, Some(Colour::YCbCr | Colour::Rgb)) {
        return None;
    }
    let metadata = metadata_of(data)?;
    if !metadata.upright {
        return None;
    }
    let (width, height) = (header.width, header.height);
    let long_edge = width.max(height);
    if long_edge <= CARD_EDGE || width * height > MAX_RESIZED_PIXELS {
        return None;
    }
    let source = decode_as(data, ColorSpace::RGB)?;
    if source.len() != width * height * 3 {
        return None;
    }
    let scaled = |edge: usize| ((edge * CARD_EDGE + long_edge / 2) / long_edge).max(1);
    let (small_width, small_height) = (scaled(width), scaled(height));
    let small = shrink(&source, width, height, small_width, small_height);
    let mut encoded = Vec::new();
    let mut encoder = Encoder::new(&mut encoded, CARD_QUALITY);
    encoder.set_sampling_factor(SamplingFactor::F_2_2);
    encoder
        .encode(
            &small,
            u16::try_from(small_width).ok()?,
            u16::try_from(small_height).ok()?,
            ColorType::Rgb,
        )
        .ok()?;
    let (start, rest) = encoded.split_at(JPEG_START_BYTES);
    let card = [start, &metadata.colour_profile, rest].concat();
    (card.len() < data.len()).then_some(card)
}

fn shrink(
    source: &[u8],
    source_width: usize,
    source_height: usize,
    width: usize,
    height: usize,
) -> Vec<u8> {
    let mut target = Vec::with_capacity(width * height * 3);
    for y in 0..height {
        let top = y * source_height / height;
        let bottom = (y + 1) * source_height / height;
        for x in 0..width {
            let left = x * source_width / width;
            let right = (x + 1) * source_width / width;
            let mut sums = [0_usize; 3];
            for row in top..bottom {
                let start = (row * source_width + left) * 3;
                let end = (row * source_width + right) * 3;
                for pixel in source[start..end].chunks_exact(3) {
                    for (sum, value) in sums.iter_mut().zip(pixel) {
                        *sum += usize::from(*value);
                    }
                }
            }
            let count = (right - left) * (bottom - top);
            target.extend(
                sums.iter()
                    .map(|sum| ((sum + count / 2).checked_div(count).unwrap_or_default()) as u8),
            );
        }
    }
    target
}

pub(super) async fn bounded_card_version_of(data: &[u8]) -> Option<Vec<u8>> {
    let _slot = RESIZE_SLOTS.acquire().await.ok()?;
    let data = data.to_vec();
    tokio::task::spawn_blocking(move || card_version_of(&data))
        .await
        .ok()
        .flatten()
}
