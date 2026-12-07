use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::photo::bounded_card_version_of;
use super::service::{
    MAX_PHOTO_BYTES, SIZED_PHOTO_SUFFIX, card_key_of, remove_photo_files, server_photo_base,
    write_sized_photo,
};
use super::{
    BackfillReport, CardBackfillFiles, CardBackfillStore, Error, PhotoKeyChange, PhotoToResize,
};

pub struct CardBackfillService {
    store: Arc<dyn CardBackfillStore>,
    files: Arc<dyn CardBackfillFiles>,
}

impl CardBackfillService {
    pub fn new(store: Arc<dyn CardBackfillStore>, files: Arc<dyn CardBackfillFiles>) -> Self {
        Self { store, files }
    }

    pub async fn preview(&self, stop: &CancellationToken) -> (BackfillReport, Result<(), Error>) {
        self.run(false, stop).await
    }

    pub async fn apply(&self, stop: &CancellationToken) -> (BackfillReport, Result<(), Error>) {
        self.run(true, stop).await
    }

    async fn run(
        &self,
        apply: bool,
        stop: &CancellationToken,
    ) -> (BackfillReport, Result<(), Error>) {
        let mut report = BackfillReport::default();
        let photos = match self.store.published_photos().await {
            Ok(photos) => photos,
            Err(error) => {
                return (report, Err(Error::context("list published photos", error)));
            }
        };
        report.photos = photos.len();
        for photo in &photos {
            if stop.is_cancelled() {
                return (report, Err(Error::Other("context canceled".into())));
            }
            if photo.object_key.ends_with(SIZED_PHOTO_SUFFIX) {
                report.already_sized += 1;
                continue;
            }
            let original = match self.files.read(&photo.object_key, MAX_PHOTO_BYTES).await {
                Ok(original) => original,
                Err(error) => {
                    tracing::warn!(photo = %photo.photo_id, %error, "Read listing photo");
                    report.failed += 1;
                    continue;
                }
            };
            let Some(card) = bounded_card_version_of(&original).await else {
                report.kept_original += 1;
                continue;
            };
            report.resizable += 1;
            report.original_bytes += original.len();
            report.card_bytes += card.len();
            if apply && let Err(error) = self.replace(photo, original, card, &mut report).await {
                tracing::warn!(photo = %photo.photo_id, %error, "Resize listing photo");
                report.failed += 1;
            }
        }
        (report, Ok(()))
    }

    async fn replace(
        &self,
        photo: &PhotoToResize,
        original: Vec<u8>,
        card: Vec<u8>,
        report: &mut BackfillReport,
    ) -> Result<(), Error> {
        let sized_key = server_photo_base(photo.listing_id, &photo.object_key) + SIZED_PHOTO_SUFFIX;
        write_sized_photo(self.files.as_ref(), &sized_key, original, card).await?;
        let changed = self
            .store
            .replace_photo_key(photo, &sized_key)
            .await
            .map_err(|error| Error::Other(format!("point photo at {sized_key}: {error}").into()))?;
        if !changed {
            let card_key = card_key_of(&sized_key).unwrap_or_default();
            remove_photo_files(self.files.as_ref(), &[&sized_key, &card_key]).await;
            return Ok(());
        }
        report.resized += 1;
        report.changes.push(PhotoKeyChange {
            photo_id: photo.photo_id,
            from: photo.object_key.clone(),
            to: sized_key,
        });
        Ok(())
    }
}
