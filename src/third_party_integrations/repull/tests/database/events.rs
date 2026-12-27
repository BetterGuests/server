use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use chrono::DateTime;
use serde_json::{Value, json};

use super::sends::Desk;
use super::*;
use crate::host_payouts::signature::sign;

pub const SECRET: &str = "pretend-repull-webhook-secret";
const CALENDAR: &str = "GET /v1/availability";

struct Door {
    desk: Desk,
    receiver: Arc<EventReceiver>,
}

impl Door {
    async fn open() -> Option<Self> {
        let desk = Desk::open().await?;
        let receiver = EventReceiver::new(desk.link.clone(), desk.syncer.clone()).unwrap();
        Some(Self {
            desk,
            receiver: Arc::new(receiver),
        })
    }

    fn event(&self, event_id: &str) -> Value {
        json!({
            "event": "reservation.created",
            "eventId": event_id,
            "data": { "object": {
                "listingId": self.desk.place_id,
                "checkIn": day(300),
                "checkOut": day(302),
                "status": "confirmed"
            } }
        })
    }

    async fn deliver_signed(&self, signature: &str, body: String) -> StatusCode {
        let mut headers = HeaderMap::new();
        headers.insert(SIGNATURE_HEADER, HeaderValue::from_str(signature).unwrap());
        self.deliver_with(headers, body).await
    }

    async fn deliver_with(&self, headers: HeaderMap, body: String) -> StatusCode {
        webhook(State(self.receiver.clone()), headers, Body::from(body))
            .await
            .status()
    }

    async fn deliver_naming(&self, id_in_the_header: &str, body: &str) -> StatusCode {
        let signature = sign(SECRET, Utc::now(), body);
        let mut headers = HeaderMap::new();
        headers.insert(SIGNATURE_HEADER, HeaderValue::from_str(&signature).unwrap());
        headers.insert(
            "X-Repull-Event-Id",
            HeaderValue::from_str(id_in_the_header).unwrap(),
        );
        self.deliver_with(headers, body.to_owned()).await
    }

    async fn deliver(&self, secret: &str, signed_at: DateTime<Utc>, body: &str) -> StatusCode {
        self.deliver_signed(&sign(secret, signed_at, body), body.to_owned())
            .await
    }

    async fn kept(&self, event_id: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM app.repull_events WHERE event_id = $1")
            .bind(event_id)
            .fetch_one(&self.desk.setup.admin)
            .await
            .unwrap()
    }

