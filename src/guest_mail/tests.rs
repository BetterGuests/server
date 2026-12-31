use std::collections::{BTreeMap, HashMap};

use axum::body::Body;
use axum::http::Request;
use chrono::{TimeDelta, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::settings::Settings;
use super::signature::Secret;
use super::text::{self, host_message, key, mailbox, new_part};
use crate::email::SenderCheck;

pub(crate) const DOMAIN: &str = "stays.example.org";
const SECRET: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";

pub(crate) fn settings(hosts: &str) -> Option<Settings> {
    let given = HashMap::from([
        ("GUEST_MAIL_DOMAIN", DOMAIN),
        ("GUEST_MAIL_HOSTS", hosts),
        ("RESEND_WEBHOOK_SECRET", SECRET),
    ]);
    Settings::from_lookup(|name| given.get(name).copied().unwrap_or_default().to_owned())
}

pub(crate) fn arrival(email_id: &str, to: &str) -> Request<Body> {
    let body = json!({
        "type": "email.received",
        "created_at": Utc::now().to_rfc3339(),
        "data": { "email_id": email_id, "to": [to], "cc": null, "received_for": [to] },
    })
    .to_string();
    let id = Uuid::new_v4().to_string();
    let timestamp = Utc::now().timestamp().to_string();
    let signature = Secret::parse(SECRET)
        .unwrap()
        .header(&id, &timestamp, body.as_bytes());
    Request::post("/webhooks/resend")
        .header("svix-id", id)
        .header("svix-timestamp", timestamp)
        .header("svix-signature", signature)
        .body(Body::from(body))
        .unwrap()
}

pub(crate) fn hospitable_email(body: &str) -> Value {
    json!({
        "from": "Jane via Hospitable <3f0c@messaging.hospitable.com>",
        "subject": "Your stay at Beach Walk",
        "reply_to": null,
        "text": format!("This message was sent using hospitable.com.\r\nPlease reply above this line.\r\n\r\n{body}\r\n"),
        "html": null,
        "authentication": { "spf": "pass", "dkim": "pass", "dmarc": "pass" },
        "message_id": "<first@messaging.hospitable.com>",
        "attachments": [],
    })
}

#[test]
fn a_published_signature_is_accepted_and_changes_are_refused() {
    let secret = Secret::parse(SECRET).unwrap();
    let (id, timestamp) = ("msg_p5jXN8AQM9LWM0D4loKWxJek", "1614265330");
    let body = br#"{"test": 2432232314}"#;
    let signature = "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=";
    let then = chrono::DateTime::from_timestamp(1_614_265_330, 0).unwrap();
    assert!(secret.signed(id, timestamp, signature, body, then));
    let several = format!("v1a,abc v1,bm90IGl0 {signature}");
    assert!(secret.signed(id, timestamp, &several, body, then));
    assert!(!secret.signed(id, timestamp, signature, b"{}", then));
    assert!(!secret.signed("", timestamp, signature, body, then));
    assert!(!secret.signed(id, timestamp, "", body, then));
    let late = then + TimeDelta::minutes(6);
    assert!(!secret.signed(id, timestamp, signature, body, late));
    assert!(Secret::parse("whsec_").is_none());
    assert!(Secret::parse("plain").is_none());
}

#[test]
fn booking_emails_stay_off_until_everything_is_set() {
    assert!(Settings::from_lookup(|_| String::new()).is_none());
    let domain_only = |name: &str| match name {
        "GUEST_MAIL_DOMAIN" => DOMAIN.to_owned(),
        _ => String::new(),
    };
    assert!(Settings::from_lookup(domain_only).is_none());
    let host = Uuid::new_v4();
    let settings = settings(&format!("{host}, not-an-id")).unwrap();
    assert!(settings.on_for(host));
    assert!(!settings.on_for(Uuid::new_v4()));
    assert!(settings.is_ours("stay-abc@STAYS.example.org"));
    assert!(!settings.is_ours("stay-abc@stays.example.org.evil.com"));
}

#[test]
fn the_hosts_words_are_read_below_the_marker() {
    let text = "This message was sent using hospitable.com. Please reply above this line.\n\nHi Maria\nSee you soon";
    assert_eq!(
        host_message(text, "").as_deref(),
        Some("Hi Maria\nSee you soon")
    );
    let html = "<style>p { color: red }</style><p>Please reply above this line.</p><p>Hi Maria</p>";
    assert_eq!(host_message("", html).as_deref(), Some("Hi Maria"));
    assert_eq!(host_message("Your booking is confirmed", ""), None);
    assert_eq!(host_message("Please reply above this line.", ""), None);
}

#[test]
fn an_emailed_answer_drops_what_it_quotes() {
    for quoted in [
        "Yes please\n\nOn Sun, Dec 27, 2026 at 5:13 PM Jane <stay@x.org> wrote:\n> Parking?",
        "Yes please\r\n\r\nOn Dec 27, 2026, at 5:13 PM, Jane Via\r\nHospitable <stay@x.org> wrote:\r\n\r\n> Parking?",
        "Yes please\n\nSent from my iPhone\n\n> Parking?",
        "Yes please\n-----Original Message-----\nParking?",
        "Yes please\n\nThis message was sent using hospitable.com. Please reply above this line.\nParking?",
    ] {
        assert_eq!(new_part(quoted, ""), "Yes please", "{quoted}");
    }
    assert_eq!(new_part("On my way", ""), "On my way");
}

#[test]
fn the_same_words_have_the_same_key() {
    assert_eq!(key("Hi Maria!\n\nSee you."), key("hi maria see  you"));
    assert_eq!(key("Look [Photo]"), key("Look https://example.com/a.jpg"));
    assert_ne!(key("Yes"), key("No"));
    assert_ne!(key("👍"), key("👎"));
}

#[test]
fn senders_are_read_safely() {
    let read = mailbox("\"Jane \r\n<Doe>\" <Jane@Example.com>");
    assert_eq!(read, ("Jane Doe".to_owned(), "jane@example.com".to_owned()));
    assert_eq!(mailbox("a@b.co"), (String::new(), "a@b.co".to_owned()));
    let headers = |name: &str, value: &str| BTreeMap::from([(name.to_owned(), value.to_owned())]);
    assert!(text::sent_by_a_machine(&headers(
        "Auto-Submitted",
        "auto-replied"
    )));
    assert!(!text::sent_by_a_machine(&headers("auto-submitted", "no")));
}

#[test]
fn only_a_check_that_passed_proves_the_sender() {
    for (dkim, dmarc, proven, forged) in [
        ("pass", "pass", true, false),
        ("gray", "pass", true, false),
        ("pass", "gray", true, false),
        ("gray", "gray", false, false),
        ("pass", "fail", false, true),
        ("pass", "processing_failed", false, false),
        ("", "", false, false),
    ] {
        let check = SenderCheck {
            dkim: dkim.to_owned(),
            dmarc: dmarc.to_owned(),
        };
        assert_eq!(
            (check.is_proven(), check.is_forged()),
            (proven, forged),
            "dkim {dkim}, dmarc {dmarc}"
        );
    }
}
