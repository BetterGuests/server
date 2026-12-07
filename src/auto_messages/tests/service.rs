use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use uuid::Uuid;

use super::super::service::{
    MAX_NAME_RUNES, MAX_TEMPLATE_RUNES, TRIGGERS, clean_input, render, suggestions,
    unused_suggestions,
};
use super::super::*;
use crate::messages::{self, Event, MessageEvent};
use crate::stays::{ArrivalDetails, Schedule};

#[derive(Default)]
struct World {
    candidates: Vec<Candidate>,
    posted: Mutex<Vec<(Candidate, Outgoing)>>,
    sealed: Vec<Sealed>,
    stale: bool,
}

impl World {
    fn posted(&self) -> Vec<Candidate> {
        let posted = self.posted.lock().unwrap();
        posted
            .iter()
            .map(|(candidate, _)| candidate.clone())
            .collect()
    }

    fn outgoing(&self) -> Vec<Outgoing> {
        let posted = self.posted.lock().unwrap();
        posted
            .iter()
            .map(|(_, outgoing)| outgoing.clone())
            .collect()
    }
}

#[async_trait]
impl Store for World {
    async fn overview(&self, _: Uuid, _: Option<Uuid>) -> Result<Overview, Error> {
        Ok(Overview::default())
    }

    async fn create(&self, _: Uuid, _: &AutoMessage, _: DateTime<Utc>) -> Result<(), Error> {
        Ok(())
    }

    async fn update(&self, _: Uuid, _: &AutoMessage, _: DateTime<Utc>) -> Result<(), Error> {
        Ok(())
    }

    async fn delete(&self, _: Uuid, _: Option<Uuid>, _: Uuid) -> Result<(), Error> {
        Ok(())
    }
}

#[async_trait]
impl Outbox for World {
    async fn candidates(
        &self,
        after_booking: Uuid,
        _: Uuid,
        _: i32,
    ) -> Result<Vec<Candidate>, Error> {
        if after_booking.is_nil() {
            Ok(self.candidates.clone())
        } else {
            Ok(Vec::new())
        }
    }

    async fn post(
        &self,
        candidate: &Candidate,
        outgoing: &Outgoing,
    ) -> Result<Option<Posted>, Error> {
        if self.stale {
            return Ok(None);
        }
        self.posted
            .lock()
            .unwrap()
            .push((candidate.clone(), outgoing.clone()));
        Ok(Some(Posted {
            conversation_id: Uuid::new_v4(),
            guest_id: Uuid::new_v4(),
            host_id: Uuid::new_v4(),
            ..Posted::default()
        }))
    }
}

#[async_trait]
impl Vault for World {
    async fn sealed(&self, _: Uuid, _: &[Uuid]) -> Result<Vec<Sealed>, Error> {
        Ok(self.sealed.clone())
    }
}

#[derive(Default)]
struct Heard(Mutex<Vec<MessageEvent>>);

impl messages::Publisher for Heard {
    fn publish(&self, _: Uuid, _: &str, event: &Event) {
        if let Event::Message(event) = event {
            self.0.lock().unwrap().push((**event).clone());
        }
    }
}

fn day(value: &str) -> NaiveDate {
    value.parse().unwrap()
}

fn instant(value: &str) -> DateTime<Utc> {
    value.parse().unwrap()
}

fn service(world: &Arc<World>, now: DateTime<Utc>) -> AutoMessageService {
    AutoMessageService::new(world.clone(), world.clone(), world.clone())
        .with_clock(Arc::new(move || now))
}

fn phoenix() -> Schedule {
    Schedule {
        check_in_time: "16:00".to_owned(),
        check_out_time: "11:00".to_owned(),
        time_zone: "America/Phoenix".to_owned(),
    }
}

fn phoenix_stay(trigger: Trigger, body: &str) -> Candidate {
    Candidate {
        booking_id: Uuid::new_v4(),
        auto_message_id: Uuid::new_v4(),
        trigger,
        body: body.to_owned(),
        private: false,
        quotes_secret: false,
        has_arrival_guide: true,
        has_entry_code: true,
        active_since: instant("2026-01-01T00:00:00Z"),
        updated_at: instant("2026-01-01T00:00:00Z"),
        confirmed_at: instant("2026-05-01T12:00:00Z"),
        starts_on: day("2026-06-10"),
        ends_on: day("2026-06-13"),
        schedule: phoenix(),
        guest_name: "Maria S.".to_owned(),
        listing_title: "Trip House".to_owned(),
    }
}

async fn send_at(now: DateTime<Utc>, candidates: &[Candidate]) -> Arc<World> {
    let world = Arc::new(World {
        candidates: candidates.to_vec(),
        ..World::default()
    });
    service(&world, now).send_due().await.expect("send due");
    world
}

