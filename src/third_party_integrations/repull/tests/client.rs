use serde_json::json;

use super::*;

#[tokio::test]
async fn a_place_is_created_listed_and_hidden() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let place_id = client.create_listing(&cabin()).await.unwrap();
    assert_eq!(
        fake.world().calls[0],
        (
            "POST /v1/listings".to_owned(),
            json!({
                "name": "Playground Cabin",
                "street": "1 Test Street",
                "city": "Austin",
                "state": "TX",
                "postalCode": "78701",
                "countryCode": "US",
                "defaultDailyPrice": 125.5
            })
        )
    );
    assert_eq!(
        client.active_properties().await.unwrap(),
        [Place {
            id: place_id,
            name: "Playground Cabin".to_owned(),
            active: true,
            currency: "USD".to_owned(),
            channels: Vec::new(),
        }]
    );
    client.deactivate_listing(place_id).await.unwrap();
    client.deactivate_listing(place_id).await.unwrap();
    assert!(client.active_properties().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_hidden_place_is_listed_when_asked_for_and_can_be_shown_again() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let place_id = client.create_listing(&cabin()).await.unwrap();
    client.deactivate_listing(place_id).await.unwrap();
    let all = client.all_properties().await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!((all[0].id, all[0].active), (place_id, false));
    client.activate_listing(place_id).await.unwrap();
    assert_eq!(client.active_properties().await.unwrap().len(), 1);
    fake.world()
        .plans
        .push_back(answers(200, json!({ "id": "1", "active": false })));
    let still_hidden = client.activate_listing(place_id).await;
    assert!(matches!(still_hidden, Err(Error::NoClearAnswer(_))));
}

#[tokio::test]
async fn every_page_of_places_is_read() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    for _ in 0..5 {
        client.create_listing(&cabin()).await.unwrap();
    }
    fake.world().places_per_page = 2;
    let before = client.calls_made();
    assert_eq!(client.active_properties().await.unwrap().len(), 5);
    assert_eq!(client.calls_made() - before, 3);
}

#[tokio::test]
async fn nights_are_read_with_their_price_and_unknown_nights_are_left_out() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let place_id = client.create_listing(&cabin()).await.unwrap();
    let nights = client
        .availability(place_id, day(364), day(366))
        .await
        .unwrap();
    assert_eq!(
        nights,
        [Night {
            date: day(364),
            available: true,
            price_cents: Some(12_550),
            minimum_nights: Some(1),
        }]
    );
}

#[tokio::test]
async fn nights_can_be_closed_and_priced() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let place_id = client.create_listing(&cabin()).await.unwrap();
    let close = NightChange {
        available: Some(false),
        price_cents: None,
    };
    let kept = client.set_availability(place_id, &[day(11)], close).await;
    assert!(kept.unwrap().is_empty());
    let price = NightChange {
        available: None,
        price_cents: Some(19_999),
    };
    client
        .set_availability(place_id, &[day(10), day(11)], price)
        .await
        .unwrap();
    let nights = client
        .availability(place_id, day(10), day(12))
        .await
        .unwrap();
    let seen: Vec<_> = nights
        .iter()
        .map(|night| (night.available, night.price_cents))
        .collect();
    assert_eq!(
        seen,
        [
            (true, Some(19_999)),
            (false, Some(19_999)),
            (true, Some(12_550))
        ]
    );
}

