pub(super) const SNIFF_BYTES: usize = 16;
pub(super) const UNKNOWN_CONTENT_TYPE: &str = "application/octet-stream";

const HEIF_BRANDS: [&[u8]; 8] = [
    b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"mif1", b"msf1",
];

pub(super) fn content_matches(head: &[u8], content_type: &str) -> bool {
    match content_type {
        "image/jpeg" => head.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/png" => head.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/webp" => head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP",
        "image/heic" | "image/heif" => {
            head.len() >= 12 && &head[4..8] == b"ftyp" && HEIF_BRANDS.contains(&&head[8..12])
        }
        "application/pdf" => head.starts_with(b"%PDF-"),
        _ => false,
    }
}