#[tokio::test]
async fn each_trigger_fires_at_its_moment_in_the_listing_time_zone() {
    let cases = [
        (Trigger::BEFORE_CHECK_IN, "2026-06-08T23:00:00Z"),
        (Trigger::CHECK_IN_DAY, "2026-06-10T15:00:00Z"),
        (Trigger::CHECK_OUT_EVE, "2026-06-13T01:00:00Z"),
        (Trigger::CHECK_OUT_DAY, "2026-06-13T15:00:00Z"),
    ];
    for (trigger, due) in cases {
        let candidate = phoenix_stay(trigger, "Hello");
        let early = send_at(
            instant(due) - TimeDelta::seconds(1),
            std::slice::from_ref(&candidate),
        )
        .await;
        assert!(early.posted().is_empty(), "sent before {due}");
        let on_time = send_at(instant(due), &[candidate]).await;
        assert_eq!(on_time.posted().len(), 1, "not sent at {due}");
    }
}

#[tokio::test]
async fn check_in_day_follows_the_listing_through_a_daylight_saving_change() {
    let mut candidate = phoenix_stay(Trigger::CHECK_IN_DAY, "Hello");
    candidate.schedule.time_zone = "America/New_York".to_owned();
    candidate.starts_on = day("2026-11-01");
    candidate.ends_on = day("2026-11-03");
    candidate.confirmed_at = instant("2026-10-01T00:00:00Z");

    let early = send_at(
        instant("2026-11-01T12:00:00Z"),
        std::slice::from_ref(&candidate),
    )
    .await;
    assert!(early.posted().is_empty(), "sent at the summer offset");
    let on_time = send_at(instant("2026-11-01T13:00:00Z"), &[candidate]).await;
    assert_eq!(on_time.posted().len(), 1);
}

#[tokio::test]
async fn booking_confirmed_sends_right_after_payment_but_not_before() {
    let candidate = phoenix_stay(Trigger::BOOKING_CONFIRMED, "Thanks for booking");
    let early = send_at(
        candidate.confirmed_at - TimeDelta::seconds(1),
        std::slice::from_ref(&candidate),
    )
    .await;
    assert!(early.posted().is_empty());
    let on_time = send_at(candidate.confirmed_at, std::slice::from_ref(&candidate)).await;
    assert_eq!(on_time.posted().len(), 1);
}

#[tokio::test]
async fn check_in_details_never_post_before_the_arrival_window() {
    let window_opens = instant("2026-06-08T23:00:00Z");
    let uses_a_fill = phoenix_stay(Trigger::BOOKING_CONFIRMED, "Code {entry_code}");
    let mut marked = phoenix_stay(Trigger::BOOKING_CONFIRMED, "Key is under the mat");
    marked.private = true;
    let mut quoted = phoenix_stay(Trigger::BOOKING_CONFIRMED, "Code 4821");
    quoted.quotes_secret = true;
    for candidate in [uses_a_fill, marked, quoted] {
        let early = send_at(
            window_opens - TimeDelta::seconds(1),
            std::slice::from_ref(&candidate),
        )
        .await;
        assert!(
            early.posted().is_empty(),
            "posted early: {}",
            candidate.body
        );
        let open = send_at(window_opens, std::slice::from_ref(&candidate)).await;
        let outgoing = open.outgoing();
        assert_eq!(outgoing.len(), 1);
        assert_eq!(outgoing[0].body, PRIVATE_NOTICE);
        assert_eq!(outgoing[0].private_body, candidate.body);
    }
}

#[tokio::test]
async fn a_late_booking_gets_overdue_messages_at_once_in_trigger_order() {
    let confirmed = instant("2026-06-10T18:00:00Z");
    let mut candidates = [
        phoenix_stay(Trigger::CHECK_IN_DAY, "Arrival day"),
        phoenix_stay(Trigger::BEFORE_CHECK_IN, "Steps"),
        phoenix_stay(Trigger::BOOKING_CONFIRMED, "Welcome"),
    ];
    for candidate in &mut candidates {
        candidate.confirmed_at = confirmed;
    }
    let world = send_at(confirmed, &candidates).await;
    let order: Vec<String> = world.outgoing().into_iter().map(|sent| sent.body).collect();
    assert_eq!(order, ["Welcome", "Steps", "Arrival day"]);
}

#[tokio::test]
async fn nothing_is_sent_after_checkout() {
    let checkout = instant("2026-06-13T18:00:00Z");
    for trigger in TRIGGERS {
        let world = send_at(checkout, &[phoenix_stay(trigger.clone(), "Hello")]).await;
        assert!(world.posted().is_empty(), "{} sent", trigger.as_str());
    }
}

