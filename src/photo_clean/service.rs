use super::Error;

pub(super) const MARKER_PREFIX: u8 = 0xff;
pub(super) const MARKER_START_OF_IMAGE: u8 = 0xd8;
const MARKER_END_OF_IMAGE: u8 = 0xd9;
pub(super) const MARKER_START_OF_SCAN: u8 = 0xda;
const MARKER_FIRST_RESTART: u8 = 0xd0;
const MARKER_TEMPORARY: u8 = 0x01;
const MARKER_APPLICATION_0: u8 = 0xe0;
pub(super) const MARKER_APPLICATION_1: u8 = 0xe1;
const MARKER_APPLICATION_2: u8 = 0xe2;
const MARKER_APPLICATION_14: u8 = 0xee;
const MARKER_LAST_APPLICATION: u8 = 0xef;
pub(super) const MARKER_COMMENT: u8 = 0xfe;

const ORIENTATION_TAG: u16 = 0x0112;
const SHORT_TYPE: u16 = 3;
pub(super) const UPRIGHT_ORIENTATION: u16 = 1;
const LAST_ORIENTATION: u16 = 8;
const TIFF_HEADER_BYTES: usize = 8;
const TIFF_ENTRY_BYTES: usize = 12;

pub(super) const PNG_CHUNK_OVERHEAD: usize = 12;
const WEBP_HEADER_BYTES: usize = 12;
const WEBP_CHUNK_HEADER: usize = 8;
pub(super) const WEBP_ANIMATION_BIT: u8 = 0x02;
pub(super) const WEBP_XMP_BIT: u8 = 0x04;
pub(super) const WEBP_EXIF_BIT: u8 = 0x08;

const JPEG_SIGNATURE: &[u8] = &[MARKER_PREFIX, MARKER_START_OF_IMAGE, MARKER_PREFIX];
pub(super) const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
pub(super) const EXIF_HEADER: &[u8] = b"Exif\x00\x00";
const PROFILE_HEADER: &[u8] = b"ICC_PROFILE\x00";

const KEPT_PNG_CHUNKS: [&[u8]; 13] = [
    b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"sBIT",
    b"bKGD", b"pHYs", b"cICP",
];
const ANIMATION_PNG_CHUNKS: [&[u8]; 3] = [b"acTL", b"fcTL", b"fdAT"];
const KEPT_WEBP_CHUNKS: [&[u8]; 5] = [b"VP8 ", b"VP8L", b"VP8X", b"ALPH", b"ICCP"];
const ANIMATION_WEBP_CHUNKS: [&[u8]; 2] = [b"ANIM", b"ANMF"];

#[derive(Clone, Copy)]
enum ByteOrder {
    Little,
    Big,
}

impl ByteOrder {
    fn u16(self, bytes: &[u8]) -> u16 {
        let pair = [bytes[0], bytes[1]];
        match self {
            Self::Little => u16::from_le_bytes(pair),
            Self::Big => u16::from_be_bytes(pair),
        }
    }

    fn u32(self, bytes: &[u8]) -> u32 {
        let quad = [bytes[0], bytes[1], bytes[2], bytes[3]];
        match self {
            Self::Little => u32::from_le_bytes(quad),
            Self::Big => u32::from_be_bytes(quad),
        }
    }
}

pub fn clean(data: &[u8]) -> Result<Vec<u8>, Error> {
    if data.starts_with(JPEG_SIGNATURE) {
        return clean_jpeg(data);
    }
    if data.starts_with(PNG_SIGNATURE) {
        return clean_png(data);
    }
    if data.len() >= WEBP_HEADER_BYTES && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return clean_webp(data);
    }
    Err(Error::Unreadable)
}

