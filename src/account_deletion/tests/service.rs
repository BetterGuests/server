use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use uuid::Uuid;

use super::super::*;
use crate::auth::BoxError;
use crate::cancellations::{self, Role};
use crate::verification::{self, DeletionResult};

#[derive(Default)]
struct Stub {
    blockers: Vec<Blocker>,
    sign_in: SignIn,
    id_fails: bool,
    removal_fails: bool,
    steps: Mutex<Vec<&'static str>>,
}

impl Stub {
    fn allowed() -> Self {
        Self {
            sign_in: SignIn {
                can_delete: true,
                emails: Vec::new(),
            },
            ..Self::default()
        }
    }

    fn step(&self, name: &'static str) {
        self.steps.lock().unwrap().push(name);
    }

    fn steps(&self) -> Vec<&'static str> {
        self.steps.lock().unwrap().clone()
    }
}

#[async_trait]
impl Store for Stub {
    async fn clerk_user_id(&self, _: Uuid) -> Result<String, Error> {
        Ok("user_1".to_owned())
    }

    async fn blockers(&self, _: Uuid) -> Result<Vec<Blocker>, Error> {
        Ok(self.blockers.clone())
    }

    async fn hosted_stays_ahead(&self, _: Uuid) -> Result<Vec<Uuid>, Error> {
        Ok(Vec::new())
    }

    async fn trips_ahead(&self, _: Uuid) -> Result<i64, Error> {
        Ok(0)
    }

    async fn delete_data(&self, _: Uuid, _: &[String]) -> Result<(), Error> {
        self.step("data");
        Ok(())
    }

    async fn remove_finished_stay_data(&self) -> Result<(), Error> {
        Ok(())
    }

    async fn closures(&self, _: i32) -> Result<Vec<Closure>, Error> {
        Ok(Vec::new())
    }

    async fn mark_sign_in_removed(&self, _: Uuid) -> Result<(), Error> {
        self.step("marked");
        Ok(())
    }
}

#[async_trait]
impl SignIns for Stub {
    async fn sign_in(&self, _: &str) -> Result<SignIn, BoxError> {
        Ok(self.sign_in.clone())
    }

    async fn remove_sign_in(&self, _: &str) -> Result<(), BoxError> {
        self.step("sign-in");
        if self.removal_fails {
            return Err("provider down".into());
        }
        Ok(())
    }
}

#[async_trait]
impl Canceller for Stub {
    async fn options(
        &self,
        _: Uuid,
        booking_id: Uuid,
    ) -> Result<cancellations::Options, cancellations::Error> {
        Ok(cancellations::Options {
            booking_id,
            role: Role::Host,
            can_cancel: false,
            can_report: false,
            report_closes_at: None,
            cancellation: None,
            report: None,
        })
    }

    async fn cancel(
        &self,
        actor_id: Uuid,
        booking_id: Uuid,
    ) -> Result<cancellations::Options, cancellations::Error> {
        self.step("cancel");
        self.options(actor_id, booking_id).await
    }
}

#[async_trait]
impl verification::IdDeleter for Stub {
    async fn delete_id_data(&self, _: Uuid) -> Result<DeletionResult, verification::Error> {
        self.step("id");
        if self.id_fails {
            return Err(verification::Error::Other("provider down".to_owned()));
        }
        Ok(DeletionResult::default())
    }
}

impl Disconnector for Stub {
    fn disconnect(&self, _: Uuid) {}
}

async fn delete_with(stub: Stub) -> (Result<Preview, Error>, Vec<&'static str>) {
    let stub = Arc::new(stub);
    let service = AccountDeletionService::new(Dependencies {
        store: stub.clone(),
        sign_ins: stub.clone(),
        canceller: stub.clone(),
        id_data: stub.clone(),
        disconnector: stub.clone(),
    });
    let outcome = service.delete(Uuid::new_v4()).await;
    (outcome, stub.steps())
}

#[tokio::test]
async fn nothing_open_deletes_everything_in_order() {
    let (outcome, steps) = delete_with(Stub::allowed()).await;
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(steps, ["id", "data", "sign-in", "marked"]);
}

#[tokio::test]
async fn an_open_item_blocks() {
    let blocker = Blocker {
        reason: "open_item".to_owned(),
        booking_id: Uuid::nil(),
        listing_title: String::new(),
    };
    let (outcome, steps) = delete_with(Stub {
        blockers: vec![blocker.clone()],
        ..Stub::allowed()
    })
    .await;
    assert!(
        matches!(&outcome, Err(Error::Blocked(Some(found))) if found == &[blocker]),
        "{outcome:?}"
    );
    assert!(steps.is_empty(), "{steps:?}");
}

#[tokio::test]
async fn deleting_turned_off_is_refused() {
    let (outcome, steps) = delete_with(Stub::default()).await;
    assert!(matches!(outcome, Err(Error::TurnedOff)), "{outcome:?}");
    assert!(steps.is_empty(), "{steps:?}");
}

#[tokio::test]
async fn data_stays_when_id_deletion_cannot_be_recorded() {
    let (outcome, steps) = delete_with(Stub {
        id_fails: true,
        ..Stub::allowed()
    })
    .await;
    assert_eq!(
        outcome.unwrap_err().to_string(),
        "delete ID data: provider down"
    );
    assert_eq!(steps, ["id"]);
}

#[tokio::test]
async fn a_failed_sign_in_removal_is_left_to_retry() {
    let (outcome, steps) = delete_with(Stub {
        removal_fails: true,
        ..Stub::allowed()
    })
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(steps, ["id", "data", "sign-in"]);
}
