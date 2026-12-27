use std::sync::Arc;

use axum::http::StatusCode;
use uuid::Uuid;

use super::super::http::media_result;
use super::super::service::{MAX_SCREENED_PHOTO_BYTES, valid_photo_key};
use super::super::*;
use super::stubs::*;

fn harness_with(screener: Arc<ScreenerStub>, content: Vec<u8>) -> Harness {
    let harness = Harness::new().screened_by(screener);
    harness.objects.set_content(content);
    harness
}

fn passing() -> Arc<ScreenerStub> {
    Arc::new(ScreenerStub::default())
}

fn broken() -> Arc<ScreenerStub> {
    Arc::new(ScreenerStub {
        down: true,
        ..ScreenerStub::default()
    })
}

fn waiting(harness: &Harness) -> ListingPhoto {
    ListingPhoto {
        id: Uuid::new_v4(),
        object_key: harness.own_key(),
        screening: PhotoScreening::PENDING,
        ..ListingPhoto::default()
    }
}

#[tokio::test]
async fn an_upload_returns_before_the_photo_is_checked() {
    let screener = passing();
    let mut harness = harness_with(screener.clone(), tiny_jpeg());
    let later = Arc::new(Queued::default());
    harness.service.background = later.clone();

    let setup = harness.add(&harness.own_key(), "").await.expect("added");

    assert_eq!(screener.calls(), 0);
    assert_eq!(setup.photos.len(), 1);
    assert_eq!(setup.photos[0].screening, PhotoScreening::PENDING);
    let work = lock(&later.0).pop().expect("queued screening");
    work.await;
    assert_eq!(screener.calls(), 1);
    assert_eq!(harness.store.only_photo().screening, PhotoScreening::PASSED);
}

#[tokio::test]
async fn a_screened_photo_is_stored_under_a_key_the_host_cannot_overwrite() {
    let harness = harness_with(passing(), tiny_jpeg());
    let upload = harness.own_key();
    harness.add(&upload, "").await.expect("added");
    let stored = harness.store.only_photo().object_key;
    assert!(stored != upload && valid_photo_key(&stored, harness.listing_id));
    assert_eq!(harness.objects.written().get(&stored), Some(&tiny_jpeg()));
    assert!(harness.objects.deleted().contains(&upload));
}

#[tokio::test]
async fn a_refused_photo_stays_on_the_listing_with_its_reason() {
    let screener = Arc::new(ScreenerStub {
        refusal: Some(PhotoRefusal::UNRELATED),
        ..ScreenerStub::default()
    });
    let harness = harness_with(screener, tiny_jpeg());
    let upload = harness.own_key();
    harness.add(&upload, "").await.expect("added");
    let photo = harness.store.only_photo();
    assert_eq!(photo.screening, PhotoScreening::REFUSED);
    assert_eq!(photo.refusal, Some(PhotoRefusal::UNRELATED));
    assert_eq!(photo.object_key, upload);
    assert!(harness.objects.written().is_empty() && harness.objects.deleted().is_empty());
}

#[tokio::test]
async fn an_unsure_photo_waits_for_the_team_under_its_checked_key() {
    let screener = Arc::new(ScreenerStub {
        refusal: Some(PhotoRefusal::UNRELATED),
        unsure: true,
        ..ScreenerStub::default()
    });
    let harness = harness_with(screener, tiny_jpeg());
    let upload = harness.own_key();
    harness.add(&upload, "").await.expect("added");
    let photo = harness.store.only_photo();
    assert_eq!(photo.screening, PhotoScreening::REVIEW);
    assert_eq!(photo.refusal, None);
    assert!(photo.object_key != upload && harness.objects.deleted().contains(&upload));
    let shown = serde_json::to_value(&photo).expect("json");
    assert_eq!(shown["screening"], "pending");
}

#[tokio::test]
async fn a_file_that_is_not_a_still_photo_is_refused_at_upload() {
    let animated = b"RIFF\x12\x00\x00\x00WEBPANIM\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00";
    for content in [b"<html></html>".to_vec(), animated.to_vec()] {
        let harness = harness_with(passing(), content);
        let upload = harness.own_key();
        let outcome = harness.add(&upload, "").await;
        assert!(matches!(outcome, Err(Error::PhotoRejected)));
        assert!(harness.store.state().added.is_empty());
        assert!(harness.objects.deleted().contains(&upload));
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|part| part == needle)
}

