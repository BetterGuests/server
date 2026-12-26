use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::routing::{get, post, put};
use chrono::NaiveDate;
use tower::ServiceExt;
use uuid::Uuid;

use super::super::*;
use super::{Addresses, MailQueue, Sender};
use crate::auth::BoxError;
use crate::web::CurrentUser;

struct Bookings(Option<BookingDetails>);

#[async_trait]
impl BookingReader for Bookings {
    async fn email_booking(&self, _: Uuid, _: Uuid) -> Result<Option<BookingDetails>, Error> {
        match &self.0 {
            Some(details) => Ok(Some(details.clone())),
            None => Err(Error::Other(BoxError::from("down"))),
        }
    }
}

fn sample_booking() -> BookingDetails {
    BookingDetails {
        listing_id: Uuid::new_v4(),
        listing_title: "Castro Studio".to_owned(),
        city: "San Francisco".to_owned(),
        region: "CA".to_owned(),
        address_line1: "650 Castro St".to_owned(),
        postal_code: "94114".to_owned(),
        starts_on: NaiveDate::from_ymd_opt(2026, 10, 24).unwrap(),
        ends_on: NaiveDate::from_ymd_opt(2026, 10, 27).unwrap(),
        check_in_time: "15:00".to_owned(),
        check_out_time: "11:00".to_owned(),
        guest_name: "Denis".to_owned(),
        host_name: "Christian".to_owned(),
        status: "confirmed".to_owned(),
        nightly_cents: 28000,
        conversation_id: Uuid::new_v4(),
        has_photo: true,
        ..BookingDetails::default()
    }
}

fn mail(queue: &Arc<MailQueue>, sender: &Arc<Sender>, web_url: &str) -> MailService {
    MailService::new(queue.clone(), sender.clone(), Arc::new(Addresses), web_url)
}

async fn sent_email(kind: Kind, booking: Option<BookingDetails>) -> Email {
    let queue = MailQueue::holding(vec![PendingEmail {
        notification_id: Uuid::new_v4(),
        booking_id: Uuid::new_v4(),
        kind,
        title: "You are booked".to_owned(),
        body: "Your stay is confirmed.".to_owned(),
        ..PendingEmail::default()
    }]);
    let sender = Arc::new(Sender::default());
    mail(&queue, &sender, "https://app.example.com")
        .with_unsubscribe_links("https://api.example.com")
        .with_booking_details(Arc::new(Bookings(booking)))
        .send_due()
        .await
        .1
        .unwrap();
    sender.sent().remove(0)
}

#[tokio::test]
async fn a_confirmed_guest_email_shows_the_trip_and_the_way_there() {
    let booking = sample_booking();
    let cover = format!(
        "https://api.example.com/api/v1/listings/{}/cover",
        booking.listing_id
    );
    let html = sent_email(Kind::BOOKING_CONFIRMED, Some(booking))
        .await
        .html;
    for wanted in [
        "Your reservation is confirmed",
        "San Francisco.",
        "Sat, Oct 24",
        "After 3:00 PM",
        "By 11:00 AM",
        "650 Castro St",
        "Get directions",
        "Message Christian",
        &cover,
        "https://app.example.com/email/stamp.png",
        "https://app.example.com/email/leather.jpg",
    ] {
        assert!(html.contains(wanted), "email is missing {wanted:?}");
    }
}

#[tokio::test]
async fn a_confirmed_host_email_tells_the_host_who_arrives() {
    let booking = BookingDetails {
        is_host: true,
        ..sample_booking()
    };
    let html = sent_email(Kind::BOOKING_CONFIRMED, Some(booking))
        .await
        .html;
    for wanted in [
        "New booking confirmed! Denis arrives Oct 24.",
        "Message Denis",
    ] {
        assert!(html.contains(wanted), "email is missing {wanted:?}");
    }
    assert!(!html.contains("650 Castro St"));
}

#[tokio::test]
async fn a_cancelled_stay_is_not_shown_as_confirmed() {
    let booking = BookingDetails {
        status: "cancelled".to_owned(),
        ..sample_booking()
    };
    let html = sent_email(Kind::BOOKING_CONFIRMED, Some(booking))
        .await
        .html;
    for unwanted in [
        "reservation is confirmed",
        "650 Castro St",
        "Message Christian",
    ] {
        assert!(!html.contains(unwanted), "email still shows {unwanted:?}");
    }
}