#[tokio::test]
async fn a_new_message_does_not_go_out_for_moments_that_already_passed() {
    let mut candidates = [
        phoenix_stay(Trigger::BOOKING_CONFIRMED, "Welcome"),
        phoenix_stay(Trigger::BEFORE_CHECK_IN, "Steps"),
        phoenix_stay(Trigger::CHECK_IN_DAY, "Arrival day"),
    ];
    for candidate in &mut candidates {
        candidate.active_since = instant("2026-06-09T00:00:00Z");
    }
    let world = send_at(instant("2026-06-10T16:00:00Z"), &candidates).await;
    let posted = world.posted();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].trigger, Trigger::CHECK_IN_DAY);
}

#[tokio::test]
async fn a_message_that_quotes_the_arrival_guide_waits_until_it_is_saved() {
    let mut candidate = phoenix_stay(Trigger::BEFORE_CHECK_IN, "{entry_instructions}");
    candidate.has_arrival_guide = false;
    let world = send_at(instant("2026-06-09T00:00:00Z"), &[candidate]).await;
    assert!(world.posted().is_empty());
}

#[tokio::test]
async fn a_door_code_message_waits_for_a_listing_that_has_a_code() {
    let body = "Hi {guest_name}, your entry code is {entry_code}.";
    let mut without = phoenix_stay(Trigger::BEFORE_CHECK_IN, body);
    without.has_entry_code = false;
    let with = phoenix_stay(Trigger::BEFORE_CHECK_IN, body);
    let world = send_at(instant("2026-06-09T00:00:00Z"), &[without, with.clone()]).await;
    let posted = world.posted();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].booking_id, with.booking_id);
}

#[tokio::test]
async fn other_check_in_details_still_go_out_for_a_listing_without_a_code() {
    let mut candidate = phoenix_stay(Trigger::BEFORE_CHECK_IN, "{entry_instructions}");
    candidate.has_entry_code = false;
    let world = send_at(instant("2026-06-09T00:00:00Z"), &[candidate]).await;
    assert_eq!(world.posted().len(), 1);
}

#[tokio::test]
async fn public_messages_fill_in_stay_details_once() {
    let mut candidate = phoenix_stay(
        Trigger::BOOKING_CONFIRMED,
        "Hi {guest_name}, {listing_title} from {check_in_time} to {check_out_time}.",
    );
    candidate.guest_name = "{entry_code}".to_owned();
    let world = send_at(candidate.confirmed_at, std::slice::from_ref(&candidate)).await;
    let outgoing = world.outgoing();
    assert_eq!(outgoing.len(), 1);
    assert_eq!(
        outgoing[0].body,
        "Hi {entry_code}, Trip House from 4:00 PM to 11:00 AM."
    );
    assert_eq!(outgoing[0].private_body, "");
}

#[tokio::test]
async fn sent_messages_are_announced_without_their_private_details() {
    let world = Arc::new(World {
        candidates: vec![phoenix_stay(Trigger::BEFORE_CHECK_IN, "Code {entry_code}")],
        ..World::default()
    });
    let heard = Arc::new(Heard::default());
    let service = service(&world, instant("2026-06-09T00:00:00Z")).with_publisher(heard.clone());
    assert_eq!(service.send_due().await.expect("send due"), 1);
    let events = heard.0.lock().unwrap();
    assert_eq!(events.len(), 2);
    let message = &events[0].message;
    assert_eq!(message.body, PRIVATE_NOTICE);
    assert_eq!(message.details, "");
    assert!(message.private && message.automatic);
    assert_eq!(message.sender_role, messages::Role::Host);
}

