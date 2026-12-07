use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::State;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::super::*;
use crate::auth::BoxError;
use crate::web::CurrentUser;

#[derive(Clone, Copy)]
enum Failure {
    AlreadyBanned,
    AccountNotFound,
    Broken,
}

impl Failure {
    fn error(self) -> Error {
        match self {
            Failure::AlreadyBanned => Error::AlreadyBanned,
            Failure::AccountNotFound => Error::AccountNotFound,
            Failure::Broken => Error::Failed("boom", "boom".into()),
        }
    }
}

#[derive(Default)]
struct MemoryStore {
    banned: Mutex<Vec<Request>>,
    lifted: Mutex<usize>,
    failure: Mutex<Option<Failure>>,
}

impl MemoryStore {
    fn outcome(&self) -> Result<(), Error> {
        match *self.failure.lock().unwrap() {
            Some(failure) => Err(failure.error()),
            None => Ok(()),
        }
    }
}

#[async_trait]
impl Store for MemoryStore {
    async fn ban(
        &self,
        _: Uuid,
        _: Uuid,
        request: &Request,
        _: DateTime<Utc>,
    ) -> Result<(), Error> {
        self.outcome()?;
        self.banned.lock().unwrap().push(request.clone());
        Ok(())
    }

    async fn lift(&self, _: Uuid, _: Uuid, _: DateTime<Utc>) -> Result<(), Error> {
        *self.lifted.lock().unwrap() += 1;
        self.outcome()
    }

    async fn list(&self, _: Uuid, _: i64) -> Result<Vec<Ban>, Error> {
        self.outcome().map(|()| Vec::new())
    }
}

struct AdminSet(HashSet<Uuid>);

#[async_trait]
impl AdminChecker for AdminSet {
    async fn is_admin(&self, account_id: Uuid) -> Result<bool, BoxError> {
        Ok(self.0.contains(&account_id))
    }
}

#[derive(Default)]
struct Dropped(Mutex<Vec<Uuid>>);

impl Disconnector for Dropped {
    fn disconnect(&self, account_id: Uuid) {
        self.0.lock().unwrap().push(account_id);
    }
}

struct Harness {
    service: Arc<BanService>,
    store: Arc<MemoryStore>,
    connections: Arc<Dropped>,
}

fn harness(admins: &[Uuid]) -> Harness {
    let store = Arc::new(MemoryStore::default());
    let connections = Arc::new(Dropped::default());
    let service = Arc::new(BanService::new(
        store.clone(),
        Arc::new(AdminSet(admins.iter().copied().collect())),
        connections.clone(),
    ));
    Harness {
        service,
        store,
        connections,
    }
}

fn request(account_id: Uuid, reason: &str) -> Request {
    Request {
        account_id,
        reason: reason.to_owned(),
    }
}

#[tokio::test]
async fn banning_needs_an_admin_a_reason_and_a_member_as_target() {
    let [admin, other_admin, member] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let long = "a".repeat(MAX_REASON_RUNES + 1);
    let cases = [
        (
            "a member tries",
            member,
            request(other_admin, "x"),
            Some("not found"),
        ),
        (
            "no reason",
            admin,
            request(member, "  "),
            Some("give a reason of 500 characters or fewer"),
        ),
        (
            "reason too long",
            admin,
            request(member, &long),
            Some("give a reason of 500 characters or fewer"),
        ),
        (
            "no account",
            admin,
            request(Uuid::nil(), "x"),
            Some("give a reason of 500 characters or fewer"),
        ),
        (
            "themself",
            admin,
            request(admin, "x"),
            Some("you cannot ban yourself or another admin"),
        ),
        (
            "another admin",
            admin,
            request(other_admin, "x"),
            Some("you cannot ban yourself or another admin"),
        ),
        (
            "a member is fine",
            admin,
            request(member, "  Fraud.  "),
            None,
        ),
    ];
    for (name, actor, request, want) in cases {
        let h = harness(&[admin, other_admin]);
        let outcome = h.service.ban(actor, request).await;
        assert_eq!(
            outcome.err().map(|error| error.to_string()).as_deref(),
            want,
            "{name}"
        );
        let applied = usize::from(want.is_none());
        assert_eq!(h.store.banned.lock().unwrap().len(), applied, "{name}");
        assert_eq!(h.connections.0.lock().unwrap().len(), applied, "{name}");
        if want.is_none() {
            assert_eq!(h.store.banned.lock().unwrap()[0].reason, "Fraud.");
        }
    }
}

#[tokio::test]
async fn a_failed_ban_disconnects_nobody() {
    let admin = Uuid::new_v4();
    let h = harness(&[admin]);
    *h.store.failure.lock().unwrap() = Some(Failure::AlreadyBanned);
    let outcome = h.service.ban(admin, request(Uuid::new_v4(), "x")).await;
    assert!(matches!(outcome, Err(Error::AlreadyBanned)));
    assert!(h.connections.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn only_admins_list_or_lift_bans() {
    let h = harness(&[]);
    assert!(matches!(
        h.service.list(Uuid::new_v4()).await,
        Err(Error::NotAdmin)
    ));
    assert!(matches!(
        h.service.lift(Uuid::new_v4(), Uuid::new_v4()).await,
        Err(Error::NotAdmin)
    ));
    assert_eq!(*h.store.lifted.lock().unwrap(), 0);
}

#[tokio::test]
async fn ban_requests_map_to_status_codes() {
    let admin = Uuid::new_v4();
    let h = harness(&[admin]);
    let valid = format!(r#"{{"account_id":"{}","reason":"Fraud."}}"#, Uuid::new_v4());
    let twice = format!("{valid} {{}}");
    let cases = [
        ("created", admin, valid.as_str(), None, 201),
        ("not an admin", Uuid::new_v4(), valid.as_str(), None, 404),
        ("unknown field", admin, r#"{"account":"x"}"#, None, 400),
        ("two objects", admin, twice.as_str(), None, 400),
        (
            "already banned",
            admin,
            valid.as_str(),
            Some(Failure::AlreadyBanned),
            409,
        ),
        (
            "no account",
            admin,
            valid.as_str(),
            Some(Failure::AccountNotFound),
            404,
        ),
        ("broken", admin, valid.as_str(), Some(Failure::Broken), 500),
    ];
    for (name, actor, body, failure, want) in cases {
        *h.store.failure.lock().unwrap() = failure;
        let response = create_ban(
            State(h.service.clone()),
            CurrentUser(actor),
            Body::from(body.to_owned()),
        )
        .await;
        assert_eq!(response.status().as_u16(), want, "{name}");
    }
}

#[test]
fn a_ban_omits_when_it_was_not_lifted_and_keeps_empty_bookings() {
    let encoded = serde_json::to_value(Ban::default()).unwrap();
    assert!(encoded.get("lifted_at").is_none());
    assert_eq!(encoded["bookings"], serde_json::json!([]));
}
