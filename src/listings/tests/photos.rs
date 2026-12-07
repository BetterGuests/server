use std::sync::Arc;

use jpeg_encoder::{ColorType, Encoder};
use uuid::Uuid;

use super::super::fingerprint::fingerprint_of;
use super::super::photo::{EXIF_ORIENTATION_TAG, EXIF_SHORT_TYPE, card_version_of};
use super::super::service::{card_key_of, valid_photo_key};
use super::super::*;
use super::stubs::*;

fn dimensions(jpeg: &[u8]) -> (u32, u32) {
    let picture =
        image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg).expect("decode card");
    (picture.width(), picture.height())
}

#[test]
fn a_card_version_keeps_its_shape_within_the_card_edge() {
    for (width, height, expected) in [
        (2400, 1600, (960, 640)),
        (1500, 2000, (720, 960)),
        (1001, 667, (960, 640)),
        (3000, 2, (960, 1)),
    ] {
        let source = jpeg_of(width, height);
        let Some(card) = card_version_of(&source) else {
            assert_eq!(height, 2, "no card version for {width}x{height}");
            continue;
        };
        assert_eq!(dimensions(&card), expected);
        assert!(card.len() < source.len());
    }
}

#[test]
fn a_card_version_averages_the_source_pixels() {
    let flat = [200, 100, 50].repeat(2000 * 1000);
    let source = jpeg_from(&flat, 2000, 1000, 100);
    let card = card_version_of(&source).expect("card");
    let decoded = image::load_from_memory(&card).expect("decode").into_rgb8();
    for (channel, wanted) in decoded
        .get_pixel(480, 240)
        .0
        .into_iter()
        .zip([200, 100, 50])
    {
        assert!(
            (i32::from(channel) - wanted).abs() <= 4,
            "{channel} {wanted}"
        );
    }
}

