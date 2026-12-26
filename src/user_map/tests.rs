use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::routing::get;
use chrono::{DateTime, TimeZone};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

use super::service::{GRAPH_DAYS, MAX_ACTIVITY_LOOKUPS};
use super::*;
use crate::accounts::deterministic_id;
use crate::web::CurrentUser;

#[derive(Default)]
struct StubDirectory {
    members: Vec<Member>,
    activities: HashMap<String, MemberActivity>,
    reads: AtomicUsize,
    lookups: AtomicUsize,
}

#[async_trait]
impl Directory for StubDirectory {
    async fn members(&self, _: usize) -> Result<(Vec<Member>, i64), BoxError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok((self.members.clone(), self.members.len() as i64 + 2))
    }

    async fn activity(&self, clerk_user_id: &str) -> Result<MemberActivity, BoxError> {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .activities
            .get(clerk_user_id)
            .cloned()
            .unwrap_or_default())
    }
}

struct Admins(bool);

#[async_trait]
impl AdminChecker for Admins {
    async fn is_admin(&self, _: Uuid) -> Result<bool, BoxError> {
        Ok(self.0)
    }
}

fn noon() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap()
}

fn ago(hours: u64) -> DateTime<Utc> {
    noon() - Duration::from_secs(hours * 60 * 60)
}

fn days_ago(days: u64) -> DateTime<Utc> {
    ago(days * 24)
}

fn member(id: &str, name: &str, joined_at: DateTime<Utc>) -> Member {
    Member {
        clerk_user_id: id.into(),
        name: name.into(),
        joined_at,
        ..Member::default()
    }
}

fn place(city: &str, country: &str) -> Place {
    Place {
        city: city.into(),
        country: country.into(),
    }
}

fn sign_in(at: DateTime<Utc>) -> SignIn {
    SignIn {
        at,
        ..SignIn::default()
    }
}

async fn summary_of(directory: StubDirectory) -> Summary {
    UserMapService::with_clock(Arc::new(directory), Arc::new(Admins(true)), noon)
        .summary(Uuid::new_v4())
        .await
        .unwrap()
}

#[tokio::test]
async fn summary_rejects_non_admins() {
    let service = UserMapService::new(Arc::new(StubDirectory::default()), Arc::new(Admins(false)));
    assert!(matches!(
        service.summary(Uuid::new_v4()).await,
        Err(Error::NotAdmin)
    ));
}

#[tokio::test]
async fn summary_counts_activity_and_places() {
    let mut fresh = member("user_new", "New", days_ago(1));
    fresh.last_active_at = Some(days_ago(1));
    let mut old = member("user_old", "Old", days_ago(40));
    old.last_active_at = Some(days_ago(40));
    let summary = summary_of(StubDirectory {
        members: vec![fresh, old],
        activities: HashMap::from([(
            "user_new".to_owned(),
            MemberActivity {
                place: place("Lisbon", "PT"),
                sign_ins: vec![
                    SignIn {
                        place: place("Lisbon", "PT"),
                        device: "Macintosh".into(),
                        browser: "Safari".into(),
                        ..sign_in(ago(1))
                    },
                    SignIn {
                        place: place("Porto", "PT"),
                        ..sign_in(days_ago(60))
                    },
                ],
            },
        )]),
        ..StubDirectory::default()
    })
    .await;
    assert_eq!((summary.total, summary.truncated), (4, true));
    assert_eq!(
        (summary.active_7d, summary.joined_30d, summary.unplaced),
        (1, 1, 1)
    );
    assert_eq!(summary.members[0].city, "Lisbon");
    assert_eq!(summary.members[0].country, "PT");
}