#[tokio::test]
async fn the_stored_photo_never_keeps_hidden_details() {
    let secret = b"GPS 35.9606N";
    let plain = tiny_jpeg();
    let comment = [&[0xff, 0xfe, 0, secret.len() as u8 + 2][..], secret].concat();
    let harness = harness_with(passing(), [&plain[..2], &comment, &plain[2..]].concat());
    harness.add(&harness.own_key(), "").await.expect("added");
    let written = harness.objects.written();
    assert!(written.len() >= 2, "{:?}", written.keys());
    for (key, stored) in written {
        assert!(!contains(&stored, secret), "{key} keeps hidden details");
    }
}

#[tokio::test]
async fn an_unavailable_screener_leaves_the_photo_pending() {
    let harness = harness_with(broken(), tiny_jpeg());
    harness.add(&harness.own_key(), "").await.expect("added");
    assert_eq!(
        harness.store.only_photo().screening,
        PhotoScreening::PENDING
    );
}

#[tokio::test]
async fn a_photo_too_large_to_check_is_refused_at_upload() {
    let harness = Harness::new().screened_by(passing());
    harness.objects.state().info.size = MAX_SCREENED_PHOTO_BYTES as i64 + 1;
    let upload = harness.own_key();
    let error = harness.add(&upload, "").await.expect_err("too large");
    assert!(matches!(error, Error::PhotoTooLargeToCheck));
    let response = media_result::<Setup>(StatusCode::CREATED, Err(error));
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(harness.store.state().added.is_empty());
    assert!(harness.objects.deleted().contains(&upload));
}

#[tokio::test]
async fn photos_are_added_checked_when_screening_is_off() {
    let harness = Harness::new();
    harness.add(&harness.own_key(), "").await.expect("added");
    assert_eq!(harness.store.only_photo().screening, PhotoScreening::PASSED);
}

#[tokio::test]
async fn publishing_checks_photos_still_waiting() {
    let screener = passing();
    let harness = harness_with(screener.clone(), tiny_jpeg());
    let mut passed = waiting(&harness);
    passed.screening = PhotoScreening::PASSED;
    harness.store.state().setup.photos = vec![waiting(&harness), passed];
    harness
        .service
        .screen_pending_photos(harness.store.owner, harness.listing_id)
        .await
        .expect("screened");
    assert_eq!(screener.calls(), 1);
    assert_eq!(harness.store.photos()[0].screening, PhotoScreening::PASSED);
}

#[tokio::test]
async fn publishing_fails_when_a_waiting_photo_cannot_be_checked() {
    let harness = harness_with(broken(), tiny_jpeg());
    harness.store.state().setup.photos = vec![waiting(&harness)];
    let outcome = harness
        .service
        .screen_pending_photos(harness.store.owner, harness.listing_id)
        .await;
    assert!(matches!(outcome, Err(Error::PhotoCheckFailed(_))));
}

#[tokio::test]
async fn a_photo_removed_while_being_checked_leaves_no_copy_behind() {
    let harness = harness_with(passing(), tiny_jpeg());
    harness
        .service
        .screen_photo(harness.store.owner, harness.listing_id, &waiting(&harness))
        .await
        .expect("screened");
    let deleted = harness.objects.deleted();
    for key in harness.objects.written().keys() {
        assert!(deleted.contains(key), "{key} was left behind");
    }
}

#[tokio::test]
async fn adding_an_existing_photo_again_leaves_it_in_place() {
    let screener = passing();
    let harness = Harness::new().screened_by(screener.clone());
    let existing = harness.own_key();
    harness.store.state().setup.photos = vec![ListingPhoto {
        object_key: existing.clone(),
        ..ListingPhoto::default()
    }];
    let outcome = harness.add(&existing, "").await;
    assert!(matches!(outcome, Err(Error::PhotoAlreadyAdded)));
    assert_eq!(screener.calls(), 0);
    assert!(harness.objects.deleted().is_empty());
}

#[tokio::test(start_paused = true)]
async fn publishing_does_not_outwait_the_connection() {
    let screener = Arc::new(ScreenerStub {
        slow: true,
        ..ScreenerStub::default()
    });
    let harness = harness_with(screener, tiny_jpeg());
    harness.store.state().setup.photos = vec![waiting(&harness)];
    let outcome = harness
        .service
        .screen_pending_photos(harness.store.owner, harness.listing_id)
        .await;
    assert!(matches!(outcome, Err(Error::PhotosStillChecking)));
}