#[tokio::test]
async fn a_message_already_taken_is_not_announced_again() {
    let world = Arc::new(World {
        candidates: vec![phoenix_stay(Trigger::BOOKING_CONFIRMED, "Welcome")],
        stale: true,
        ..World::default()
    });
    let heard = Arc::new(Heard::default());
    let service = service(&world, instant("2026-06-09T00:00:00Z")).with_publisher(heard.clone());
    assert_eq!(service.send_due().await.expect("send due"), 0);
    assert!(heard.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn private_details_open_only_from_two_days_before_check_in_until_checkout() {
    let sealed = Sealed {
        message_id: Uuid::new_v4(),
        template: "Code {entry_code}\nWi-Fi: {wifi_name}".to_owned(),
        viewer_is_host: false,
        booking_status: "confirmed".to_owned(),
        starts_on: day("2026-06-10"),
        ends_on: day("2026-06-13"),
        schedule: phoenix(),
        checked_out_at: None,
        approved_at: None,
        guest_name: String::new(),
        listing_title: String::new(),
        arrival: ArrivalDetails {
            entry_code: "4821".to_owned(),
            ..ArrivalDetails::default()
        },
    };
    let cancelled = Sealed {
        booking_status: "cancelled".to_owned(),
        ..sealed.clone()
    };
    let checked_out = Sealed {
        checked_out_at: Some(instant("2026-06-12T00:00:00Z")),
        ..sealed.clone()
    };
    let host = Sealed {
        viewer_is_host: true,
        ..sealed.clone()
    };
    let cases = [
        (
            "a second before the window",
            &sealed,
            "2026-06-08T22:59:59Z",
            false,
        ),
        ("as the window opens", &sealed, "2026-06-08T23:00:00Z", true),
        (
            "a second before checkout",
            &sealed,
            "2026-06-13T17:59:59Z",
            true,
        ),
        ("at checkout", &sealed, "2026-06-13T18:00:00Z", false),
        ("cancelled", &cancelled, "2026-06-10T00:00:00Z", false),
        (
            "checked out early",
            &checked_out,
            "2026-06-12T01:00:00Z",
            false,
        ),
        ("the host, any time", &host, "2026-07-01T00:00:00Z", true),
    ];
    for (name, item, now, open) in cases {
        let world = Arc::new(World {
            sealed: vec![item.clone()],
            ..World::default()
        });
        let details = service(&world, instant(now))
            .unseal(Uuid::new_v4(), &[sealed.message_id])
            .await
            .expect("unseal");
        let expected = open.then(|| "Code 4821".to_owned());
        assert_eq!(details.get(&sealed.message_id), expected.as_ref(), "{name}");
    }
}

#[test]
fn lines_for_missing_details_are_left_out() {
    let values = HashMap::from([
        (FILL_WIFI_NAME, String::new()),
        (FILL_WIFI_PASSWORD, String::new()),
        (FILL_ENTRY_CODE, "4821".to_owned()),
    ]);
    let rendered = render(
        "Welcome\n\nWi-Fi: {wifi_name}\nPassword: {wifi_password}\n\nCode: {entry_code}",
        &values,
    );
    assert_eq!(rendered, "Welcome\n\nCode: 4821");
}

fn input(name: &str, trigger: Trigger, body: &str) -> Input {
    Input {
        name: name.to_owned(),
        trigger,
        body: body.to_owned(),
        ..Input::default()
    }
}

#[test]
fn saving_checks_the_message_and_marks_fill_ins_private() {
    let cleaned = clean_input(input(
        " Steps ",
        Trigger::BEFORE_CHECK_IN,
        " Code {entry_code} ",
    ))
    .expect("valid input");
    assert_eq!(cleaned.name, "Steps");
    assert_eq!(cleaned.body, "Code {entry_code}");
    assert!(cleaned.private);
    let invalid = [
        input("", Trigger::CHECK_IN_DAY, "Hi"),
        input("Hi", Trigger::CHECK_IN_DAY, "  "),
        input("Hi", Trigger::from("later".to_owned()), "Hi"),
        input(&"a".repeat(MAX_NAME_RUNES + 1), Trigger::CHECK_IN_DAY, "Hi"),
        input(
            "Hi",
            Trigger::CHECK_IN_DAY,
            &"a".repeat(MAX_TEMPLATE_RUNES + 1),
        ),
        input("Hi", Trigger::CHECK_IN_DAY, "a\0b"),
    ];
    for case in invalid {
        let result = clean_input(case.clone());
        assert!(matches!(result, Err(Error::InvalidMessage(_))), "{case:?}");
    }
}

#[test]
fn suggestions_are_valid_and_skip_triggers_already_used() {
    for suggestion in suggestions() {
        let cleaned = clean_input(suggestion.clone()).expect("valid suggestion");
        assert_eq!(cleaned, suggestion);
    }
    let unused = unused_suggestions(&[AutoMessage {
        input: input("", Trigger::BEFORE_CHECK_IN, ""),
        ..AutoMessage::default()
    }]);
    assert!(
        unused
            .iter()
            .all(|kept| kept.trigger != Trigger::BEFORE_CHECK_IN)
    );
    assert_eq!(unused.len(), suggestions().len() - 1);
}

#[test]
fn a_message_with_the_door_code_is_always_sent_before_check_in() {
    for trigger in TRIGGERS {
        let cleaned = clean_input(input("Door code", trigger, "Your code is {entry_code}."))
            .expect("valid input");
        assert_eq!(cleaned.trigger, Trigger::BEFORE_CHECK_IN);
        assert!(cleaned.private);
    }
    let cleaned = clean_input(input("Wi-Fi", Trigger::CHECK_IN_DAY, "Wi-Fi {wifi_name}"))
        .expect("valid input");
    assert_eq!(cleaned.trigger, Trigger::CHECK_IN_DAY);
}