#[tokio::test]
async fn a_booking_is_made_read_and_cancelled() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let place_id = client.create_listing(&cabin()).await.unwrap();
    let open = async || {
        let nights = client.availability(place_id, day(20), day(22)).await;
        nights
            .unwrap()
            .iter()
            .map(|night| night.available)
            .collect::<Vec<_>>()
    };
    let made = client
        .create_reservation(&stay(place_id, 20, 22), "key-1")
        .await
        .unwrap();
    assert_eq!(made.place_id, place_id);
    assert_eq!((made.check_in, made.check_out), (day(20), day(22)));
    assert_eq!(made.status, ReservationStatus::Confirmed);
    assert_eq!(made.total_cents, Some(0));
    let read = client.reservation(made.id).await.unwrap();
    assert_eq!(
        read,
        Reservation {
            source: "direct".to_owned(),
            guest: Some(stay(place_id, 20, 22).guest),
            ..made.clone()
        }
    );
    let listed = client
        .reservations_on(place_id, day(20), day(22))
        .await
        .unwrap();
    assert_eq!(
        listed,
        [Reservation {
            source: "DIRECT".to_owned(),
            total_cents: None,
            ..read
        }]
    );
    let other_dates = client.reservations_on(place_id, day(20), day(23)).await;
    assert!(other_dates.unwrap().is_empty());
    assert_eq!(open().await, [false, false, true]);
    let reopen = NightChange {
        available: Some(true),
        price_cents: None,
    };
    let kept = client
        .set_availability(place_id, &[day(20), day(22)], reopen)
        .await;
    assert_eq!(kept.unwrap(), [day(20)]);

    assert!(!client.cancel_reservation(made.id, "test").await.unwrap());
    assert!(client.cancel_reservation(made.id, "test").await.unwrap());
    let after = client.reservation(made.id).await.unwrap();
    assert_eq!(after.status, ReservationStatus::Cancelled);
    assert_eq!(open().await, [true, true, true]);
}

#[tokio::test]
async fn a_booking_carries_only_the_fields_a_made_up_place_takes() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let place_id = client.create_listing(&cabin()).await.unwrap();
    client
        .create_reservation(&stay(place_id, 5, 7), "key-1")
        .await
        .unwrap();
    assert_eq!(
        fake.world().calls[1],
        (
            "POST /v1/reservations".to_owned(),
            json!({
                "listingId": place_id,
                "checkIn": day(5),
                "checkOut": day(7),
                "guest": {
                    "firstName": "Test",
                    "lastName": "Guest",
                    "email": "guest@example.com"
                },
                "status": "confirmed",
                "platform": "direct"
            })
        )
    );
}

#[tokio::test]
async fn only_a_connected_place_gets_the_note_and_no_email_wish() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let place_id = client.create_listing(&cabin()).await.unwrap();
    assert!(!client.is_connected(place_id).await.unwrap());
    let connected = NewReservation {
        connected: true,
        ..stay(place_id, 5, 7)
    };
    let refused = client.create_reservation(&connected, "key-1").await;
    assert!(
        matches!(&refused, Err(Error::Refused { status: 422, code }) if code == "unsupported_field"),
        "{refused:?}"
    );

    fake.world().places.get_mut(&place_id).unwrap().checks_dates = true;
    assert!(client.is_connected(place_id).await.unwrap());
    client
        .create_reservation(&connected, "key-2")
        .await
        .unwrap();
    let sent = fake.world().calls.last().unwrap().1.clone();
    assert_eq!(sent["sendConfirmationEmail"], json!(false));
    let told = |pays_here: bool| {
        let payment = if pays_here {
            "Better Guests takes the guest's payment. Please do not charge the guest."
        } else {
            "The guest pays you directly. Better Guests has not charged the guest."
        };
        format!("Booked on Better Guests. Our booking code: BG-1A2B3C4D. {payment}")
    };
    assert_eq!(sent["notes"], told(false));
    assert!(sent.get("totalPrice").is_none(), "{sent}");
    let paid_here = NewReservation {
        connected: true,
        pays_here: true,
        ..stay(place_id, 15, 17)
    };
    client
        .create_reservation(&paid_here, "key-3")
        .await
        .unwrap();
    let world = fake.world();
    assert_eq!(world.calls.last().unwrap().1["notes"], told(true));
}

#[tokio::test]
async fn the_same_booking_key_makes_one_booking() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let place_id = client.create_listing(&cabin()).await.unwrap();
    let booking = stay(place_id, 30, 33);
    let first = client.create_reservation(&booking, "key-1").await.unwrap();
    let again = client.create_reservation(&booking, "key-1").await.unwrap();
    assert_eq!(first, again);
    assert_eq!(fake.world().reservations.len(), 1);

    let different = client
        .create_reservation(&stay(place_id, 40, 42), "key-1")
        .await;
    assert!(matches!(different, Err(Error::KeyReused)));
    assert_eq!(fake.world().reservations.len(), 1);
}

