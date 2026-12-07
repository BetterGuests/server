use std::io::Cursor;

use image::{DynamicImage, ImageFormat, RgbImage};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use super::service::*;
use super::{Error, clean};

const LOCATION: &[u8] = b"GPS 35.9606N 83.9207W";
const FUZZ_ROUNDS: usize = 20_000;

fn encoded(format: ImageFormat) -> Vec<u8> {
    let mut buffer = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(RgbImage::new(8, 6))
        .write_to(&mut buffer, format)
        .unwrap();
    buffer.into_inner()
}

fn contains(data: &[u8], wanted: &[u8]) -> bool {
    data.windows(wanted.len()).any(|window| window == wanted)
}

fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
    let mut segment = vec![MARKER_PREFIX, marker];
    segment.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    segment.extend_from_slice(body);
    segment
}

#[test]
fn a_jpeg_loses_its_location_comments_and_trailing_files() {
    let plain = encoded(ImageFormat::Jpeg);
    let exif = [
        EXIF_HEADER,
        &orientation_only(UPRIGHT_ORIENTATION),
        LOCATION,
    ]
    .concat();
    let xmp = [b"http://ns.adobe.com/xap/1.0/\x00".as_slice(), LOCATION].concat();
    let tagged = [
        &plain[..2],
        &segment(MARKER_APPLICATION_1, &exif),
        &segment(MARKER_APPLICATION_1, &xmp),
        &segment(MARKER_COMMENT, LOCATION),
        &plain[2..],
        LOCATION,
    ]
    .concat();
    let cleaned = clean(&tagged).unwrap();
    assert!(!contains(&cleaned, LOCATION), "location kept");
    image::load_from_memory_with_format(&cleaned, ImageFormat::Jpeg)
        .expect("the cleaned photo no longer opens");
    assert_eq!(
        clean(&cleaned).unwrap(),
        cleaned,
        "cleaning twice changed it"
    );
}

#[test]
fn a_turned_jpeg_stays_turned_with_nothing_else() {
    let plain = encoded(ImageFormat::Jpeg);
    let exif = [EXIF_HEADER, &orientation_only(6), LOCATION].concat();
    let cleaned = clean(
        &[
            &plain[..2],
            &segment(MARKER_APPLICATION_1, &exif),
            &plain[2..],
        ]
        .concat(),
    )
    .unwrap();
    assert!(!contains(&cleaned, LOCATION), "location kept");
    let at = cleaned
        .windows(EXIF_HEADER.len())
        .position(|window| window == EXIF_HEADER)
        .expect("orientation lost");
    assert_eq!(
        orientation_in(&cleaned[at + EXIF_HEADER.len()..], UPRIGHT_ORIENTATION),
        6
    );
}

fn png_chunk(kind: &[u8], body: &[u8]) -> Vec<u8> {
    let mut chunk = (body.len() as u32).to_be_bytes().to_vec();
    chunk.extend_from_slice(kind);
    chunk.extend_from_slice(body);
    chunk.extend_from_slice(&[0; 4]);
    chunk
}

#[test]
fn a_png_loses_its_text_and_refuses_animation() {
    let plain = encoded(ImageFormat::Png);
    let after_header = PNG_SIGNATURE.len() + PNG_CHUNK_OVERHEAD + 13;
    let with = |extra: &[u8]| [&plain[..after_header], extra, &plain[after_header..]].concat();
    let metadata = [png_chunk(b"eXIf", LOCATION), png_chunk(b"tEXt", LOCATION)].concat();
    assert_eq!(clean(&with(&metadata)).unwrap(), plain, "metadata kept");
    assert_eq!(
        clean(&with(&png_chunk(b"acTL", &[0; 8]))),
        Err(Error::Animated)
    );
}

fn webp(chunks: &[&[u8]]) -> Vec<u8> {
    let body = chunks.concat();
    let size = ((body.len() + 4) as u32).to_le_bytes();
    [b"RIFF".as_slice(), &size, b"WEBP", &body].concat()
}

fn flags(bits: u8) -> Vec<u8> {
    let mut body = vec![bits];
    body.extend_from_slice(&[0; 9]);
    webp_chunk(b"VP8X", &body)
}

#[test]
fn a_webp_loses_its_location_and_refuses_animation() {
    let frame = webp_chunk(b"VP8 ", b"frame");
    let mut tagged = webp(&[
        &flags(WEBP_EXIF_BIT | WEBP_XMP_BIT),
        &frame,
        &webp_chunk(b"EXIF", LOCATION),
        &webp_chunk(b"XMP ", LOCATION),
    ]);
    tagged.extend_from_slice(LOCATION);
    assert_eq!(clean(&tagged).unwrap(), webp(&[&flags(0), &frame]));
    for animated in [
        webp(&[&flags(WEBP_ANIMATION_BIT), &frame]),
        webp(&[&frame, &webp_chunk(b"ANMF", b"later")]),
    ] {
        assert_eq!(clean(&animated), Err(Error::Animated));
    }
}

#[test]
fn a_turned_webp_keeps_only_its_orientation() {
    let frame = webp_chunk(b"VP8 ", b"frame");
    let exif = [EXIF_HEADER, &orientation_only(8), LOCATION].concat();
    let tagged = webp(&[&flags(WEBP_EXIF_BIT), &frame, &webp_chunk(b"EXIF", &exif)]);
    let turned = webp_chunk(b"EXIF", &orientation_only(8));
    assert_eq!(
        clean(&tagged).unwrap(),
        webp(&[&flags(WEBP_EXIF_BIT), &frame, &turned])
    );
}

#[test]
fn broken_and_unknown_files_are_refused() {
    let jpeg = encoded(ImageFormat::Jpeg);
    let png = encoded(ImageFormat::Png);
    let cases: [(&str, Vec<u8>); 6] = [
        ("empty", Vec::new()),
        ("text", b"not a photo".to_vec()),
        ("cut jpeg", jpeg[..20].to_vec()),
        ("cut png", png[..30].to_vec()),
        ("empty webp", webp(&[])),
        ("lying lengths", webp(&[b"VP8 \xff\xff\xff\x7f"])),
    ];
    for (name, data) in cases {
        assert_eq!(clean(&data), Err(Error::Unreadable), "{name}");
    }
}

#[test]
fn cleaning_never_panics() {
    let seeds = [
        vec![
            MARKER_PREFIX,
            MARKER_START_OF_IMAGE,
            MARKER_PREFIX,
            MARKER_START_OF_SCAN,
            0,
            2,
        ],
        webp(&[&webp_chunk(b"VP8 ", b"x")]),
        [
            PNG_SIGNATURE,
            &png_chunk(b"IDAT", b""),
            &png_chunk(b"IEND", b""),
        ]
        .concat(),
        encoded(ImageFormat::Jpeg),
        webp(&[
            &flags(WEBP_EXIF_BIT),
            &webp_chunk(b"EXIF", &orientation_only(3)),
        ]),
    ];
    let mut random = StdRng::seed_from_u64(1);
    for seed in &seeds {
        let _ = clean(seed);
    }
    for round in 0..FUZZ_ROUNDS {
        let mut data = seeds[round % seeds.len()].clone();
        for _ in 0..random.random_range(1..6) {
            let at = random.random_range(0..data.len());
            data[at] = random.random();
        }
        data.truncate(random.random_range(0..=data.len()));
        if data.is_empty() {
            data.push(random.random());
        }
        let _ = clean(&data);
    }
}
