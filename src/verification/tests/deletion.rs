use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::extract::State;
use axum::http::{StatusCode, header};
use uuid::Uuid;

use super::super::{
    DeletionResult, DeletionService, DeletionStore, Error, IdDeleter, RedactionMarker,
    RequestedDeletion, VerificationHttp, delete_id_data,
};
use crate::web::MaybeUser;

#[derive(Default)]
struct FakeDeletionStore {
    requested: Vec<RequestedDeletion>,
    request_fails: bool,
    mark_fails: bool,
    marked: Mutex<Vec<Uuid>>,
    account_id: Mutex<Uuid>,
}

#[async_trait]
impl RedactionMarker for FakeDeletionStore {
    async fn mark_redacted(&self, id: Uuid) -> Result<(), Error> {
        if self.mark_fails {
            return Err(Error::Other("db down".to_owned()));
        }
        self.marked.lock().unwrap().push(id);
        Ok(())
    }
}

#[async_trait]
impl DeletionStore for FakeDeletionStore {
    async fn request_deletion(&self, account_id: Uuid) -> Result<Vec<RequestedDeletion>, Error> {
        *self.account_id.lock().unwrap() = account_id;
        if self.request_fails {
            return Err(Error::Other("db down".to_owned()));
        }
        Ok(self.requested.clone())
    }
}

fn requested(held: &[bool]) -> Vec<RequestedDeletion> {
    held.iter()
        .map(|&held| RequestedDeletion {
            id: Uuid::new_v4(),
            held,
        })
        .collect()
}

fn result(deleted: usize, waiting: usize, retrying: usize) -> DeletionResult {
    DeletionResult {
        deleted,
        waiting,
        retrying,
    }
}

#[tokio::test]
async fn redacts_everything_not_held() {
    let account_id = Uuid::new_v4();
    let store = Arc::new(FakeDeletionStore {
        requested: requested(&[false, true, false]),
        ..FakeDeletionStore::default()
    });
    let got = DeletionService::new(store.clone())
        .delete_id_data(account_id)
        .await
        .unwrap();
    assert_eq!(got, result(2, 1, 0));
    assert_eq!(*store.account_id.lock().unwrap(), account_id);
    assert_eq!(
        *store.marked.lock().unwrap(),
        [store.requested[0].id, store.requested[2].id]
    );
}

#[tokio::test]
async fn nothing_to_delete_succeeds() {
    let got = DeletionService::new(Arc::new(FakeDeletionStore::default()))
        .delete_id_data(Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(got, result(0, 0, 0));
}

#[tokio::test]
async fn a_record_failure_is_retried() {
    let store = Arc::new(FakeDeletionStore {
        requested: requested(&[false]),
        mark_fails: true,
        ..FakeDeletionStore::default()
    });
    let got = DeletionService::new(store)
        .delete_id_data(Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(got, result(0, 0, 1));
}

#[tokio::test]
async fn a_store_failure_is_an_error() {
    let store = Arc::new(FakeDeletionStore {
        request_fails: true,
        ..FakeDeletionStore::default()
    });
    assert!(
        DeletionService::new(store)
            .delete_id_data(Uuid::new_v4())
            .await
            .is_err()
    );
}

#[derive(Default)]
struct StubDeleter {
    fail: bool,
    calls: Mutex<Vec<Uuid>>,
}

#[async_trait]
impl IdDeleter for StubDeleter {
    async fn delete_id_data(&self, account_id: Uuid) -> Result<DeletionResult, Error> {
        self.calls.lock().unwrap().push(account_id);
        if self.fail {
            return Err(Error::Other("pq: secret detail".to_owned()));
        }
        Ok(result(2, 1, 0))
    }
}

#[tokio::test]
async fn delete_id_data_endpoint() {
    let account_id = Uuid::new_v4();
    let cases = [
        (
            "unauthenticated",
            false,
            true,
            false,
            StatusCode::UNAUTHORIZED,
        ),
        ("not configured", true, false, false, StatusCode::NOT_FOUND),
        ("deleted", true, true, false, StatusCode::OK),
        (
            "failure",
            true,
            true,
            true,
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ];
    for (case, authenticated, with_deleter, fail, want) in cases {
        let stub = Arc::new(StubDeleter {
            fail,
            ..StubDeleter::default()
        });
        let deleter: Option<Arc<dyn IdDeleter>> = if with_deleter {
            Some(stub.clone())
        } else {
            None
        };
        let handler = Arc::new(VerificationHttp::new(None, deleter));
        let response = delete_id_data(
            State(handler),
            MaybeUser(authenticated.then_some(account_id)),
        )
        .await;
        assert_eq!(response.status(), want, "{case}");
        let cache = response.headers().get(header::CACHE_CONTROL).cloned();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        if want == StatusCode::OK {
            let decoded: DeletionResult = serde_json::from_slice(&body).unwrap();
            assert_eq!(decoded, result(2, 1, 0));
            assert_eq!(cache.unwrap(), "no-store");
            assert_eq!(*stub.calls.lock().unwrap(), [account_id]);
        } else {
            assert!(cache.is_none(), "{case}");
        }
        if !authenticated {
            assert!(stub.calls.lock().unwrap().is_empty());
        }
        if fail {
            assert_eq!(body.as_ref(), b"{\"error\":\"could not delete ID data\"}\n");
        }
    }
}