#[tokio::test]
async fn an_email_still_goes_when_the_booking_cannot_be_read() {
    let html = sent_email(Kind::BOOKING_CONFIRMED, None).await.html;
    assert!(html.contains("Your stay is confirmed."));
    assert!(html.contains("View booking"));
}

#[tokio::test]
async fn names_and_titles_cannot_add_markup() {
    let booking = BookingDetails {
        listing_title: r#"<a href="https://evil.example">Sign in</a>"#.to_owned(),
        ..sample_booking()
    };
    let html = sent_email(Kind::BOOKING_CONFIRMED, Some(booking))
        .await
        .html;
    assert!(!html.contains(r#"<a href="https://evil.example">"#));
}

#[tokio::test]
async fn team_mail_goes_to_the_admin_address_and_one_failure_does_not_stop_the_rest() {
    let team = PendingEmail {
        notification_id: Uuid::new_v4(),
        kind: Kind::from("report_filed".to_owned()),
        title: "Report".to_owned(),
        body: "Look".to_owned(),
        for_team: true,
        team_email: "team@example.com".to_owned(),
        ..PendingEmail::default()
    };
    let host = PendingEmail {
        notification_id: Uuid::new_v4(),
        kind: Kind::from("listing_paused".to_owned()),
        title: "Paused".to_owned(),
        body: "Why".to_owned(),
        ..PendingEmail::default()
    };
    let (team_id, host_id) = (team.notification_id, host.notification_id);
    let queue = MailQueue::holding(vec![team, host]);
    let sender = Arc::new(Sender {
        fail: "team@example.com",
        ..Sender::default()
    });

    let (sent, outcome) = mail(&queue, &sender, "https://app.example.com/")
        .send_due()
        .await;

    assert_eq!(sent, 1);
    assert_eq!(
        outcome.unwrap_err().to_string(),
        format!("email notification {team_id}: rejected")
    );
    assert_eq!(
        queue.attempts(),
        HashMap::from([(team_id, false), (host_id, true)])
    );
    let message = sender.sent().remove(0);
    assert_eq!(message.to, "host@example.com");
    assert!(message.text.ends_with("https://app.example.com/hosting"));
    assert_eq!(message.idempotency_key, format!("notification/{host_id}"));
}

#[tokio::test]
async fn a_safety_report_email_links_the_team_to_the_safety_queue() {
    let queue = MailQueue::holding(vec![PendingEmail {
        notification_id: Uuid::new_v4(),
        kind: Kind::from("user_report_filed".to_owned()),
        title: "A new safety report".to_owned(),
        body: "Review it.".to_owned(),
        for_team: true,
        team_email: "team@example.com".to_owned(),
        ..PendingEmail::default()
    }]);
    let sender = Arc::new(Sender::default());
    mail(&queue, &sender, "https://app.example.com")
        .send_due()
        .await
        .1
        .unwrap();
    assert!(
        sender.sent()[0]
            .text
            .ends_with("https://app.example.com/admin/user-reports")
    );
}

#[tokio::test]
async fn payout_emails_open_the_payments_page() {
    for kind in ["payout_sent", "payout_setup_needed", "payout_on_hold"] {
        let queue = MailQueue::holding(vec![PendingEmail {
            notification_id: Uuid::new_v4(),
            kind: Kind::from(kind.to_owned()),
            title: "Your payout".to_owned(),
            ..PendingEmail::default()
        }]);
        let sender = Arc::new(Sender::default());
        mail(&queue, &sender, "https://app.example.com")
            .send_due()
            .await
            .1
            .unwrap();
        let sent = sender.sent().remove(0);
        assert!(
            sent.text
                .ends_with("https://app.example.com/hosting/payments")
        );
        assert!(sent.html.contains("Open your payments"), "{kind}");
    }
}

#[tokio::test]
async fn optional_emails_carry_a_way_out_and_wait_until_there_is_one() {
    let (conversation, token) = (Uuid::new_v4(), Uuid::new_v4());
    let pending = vec![
        PendingEmail {
            notification_id: Uuid::new_v4(),
            kind: Kind::from("new_message".to_owned()),
            title: "New message".to_owned(),
            conversation_id: conversation,
            category: "messages".to_owned(),
            unsubscribe: token,
            as_host: true,
            ..PendingEmail::default()
        },
        PendingEmail {
            notification_id: Uuid::new_v4(),
            kind: Kind::BOOKING_REQUESTED,
            title: "New booking request".to_owned(),
            ..PendingEmail::default()
        },
    ];
    for api_url in ["", "https://api.example.com/"] {
        let queue = MailQueue::holding(pending.clone());
        let sender = Arc::new(Sender::default());
        mail(&queue, &sender, "https://example.com")
            .with_unsubscribe_links(api_url)
            .send_due()
            .await
            .1
            .unwrap();
        let sent = sender.sent();
        if api_url.is_empty() {
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].unsubscribe_url, "");
            assert_eq!(queue.attempts().len(), 1);
            assert!(
                sent[0]
                    .text
                    .ends_with("https://example.com/hosting/requests")
            );
            continue;
        }
        let wanted = format!(
            "https://api.example.com/api/v1/email/unsubscribe?category=messages&token={token}"
        );
        assert_eq!(sent[0].unsubscribe_url, wanted);
        assert!(sent[0].text.contains(&wanted));
        assert!(sent[0].text.contains(&format!(
            "https://example.com/hosting/messages/{conversation}"
        )));
    }
}

