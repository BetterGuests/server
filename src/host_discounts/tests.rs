use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::routing::{get as get_route, put as put_route};
use tower::ServiceExt;

use super::service::{settings_from, with_defaults};
use super::*;
use crate::testing;
use crate::web::CurrentUser;

#[derive(Clone, Copy)]
enum Failure {
    InvalidTiers,
    InvalidPercent,
    Storage,
}

#[derive(Default)]
struct ManagerStub {
    host_id: Mutex<Option<Uuid>>,
    changes: Mutex<Vec<TierChange>>,
    failure: Option<Failure>,
}

impl ManagerStub {
    fn settings(&self) -> Result<Settings, Error> {
        match self.failure {
            None => Ok(settings_from(&with_defaults(&Percents::new()))),
            Some(Failure::InvalidTiers) => Err(Error::InvalidTiers),
            Some(Failure::InvalidPercent) => Err(Error::InvalidPercent),
            Some(Failure::Storage) => Err(Error::Database(
                "database detail",
                sqlx::Error::PoolTimedOut,
            )),
        }
    }
}

#[async_trait]
impl Manager for ManagerStub {
    async fn tiers(&self, host_id: Uuid) -> Result<Settings, Error> {
        *self.host_id.lock().unwrap() = Some(host_id);
        self.settings()
    }

    async fn set_tiers(&self, host_id: Uuid, changes: &[TierChange]) -> Result<Settings, Error> {
        *self.host_id.lock().unwrap() = Some(host_id);
        *self.changes.lock().unwrap() = changes.to_vec();
        self.settings()
    }

    async fn listing_percents(&self, _: Uuid) -> Result<HashMap<Uuid, i64>, Error> {
        Ok(HashMap::new())
    }
}

