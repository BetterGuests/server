use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};
use jpeg_encoder::{ColorType, Encoder};

use super::super::*;

fn checkerboard(width: usize, height: usize, cell: usize, light: u8, dark: u8) -> Vec<u8> {
    (0..width * height)
        .map(|index| {
            let (x, y) = (index % width, index / width);
            if (x / cell + y / cell).is_multiple_of(2) {
                light
            } else {
                dark
            }
        })
        .collect()
}

fn encode_jpeg(gray: &[u8], width: u16, height: u16) -> Vec<u8> {
    let mut out = Vec::new();
    Encoder::new(&mut out, 92)
        .encode(gray, width, height, ColorType::Luma)
        .expect("encode");
    out
}

fn contains(data: &[u8], needle: &[u8]) -> bool {
    data.windows(needle.len()).any(|window| window == needle)
}

fn problems(data: &[u8]) -> Vec<String> {
    accept(data).expect("accepted").quality.problems
}

#[test]
fn accepts_a_sharp_well_lit_photo_and_reencodes() {
    let mut tainted = encode_jpeg(&checkerboard(1200, 800, 6, 220, 40), 1200, 800);
    tainted.extend_from_slice(b"<?php system($_GET['x']); ?>");
    let accepted = accept(&tainted).expect("accepted");
    assert!(!contains(&accepted.jpeg, b"<?php"));
    assert!(
        accepted.quality.problems.is_empty(),
        "{:?}",
        accepted.quality
    );
}

#[test]
fn flags_blur_glare_and_darkness() {
    let flat = problems(&encode_jpeg(&vec![30; 1000 * 700], 1000, 700));
    assert!(flat.contains(&"blurry".to_owned()), "{flat:?}");
    assert!(flat.contains(&"too_dark".to_owned()), "{flat:?}");
    let white = problems(&encode_jpeg(&vec![255; 1000 * 700], 1000, 700));
    assert!(white.contains(&"glare".to_owned()), "{white:?}");
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

#[test]
fn refuses_hostile_uploads() {
    let mut small = Vec::new();
    PngEncoder::new(&mut small)
        .write_image(
            &checkerboard(200, 120, 4, 200, 20),
            200,
            120,
            ExtendedColorType::L8,
        )
        .expect("png");
    let header = [
        b'I', b'H', b'D', b'R', 0, 0, 0xC3, 0x50, 0, 0, 0xC3, 0x50, 8, 0, 0, 0, 0,
    ];
    let mut bomb = vec![
        0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n', 0, 0, 0, 13,
    ];
    bomb.extend_from_slice(&header);
    bomb.extend_from_slice(&crc32(&header).to_be_bytes());
    bomb.extend_from_slice(&[0; 64]);

    let refusal = |data: &[u8]| accept(data).err().map(|error| error.to_string());
    for (name, data, want) in [
        (
            "too large",
            vec![0; MAX_UPLOAD_BYTES + 1],
            Error::UploadTooLarge,
        ),
        (
            "html labelled as image",
            b"<html><script>alert(1)</script></html>".to_vec(),
            Error::UnsupportedImage,
        ),
        ("pdf", b"%PDF-1.7\n...".to_vec(), Error::UnsupportedImage),
        (
            "svg",
            br#"<svg xmlns="http://www.w3.org/2000/svg"/>"#.to_vec(),
            Error::UnsupportedImage,
        ),
        ("too small to read", small, Error::ImageDimensions),
        ("decompression bomb", bomb, Error::ImageDimensions),
        (
            "truncated jpeg",
            vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F', b'I', b'F'],
            Error::ImageCorrupt,
        ),
    ] {
        assert_eq!(refusal(&data), Some(want.to_string()), "{name}");
    }
}

#[test]
fn refuses_a_jpeg_cut_off_partway() {
    let mut photo = encode_jpeg(&checkerboard(1200, 800, 6, 220, 40), 1200, 800);
    photo.truncate(photo.len() / 2);
    assert!(matches!(accept(&photo), Err(Error::ImageCorrupt)));
}

#[test]
fn quality_keeps_the_stored_shape() {
    let quality = Quality {
        width: 1000,
        height: 700,
        sharpness: 12.0,
        ..Quality::default()
    };
    assert_eq!(
        serde_json::to_string(&quality).expect("json"),
        r#"{"Width":1000,"Height":700,"Sharpness":12,"GlareFraction":0,"MeanLuma":0,"Problems":null}"#
    );
}
