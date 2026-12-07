use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::super::service::{card_key_of, valid_photo_key};
use super::super::*;
use super::stubs::*;

struct BackfillStoreStub {
    photos: Mutex<Vec<PhotoToResize>>,
    replaced: Mutex<Vec<(Uuid, String)>>,
    changed: bool,
    down: bool,
}

#[async_trait]
impl CardBackfillStore for BackfillStoreStub {
    async fn published_photos(&self) -> Result<Vec<PhotoToResize>, Error> {
        Ok(lock(&self.photos).clone())
    }

    async fn replace_photo_key(&self, photo: &PhotoToResize, new_key: &str) -> Result<bool, Error> {
        lock(&self.replaced).push((photo.photo_id, new_key.to_owned()));
        if self.down {
            return Err(Error::Other("connection lost".into()));
        }
        Ok(self.changed)
    }
}

fn harness(
    changed: bool,
    down: bool,
) -> (Arc<BackfillStoreStub>, Arc<PhotoObjectsStub>, PhotoToResize) {
    let listing_id = Uuid::new_v4();
    let photo = PhotoToResize {
        host_id: Uuid::new_v4(),
        listing_id,
        photo_id: Uuid::new_v4(),
        object_key: own_key(listing_id),
    };
    let store = Arc::new(BackfillStoreStub {
        photos: Mutex::new(vec![photo.clone()]),
        replaced: Mutex::default(),
        changed,
        down,
    });
    (store, PhotoObjectsStub::holding(jpeg_of(2000, 1500)), photo)
}

async fn run(
    store: &Arc<BackfillStoreStub>,
    files: &Arc<PhotoObjectsStub>,
    apply: bool,
) -> BackfillReport {
    let service = CardBackfillService::new(store.clone(), files.clone());
    let stop = CancellationToken::new();
    let (report, outcome) = if apply {
        service.apply(&stop).await
    } else {
        service.preview(&stop).await
    };
    outcome.expect("backfill");
    report
}

#[tokio::test]
async fn a_backfill_preview_changes_nothing() {
    let (store, files, _) = harness(true, false);
    let report = run(&store, &files, false).await;
    assert!(files.written().is_empty() && files.deleted().is_empty());
    assert!(lock(&store.replaced).is_empty());
    assert_eq!((report.resizable, report.resized), (1, 0));
    assert_eq!(report.original_bytes, files.state().content.len());
    assert!(report.card_bytes > 0 && report.card_bytes < report.original_bytes);
}

#[tokio::test]
async fn a_backfill_points_the_photo_at_its_new_files_and_keeps_the_original() {
    let (store, files, photo) = harness(true, false);
    let report = run(&store, &files, true).await;
    let new_key = lock(&store.replaced)[0].1.clone();
    let card = card_key_of(&new_key).expect("sized key");
    assert!(valid_photo_key(&new_key, photo.listing_id));
    let written = files.written();
    assert!(!written[&new_key].is_empty() && !written[&card].is_empty());
    assert!(files.deleted().is_empty());
    assert_eq!(report.resized, 1);
    assert_eq!(
        report.changes,
        vec![PhotoKeyChange {
            photo_id: photo.photo_id,
            from: photo.object_key,
            to: new_key,
        }]
    );
}

#[tokio::test]
async fn a_backfill_skips_photos_that_need_no_card() {
    let (store, files, _) = harness(true, false);
    lock(&store.photos)[0].object_key = "listings/a/one.sized.jpg".to_owned();
    let report = run(&store, &files, true).await;
    assert_eq!(
        (report.already_sized, report.kept_original, report.resized),
        (1, 0, 0)
    );
    assert!(files.written().is_empty());

    let (store, files, _) = harness(true, false);
    files.set_content(b"not a large picture".to_vec());
    let report = run(&store, &files, true).await;
    assert_eq!(
        (report.already_sized, report.kept_original, report.resized),
        (0, 1, 0)
    );
    assert!(files.written().is_empty());
}

#[tokio::test]
async fn a_backfill_removes_new_files_only_when_the_photo_surely_did_not_change() {
    for (down, removed, failed) in [(false, 2, 0), (true, 0, 1)] {
        let (store, files, _) = harness(false, down);
        let report = run(&store, &files, true).await;
        assert_eq!((report.resized, report.failed), (0, failed));
        assert_eq!(files.deleted().len(), removed);
    }
}