#[tokio::test]
async fn a_lost_answer_is_unclear_and_the_same_key_finds_the_booking() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let place_id = client.create_listing(&cabin()).await.unwrap();
    fake.world().plans.push_back(Plan {
        takes_effect: true,
        answer_arrives: false,
        answer_instead: None,
    });
    let booking = stay(place_id, 30, 33);
    let lost = client.create_reservation(&booking, "key-1").await;
    assert!(matches!(lost, Err(Error::NoClearAnswer(_))), "{lost:?}");
    let found = client.create_reservation(&booking, "key-1").await.unwrap();
    assert_eq!(
        fake.world().reservations.keys().collect::<Vec<_>>(),
        [&found.id]
    );
}

#[tokio::test]
async fn a_connected_system_refuses_taken_nights_but_a_made_up_place_does_not() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let place_id = client.create_listing(&cabin()).await.unwrap();
    let book = async |from, to, key| {
        client
            .create_reservation(&stay(place_id, from, to), key)
            .await
    };
    book(10, 12, "key-1").await.unwrap();
    book(11, 13, "key-2").await.unwrap();
    assert_eq!(fake.world().reservations.len(), 2);

    fake.world().places.get_mut(&place_id).unwrap().checks_dates = true;
    let taken = book(11, 13, "key-3").await;
    assert!(matches!(taken, Err(Error::DatesTaken)), "{taken:?}");
    book(13, 14, "key-4").await.unwrap();
    assert_eq!(fake.world().reservations.len(), 3);
}

#[tokio::test]
async fn a_hidden_place_refuses_every_call_about_it() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let place_id = client.create_listing(&cabin()).await.unwrap();
    let made = client
        .create_reservation(&stay(place_id, 5, 7), "key-1")
        .await
        .unwrap();
    client.deactivate_listing(place_id).await.unwrap();
    let change = NightChange {
        available: Some(true),
        price_cents: None,
    };
    let refusals = [
        client.availability(place_id, day(1), day(2)).await.err(),
        client
            .set_availability(place_id, &[day(1)], change)
            .await
            .err(),
        client
            .create_reservation(&stay(place_id, 1, 2), "key-2")
            .await
            .err(),
        client.reservation(made.id).await.err(),
        client.cancel_reservation(made.id, "test").await.err(),
    ];
    for refusal in refusals {
        assert!(
            matches!(refusal, Some(Error::ListingInactive)),
            "{refusal:?}"
        );
    }
}

#[tokio::test]
async fn the_call_limit_stops_the_next_call_before_it_is_made() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake).with_call_cap(3);
    let copy = client.clone();
    client.create_listing(&cabin()).await.unwrap();
    copy.active_properties().await.unwrap();
    assert!(matches!(client.reservation(1).await, Err(Error::NotFound)));
    for limited in [&client, &copy] {
        let stopped = limited.create_listing(&cabin()).await;
        assert!(
            matches!(stopped, Err(Error::CallCapReached { most: 3 })),
            "{stopped:?}"
        );
        assert_eq!(limited.calls_made(), 3);
    }
    assert_eq!(fake.world().calls.len(), 3);
}

#[tokio::test]
async fn calls_at_the_same_moment_never_pass_the_limit() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake).with_call_cap(5);
    let calls = (0..20).map(|_| client.active_properties());
    let outcomes = futures_util::future::join_all(calls).await;
    assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 5);
    assert_eq!(fake.world().calls.len(), 5);
}

#[tokio::test]
async fn a_hospitable_token_opens_a_session_and_gives_back_the_new_connection() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let padded = format!("  {HOSPITABLE_TOKEN}\n");
    let connected = client.connect_hospitable(&padded).await.unwrap();
    assert_eq!(connected.connection_id, "hospitable:88000");
    let webhook = connected.webhook_url.unwrap();
    assert!(
        webhook.contains("/webhooks/pms/hospitable?token="),
        "{webhook}"
    );

    let world = fake.world();
    let made: Vec<&str> = world.calls.iter().map(|(call, _)| call.as_str()).collect();
    assert_eq!(
        made,
        [
            "GET /v1/connect",
            "POST /v1/connect/hospitable",
            "POST /v1/connect/hospitable/credentials",
            "GET /v1/connect"
        ]
    );
    assert_eq!(
        world.calls[2].1,
        json!({
            "sessionId": "cs_pretend_0",
            "credentials": { "token": HOSPITABLE_TOKEN }
        })
    );
    assert!(world.open_sessions.is_empty());
}

