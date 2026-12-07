use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::super::*;
use crate::auth::BoxError;

#[derive(Default)]
struct MemoryStore {
    filed: Mutex<Vec<Submission>>,
    decided: Mutex<Vec<Decision>>,
    listed: Mutex<usize>,
}

#[async_trait]
impl Store for MemoryStore {
    async fn create(
        &self,
        _: Uuid,
        _: Uuid,
        submission: &Submission,
        _: DateTime<Utc>,
    ) -> Result<(), Error> {
        self.filed.lock().unwrap().push(submission.clone());
        Ok(())
    }

    async fn list(&self, _: Uuid, _: bool, _: i64) -> Result<Vec<Report>, Error> {
        *self.listed.lock().unwrap() += 1;
        Ok(Vec::new())
    }

    async fn resolve(
        &self,
        _: Uuid,
        _: Uuid,
        decision: &Decision,
        _: DateTime<Utc>,
    ) -> Result<(), Error> {
        self.decided.lock().unwrap().push(decision.clone());
        Ok(())
    }
}

#[derive(Default)]
struct Admins(Option<Uuid>);

#[async_trait]
impl AdminChecker for Admins {
    async fn is_admin(&self, account_id: Uuid) -> Result<bool, BoxError> {
        Ok(self.0 == Some(account_id))
    }
}

fn service(store: &Arc<MemoryStore>, admin: Option<Uuid>) -> ReportService {
    ReportService::new(store.clone(), Arc::new(Admins(admin)))
}

#[tokio::test]
async fn each_target_accepts_only_its_own_reasons_and_context() {
    let (listing, booking, conversation) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let nil = Uuid::nil();
    let unknown_target = || Target::from("city".to_owned());
    let offensive = || Reason::from("offensive".to_owned());
    #[rustfmt::skip]
    let cases = [
        ("listing", Target::LISTING, Reason::INACCURATE, listing, nil, nil, true),
        ("listing that is not real", Target::LISTING, Reason::NOT_REAL, listing, nil, nil, true),
        ("offensive listing", Target::LISTING, offensive(), listing, nil, nil, false),
        ("unsafe listing", Target::LISTING, Reason::UNSAFE, listing, nil, nil, false),
        ("host from a listing", Target::HOST, Reason::HARASSMENT, listing, nil, nil, true),
        ("host from a trip", Target::HOST, Reason::SCAM, nil, booking, nil, true),
        ("host from messages", Target::HOST, Reason::OTHER, nil, nil, conversation, true),
        ("guest from a booking", Target::GUEST, Reason::PROPERTY_DAMAGE, nil, booking, nil, true),
        ("guest from messages", Target::GUEST, Reason::OFF_PLATFORM_PAYMENT, nil, nil, conversation, true),
        ("unknown target", unknown_target(), Reason::OTHER, listing, nil, nil, false),
        ("host reason on listing", Target::LISTING, Reason::HARASSMENT, listing, nil, nil, false),
        ("damage is only a guest", Target::HOST, Reason::PROPERTY_DAMAGE, nil, booking, nil, false),
        ("listing without an id", Target::LISTING, Reason::SCAM, nil, nil, nil, false),
        ("listing from a trip", Target::LISTING, Reason::SCAM, nil, booking, nil, false),
        ("guest from a listing", Target::GUEST, Reason::SCAM, listing, nil, nil, false),
        ("host with two contexts", Target::HOST, Reason::SCAM, nil, booking, conversation, false),
        ("guest with two contexts", Target::GUEST, Reason::SCAM, nil, booking, conversation, false),
    ];
    for (name, target, reason, listing_id, booking_id, conversation_id, accepted) in cases {
        let store = Arc::new(MemoryStore::default());
        let submission = Submission {
            target,
            reason,
            details: "Something happened.".to_owned(),
            listing_id,
            booking_id,
            conversation_id,
        };
        let filed = service(&store, None).file(Uuid::new_v4(), submission).await;
        match filed {
            Ok(receipt) => assert!(accepted && !receipt.id.is_nil(), "{name}"),
            Err(error) => assert!(
                !accepted && matches!(error, Error::InvalidReport),
                "{name}: {error}"
            ),
        }
        assert_eq!(store.filed.lock().unwrap().len() == 1, accepted, "{name}");
    }
}

#[tokio::test]
async fn details_are_trimmed_and_must_fit_the_limit() {
    let cases = [
        ("blank", "   \n ".to_owned(), false),
        ("too long", "é".repeat(MAX_DETAILS_RUNES + 1), false),
        (
            "longest counted in letters",
            "é".repeat(MAX_DETAILS_RUNES),
            true,
        ),
        (
            "padding does not count",
            format!("  {}  ", "a".repeat(MAX_DETAILS_RUNES)),
            true,
        ),
        (
            "surrounding space is removed",
            "  Broken lock.  ".to_owned(),
            true,
        ),
    ];
    for (name, details, accepted) in cases {
        let store = Arc::new(MemoryStore::default());
        let submission = Submission {
            target: Target::LISTING,
            reason: Reason::OTHER,
            listing_id: Uuid::new_v4(),
            details: details.clone(),
            ..Submission::default()
        };
        let filed = service(&store, None).file(Uuid::new_v4(), submission).await;
        if accepted {
            filed.expect(name);
            assert_eq!(store.filed.lock().unwrap()[0].details, details.trim());
        } else {
            assert!(matches!(filed, Err(Error::InvalidDetails)), "{name}");
        }
    }
}

#[tokio::test]
async fn only_the_team_can_read_or_close_reports() {
    let admin = Uuid::new_v4();
    let store = Arc::new(MemoryStore::default());
    let service = service(&store, Some(admin));
    let dismiss = Decision {
        outcome: Status::DISMISSED,
        ..Decision::default()
    };

    let listed = service.list(Uuid::new_v4(), true).await;
    assert!(matches!(listed, Err(Error::NotAdmin)), "{listed:?}");
    let resolved = service
        .resolve(Uuid::new_v4(), Uuid::new_v4(), dismiss)
        .await;
    assert!(matches!(resolved, Err(Error::NotAdmin)), "{resolved:?}");
    assert_eq!(*store.listed.lock().unwrap(), 0);
    assert!(store.decided.lock().unwrap().is_empty());

    service.list(admin, true).await.expect("list");
    let decision = Decision {
        outcome: Status::ACTIONED,
        note: "  Warned.  ".to_owned(),
    };
    service
        .resolve(admin, Uuid::new_v4(), decision)
        .await
        .expect("resolve");
    assert_eq!(store.decided.lock().unwrap()[0].note, "Warned.");
}

#[tokio::test]
async fn a_decision_must_close_the_report() {
    let admin = Uuid::new_v4();
    let service = service(&Arc::default(), Some(admin));
    let cases = [
        Decision {
            outcome: Status::OPEN,
            ..Decision::default()
        },
        Decision::default(),
        Decision {
            outcome: Status::DISMISSED,
            note: "a".repeat(MAX_NOTE_RUNES + 1),
        },
    ];
    for decision in cases {
        let resolved = service
            .resolve(admin, Uuid::new_v4(), decision.clone())
            .await;
        assert!(
            matches!(resolved, Err(Error::InvalidDecision)),
            "{decision:?}"
        );
    }
}