#[tokio::test]
async fn every_member_is_listed_but_only_the_newest_have_history() {
    let directory = Arc::new(StubDirectory {
        members: (0..=MAX_ACTIVITY_LOOKUPS)
            .map(|index| member(&format!("user_{index}"), "", days_ago(1)))
            .collect(),
        ..StubDirectory::default()
    });
    let summary = UserMapService::with_clock(directory.clone(), Arc::new(Admins(true)), noon)
        .summary(Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(summary.members.len(), MAX_ACTIVITY_LOOKUPS + 1);
    assert_eq!(
        directory.lookups.load(Ordering::SeqCst),
        MAX_ACTIVITY_LOOKUPS
    );
    let without_history: Vec<&str> = summary
        .members
        .iter()
        .filter(|member| !member.has_history)
        .map(|member| member.id.as_str())
        .collect();
    assert_eq!(without_history, ["user_500"]);
}

#[tokio::test]
async fn a_moved_member_is_linked_to_the_account_of_their_first_clerk_id() {
    let mut moved = member("user_live", "", Utc::now());
    moved.original_clerk_user_id = "user_sandbox".into();
    let summary = summary_of(StubDirectory {
        members: vec![moved],
        ..StubDirectory::default()
    })
    .await;
    assert_eq!(summary.members[0].id, "user_live");
    assert_eq!(
        summary.members[0].account_id,
        deterministic_id("user_sandbox").to_string()
    );
}

#[tokio::test]
async fn summary_reuses_a_recent_read() {
    let directory = Arc::new(StubDirectory::default());
    let service = UserMapService::new(directory.clone(), Arc::new(Admins(true)));
    for _ in 0..3 {
        service.summary(Uuid::new_v4()).await.unwrap();
    }
    assert_eq!(directory.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn summary_lists_newest_events_and_daily_counts() {
    let summary = summary_of(StubDirectory {
        members: vec![member("user_a", "Ava", days_ago(2))],
        activities: HashMap::from([(
            "user_a".to_owned(),
            MemberActivity {
                sign_ins: vec![
                    SignIn {
                        place: place("Austin", "US"),
                        ..sign_in(ago(1))
                    },
                    sign_in(ago(3)),
                ],
                ..MemberActivity::default()
            },
        )]),
        ..StubDirectory::default()
    })
    .await;
    let kinds: Vec<EventKind> = summary.events.iter().map(|event| event.kind).collect();
    assert_eq!(
        kinds,
        [EventKind::SignedIn, EventKind::SignedIn, EventKind::Joined]
    );
    assert_eq!(summary.events[0].city, "Austin");
    assert_eq!(summary.days.len(), GRAPH_DAYS);
    let active: Vec<usize> = summary
        .days
        .iter()
        .enumerate()
        .filter(|(_, day)| day.active > 0)
        .map(|(index, _)| summary.days.len() - 1 - index)
        .collect();
    assert_eq!(active, [2, 0]);
    assert_eq!(
        summary.days.last(),
        Some(&DayView {
            date: "2026-11-25".into(),
            active: 1
        })
    );
    assert_eq!(summary.members[0].sign_ins_30d, 2);
}

#[tokio::test]
async fn daily_activity_counts_each_member_once_per_day_across_long_sessions() {
    let long = |from, until| SignIn {
        last_active_at: until,
        ..sign_in(from)
    };
    let sessions = |sign_ins| MemberActivity {
        sign_ins,
        ..MemberActivity::default()
    };
    let summary = summary_of(StubDirectory {
        members: vec![
            member("user_a", "", days_ago(400)),
            member("user_b", "", days_ago(400)),
        ],
        activities: HashMap::from([
            (
                "user_a".to_owned(),
                sessions(vec![
                    long(days_ago(3), days_ago(1)),
                    long(days_ago(2), days_ago(2)),
                ]),
            ),
            ("user_b".to_owned(), sessions(vec![long(ago(1), noon())])),
        ]),
        ..StubDirectory::default()
    })
    .await;
    let active: Vec<i64> = summary.days[summary.days.len() - 4..]
        .iter()
        .map(|day| day.active)
        .collect();
    assert_eq!(active, [1, 1, 1, 1]);
}

struct Answering(fn() -> Result<Summary, Error>);

#[async_trait]
impl Reader for Answering {
    async fn summary(&self, _: Uuid) -> Result<Summary, Error> {
        (self.0)()
    }
}

async fn ask(reader: Arc<dyn Reader>, signed_in: bool) -> (u16, Value) {
    let app = Router::new().route("/", get(summary)).with_state(reader);
    let mut request = Request::builder().uri("/").body(Body::empty()).unwrap();
    if signed_in {
        request
            .extensions_mut()
            .insert(CurrentUser(Uuid::from_u128(1)));
    }
    let response = app.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn the_handler_maps_answers_to_status_codes() {
    let empty = UserMapService::with_clock(
        Arc::new(StubDirectory::default()),
        Arc::new(Admins(true)),
        noon,
    );
    let (status, body) = ask(Arc::new(empty), true).await;
    assert_eq!(status, 200);
    assert_eq!(body["members"], json!([]));
    assert_eq!(body["events"], json!([]));
    assert_eq!(body["read_at"], "2026-11-25T12:00:00Z");

    let reader = Arc::new(Answering(|| Err(Error::NotAdmin)));
    assert_eq!(
        ask(reader.clone(), true).await,
        (404, json!({ "error": "not found" }))
    );
    assert_eq!(ask(reader, false).await.0, 401);
    let broken = Arc::new(Answering(|| Err(Error::ListMembers("down".into()))));
    assert_eq!(
        ask(broken, true).await,
        (502, json!({ "error": "could not read members right now" }))
    );
}

#[tokio::test]
async fn the_clerk_directory_reads_users_and_sessions() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let app = Router::new().fallback(move |request: Request| {
        let recorded = recorded.clone();
        async move {
            recorded.lock().unwrap().push(format!(
                "{} {} {}",
                request.uri(),
                request.headers()["authorization"].to_str().unwrap(),
                request.headers()["clerk-api-version"].to_str().unwrap()
            ));
            let body = match request.uri().path() {
                "/users" => json!([
                    {"id":"user_a","external_id":null,"first_name":" Ava","last_name":null,"created_at":1000,"last_active_at":2000},
                    {"id":"user_b","username":"bee","created_at":1000,"last_active_at":null},
                    {"id":"user_c","created_at":1000}
                ]),
                "/users/count" => json!({"object":"total_count","total_count":3}),
                _ => json!({"total_count":2,"data":[
                    {"created_at":1000,"last_active_at":5000,"latest_activity":{"city":" Lisbon ","country":"PT","device_type":"iPhone","browser_name":"Safari"}},
                    {"created_at":2000,"last_active_at":9000,"latest_activity":null}
                ]}),
            };
            axum::Json(body)
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let directory = ClerkDirectory::with_base_url("sk_test_x", &base_url).unwrap();

    let (members, total) = directory.members(500).await.unwrap();
    let names: Vec<&str> = members.iter().map(|member| member.name.as_str()).collect();
    assert_eq!(names, ["Ava", "bee", "Unnamed member"]);
    assert_eq!(total, 3);
    let activity = directory.activity("user_a").await.unwrap();
    assert_eq!(activity.place, place("Lisbon", "PT"));
    assert_eq!(activity.sign_ins.len(), 2);
    assert_eq!(activity.sign_ins[0].device, "iPhone");
    assert_eq!(
        *seen.lock().unwrap(),
        [
            "/users?limit=100&offset=0&order_by=-created_at Bearer sk_test_x 2026-05-12",
            "/users/count?limit=100&offset=0&order_by=-created_at Bearer sk_test_x 2026-05-12",
            "/sessions?limit=100&paginated=true&user_id=user_a Bearer sk_test_x 2026-05-12",
        ]
    );
    assert!(ClerkDirectory::new("").is_err());
}
