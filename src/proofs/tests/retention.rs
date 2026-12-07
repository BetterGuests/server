use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::super::*;
use crate::auth::BoxError;

#[derive(Default)]
struct RetentionStub {
    due: Vec<DueFile>,
    marked: Mutex<Vec<Uuid>>,
}

#[async_trait]
impl AuthorityStore for RetentionStub {
    async fn expire_authority(&self, _: DateTime<Utc>) -> Result<i32, Error> {
        Ok(0)
    }
}

#[async_trait]
impl FileRetentionStore for RetentionStub {
    async fn files_due_for_deletion(&self, _: i32) -> Result<Vec<DueFile>, Error> {
        Ok(self.due.clone())
    }

    async fn mark_file_deleted(&self, proof_id: Uuid) -> Result<(), Error> {
        self.marked.lock().unwrap().push(proof_id);
        Ok(())
    }
}

struct FailingRemover(&'static str);

#[async_trait]
impl FileRemover for FailingRemover {
    async fn remove(&self, key: &str) -> Result<(), BoxError> {
        if key == self.0 {
            return Err("storage offline".into());
        }
        Ok(())
    }
}

fn due(object_key: &str) -> DueFile {
    DueFile {
        proof_id: Uuid::new_v4(),
        object_key: object_key.to_owned(),
    }
}

#[tokio::test]
async fn a_file_that_cannot_be_removed_stays_due() {
    let (kept, removed) = (due("kept"), due("removed"));
    let store = Arc::new(RetentionStub {
        due: vec![kept, removed.clone()],
        ..RetentionStub::default()
    });

    let deleted = FileRetentionService::new(store.clone(), Some(Arc::new(FailingRemover("kept"))))
        .run_once()
        .await
        .unwrap();

    assert_eq!(deleted, 1);
    assert_eq!(*store.marked.lock().unwrap(), vec![removed.proof_id]);
}