    async fn until_closed_here(&self, days_ahead: u64) {
        for _ in 0..200 {
            if self.desk.closed_here(days_ahead).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the event did not bring the booking in");
    }
}

fn new_event_id() -> String {
    format!("evt_{}", Uuid::new_v4().simple())
}

#[tokio::test]
async fn a_signed_event_brings_in_what_repull_says_now_and_counts_once() {
    let Some(door) = Door::open().await else {
        return;
    };
    let event_id = new_event_id();
    let body = door.event(&event_id).to_string();
    door.desk.taken_elsewhere(20);
    let first = door.deliver(SECRET, Utc::now(), &body).await;
    assert_eq!(first, StatusCode::OK);
    door.until_closed_here(20).await;
    assert!(
        !door.desk.closed_here(300).await,
        "the dates in the event itself are never trusted"
    );
    assert_eq!(door.desk.calls(CALENDAR), 1);

    for _ in 0..2 {
        let again = door.deliver(SECRET, Utc::now(), &body).await;
        assert_eq!(again, StatusCode::OK);
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(door.desk.calls(CALENDAR), 1, "the same event again");
    assert_eq!(door.kept(&event_id).await, 1);
}

#[tokio::test]
async fn a_booking_event_asks_for_a_look_at_guests_we_sent_there() {
    let Some(door) = Door::open().await else {
        return;
    };
    let setup = &door.desk.setup;
    let near: Uuid = sqlx::query_scalar(
        "INSERT INTO app.site_bookings (listing_id, host_id, guest_id, starts_on, ends_on)
         SELECT l.id, l.host_id, $2, $3, $4 FROM app.listings l WHERE l.id = $1 RETURNING id",
    )
    .bind(setup.listing_id)
    .bind(setup.guest_id)
    .bind(day(295))
    .bind(day(297))
    .fetch_one(&setup.admin)
    .await
    .unwrap();
    let asked = async || -> bool {
        sqlx::query_scalar("SELECT look_at IS NOT NULL FROM app.site_bookings WHERE id = $1")
            .bind(near)
            .fetch_one(&setup.admin)
            .await
            .unwrap()
    };
    let mut other = door.event(&new_event_id());
    other["event"] = json!("availability.updated");
    let answer = door.deliver(SECRET, Utc::now(), &other.to_string()).await;
    assert_eq!((answer, asked().await), (StatusCode::OK, false));
    let mut event = door.event(&new_event_id());
    event["data"]["object"]["checkIn"] = json!(format!("{}T00:00:00Z", day(300)));
    let answer = door.deliver(SECRET, Utc::now(), &event.to_string()).await;
    assert_eq!((answer, asked().await), (StatusCode::OK, true));
}

#[tokio::test]
async fn the_same_event_twice_at_once_is_kept_once() {
    let Some(door) = Door::open().await else {
        return;
    };
    let event_id = new_event_id();
    let body = door.event(&event_id).to_string();
    let (one, two) = tokio::join!(
        door.deliver(SECRET, Utc::now(), &body),
        door.deliver(SECRET, Utc::now(), &body)
    );
    assert_eq!((one, two), (StatusCode::OK, StatusCode::OK));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(door.kept(&event_id).await, 1);
    assert_eq!(door.desk.calls(CALENDAR), 1);
}

#[tokio::test]
async fn a_bad_old_or_missing_signature_changes_nothing() {
    let Some(door) = Door::open().await else {
        return;
    };
    let event_id = new_event_id();
    let body = door.event(&event_id).to_string();
    let changed = body.replace("confirmed", "cancelled");
    let signature = sign(SECRET, Utc::now(), &body);
    let hour = TimeDelta::hours(1);
    for (name, answer) in [
        (
            "another secret",
            door.deliver("wrong", Utc::now(), &body).await,
        ),
        ("old", door.deliver(SECRET, Utc::now() - hour, &body).await),
        (
            "from the future",
            door.deliver(SECRET, Utc::now() + hour, &body).await,
        ),
        (
            "changed on the way",
            door.deliver_signed(&signature, changed).await,
        ),
        ("missing", door.deliver_signed("", body.clone()).await),
    ] {
        assert_eq!(answer, StatusCode::BAD_REQUEST, "{name}");
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(door.kept(&event_id).await, 0);
    assert_eq!(door.desk.calls("/v1/"), 0);
}

#[tokio::test]
async fn an_event_that_carries_its_number_only_in_the_header_counts_once() {
    let Some(door) = Door::open().await else {
        return;
    };
    let event_id = new_event_id();
    let mut event = door.event("");
    event.as_object_mut().unwrap().remove("eventId");
    let body = event.to_string();
    for _ in 0..2 {
        assert_eq!(door.deliver_naming(&event_id, &body).await, StatusCode::OK);
    }
    assert_eq!(door.kept(&event_id).await, 1);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(door.desk.calls(CALENDAR), 1);

    let (in_the_body, in_the_header) = (new_event_id(), new_event_id());
    let both = door.event(&in_the_body).to_string();
    assert_eq!(
        door.deliver_naming(&in_the_header, &both).await,
        StatusCode::OK
    );
    assert_eq!(door.kept(&in_the_body).await, 1, "the signed number wins");
    assert_eq!(door.kept(&in_the_header).await, 0);
}

#[tokio::test]
async fn an_event_about_nothing_of_ours_is_kept_and_costs_no_call() {
    let Some(door) = Door::open().await else {
        return;
    };
    let mut elsewhere = door.event(&new_event_id());
    elsewhere["data"]["object"]["listingId"] = json!(unused_place_id());
    let no_place = json!({ "event": "ping", "eventId": new_event_id() });
    for event in [elsewhere, no_place] {
        let body = event.to_string();
        let answer = door.deliver(SECRET, Utc::now(), &body).await;
        assert_eq!(answer, StatusCode::OK, "{event}");
        let event_id = event["eventId"].as_str().unwrap();
        assert_eq!(door.kept(event_id).await, 1);
    }
    for unreadable in ["not json", "{}", r#"{"event":"ping","eventId":""}"#] {
        let answer = door.deliver(SECRET, Utc::now(), unreadable).await;
        assert_eq!(answer, StatusCode::BAD_REQUEST, "{unreadable}");
    }
    let too_long = " ".repeat((512 << 10) + 1);
    let answer = door.deliver(SECRET, Utc::now(), &too_long).await;
    assert_eq!(answer, StatusCode::PAYLOAD_TOO_LARGE);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(door.desk.calls("/v1/"), 0);
}

#[tokio::test]
async fn an_event_whose_sync_failed_is_picked_up_by_the_job() {
    let Some(door) = Door::open().await else {
        return;
    };
    door.desk.taken_elsewhere(20);
    let gone = Plan {
        takes_effect: false,
        answer_arrives: false,
        answer_instead: None,
    };
    door.desk.fake.world().plans_for.push((CALENDAR, gone));
    let body = door.event(&new_event_id()).to_string();
    let answer = door.deliver(SECRET, Utc::now(), &body).await;
    assert_eq!(answer, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!door.desk.closed_here(20).await);
    door.desk.syncer.sweep().await.unwrap();
    assert_eq!(door.desk.calls(CALENDAR), 1, "not hammered");
    door.desk
        .setup
        .run(
            "UPDATE app.repull_places SET checked_at = now() - interval '31 minutes' WHERE listing_id = $1",
            door.desk.setup.listing_id,
        )
        .await;
    door.desk.syncer.sweep().await.unwrap();
    assert!(door.desk.closed_here(20).await);
}

#[tokio::test]
async fn without_a_secret_there_is_no_receiver() {
    let Some(desk) = Desk::open().await else {
        return;
    };
    let host = desk.setup.host_id.to_string();
    let settings = lookup("true", KEY, &host, &desk.fake.url);
    let link = Arc::new(Link::from_lookup(settings, &desk.setup.pool).unwrap());
    assert!(EventReceiver::new(link, desk.syncer.clone()).is_none());
}
