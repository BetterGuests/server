use std::sync::{Arc, LazyLock, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Utc};
use uuid::Uuid;

use super::super::service::{plan_for, sent_key};
use super::super::*;
use crate::stays::Nudger;

static GUEST: LazyLock<Uuid> = LazyLock::new(Uuid::new_v4);
static HOST: LazyLock<Uuid> = LazyLock::new(Uuid::new_v4);

fn check_in_utc() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 23, 0, 0).unwrap()
}

fn end_utc() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 13, 18, 0, 0).unwrap()
}

fn stay(status: &str) -> Journey {
    Journey {
        booking_id: Uuid::new_v4(),
        listing_title: "Desert House".to_owned(),
        status: status.to_owned(),
        guest_id: *GUEST,
        host_id: *HOST,
        guest_name: "Maria S.".to_owned(),
        has_arrival_guide: true,
        starts_on: NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(),
        ends_on: NaiveDate::from_ymd_opt(2026, 12, 13).unwrap(),
        check_in_time: "16:00".to_owned(),
        check_out_time: "11:00".to_owned(),
        time_zone: "America/Phoenix".to_owned(),
        ..Journey::default()
    }
}

fn alert_names(plan: &Plan) -> Vec<String> {
    let mut names: Vec<String> = plan
        .alerts
        .iter()
        .map(|alert| {
            let to = if alert.recipient == *HOST {
                "host"
            } else {
                "guest"
            };
            format!("{to}:{}", alert.kind)
        })
        .collect();
    names.sort();
    names
}