fn clean_jpeg(data: &[u8]) -> Result<Vec<u8>, Error> {
    let mut kept = Vec::new();
    let mut orientation = UPRIGHT_ORIENTATION;
    let mut scanned = false;
    let mut at = 2;
    while at + 1 < data.len() {
        if data[at] != MARKER_PREFIX {
            return Err(Error::Unreadable);
        }
        let marker = data[at + 1];
        if marker == MARKER_PREFIX {
            at += 1;
            continue;
        }
        if marker == MARKER_END_OF_IMAGE {
            if !scanned {
                return Err(Error::Unreadable);
            }
            kept.extend_from_slice(&[MARKER_PREFIX, MARKER_END_OF_IMAGE]);
            return Ok(assemble_jpeg(orientation, &kept));
        }
        if marker == MARKER_TEMPORARY
            || (MARKER_FIRST_RESTART..MARKER_START_OF_IMAGE).contains(&marker)
        {
            kept.extend_from_slice(&data[at..at + 2]);
            at += 2;
            continue;
        }
        if at + 4 > data.len() {
            return Err(Error::Unreadable);
        }
        let end = at + 2 + usize::from(ByteOrder::Big.u16(&data[at + 2..]));
        if end < at + 4 || end > data.len() {
            return Err(Error::Unreadable);
        }
        let body = &data[at + 4..end];
        if marker == MARKER_APPLICATION_1
            && !scanned
            && let Some(tiff) = body.strip_prefix(EXIF_HEADER)
        {
            orientation = orientation_in(tiff, orientation);
        }
        if keeps_jpeg_segment(marker, body) {
            kept.extend_from_slice(&data[at..end]);
        }
        at = end;
        if marker == MARKER_START_OF_SCAN {
            scanned = true;
            let next = next_marker(data, at);
            kept.extend_from_slice(&data[at..next]);
            at = next;
        }
    }
    if !scanned {
        return Err(Error::Unreadable);
    }
    Ok(assemble_jpeg(orientation, &kept))
}

fn keeps_jpeg_segment(marker: u8, body: &[u8]) -> bool {
    match marker {
        MARKER_COMMENT => false,
        MARKER_APPLICATION_0 | MARKER_APPLICATION_14 => true,
        MARKER_APPLICATION_2 => body.starts_with(PROFILE_HEADER),
        MARKER_APPLICATION_1..=MARKER_LAST_APPLICATION => false,
        _ => true,
    }
}

fn next_marker(data: &[u8], from: usize) -> usize {
    let mut at = from;
    while at + 1 < data.len() {
        if data[at] == MARKER_PREFIX {
            let following = data[at + 1];
            let stuffed = following == 0 || following == MARKER_PREFIX;
            let restart = (MARKER_FIRST_RESTART..MARKER_START_OF_IMAGE).contains(&following);
            if !stuffed && !restart {
                return at;
            }
        }
        at += 1;
    }
    data.len()
}

fn assemble_jpeg(orientation: u16, segments: &[u8]) -> Vec<u8> {
    let mut assembled = vec![MARKER_PREFIX, MARKER_START_OF_IMAGE];
    if orientation != UPRIGHT_ORIENTATION {
        let payload = [EXIF_HEADER, &orientation_only(orientation)].concat();
        assembled.extend_from_slice(&[MARKER_PREFIX, MARKER_APPLICATION_1]);
        assembled.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        assembled.extend_from_slice(&payload);
    }
    assembled.extend_from_slice(segments);
    assembled
}

pub(super) fn orientation_in(tiff: &[u8], fallback: u16) -> u16 {
    if tiff.len() < TIFF_HEADER_BYTES {
        return fallback;
    }
    let order = match &tiff[..2] {
        b"II" => ByteOrder::Little,
        b"MM" => ByteOrder::Big,
        _ => return fallback,
    };
    let directory = order.u32(&tiff[4..]) as usize;
    if directory < TIFF_HEADER_BYTES || directory > tiff.len() - 2 {
        return fallback;
    }
    let entries = &tiff[directory + 2..];
    let count = usize::from(order.u16(&tiff[directory..]));
    for entry in entries.chunks_exact(TIFF_ENTRY_BYTES).take(count) {
        if order.u16(entry) != ORIENTATION_TAG || order.u16(&entry[2..]) != SHORT_TYPE {
            continue;
        }
        let value = order.u16(&entry[8..]);
        if (UPRIGHT_ORIENTATION..=LAST_ORIENTATION).contains(&value) {
            return value;
        }
    }
    fallback
}

pub(super) fn orientation_only(orientation: u16) -> Vec<u8> {
    let mut tiff = b"MM\x00\x2a".to_vec();
    tiff.extend_from_slice(&(TIFF_HEADER_BYTES as u32).to_be_bytes());
    tiff.extend_from_slice(&1u16.to_be_bytes());
    tiff.extend_from_slice(&ORIENTATION_TAG.to_be_bytes());
    tiff.extend_from_slice(&SHORT_TYPE.to_be_bytes());
    tiff.extend_from_slice(&1u32.to_be_bytes());
    tiff.extend_from_slice(&orientation.to_be_bytes());
    tiff.extend_from_slice(&0u16.to_be_bytes());
    tiff.extend_from_slice(&0u32.to_be_bytes());
    tiff
}

