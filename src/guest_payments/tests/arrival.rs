use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

use super::fakes::Setup;
use crate::db;
use crate::notifications::{BookingReader, JourneyStore, PostgresNotificationStore};
use crate::stays::{
    ArrivalDetails, GuideInput, Phase, PostgresStayStore, Schedule, StayService, View,
};
use crate::testing::OwnJourneys;

const ENTRY_CODE: &str = "4821";
const PRIVATE_NOTE: &str = "The door code is 4821";

fn stays_at(setup: &Setup, now: DateTime<Utc>) -> StayService {
    let store = Arc::new(PostgresStayStore::new(setup.pool.clone()));
    StayService::with_clock(store.clone(), store, Arc::new(move || now))
}

async fn save_guide(setup: &Setup) {
    let input = GuideInput {
        schedule: Schedule {
            check_in_time: "15:00".to_owned(),
            check_out_time: "11:00".to_owned(),
            time_zone: "America/Phoenix".to_owned(),
        },
        details: ArrivalDetails {
            entry_instructions: "Side gate".to_owned(),
            entry_code: ENTRY_CODE.to_owned(),
            wifi_name: "Paid House".to_owned(),
            wifi_password: "sunny-days".to_owned(),
            ..ArrivalDetails::default()
        },
    };
    stays_at(setup, Utc::now())
        .save_guide(setup.host_id, setup.listing_id, input)
        .await
        .unwrap();
}

async fn send_private_note(setup: &Setup, booking_id: Uuid) {
    for statement in [
        "INSERT INTO app.conversations (id, listing_id, guest_id, host_id, created_at)
         SELECT b.id, b.listing_id, b.guest_id, l.host_id, now()
         FROM app.bookings b JOIN app.listings l ON l.id = b.listing_id WHERE b.id = $1",
        "INSERT INTO app.messages (id, conversation_id, sender_id, body, created_at, automatic, private)
         SELECT c.id, c.id, c.host_id, 'Private', now(), true, true FROM app.conversations c WHERE c.id = $1",
        "INSERT INTO app.message_private_bodies (message_id, booking_id, body)
         VALUES ($1, $1, 'The door code is 4821')",
    ] {
        setup.run(statement, booking_id).await;
    }
}

async fn read_as(
    setup: &Setup,
    account_id: Uuid,
    statement: &'static str,
    id: Uuid,
) -> Vec<String> {
    let mut tx = db::user_tx(&setup.pool, account_id).await.unwrap();
    sqlx::query_scalar(statement)
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .unwrap()
}

struct Seen {
    view: View,
    entry_codes: Vec<String>,
    private_notes: Vec<String>,
    emailed_street: String,
    notices_planned: bool,
}

async fn seen_by(setup: &Setup, account_id: Uuid, booking_id: Uuid) -> Seen {
    let check_in_at = stays_at(setup, Utc::now())
        .stay(account_id, booking_id)
        .await
        .unwrap()
        .check_in_at;
    let view = stays_at(setup, check_in_at + TimeDelta::minutes(1))
        .stay(account_id, booking_id)
        .await
        .unwrap();
    let entry_codes = read_as(
        setup,
        account_id,
        "SELECT entry_code FROM app.listing_arrival_guides WHERE listing_id = $1",
        setup.listing_id,
    )
    .await;
    let private_notes = read_as(
        setup,
        account_id,
        "SELECT body FROM app.message_private_bodies WHERE booking_id = $1",
        booking_id,
    )
    .await;
    let emailed_street = PostgresNotificationStore::new(setup.pool.clone())
        .email_booking(booking_id, account_id)
        .await
        .unwrap()
        .unwrap()
        .address_line1;
    let notices_planned = OwnJourneys::new(setup.pool.clone(), setup.host_id)
        .journeys(Uuid::nil(), 10)
        .await
        .unwrap()
        .iter()
        .any(|journey| journey.booking_id == booking_id);
    Seen {
        view,
        entry_codes,
        private_notes,
        emailed_street,
        notices_planned,
    }
}

async fn assert_everything_is_shown(setup: &Setup, account_id: Uuid, booking_id: Uuid) {
    let seen = seen_by(setup, account_id, booking_id).await;
    assert!(
        seen.view.address.unwrap().line1.starts_with("1 Paid Way"),
        "the street"
    );
    assert_eq!(seen.view.arrival.unwrap().entry_code, ENTRY_CODE);
    assert_eq!(seen.entry_codes, [ENTRY_CODE]);
    assert_eq!(seen.private_notes, [PRIVATE_NOTE]);
    assert!(seen.emailed_street.starts_with("1 Paid Way"));
}

#[tokio::test]
async fn nothing_says_how_to_get_in_until_the_payment_is_paid() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    save_guide(&setup).await;
    let booking_id = setup.request(1).await;
    send_private_note(&setup, booking_id).await;
    let nothing_is_shown = async |payment: &'static str| {
        assert_eq!(setup.statuses(booking_id).await, ("confirmed", payment));
        let seen = seen_by(&setup, setup.guest_id, booking_id).await;
        assert_eq!(seen.view.phase, Phase::CheckInOpen);
        let reply = serde_json::to_value(&seen.view).unwrap();
        for field in ["address", "arrival"] {
            assert!(reply.get(field).is_none(), "{payment}: {reply}");
        }
        assert_eq!(seen.entry_codes, Vec::<String>::new(), "{payment}");
        assert_eq!(seen.private_notes, Vec::<String>::new(), "{payment}");
        assert_eq!(seen.emailed_street, "", "{payment}");
        assert!(!seen.notices_planned, "{payment}");
        assert_everything_is_shown(&setup, setup.host_id, booking_id).await;
    };

    setup.world().down = true;
    setup
        .bookings()
        .approve(setup.host_id, booking_id)
        .await
        .unwrap();
    nothing_is_shown("held").await;

    setup.world().down = false;
    setup.world().host_paused = true;
    assert!(setup.service().settle(booking_id, false).await.is_err());
    nothing_is_shown("capturing").await;

    setup.world().host_paused = false;
    setup.service().settle(booking_id, false).await.unwrap();
    assert_eq!(setup.statuses(booking_id).await, ("confirmed", "paid"));
    assert_everything_is_shown(&setup, setup.guest_id, booking_id).await;
    let paid = seen_by(&setup, setup.guest_id, booking_id).await;
    assert!(paid.notices_planned);
}
