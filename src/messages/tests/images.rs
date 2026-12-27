use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use uuid::Uuid;

use super::super::*;
use crate::listings::{BoxError, PhotoRefusal, PhotoScreener, PhotoVerdict};
use crate::object_store;

#[derive(Default)]
struct Bucket(Mutex<HashMap<String, Vec<u8>>>);

fn missing() -> object_store::Error {
    object_store::Error::Operation {
        operation: "read",
        reason: "missing".to_owned(),
        code: None,
    }
}

#[async_trait]
impl object_store::Store for Bucket {
    async fn presign_upload(
        &self,
        key: &str,
        _: &str,
        _: i64,
        _: Duration,
    ) -> Result<String, object_store::Error> {
        Ok(format!("https://storage.example/{key}"))
    }

    async fn presign_download(
        &self,
        key: &str,
        _: Duration,
    ) -> Result<String, object_store::Error> {
        Ok(format!("https://storage.example/{key}"))
    }

    async fn stat(&self, key: &str) -> Result<object_store::Info, object_store::Error> {
        let objects = self.0.lock().unwrap();
        let data = objects.get(key).ok_or_else(missing)?;
        Ok(object_store::Info {
            size: data.len() as i64,
            content_type: "image/jpeg".to_owned(),
        })
    }

    async fn read(&self, key: &str, _: u64) -> Result<Vec<u8>, object_store::Error> {
        self.0.lock().unwrap().get(key).cloned().ok_or_else(missing)
    }

    async fn write(&self, key: &str, _: &str, data: Vec<u8>) -> Result<(), object_store::Error> {
        self.0.lock().unwrap().insert(key.to_owned(), data);
        Ok(())
    }

    async fn remove(&self, key: &str) -> Result<(), object_store::Error> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }
}

struct Verdict(PhotoVerdict);

#[async_trait]
impl PhotoScreener for Verdict {
    async fn screen(&self, _: &[u8], _: &str) -> Result<PhotoVerdict, BoxError> {
        Ok(self.0.clone())
    }
}

fn png() -> Vec<u8> {
    let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, length) in [(b"IHDR", 13_u32), (b"IDAT", 1), (b"IEND", 0)] {
        data.extend(length.to_be_bytes());
        data.extend(kind);
        data.extend(vec![0; length as usize + 4]);
    }
    data
}

struct Upload {
    bucket: Arc<Bucket>,
    images: ChatImages,
    conversation: Uuid,
    sender: Uuid,
    key: String,
}

async fn uploaded(verdict: PhotoVerdict, data: Vec<u8>) -> Upload {
    let bucket = Arc::new(Bucket::default());
    let images = ChatImages::new(bucket.clone(), Arc::new(Verdict(verdict)));
    let (conversation, sender) = (Uuid::new_v4(), Uuid::new_v4());
    let upload = images
        .upload(conversation, sender, "image/png", 100)
        .await
        .expect("start upload");
    bucket
        .0
        .lock()
        .unwrap()
        .insert(upload.image_key.clone(), data);
    Upload {
        bucket,
        images,
        conversation,
        sender,
        key: upload.image_key,
    }
}

impl Upload {
    async fn check(&self, sender: Uuid, from_host: bool) -> Result<String, Error> {
        self.images
            .check(self.conversation, sender, &self.key, from_host)
            .await
    }

    fn holds(&self, key: &str) -> bool {
        self.bucket.0.lock().unwrap().contains_key(key)
    }
}

#[tokio::test]
async fn a_checked_photo_replaces_the_upload_and_survives_a_retry() {
    let upload = uploaded(PhotoVerdict::Refused(PhotoRefusal::UNRELATED), png()).await;
    let checked = upload.check(upload.sender, true).await.expect("check");
    assert!(upload.holds(&checked));
    assert!(!upload.holds(&upload.key));
    let again = upload.check(upload.sender, true).await.expect("retry");
    assert_eq!(again, checked);
}

#[tokio::test]
async fn someone_else_cannot_send_the_upload() {
    let upload = uploaded(PhotoVerdict::Passed, png()).await;
    let outcome = upload.check(Uuid::new_v4(), false).await;
    assert!(matches!(outcome, Err(Error::InvalidMessage(_))));
}

#[tokio::test]
async fn contact_details_are_refused_from_hosts_only() {
    let upload = uploaded(PhotoVerdict::Refused(PhotoRefusal::CONTACT_DETAILS), png()).await;
    let outcome = upload.check(upload.sender, true).await;
    assert!(matches!(outcome, Err(Error::ImageRefused(_))));
    assert!(!upload.holds(&upload.key));

    let upload = uploaded(PhotoVerdict::Refused(PhotoRefusal::CONTACT_DETAILS), png()).await;
    assert!(upload.check(upload.sender, false).await.is_ok());
}

#[tokio::test]
async fn explicit_photos_and_other_files_are_refused() {
    let upload = uploaded(PhotoVerdict::Refused(PhotoRefusal::EXPLICIT), png()).await;
    let outcome = upload.check(upload.sender, false).await;
    assert!(matches!(outcome, Err(Error::ImageRefused(_))));

    let upload = uploaded(PhotoVerdict::Passed, b"%PDF-1.7".to_vec()).await;
    let outcome = upload.check(upload.sender, false).await;
    assert!(matches!(outcome, Err(Error::ImageRefused(_))));
}

#[tokio::test]
async fn an_unsure_photo_is_held_back_only_when_it_may_be_explicit() {
    let upload = uploaded(PhotoVerdict::Unsure(PhotoRefusal::UNRELATED), png()).await;
    assert!(upload.check(upload.sender, false).await.is_ok());

    let upload = uploaded(PhotoVerdict::Unsure(PhotoRefusal::EXPLICIT), png()).await;
    let outcome = upload.check(upload.sender, false).await;
    assert!(matches!(outcome, Err(Error::ImageRefused(_))));
}