fn clean_png(data: &[u8]) -> Result<Vec<u8>, Error> {
    let mut cleaned = PNG_SIGNATURE.to_vec();
    let mut pictured = false;
    let mut at = PNG_SIGNATURE.len();
    while at + PNG_CHUNK_OVERHEAD <= data.len() {
        let length = ByteOrder::Big.u32(&data[at..]) as usize;
        if length > data.len() - at - PNG_CHUNK_OVERHEAD {
            return Err(Error::Unreadable);
        }
        let kind = &data[at + 4..at + 8];
        let end = at + PNG_CHUNK_OVERHEAD + length;
        if ANIMATION_PNG_CHUNKS.contains(&kind) {
            return Err(Error::Animated);
        }
        if KEPT_PNG_CHUNKS.contains(&kind) {
            cleaned.extend_from_slice(&data[at..end]);
        }
        pictured = pictured || kind == b"IDAT";
        if kind == b"IEND" {
            if !pictured {
                return Err(Error::Unreadable);
            }
            return Ok(cleaned);
        }
        at = end;
    }
    Err(Error::Unreadable)
}

fn clean_webp(data: &[u8]) -> Result<Vec<u8>, Error> {
    let declared = ByteOrder::Little.u32(&data[4..]) as usize;
    if declared < 4 || declared > data.len() - 8 {
        return Err(Error::Unreadable);
    }
    let data = &data[..declared + 8];
    let mut chunks: Vec<u8> = Vec::new();
    let mut turned: Option<Vec<u8>> = None;
    let mut flags_at: Option<usize> = None;
    let mut pictured = false;
    let mut at = WEBP_HEADER_BYTES;
    while at + WEBP_CHUNK_HEADER <= data.len() {
        let kind = &data[at..at + 4];
        let length = ByteOrder::Little.u32(&data[at + 4..]) as usize;
        if length > data.len() - at - WEBP_CHUNK_HEADER {
            return Err(Error::Unreadable);
        }
        let body = &data[at + WEBP_CHUNK_HEADER..at + WEBP_CHUNK_HEADER + length];
        let end = (at + WEBP_CHUNK_HEADER + length + length % 2).min(data.len());
        if ANIMATION_WEBP_CHUNKS.contains(&kind) {
            return Err(Error::Animated);
        }
        if kind == b"VP8X" {
            if body
                .first()
                .is_none_or(|flags| flags & WEBP_ANIMATION_BIT != 0)
            {
                return Err(Error::Animated);
            }
            flags_at = Some(chunks.len() + WEBP_CHUNK_HEADER);
        } else if kind == b"EXIF" {
            let tiff = body.strip_prefix(EXIF_HEADER).unwrap_or(body);
            let orientation = orientation_in(tiff, UPRIGHT_ORIENTATION);
            if orientation != UPRIGHT_ORIENTATION {
                turned = Some(webp_chunk(b"EXIF", &orientation_only(orientation)));
            }
        }
        if KEPT_WEBP_CHUNKS.contains(&kind) {
            chunks.extend_from_slice(&data[at..end]);
            if length % 2 == 1 && end - at == WEBP_CHUNK_HEADER + length {
                chunks.push(0);
            }
        }
        pictured = pictured || kind == b"VP8 " || kind == b"VP8L";
        at = end;
    }
    if !pictured {
        return Err(Error::Unreadable);
    }
    if let Some(flags_at) = flags_at {
        chunks[flags_at] &= !(WEBP_EXIF_BIT | WEBP_XMP_BIT);
        if let Some(turned) = turned {
            chunks[flags_at] |= WEBP_EXIF_BIT;
            chunks.extend_from_slice(&turned);
        }
    }
    let size = ((chunks.len() + 4) as u32).to_le_bytes();
    Ok([b"RIFF".as_slice(), &size, b"WEBP", &chunks].concat())
}

pub(super) fn webp_chunk(kind: &[u8], body: &[u8]) -> Vec<u8> {
    let mut chunk = kind.to_vec();
    chunk.extend_from_slice(&(body.len() as u32).to_le_bytes());
    chunk.extend_from_slice(body);
    if body.len() % 2 == 1 {
        chunk.push(0);
    }
    chunk
}