#[test]
fn photos_that_cannot_be_safely_resized_get_no_card_version() {
    let mut transparent = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_raw(2000, 1000, picture(2000, 1000))
        .expect("picture")
        .write_to(&mut transparent, image::ImageFormat::Png)
        .expect("encode png");
    let large = jpeg_of(2000, 1000);
    let rotated = [&large[..2], b"\xff\xe1\x00\x08Exif\x00\x00", &large[2..]].concat();
    let mut declared_huge = large.clone();
    let frame = large
        .windows(2)
        .position(|pair| pair == b"\xff\xc0")
        .expect("frame header");
    declared_huge[frame + 5..frame + 9].fill(0xff);

    for (name, source) in [
        ("already small", jpeg_of(960, 640)),
        ("not a JPEG", transparent.into_inner()),
        ("not an image", b"<html></html>".to_vec()),
        ("orientation kept in EXIF", rotated),
        ("too many pixels to decode", declared_huge),
        ("cut off", large[..large.len() / 3].to_vec()),
    ] {
        assert_eq!(
            card_version_of(&source).map(|card| card.len()),
            None,
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_checked_photo_is_stored_with_its_card_version() {
    for screened in [true, false] {
        let mut harness = Harness::new();
        if screened {
            harness = harness.screened_by(Arc::new(ScreenerStub::default()));
        }
        let content = jpeg_of(2000, 1500);
        harness.objects.set_content(content.clone());
        let upload = harness.own_key();

        harness.add(&upload, "").await.expect("added");

        let stored = harness.store.only_photo().object_key;
        let card = card_key_of(&stored).expect("sized key");
        assert!(stored != upload && valid_photo_key(&stored, harness.listing_id));
        let written = harness.objects.written();
        assert!(
            written.get(&stored) == Some(&content),
            "screened {screened}"
        );
        assert!(written.get(&card).is_some_and(|card| !card.is_empty()));
        assert!(harness.objects.deleted().contains(&upload));
    }
}

#[tokio::test]
async fn a_small_photo_keeps_its_upload_when_screening_is_off() {
    let harness = Harness::new();
    harness.objects.set_content(jpeg_of(400, 300));
    let upload = harness.own_key();
    harness.add(&upload, "").await.expect("added");
    assert_eq!(harness.store.only_photo().object_key, upload);
    assert!(harness.objects.written().is_empty() && harness.objects.deleted().is_empty());
}

#[tokio::test]
async fn resending_a_resized_upload_says_it_was_already_added() {
    let harness = Harness::new();
    harness.objects.set_content(jpeg_of(2000, 1500));
    let upload = harness.own_key();
    harness.add(&upload, "").await.expect("added");
    let outcome = harness.add(&upload, "").await;
    assert!(matches!(outcome, Err(Error::PhotoAlreadyAdded)));
}

fn sized_key(harness: &Harness) -> String {
    harness.own_key().replace(".jpg", ".sized.jpg")
}

#[tokio::test]
async fn hosts_cannot_attach_a_server_named_photo_key() {
    let harness = Harness::new();
    let outcome = harness.add(&sized_key(&harness), "").await;
    assert!(matches!(outcome, Err(Error::InvalidPhotoKey)));
}

#[tokio::test]
async fn removing_a_resized_photo_removes_both_files() {
    let harness = Harness::new();
    let removed = sized_key(&harness);
    harness.store.state().removed.clone_from(&removed);
    let card = card_key_of(&removed).expect("card key");
    harness
        .service
        .remove_photo(harness.store.owner, harness.listing_id, Uuid::new_v4())
        .await
        .expect("removed");
    assert_eq!(harness.objects.deleted(), vec![removed, card]);
}

fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
    let length = (body.len() as u16 + 2).to_be_bytes();
    [&[0xff, marker], &length[..], body].concat()
}

fn with_segments(source: &[u8], segments: &[&[u8]]) -> Vec<u8> {
    [&source[..2], &segments.concat(), &source[2..]].concat()
}

fn exif_segment(little: bool, tag: u16, value: u16) -> Vec<u8> {
    let short = |value: u16| {
        if little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    };
    let long = |value: u32| {
        if little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    };
    let mark: &[u8] = if little { b"II" } else { b"MM" };
    let tiff = [
        mark,
        &short(42),
        &long(8),
        &short(1),
        &short(tag),
        &short(EXIF_SHORT_TYPE),
        &long(1),
        &short(value),
        &short(0),
        &long(0),
    ]
    .concat();
    segment(0xe1, &[&b"Exif\x00\x00"[..], &tiff].concat())
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|part| part == needle)
}

#[test]
fn only_upright_photos_with_camera_metadata_are_resized() {
    let source = jpeg_of(2000, 1000);
    let unrelated_tag = 0x010f;
    for (name, extra, resized) in [
        (
            "upright, big endian",
            exif_segment(false, EXIF_ORIENTATION_TAG, 1),
            true,
        ),
        (
            "upright, little endian",
            exif_segment(true, EXIF_ORIENTATION_TAG, 1),
            true,
        ),
        (
            "no orientation recorded",
            exif_segment(false, unrelated_tag, 7),
            true,
        ),
        (
            "turned a quarter",
            exif_segment(false, EXIF_ORIENTATION_TAG, 6),
            false,
        ),
        (
            "upside down",
            exif_segment(true, EXIF_ORIENTATION_TAG, 3),
            false,
        ),
        (
            "unknown value",
            exif_segment(false, EXIF_ORIENTATION_TAG, 0),
            false,
        ),
        (
            "entries cut off",
            segment(0xe1, b"Exif\x00\x00MM\x00\x2a\x00\x00\x00\x08\x00\x05"),
            false,
        ),
        (
            "directory beyond the data",
            segment(0xe1, b"Exif\x00\x00MM\x00\x2a\xff\xff\xff\xff"),
            false,
        ),
        (
            "unknown byte order",
            segment(0xe1, b"Exif\x00\x00XX\x00\x2a\x00\x00\x00\x08\x00\x00"),
            false,
        ),
    ] {
        let card = card_version_of(&with_segments(&source, &[&extra]));
        assert_eq!(card.is_some(), resized, "{name}");
        assert!(
            !card.is_some_and(|card| contains(&card, b"Exif")),
            "{name} kept camera metadata"
        );
    }
}

#[test]
fn one_turned_exif_block_is_enough_to_keep_the_original() {
    let source = with_segments(
        &jpeg_of(2000, 1000),
        &[
            &exif_segment(false, EXIF_ORIENTATION_TAG, 1),
            &exif_segment(false, EXIF_ORIENTATION_TAG, 8),
        ],
    );
    assert!(card_version_of(&source).is_none());
}

#[test]
fn a_card_version_keeps_the_colour_profile() {
    let first = segment(0xe2, b"ICC_PROFILE\x00\x01\x02first half");
    let second = segment(0xe2, b"ICC_PROFILE\x00\x02\x02second half");
    let unrelated = segment(0xe2, b"MPF\x00not a colour profile");
    let source = with_segments(&jpeg_of(2000, 1000), &[&first, &unrelated, &second]);

    let card = card_version_of(&source).expect("card");

    assert!(contains(&card, &[first, second].concat()));
    assert!(!contains(&card, b"MPF"));
    assert_eq!(dimensions(&card), (960, 480));
}

#[test]
fn greyscale_photos_keep_the_original() {
    let grey: Vec<u8> = (0..2000 * 1000).map(|index| (index * 7) as u8).collect();
    let mut source = Vec::new();
    Encoder::new(&mut source, 95)
        .encode(&grey, 2000, 1000, ColorType::Luma)
        .expect("encode grey");
    assert!(card_version_of(&source).is_none());
}

fn scene(width: usize, height: usize, shade: fn(f64, f64) -> u8, quality: u8) -> Vec<u8> {
    let pixels: Vec<u8> = (0..height)
        .flat_map(|y| {
            (0..width).flat_map(move |x| {
                let level = shade(x as f64 / width as f64, y as f64 / height as f64);
                [level, level / 2, 255 - level]
            })
        })
        .collect();
    jpeg_from(&pixels, width, height, quality)
}

fn porch(x: f64, y: f64) -> u8 {
    if y > 0.6 {
        return (40.0 + 80.0 * x) as u8;
    }
    if x > 0.3 && x < 0.7 && y > 0.25 {
        return 220;
    }
    (150.0 - 100.0 * y) as u8
}

fn kitchen(x: f64, y: f64) -> u8 {
    if ((x * 6.0) as i32 + (y * 4.0) as i32) % 2 == 0 {
        return 230;
    }
    (30.0 + 60.0 * y) as u8
}

#[test]
fn the_same_photo_resaved_at_another_size_matches() {
    let original = fingerprint_of(&scene(1200, 900, porch, 90));
    let resaved = fingerprint_of(&scene(640, 480, porch, 60));
    assert!(original != PhotoFingerprint::NONE && original.same_image_as(resaved));
}

#[test]
fn different_photos_do_not_match() {
    let porch = fingerprint_of(&scene(800, 600, porch, 85));
    assert!(!porch.same_image_as(fingerprint_of(&scene(800, 600, kitchen, 85))));
}

#[test]
fn unreadable_photos_never_match() {
    let unreadable = fingerprint_of(b"not an image");
    assert_eq!(unreadable, PhotoFingerprint::NONE);
    assert!(!unreadable.same_image_as(unreadable));
}

#[tokio::test]
async fn a_photo_listed_before_fingerprints_still_counts_as_a_duplicate() {
    let harness = Harness::new();
    harness.store.state().setup.photos = vec![ListingPhoto {
        id: Uuid::new_v4(),
        object_key: harness.own_key(),
        screening: PhotoScreening::PASSED,
        ..ListingPhoto::default()
    }];
    harness.objects.set_content(scene(1000, 750, porch, 80));
    let outcome = harness.add(&harness.own_key(), "").await;
    assert!(matches!(outcome, Err(Error::DuplicatePhoto)));
}

#[tokio::test]
async fn a_lookalike_added_while_the_check_ran_is_refused_and_discarded() {
    let harness = Harness::new();
    harness.objects.set_content(scene(1200, 900, porch, 90));
    harness.add(&harness.own_key(), "").await.expect("first");
    {
        let mut state = harness.store.state();
        state.racing_photos = std::mem::take(&mut state.setup.photos);
    }
    harness.objects.set_content(scene(900, 675, porch, 75));
    let racing = harness.own_key();
    let outcome = harness.add(&racing, "").await;
    assert!(matches!(outcome, Err(Error::DuplicatePhoto)));
    assert!(harness.objects.deleted().contains(&racing));
}

#[tokio::test]
async fn a_duplicate_photo_is_refused_and_its_upload_discarded() {
    let harness = Harness::new();
    harness.objects.set_content(scene(1200, 900, porch, 90));
    harness.add(&harness.own_key(), "").await.expect("first");

    harness.objects.set_content(scene(800, 600, porch, 70));
    let again = harness.own_key();
    let outcome = harness.add(&again, "").await;
    assert!(matches!(outcome, Err(Error::DuplicatePhoto)));
    assert!(harness.objects.deleted().contains(&again));

    harness.objects.set_content(scene(1200, 900, kitchen, 90));
    let setup = harness
        .add(&harness.own_key(), "")
        .await
        .expect("different");
    assert_eq!(setup.photos.len(), 2);
}