#[test]
fn who_hears_what_during_a_stay() {
    let hours = TimeDelta::hours;
    let confirmed = ["guest:booking_confirmed", "host:booking_confirmed"];
    let completed = || Journey {
        completed_at: Some(end_utc()),
        ..stay("completed")
    };
    let with_confirmed = |extra: &[&'static str]| [&confirmed[..], extra].concat::<&'static str>();
    let cases: Vec<(&str, Journey, DateTime<Utc>, Vec<&str>)> = vec![
        (
            "a request reaches the host",
            stay("requested"),
            check_in_utc() - hours(72),
            vec!["host:booking_requested"],
        ),
        (
            "declined",
            stay("declined"),
            check_in_utc() - hours(72),
            vec!["guest:booking_declined"],
        ),
        (
            "cancelled before the host ever heard of it",
            stay("cancelled"),
            check_in_utc() - hours(72),
            vec![],
        ),
        (
            "a charge that failed reaches both sides",
            Journey {
                cancelled_by: "payment_failed".to_owned(),
                ..stay("cancelled")
            },
            check_in_utc() - hours(72),
            vec!["guest:booking_cancelled", "host:booking_cancelled"],
        ),
        (
            "dates taken somewhere else reach both sides",
            Journey {
                cancelled_by: "dates_taken".to_owned(),
                ..stay("cancelled")
            },
            check_in_utc() - hours(72),
            vec!["guest:booking_cancelled", "host:booking_cancelled"],
        ),
        (
            "a stay still being paid for tells nobody",
            stay("awaiting_payment"),
            check_in_utc() - hours(72),
            vec![],
        ),
        (
            "confirmed well ahead",
            stay("confirmed"),
            check_in_utc() - hours(96),
            confirmed.to_vec(),
        ),
        (
            "two days out",
            stay("confirmed"),
            check_in_utc() - hours(47),
            with_confirmed(&["guest:arrival_ready"]),
        ),
        (
            "two days out with no guide",
            Journey {
                has_arrival_guide: false,
                ..stay("confirmed")
            },
            check_in_utc() - hours(47),
            with_confirmed(&["host:arrival_guide_needed"]),
        ),
        (
            "check-in time",
            stay("confirmed"),
            check_in_utc(),
            with_confirmed(&["guest:arrival_ready", "guest:check_in_open"]),
        ),
        (
            "checked in, the evening before checkout",
            Journey {
                checked_in_at: Some(check_in_utc() + hours(1)),
                ..stay("confirmed")
            },
            end_utc() - hours(17),
            with_confirmed(&[
                "guest:arrival_ready",
                "guest:check_out_reminder",
                "host:guest_checked_in",
            ]),
        ),
        (
            "completed",
            completed(),
            end_utc() + hours(1),
            vec!["guest:review_invite", "host:review_invite"],
        ),
        (
            "completed long ago invites nobody",
            completed(),
            end_utc() + hours(15 * 24),
            vec![],
        ),
        (
            "both reviews published",
            Journey {
                guest_reviewed: true,
                host_reviewed: true,
                guest_review_published: true,
                host_review_published: true,
                ..completed()
            },
            end_utc() + hours(1),
            vec!["guest:review_published", "host:review_published"],
        ),
    ];
    for (name, journey, now, mut want) in cases {
        let plan = plan_for(&journey, now).expect(name);
        want.sort_unstable();
        assert_eq!(alert_names(&plan), want, "{name}");
    }
}

#[test]
fn nothing_is_sent_twice() {
    let journey = Journey {
        sent_notifications: vec![
            sent_key(&Kind::BOOKING_CONFIRMED, *GUEST),
            sent_key(&Kind::BOOKING_CONFIRMED, *HOST),
        ],
        posted_events: vec![Kind::BOOKING_CONFIRMED.to_string()],
        ..stay("confirmed")
    };
    let plan = plan_for(&journey, check_in_utc() - TimeDelta::hours(96)).unwrap();
    assert_eq!(plan, Plan::default());
}

#[test]
fn thread_notes_never_carry_the_entry_code() {
    let plan = plan_for(&stay("confirmed"), check_in_utc()).unwrap();
    let kinds: Vec<Kind> = plan.notes.into_iter().map(|note| note.kind).collect();
    assert_eq!(kinds, [Kind::BOOKING_CONFIRMED, Kind::ARRIVAL_READY]);
}

struct Journeys {
    journeys: Vec<Journey>,
    fresh: bool,
}

#[async_trait]
impl JourneyStore for Journeys {
    async fn journeys(&self, _: Uuid, _: i32) -> Result<Vec<Journey>, Error> {
        Ok(self.journeys.clone())
    }

    async fn deliver_alert(&self, _: Uuid, _: Uuid, _: &Alert) -> Result<bool, Error> {
        Ok(self.fresh)
    }

    async fn post_note(
        &self,
        _: Uuid,
        _: Uuid,
        _: Uuid,
        _: &ThreadNote,
    ) -> Result<Option<Posted>, Error> {
        Ok(self.fresh.then(|| Posted {
            conversation_id: Uuid::new_v4(),
            guest_id: *GUEST,
            host_id: *HOST,
            created_at: Utc::now(),
        }))
    }
}

#[derive(Default)]
struct Published(Mutex<Vec<String>>);

impl Publisher for Published {
    fn publish(&self, _: Uuid, kind: &str, _: &Event) {
        self.0.lock().unwrap().push(kind.to_owned());
    }
}

#[tokio::test]
async fn sweep_pushes_only_what_was_newly_stored() {
    for (fresh, want) in [(true, 4), (false, 0)] {
        let publisher = Arc::new(Published::default());
        let service = JourneyService::new(
            Arc::new(Journeys {
                journeys: vec![stay("confirmed")],
                fresh,
            }),
            publisher.clone(),
        )
        .with_clock(Arc::new(|| check_in_utc() - TimeDelta::hours(96)));
        service.sweep().await.unwrap();
        assert_eq!(publisher.0.lock().unwrap().len(), want, "fresh={fresh}");
    }
}

#[test]
fn nudge_never_blocks_and_the_job_can_be_spawned() {
    let service = JourneyService::new(
        Arc::new(Journeys {
            journeys: vec![],
            fresh: false,
        }),
        Arc::new(Published::default()),
    );
    for _ in 0..5 {
        service.nudge();
    }
    fn spawnable<T: Send>(_: T) {}
    spawnable(service.run());
}

#[test]
fn events_keep_the_wire_shape() {
    let alert = Event::Alert(AlertEvent {
        booking_id: Uuid::nil(),
        kind: Kind::CHECK_IN_OPEN,
        title: "t".to_owned(),
        body: "b".to_owned(),
        role: None,
    });
    assert_eq!(
        serde_json::to_string(&alert).unwrap(),
        r#"{"booking_id":"00000000-0000-0000-0000-000000000000","kind":"check_in_open","title":"t","body":"b"}"#
    );
}

#[test]
fn a_failed_payment_is_told_without_blaming_the_card() {
    let journey = Journey {
        cancelled_by: "payment_failed".to_owned(),
        ..stay("cancelled")
    };
    let plan = plan_for(&journey, end_utc() + TimeDelta::days(5)).unwrap();
    assert_eq!(plan.alerts.len(), 2);
    for alert in &plan.alerts {
        let said = format!("{} {}", alert.title, alert.body);
        assert!(!said.to_lowercase().contains("card"), "{said}");
        assert!(said.contains("cancelled"), "{said}");
    }
}

#[test]
fn dates_taken_somewhere_else_blame_neither_the_guest_nor_the_host() {
    let journey = Journey {
        cancelled_by: "dates_taken".to_owned(),
        ..stay("cancelled")
    };
    let plan = plan_for(&journey, check_in_utc() - TimeDelta::hours(72)).unwrap();
    let told = |recipient: Uuid| {
        plan.alerts
            .iter()
            .find(|alert| alert.recipient == recipient)
            .map(|alert| alert.body.clone())
            .unwrap()
    };
    assert!(told(*GUEST).contains("You were not charged"));
    assert!(told(*HOST).contains("does not count as a cancellation by you"));
    assert_eq!(plan.notes.len(), 1);
}

#[test]
fn a_failed_payment_relabelled_by_the_undo_sends_nothing_more() {
    let told = |cancelled_by: &str| {
        let journey = Journey {
            cancelled_by: cancelled_by.to_owned(),
            ..stay("cancelled")
        };
        let sent = plan_for(
            &Journey {
                cancelled_by: "payment_failed".to_owned(),
                ..journey.clone()
            },
            check_in_utc(),
        )
        .unwrap();
        let journey = Journey {
            sent_notifications: sent
                .alerts
                .iter()
                .map(|alert| sent_key(&alert.kind, alert.recipient))
                .collect(),
            posted_events: sent
                .notes
                .iter()
                .map(|note| note.kind.as_str().to_owned())
                .collect(),
            ..journey
        };
        let plan = plan_for(&journey, check_in_utc()).unwrap();
        plan.alerts.len() + plan.notes.len()
    };
    assert_eq!(told("team"), 0);
    assert!(told("expired") > 0);
}