#[derive(Default)]
struct Picks {
    digests: Vec<Digest>,
    attempts: Mutex<HashMap<Uuid, bool>>,
}

#[async_trait]
impl PicksQueue for Picks {
    async fn picks_due(&self, _: i32) -> Result<Vec<Digest>, Error> {
        Ok(self.digests.clone())
    }

    async fn record_picks_attempt(&self, id: Uuid, delivered: bool) -> Result<(), Error> {
        self.attempts.lock().unwrap().insert(id, delivered);
        Ok(())
    }
}

#[tokio::test]
async fn the_picks_email_carries_a_way_out_and_our_postal_address() {
    let listing_id = Uuid::new_v4();
    let digest = Digest {
        account_id: Uuid::new_v4(),
        unsubscribe: Uuid::new_v4(),
        picks: vec![Pick {
            listing_id,
            title: "Desert House".to_owned(),
            city: "Phoenix".to_owned(),
            region: "AZ".to_owned(),
            nightly_cents: 18000,
            currency: "USD".to_owned(),
            has_photo: true,
        }],
    };
    for api_url in ["", "https://api.example.com"] {
        let picks = Arc::new(Picks {
            digests: vec![digest.clone()],
            ..Picks::default()
        });
        let sender = Arc::new(Sender::default());
        mail(
            &MailQueue::holding(vec![]),
            &sender,
            "https://app.example.com",
        )
        .with_unsubscribe_links(api_url)
        .with_picks(picks.clone())
        .send_due()
        .await
        .1
        .unwrap();
        if api_url.is_empty() {
            assert!(sender.sent().is_empty());
            assert!(picks.attempts.lock().unwrap().is_empty());
            continue;
        }
        let message = sender.sent().remove(0);
        assert!(message.unsubscribe_url.contains("category=picks"));
        assert_eq!(
            picks.attempts.lock().unwrap().get(&digest.account_id),
            Some(&true)
        );
        let stay_url = format!("https://app.example.com/stays/{listing_id}");
        assert!(message.html.contains("Stays in Phoenix, AZ"));
        for wanted in [
            "Desert House",
            "$180.00 a night",
            &stay_url,
            "9039 Cross Park Dr. 30086",
            "Stop these emails",
        ] {
            assert!(message.html.contains(wanted), "html is missing {wanted:?}");
            assert!(message.text.contains(wanted), "text is missing {wanted:?}");
        }
    }
}

#[derive(Default)]
struct Preferences {
    saved: Mutex<Vec<String>>,
}

#[async_trait]
impl PreferenceStore for Preferences {
    async fn preferences(&self, _: Uuid) -> Result<EmailPreferences, Error> {
        Ok(EmailPreferences::default())
    }

    async fn save_preferences(&self, _: Uuid, _: EmailPreferences) -> Result<(), Error> {
        Ok(())
    }

    async fn save_interest(&self, _: Uuid, kind: &str, subject: &str) -> Result<(), Error> {
        self.saved.lock().unwrap().push(format!("{kind}:{subject}"));
        Ok(())
    }
}

#[tokio::test]
async fn an_interest_is_exactly_one_place_or_one_stay() {
    let stay = Uuid::new_v4();
    let interest = |place: &str, listing_id: Uuid| Interest {
        place: place.to_owned(),
        listing_id,
    };
    let cases = [
        (
            "a place is tidied",
            interest("  Phoenix, AZ ", Uuid::nil()),
            Some("search:phoenix, az".to_owned()),
        ),
        ("a stay", interest("", stay), Some(format!("view:{stay}"))),
        ("nothing", interest("   ", Uuid::nil()), None),
        ("both", interest("Phoenix", stay), None),
        ("too long", interest(&"a".repeat(121), Uuid::nil()), None),
    ];
    for (name, interest, saved) in cases {
        let store = Arc::new(Preferences::default());
        let outcome = EmailPreferenceService::new(store.clone())
            .record_interest(Uuid::new_v4(), interest)
            .await;
        match saved {
            None => assert!(matches!(outcome, Err(Error::InvalidInterest)), "{name}"),
            Some(_) => assert!(outcome.is_ok(), "{name}"),
        }
        assert_eq!(
            *store.saved.lock().unwrap(),
            Vec::from_iter(saved),
            "{name}"
        );
    }
}