#[tokio::test]
async fn each_hospitable_account_is_told_apart_from_the_ones_already_connected() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let first = client.connect_hospitable(HOSPITABLE_TOKEN).await.unwrap();
    let second = client.connect_hospitable(HOSPITABLE_TOKEN).await.unwrap();
    assert_eq!(first.connection_id, "hospitable:88000");
    assert_eq!(second.connection_id, "hospitable:88001");
    assert_eq!(
        client.list_connections().await.unwrap(),
        [
            Connection {
                provider: "hospitable".to_owned(),
                id: "hospitable:88000".to_owned(),
            },
            Connection {
                provider: "hospitable".to_owned(),
                id: "hospitable:88001".to_owned(),
            }
        ]
    );
}

#[tokio::test]
async fn a_wrong_hospitable_token_is_refused_and_never_shown() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let wrong = "pretend-wrong-hospitable-token";
    let refused = client.connect_hospitable(wrong).await;
    assert!(
        matches!(refused, Err(Error::InvalidCredentials)),
        "{refused:?}"
    );
    let error = refused.unwrap_err();
    assert!(!format!("{error} {error:?}").contains(wrong));
    assert!(fake.world().connections.is_empty());
    assert!(client.list_connections().await.unwrap().is_empty());

    let calls_before = fake.world().calls.len();
    let blank = client.connect_hospitable("  ").await;
    assert!(matches!(blank, Err(Error::InvalidCredentials)), "{blank:?}");
    assert_eq!(fake.world().calls.len(), calls_before);
}

#[tokio::test]
async fn a_connection_that_cannot_be_picked_out_is_unclear() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    fake.world().plans_for.push((
        "POST /v1/connect/hospitable/credentials",
        answers(200, json!({ "ok": true, "webhook": null })),
    ));
    let unclear = client.connect_hospitable(HOSPITABLE_TOKEN).await;
    assert!(
        matches!(unclear, Err(Error::NoClearAnswer(_))),
        "{unclear:?}"
    );
}

#[tokio::test]
async fn a_connected_account_has_its_listings_imported_once() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let connected = client.connect_hospitable(HOSPITABLE_TOKEN).await.unwrap();
    let id = connected.connection_id;
    assert_eq!(
        client.import_listings(&id).await.unwrap(),
        ImportStart::Started
    );
    assert_eq!(
        fake.world().calls.last().unwrap(),
        &(
            "POST /v1/connections/hospitable:88000/imports".to_owned(),
            json!({ "scope": "listings" })
        )
    );
    assert_eq!(
        client.import_listings(&id).await.unwrap(),
        ImportStart::AlreadyImported
    );
}

#[tokio::test]
async fn an_import_that_needs_a_new_sign_in_is_not_called_already_imported() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    fake.world().plans.push_back(answers(
        409,
        json!({ "error": { "code": "connection_reauth_required" } }),
    ));
    let refused = client.import_listings("hospitable:88000").await;
    assert!(
        matches!(&refused, Err(Error::Refused { status: 409, code }) if code == "connection_reauth_required"),
        "{refused:?}"
    );
}

#[tokio::test]
async fn an_import_for_an_unknown_or_oddly_written_connection_is_not_found() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    let unknown = client.import_listings("hospitable:1").await;
    assert!(matches!(unknown, Err(Error::NotFound)), "{unknown:?}");
    let calls_before = fake.world().calls.len();
    for odd in ["", "hospitable:1/imports", "hospitable:1?scope=full"] {
        let refused = client.import_listings(odd).await;
        assert!(
            matches!(refused, Err(Error::NotFound)),
            "{odd}: {refused:?}"
        );
    }
    assert_eq!(fake.world().calls.len(), calls_before);
}