async fn send(
    stub: Arc<ManagerStub>,
    method: &str,
    path: &str,
    body: &str,
    user: Option<Uuid>,
) -> (u16, Option<String>, String) {
    let manager: Arc<dyn Manager> = stub;
    let app = Router::new()
        .route("/tiers", get_route(get))
        .route("/tiers", put_route(put))
        .route("/discounts", get_route(guest_listing_discounts))
        .with_state(manager);
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap();
    if let Some(user) = user {
        request.extensions_mut().insert(CurrentUser(user));
    }
    let response = app.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let caching = response
        .headers()
        .get("cache-control")
        .map(|value| value.to_str().unwrap().to_owned());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, caching, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn get_returns_the_own_tiers_in_the_agreed_shape() {
    let host = Uuid::new_v4();
    let stub = Arc::new(ManagerStub::default());
    let (status, caching, body) = send(stub.clone(), "GET", "/tiers", "", Some(host)).await;
    let want = r#"{"tiers":[{"tier":"new","label":"New guests","percent":10},{"tier":"good","label":"Good guests","percent":10},{"tier":"great","label":"Great guests","percent":10},{"tier":"top","label":"Top guests","percent":15}],"max_percent":100}"#;
    assert_eq!((status, body.trim_end()), (200, want));
    assert_eq!(caching, None);
    assert_eq!(*stub.host_id.lock().unwrap(), Some(host));
}

#[tokio::test]
async fn listing_discounts_are_private_and_never_null() {
    let stub = Arc::new(ManagerStub::default());
    let (status, caching, body) = send(stub, "GET", "/discounts", "", Some(Uuid::new_v4())).await;
    assert_eq!((status, body.as_str()), (200, "{\"discounts\":{}}\n"));
    assert_eq!(caching.as_deref(), Some("private, no-store"));
}

#[tokio::test]
async fn without_signing_in_nothing_is_served() {
    for (method, path) in [("GET", "/tiers"), ("PUT", "/tiers"), ("GET", "/discounts")] {
        let stub = Arc::new(ManagerStub::default());
        assert_eq!(send(stub, method, path, "{}", None).await.0, 401);
    }
}

#[tokio::test]
async fn put_passes_the_signed_in_host_and_the_tiers() {
    let host = Uuid::new_v4();
    let stub = Arc::new(ManagerStub::default());
    let body = r#"{"tiers":[{"tier":"new","percent":0},{"tier":"good","percent":7},{"tier":"great","percent":10},{"tier":"top","percent":15}]}"#;
    let (status, _, response) = send(stub.clone(), "PUT", "/tiers", body, Some(host)).await;
    assert_eq!(status, 200);
    assert_eq!(*stub.host_id.lock().unwrap(), Some(host));
    let changes = stub.changes.lock().unwrap();
    assert_eq!(changes.len(), 4);
    assert_eq!(changes[1].percent, 7);
    let decoded: serde_json::Value = serde_json::from_str(&response).unwrap();
    assert_eq!(decoded["tiers"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn put_rejects_bad_requests() {
    let empty = r#"{"tiers":[]}"#;
    for (name, body, failure, want) in [
        ("not JSON", "nope", None, 400),
        ("unknown field", r#"{"tiers":[],"host_id":"x"}"#, None, 400),
        (
            "unknown tier field",
            r#"{"tiers":[{"host_id":"x"}]}"#,
            None,
            400,
        ),
        ("a tier as a list", r#"{"tiers":[["new",1]]}"#, None, 400),
        ("two values", r#"{"tiers":[]}{"tiers":[]}"#, None, 400),
        ("invalid percent", empty, Some(Failure::InvalidPercent), 400),
        ("invalid tiers", empty, Some(Failure::InvalidTiers), 400),
        ("storage failure", empty, Some(Failure::Storage), 500),
    ] {
        let stub = Arc::new(ManagerStub {
            failure,
            ..ManagerStub::default()
        });
        let (status, _, response) = send(stub, "PUT", "/tiers", body, Some(Uuid::new_v4())).await;
        assert_eq!(status, want, "{name}");
        assert!(!response.contains("database detail"), "{name}");
    }
}

#[derive(Default)]
struct StoreStub {
    stored: Percents,
    replaced: Mutex<Option<Percents>>,
    host: Option<Uuid>,
    published: HashMap<Uuid, Uuid>,
}

#[async_trait]
impl Store for StoreStub {
    async fn percents(&self, _: Uuid, _: Uuid) -> Result<Percents, Error> {
        Ok(self.stored.clone())
    }

    async fn replace(&self, _: Uuid, percents: &Percents) -> Result<(), Error> {
        *self.replaced.lock().unwrap() = Some(percents.clone());
        Ok(())
    }

    async fn listing_host(&self, _: Uuid, _: Uuid) -> Result<Option<Uuid>, Error> {
        Ok(self.host)
    }

    async fn published_hosts(&self, _: Uuid) -> Result<HashMap<Uuid, Uuid>, Error> {
        Ok(self.published.clone())
    }
}

struct ResolverStub(Option<Tier>);

#[async_trait]
impl TierResolver for ResolverStub {
    async fn tier_of(&self, _: Uuid) -> Result<Tier, Error> {
        self.0
            .ok_or(Error::Database("down", sqlx::Error::PoolTimedOut))
    }
}

fn service(store: &Arc<StoreStub>, tier: Tier) -> HostDiscountService {
    HostDiscountService::new(store.clone(), Arc::new(ResolverStub(Some(tier))))
}

fn change(tier: &str, percent: i64) -> TierChange {
    TierChange {
        tier: tier.into(),
        percent,
    }
}

fn changes(percents: [i64; 4]) -> Vec<TierChange> {
    Tier::ALL
        .into_iter()
        .zip(percents)
        .map(|(tier, percent)| change(tier.as_str(), percent))
        .collect()
}

fn by_tier(percents: [i64; 4]) -> Percents {
    Tier::ALL.into_iter().zip(percents).collect()
}

#[tokio::test]
async fn a_host_with_no_rows_gets_the_defaults() {
    let settings = service(&Arc::default(), Tier::New)
        .tiers(Uuid::new_v4())
        .await
        .unwrap();
    let setting = |tier: &str, label: &str, percent| TierSetting {
        tier: tier.into(),
        label: label.into(),
        percent,
    };
    let want = Settings {
        max_percent: 100,
        tiers: vec![
            setting("new", "New guests", 10),
            setting("good", "Good guests", 10),
            setting("great", "Great guests", 10),
            setting("top", "Top guests", 15),
        ],
    };
    assert_eq!(settings, want);
}

#[tokio::test]
async fn stored_percents_override_only_their_own_tier() {
    let store = Arc::new(StoreStub {
        stored: Percents::from([(Tier::Good, 7)]),
        ..StoreStub::default()
    });
    let settings = service(&store, Tier::New)
        .tiers(Uuid::new_v4())
        .await
        .unwrap();
    let got: Vec<_> = settings.tiers.iter().map(|tier| tier.percent).collect();
    assert_eq!(got, [10, 7, 10, 15]);
}

#[tokio::test]
async fn setting_tiers_validates_before_saving() {
    let unknown = vec![
        change("new", 0),
        change("good", 5),
        change("great", 10),
        change("vip", 15),
    ];
    let repeated = vec![
        change("new", 0),
        change("good", 5),
        change("good", 10),
        change("top", 15),
    ];
    let tiers = Some("send each of the four guest tiers exactly once: new, good, great and top");
    let percent = Some("each discount must be a whole number from 0 to 100 percent");
    for (name, sent, want) in [
        ("valid", changes([0, 7, 12, 20]), None),
        ("all equal", changes([5, 5, 5, 5]), None),
        ("all zero", changes([0, 0, 0, 0]), None),
        (
            "missing a tier",
            changes([0, 5, 10, 15])[..3].to_vec(),
            tiers,
        ),
        ("an unknown tier", unknown, tiers),
        ("a repeated tier", repeated, tiers),
        ("no tiers", Vec::new(), tiers),
        ("above the maximum", changes([0, 5, 10, 101]), percent),
        ("below zero", changes([-1, 5, 10, 15]), percent),
        (
            "flat 17 for all four tiers",
            changes([17, 17, 17, 17]),
            None,
        ),
        ("good below new", changes([5, 3, 10, 15]), None),
        ("top below great", changes([0, 5, 12, 11]), None),
        ("good higher than top", changes([0, 20, 10, 5]), None),
    ] {
        let store = Arc::new(StoreStub::default());
        let result = service(&store, Tier::New)
            .set_tiers(Uuid::new_v4(), &sent)
            .await;
        assert_eq!(
            result.as_ref().err().map(ToString::to_string).as_deref(),
            want,
            "{name}"
        );
        assert_eq!(
            store.replaced.lock().unwrap().is_some(),
            want.is_none(),
            "{name}"
        );
        if let Ok(settings) = result {
            assert_eq!((settings.tiers.len(), settings.max_percent), (4, 100));
        }
    }
}

#[tokio::test]
async fn percents_are_saved_exactly_as_sent() {
    for percents in [[17, 17, 17, 17], [9, 20, 2, 0]] {
        let store = Arc::new(StoreStub::default());
        service(&store, Tier::New)
            .set_tiers(Uuid::new_v4(), &changes(percents))
            .await
            .unwrap();
        assert_eq!(*store.replaced.lock().unwrap(), Some(by_tier(percents)));
    }
}

#[tokio::test]
async fn guest_discount() {
    let (host, guest) = (Uuid::new_v4(), Uuid::new_v4());
    let custom = Percents::from([(Tier::Great, 12)]);
    for (name, listing_host, stored, tier, percent) in [
        (
            "great guest and default host",
            Some(host),
            Percents::new(),
            Tier::Great,
            10,
        ),
        (
            "great guest and a custom host",
            Some(host),
            custom,
            Tier::Great,
            12,
        ),
        ("new guest", Some(host), Percents::new(), Tier::New, 10),
        (
            "the host booking their own place",
            Some(guest),
            Percents::new(),
            Tier::Top,
            0,
        ),
        ("listing not found", None, Percents::new(), Tier::Top, 0),
    ] {
        let store = Arc::new(StoreStub {
            host: listing_host,
            stored,
            ..StoreStub::default()
        });
        let got = service(&store, tier)
            .guest_discount(guest, Uuid::new_v4())
            .await
            .unwrap();
        assert_eq!(got, (tier, percent), "{name}");
    }
}

#[tokio::test]
async fn guest_discount_fails_when_the_tier_cannot_be_worked_out() {
    let service =
        HostDiscountService::new(Arc::new(StoreStub::default()), Arc::new(ResolverStub(None)));
    assert!(
        service
            .guest_discount(Uuid::new_v4(), Uuid::new_v4())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn listing_percents_skip_own_listings() {
    let (guest, host, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (discounted, own, second) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let store = Arc::new(StoreStub {
        stored: Percents::from([(Tier::Great, 12)]),
        published: HashMap::from([(discounted, host), (own, guest), (second, other)]),
        ..StoreStub::default()
    });
    let percents = service(&store, Tier::Great)
        .listing_percents(guest)
        .await
        .unwrap();
    assert_eq!(percents, HashMap::from([(discounted, 12), (second, 12)]));
}

#[tokio::test]
async fn listing_percents_give_new_guests_the_default_discount() {
    let store = Arc::new(StoreStub {
        published: HashMap::from([(Uuid::new_v4(), Uuid::new_v4())]),
        ..StoreStub::default()
    });
    let percents = service(&store, Tier::New)
        .listing_percents(Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(percents.into_values().collect::<Vec<_>>(), [10]);
}

#[tokio::test]
async fn tiers_round_trip_through_the_database() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let guest = testing::signed_up_account(&pool).await;
    let store = PostgresHostDiscountStore::new(pool);
    assert!(store.percents(host, host).await.unwrap().is_empty());
    store.replace(host, &by_tier([1, 2, 3, 4])).await.unwrap();
    store.replace(host, &by_tier([5, 6, 7, 8])).await.unwrap();
    assert_eq!(
        store.percents(guest, host).await.unwrap(),
        by_tier([5, 6, 7, 8])
    );
    assert_eq!(
        store.listing_host(guest, Uuid::new_v4()).await.unwrap(),
        None
    );
    store.published_hosts(guest).await.unwrap();
}