#[derive(Default)]
struct Unsubscribed(Mutex<Vec<String>>);

#[async_trait]
impl Unsubscriber for Unsubscribed {
    async fn unsubscribe(&self, _: Uuid, category: &str) -> Result<bool, Error> {
        self.0.lock().unwrap().push(category.to_owned());
        Ok(true)
    }
}

fn router(api: NotificationApi) -> Router {
    Router::new()
        .route(
            "/api/v1/email/unsubscribe",
            get(unsubscribe_page).post(unsubscribe),
        )
        .route(
            "/api/v1/email/preferences",
            put(save_email_preferences).get(email_preferences),
        )
        .route("/api/v1/email/interests", post(record_interest))
        .route("/api/v1/notifications", get(list_notifications))
        .route(
            "/api/v1/notifications/{notification_id}/read",
            post(mark_notification_read),
        )
        .with_state(Arc::new(api))
}

async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    user: Option<Uuid>,
    body: &str,
) -> (StatusCode, Option<String>, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::from(body.to_owned()))
        .unwrap();
    if let Some(user) = user {
        request.extensions_mut().insert(CurrentUser(user));
    }
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let cache = response
        .headers()
        .get(header::CACHE_CONTROL)
        .map(|value| value.to_str().unwrap().to_owned());
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    (status, cache, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn opening_the_link_asks_first_and_only_posting_unsubscribes() {
    let stub = Arc::new(Unsubscribed::default());
    let app = router(NotificationApi::default().with_unsubscriber(stub.clone()));
    let token = Uuid::new_v4();
    let target = format!("/api/v1/email/unsubscribe?category=reminders&token={token}");

    let (status, _, page) = call(&app, Method::GET, &target, None, "").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains(&format!(
        r#"action="/api/v1/email/unsubscribe?category=reminders&amp;token={token}""#
    )));
    assert!(stub.0.lock().unwrap().is_empty());

    let (status, _, _) = call(&app, Method::POST, &target, None, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stub.0.lock().unwrap().len(), 1);

    for bad in [
        format!("?category=booking&token={}", Uuid::new_v4()),
        "?category=reminders&token=nope".to_owned(),
    ] {
        let uri = format!("/api/v1/email/unsubscribe{bad}");
        let (status, _, _) = call(&app, Method::POST, &uri, None, "").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{bad}");
        assert_eq!(stub.0.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn request_errors_match_the_previous_server() {
    let preferences = Arc::new(EmailPreferenceService::new(
        Arc::new(Preferences::default()),
    ));
    let app = router(NotificationApi::default().with_preferences(preferences));
    let user = Some(Uuid::new_v4());

    let (status, cache, body) = call(&app, Method::GET, "/api/v1/notifications", None, "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(cache, None);
    assert_eq!(body, "{\"error\":\"authentication required\"}\n");

    let (status, _, body) = call(
        &app,
        Method::POST,
        "/api/v1/notifications/nope/read",
        user,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, "{\"error\":\"notification not found\"}\n");

    let too_long = format!("{{\"place\":\"a\"}}{}", " ".repeat(1 << 10));
    for bad in ["", "{\"extra\":1}", "{} {}", too_long.as_str()] {
        let (status, _, body) =
            call(&app, Method::POST, "/api/v1/email/interests", user, bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, "{\"error\":\"invalid request body\"}\n");
    }
    let (status, _, body) = call(&app, Method::POST, "/api/v1/email/interests", user, "null").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body,
        "{\"error\":\"send one searched place or one viewed stay\"}\n"
    );

    let (status, cache, body) =
        call(&app, Method::GET, "/api/v1/email/preferences", user, "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cache.as_deref(), Some("no-store"));
    assert_eq!(body, "{\"picks\":false}\n");
    let (status, _, _) = call(
        &app,
        Method::PUT,
        "/api/v1/email/preferences",
        user,
        "{\"picks\":null}",
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}
