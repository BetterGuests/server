use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use tokio::sync::Mutex as Turn;
use tower::ServiceExt;

use super::hospitable::said;
use super::*;
use crate::direct_checkout::BookingEmails;
use crate::email::{self, ResendClient};
use crate::guest_mail::tests::{DOMAIN, arrival, hospitable_email, settings};
use crate::guest_mail::{self, BookingAddresses, Receiver, Relay};
use crate::messages::{Draft, OpenTarget, PostgresMessageStore, Store as _, Summary};
use crate::realtime::RealtimeService;

static ONE_AT_A_TIME: Turn<()> = Turn::const_new(());

const HOST_CHAT: &str = "3f0c@messaging.hospitable.com";

#[derive(Default)]
struct Post {
    received: HashMap<String, Value>,
    files: Vec<Value>,
    sent: Vec<Value>,
}

type Office = Arc<Mutex<Post>>;

async fn send(State(office): State<Office>, Json(letter): Json<Value>) -> &'static str {
    office.lock().unwrap().sent.push(letter);
    "{}"
}

async fn read(State(office): State<Office>, Path(id): Path<String>) -> Response {
    match office.lock().unwrap().received.get(&id) {
        Some(mail) => Json(mail.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn files(State(office): State<Office>, Path(_): Path<String>) -> Json<Value> {
    Json(json!({ "data": office.lock().unwrap().files }))
}

struct Mail {
    site: Site,
    office: Office,
    address: String,
    webhook: axum::Router,
    relay: Relay,
    chat: PostgresMessageStore,
    _turn: tokio::sync::MutexGuard<'static, ()>,
}

impl Mail {
    async fn start() -> Option<Self> {
        let turn = ONE_AT_A_TIME.lock().await;
        let site = Site::start().await?;
        site.change(
            "UPDATE app.listings SET status = 'published', nightly_price_cents = 20000 WHERE id = $1",
        )
        .await;
        let office = Office::default();
        let routes = axum::Router::new()
            .route("/emails", post(send))
            .route("/emails/receiving/{id}", get(read))
            .route("/emails/receiving/{id}/attachments", get(files))
            .with_state(office.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/emails", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });

        let settings = settings(&site.host.to_string()).unwrap();
        let store = || guest_mail::PostgresStore::new(site.pool.clone());
        let address = BookingAddresses::new(store(), settings.clone())
            .address_for(site.guest, site.host, &stay(&site), "maria@example.com")
            .await
            .expect("an address for the booking");
        let relay = Relay::new(
            store(),
            settings.clone(),
            Arc::new(ResendClient::with_endpoint(
                email::Config::default(),
                endpoint,
            )),
            Arc::new(Contacts),
            HospitableBookings::new(
                Arc::new(HospitableSource::new("", "").with_base_url(&site.hospitable.url)),
                site.hospitable.tokens.clone(),
                Arc::new(PostgresConnectionStore::new(site.pool.clone())),
            ),
            Arc::new(RealtimeService::new()),
        );
        let webhook = axum::Router::new()
            .route("/webhooks/resend", post(guest_mail::webhook))
            .with_state(Arc::new(Receiver::new(store(), settings)));
        Some(Self {
            chat: PostgresMessageStore::new(site.pool.clone()),
            site,
            office,
            address,
            webhook,
            relay,
            _turn: turn,
        })
    }

    fn office(&self) -> MutexGuard<'_, Post> {
        self.office.lock().unwrap()
    }

    fn sent_to(&self, address: &str) -> Vec<Value> {
        self.office()
            .sent
            .iter()
            .filter(|letter| letter["to"] == json!([address]))
            .cloned()
            .collect()
    }

    fn own_email(&self) -> String {
        format!("{}@example.com", self.site.guest)
    }

    async fn booked_with(&self, email: &str) -> String {
        PostgresCheckoutStore::new(self.site.pool.clone())
            .record_visit(
                self.site.guest,
                &stay(&self.site),
                None,
                Some(&self.address),
            )
            .await
            .expect("record the visit");
        let guest = json!({ "first_name": "M", "last_name": null, "email": self.address });
        let id = self.site.booked_on_hospitable(30, 33, guest);
        self.site.look_a_day_later().await;
        assert_eq!(self.site.status().await, "booked");
        self.site
            .hospitable
            .change(&id, "/guest/email", json!(email));
        id
    }

    async fn arrives(&self, mail: Value) {
        let id = Uuid::new_v4().to_string();
        self.office().received.insert(id.clone(), mail);
        for _ in 0..2 {
            let answer = self
                .webhook
                .clone()
                .oneshot(arrival(&id, &self.address))
                .await
                .unwrap();
            assert_eq!(answer.status(), StatusCode::OK);
        }
        self.relay.sweep().await.expect("pass on the mail");
    }

    async fn open(&self, person: Uuid) -> Uuid {
        let target = OpenTarget {
            listing_id: self.site.listing,
            ..OpenTarget::default()
        };
        self.chat
            .open(person, Uuid::new_v4(), target, Utc::now())
            .await
            .expect("open the chat")
    }

    async fn says(&self, person: Uuid, body: &str) -> Uuid {
        let conversation = self.open(self.site.guest).await;
        let draft = Draft {
            id: Uuid::new_v4(),
            body: body.to_owned(),
            ..Draft::default()
        };
        self.chat
            .insert(person, conversation, &draft, Utc::now())
            .await
            .expect("send a message");
        self.relay.sweep().await.expect("pass on the message");
        draft.id
    }

    async fn summary(&self, person: Uuid) -> Summary {
        let conversation = self.open(self.site.guest).await;
        self.chat.get(person, conversation).await.unwrap()
    }

    async fn gets_our_email(&self, person: Uuid) -> bool {
        self.site
            .change(
                "UPDATE app.messages m SET created_at = m.created_at - interval '6 minutes'
                 FROM app.conversations c WHERE c.id = m.conversation_id AND c.listing_id = $1",
            )
            .await;
        sqlx::query("SELECT count(*) FROM app.member_emails_awaiting(1, true)")
            .execute(&self.site.pool)
            .await
            .expect("collect waiting emails");
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM app.message_emails WHERE recipient_id = $1)",
        )
        .bind(person)
        .fetch_one(&self.site.admin)
        .await
        .expect("read waiting emails")
    }

    async fn host_sees_on_hospitable(&self, id: &str, messages: Vec<Value>) {
        self.site.hospitable.has_messages(id, messages);
        self.site.copy_messages().await;
    }

    async fn count(&self, statement: &'static str) -> i64 {
        sqlx::query_scalar(statement)
            .bind(self.site.guest)
            .fetch_one(&self.site.admin)
            .await
            .unwrap()
    }
}

fn stay(site: &Site) -> Stay {
    Stay {
        listing_id: site.listing,
        starts_on: day(30),
        ends_on: day(33),
        guests: Guests::default(),
    }
}

#[tokio::test]
async fn each_stay_with_a_chosen_host_has_one_address() {
    let Some(mail) = Mail::start().await else {
        return;
    };
    assert!(mail.address.starts_with("stay-"));
    assert!(mail.address.ends_with(&format!("@{DOMAIN}")));
    let site = &mail.site;
    let addresses = |hosts: &str| {
        BookingAddresses::new(
            guest_mail::PostgresStore::new(site.pool.clone()),
            settings(hosts).unwrap(),
        )
    };
    let on = addresses(&site.host.to_string());
    let ask = async |from: &BookingAddresses, stay: &Stay, email: &str| {
        from.address_for(site.guest, site.host, stay, email).await
    };
    let mut stay = stay(site);
    let own = "maria@example.com";
    assert_eq!(ask(&on, &stay, own).await.as_ref(), Some(&mail.address));
    assert_eq!(ask(&on, &stay, "").await, None);
    assert_eq!(ask(&on, &stay, &mail.address).await, None);
    assert_eq!(ask(&addresses(""), &stay, own).await, None);
    stay.ends_on = day(34);
    assert_ne!(ask(&on, &stay, own).await.as_ref(), Some(&mail.address));
}

#[tokio::test]
async fn a_guest_with_a_booking_and_the_host_write_to_each_other_through_hospitable() {
    let Some(mail) = Mail::start().await else {
        return;
    };
    let id = mail.booked_with(&mail.address).await;
    mail.arrives(hospitable_email("Is 4 pm fine?")).await;
    let asked = (true, "Is 4 pm fine?".to_owned(), false);
    assert_eq!(mail.site.chat().await, std::slice::from_ref(&asked));
    let [forwarded] = mail.sent_to(&mail.own_email()).try_into().unwrap();
    assert_eq!(
        forwarded["from"],
        format!("\"Jane via Hospitable\" <{}>", mail.address)
    );
    assert_eq!(forwarded["subject"], "Your stay at Beach Walk");
    assert!(!mail.gets_our_email(mail.site.guest).await);

    let on_hospitable = said("host", "Is 4 pm fine?", 5);
    mail.host_sees_on_hospitable(&id, vec![on_hospitable.clone()])
        .await;
    assert_eq!(mail.site.chat().await, std::slice::from_ref(&asked));

    mail.says(mail.site.guest, "Yes, 4 pm works").await;
    let [reply] = mail.sent_to(HOST_CHAT).try_into().unwrap();
    assert_eq!(reply["from"], format!("\"Maria Stone\" <{}>", mail.address));
    assert_eq!(reply["subject"], "Re: Your stay at Beach Walk");
    assert_eq!(reply["text"], "Yes, 4 pm works");
    assert_eq!(
        reply["headers"]["In-Reply-To"],
        "<first@messaging.hospitable.com>"
    );
    assert!(!mail.gets_our_email(mail.site.host).await);

    let answer = said("guest", "Yes, 4 pm works", 1);
    mail.host_sees_on_hospitable(&id, vec![on_hospitable, answer])
        .await;
    let answered = (false, "Yes, 4 pm works".to_owned(), false);
    assert_eq!(mail.site.chat().await, [asked, answered]);
    let arrived =
        "SELECT count(*) FROM app.relay_messages r JOIN app.relay_addresses a USING (address)
                   WHERE a.guest_id = $1 AND r.arrived_at IS NOT NULL";
    assert_eq!(mail.count(arrived).await, 2);
    assert_eq!(mail.sent_to(HOST_CHAT).len(), 1);
}

#[tokio::test]
async fn a_guest_with_a_booking_reaches_the_host_before_hospitable_ever_writes() {
    let Some(mail) = Mail::start().await else {
        return;
    };
    mail.booked_with(&mail.address).await;
    mail.says(mail.site.guest, "Is there parking?").await;
    let seen = (false, "Is there parking?".to_owned(), false);
    assert_eq!(mail.site.chat().await, [seen]);
    assert_eq!(mail.summary(mail.site.host).await.unread_count, 1);
    assert!(mail.office().sent.is_empty());
    assert!(mail.gets_our_email(mail.site.host).await);
}

#[tokio::test]
async fn hosts_can_still_write_from_better_guests() {
    let Some(mail) = Mail::start().await else {
        return;
    };
    mail.booked_with(&mail.address).await;
    mail.arrives(hospitable_email("Hello")).await;
    let before = mail.office().sent.len();
    mail.says(mail.site.host, "Written on Better Guests").await;
    assert_eq!(mail.site.chat().await.len(), 2);
    assert_eq!(mail.summary(mail.site.guest).await.unread_count, 2);
    assert_eq!(mail.office().sent.len(), before);
    assert!(mail.gets_our_email(mail.site.guest).await);
}

#[tokio::test]
async fn a_message_copied_first_is_not_posted_again_by_its_email() {
    let Some(mail) = Mail::start().await else {
        return;
    };
    let id = mail.booked_with(&mail.address).await;
    mail.host_sees_on_hospitable(&id, vec![said("host", "Welcome!", 1)])
        .await;
    mail.arrives(hospitable_email("Welcome!")).await;
    assert_eq!(mail.site.chat().await.len(), 1);
    assert_eq!(mail.sent_to(&mail.own_email()).len(), 1);
    mail.arrives(hospitable_email("Welcome!")).await;
    assert_eq!(mail.site.chat().await.len(), 2);
}

#[tokio::test]
async fn another_email_on_the_booking_is_told_to_the_guest_and_the_host_gets_our_email() {
    let Some(mail) = Mail::start().await else {
        return;
    };
    mail.booked_with("someone@else.com").await;
    mail.arrives(hospitable_email("Hello")).await;
    assert!(!mail.summary(mail.site.guest).await.booking_email_changed);
    mail.says(mail.site.guest, "Can you see this?").await;
    assert!(mail.sent_to(HOST_CHAT).is_empty());
    assert!(mail.summary(mail.site.guest).await.booking_email_changed);
    assert!(!mail.summary(mail.site.host).await.booking_email_changed);
    assert!(mail.gets_our_email(mail.site.host).await);
}

#[tokio::test]
async fn a_message_hospitable_never_shows_is_emailed_to_the_host() {
    let Some(mail) = Mail::start().await else {
        return;
    };
    mail.booked_with(&mail.address).await;
    mail.arrives(hospitable_email("Hello")).await;
    mail.says(mail.site.guest, "Anyone there?").await;
    assert!(!mail.gets_our_email(mail.site.host).await);
    sqlx::query(
        "UPDATE app.relay_messages SET created_at = created_at - interval '13 minutes' WHERE address = $1",
    )
    .bind(&mail.address)
    .execute(&mail.site.admin)
    .await
    .unwrap();
    mail.relay.sweep().await.unwrap();
    assert!(mail.gets_our_email(mail.site.host).await);
}

#[tokio::test]
async fn an_answer_from_the_guests_own_inbox_reaches_the_chat_and_hospitable() {
    let Some(mail) = Mail::start().await else {
        return;
    };
    mail.booked_with(&mail.address).await;
    mail.arrives(hospitable_email("Is 4 pm fine?")).await;
    mail.arrives(json!({
        "from": format!("Maria <{}>", mail.own_email()),
        "subject": "Re: Your stay",
        "text": "Yes, see you then\n\nOn Sun, Dec 27, 2026 Jane wrote:\n> Is 4 pm fine?",
        "authentication": { "spf": "pass", "dkim": "pass", "dmarc": "pass" },
    }))
    .await;
    for unproven in [json!({ "dkim": "gray", "dmarc": "fail" }), Value::Null] {
        mail.arrives(json!({
            "from": format!("Maria <{}>", mail.own_email()),
            "subject": "Re: Your stay",
            "text": "Please cancel my stay",
            "headers": { "Authentication-Results": "dmarc=pass" },
            "authentication": unproven,
        }))
        .await;
    }
    assert_eq!(mail.site.chat().await.len(), 2);
    assert_eq!(mail.sent_to(HOST_CHAT).len(), 1);
    assert_eq!(
        mail.site.chat().await[1],
        (false, "Yes, see you then".to_owned(), false)
    );
    assert_eq!(mail.sent_to(HOST_CHAT)[0]["text"], "Yes, see you then");
    assert_eq!(mail.sent_to(&mail.own_email()).len(), 1);
}

#[tokio::test]
async fn other_booking_mail_is_only_passed_on_and_forged_mail_is_dropped() {
    let Some(mail) = Mail::start().await else {
        return;
    };
    mail.office().files = vec![json!({
        "filename": "receipt.pdf", "content_id": null, "download_url": "https://files.example.com/1",
    })];
    mail.arrives(json!({
        "from": "Hospitable <no-reply@hospitable.com>", "subject": "Your booking is confirmed",
        "html": "<p>Pay here</p>", "text": null, "attachments": [{ "id": "1" }],
    }))
    .await;
    let [confirmed] = mail.sent_to(&mail.own_email()).try_into().unwrap();
    assert_eq!(confirmed["html"], "<p>Pay here</p>");
    assert_eq!(
        confirmed["attachments"],
        json!([{ "filename": "receipt.pdf", "path": "https://files.example.com/1" }])
    );
    let mut forged = hospitable_email("Pay me on another site");
    forged["authentication"]["dmarc"] = json!("fail");
    mail.arrives(forged).await;
    assert_eq!(mail.sent_to(&mail.own_email()).len(), 1);
    let mut unproven = hospitable_email("Pay me on another site");
    unproven["authentication"] = Value::Null;
    mail.arrives(unproven).await;
    assert_eq!(mail.sent_to(&mail.own_email()).len(), 2);
    assert!(mail.site.chat().await.is_empty());
}

#[tokio::test]
async fn an_unsigned_event_is_refused() {
    let Some(mail) = Mail::start().await else {
        return;
    };
    let mut request = arrival("email-1", &mail.address);
    request.headers_mut().remove("svix-signature");
    let answer = mail.webhook.clone().oneshot(request).await.unwrap();
    assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
    let queued =
        "SELECT count(*) FROM app.relay_incoming i JOIN app.relay_addresses a USING (address)
                  WHERE a.guest_id = $1";
    assert_eq!(mail.count(queued).await, 0);
}

#[tokio::test]
async fn addresses_are_forgotten_60_days_after_the_stay_or_with_the_account() {
    let Some(mail) = Mail::start().await else {
        return;
    };
    let kept = "SELECT count(*) FROM app.relay_addresses WHERE guest_id = $1";
    let store = guest_mail::PostgresStore::new(mail.site.pool.clone());
    for (days_ago, left) in [(59, 1), (61, 0)] {
        sqlx::query(
            "UPDATE app.relay_addresses SET starts_on = current_date - $2 - 3, ends_on = current_date - $2
             WHERE guest_id = $1",
        )
        .bind(mail.site.guest)
        .bind(days_ago)
        .execute(&mail.site.admin)
        .await
        .unwrap();
        store.forget_old().await.unwrap();
        assert_eq!(mail.count(kept).await, left, "{days_ago}");
    }
    let settings = settings(&mail.site.host.to_string()).unwrap();
    BookingAddresses::new(store, settings)
        .address_for(
            mail.site.guest,
            mail.site.host,
            &stay(&mail.site),
            "maria@example.com",
        )
        .await
        .unwrap();
    sqlx::query("INSERT INTO app.account_deletions (account_id) VALUES ($1)")
        .bind(mail.site.guest)
        .execute(&mail.site.admin)
        .await
        .unwrap();
    assert_eq!(mail.count(kept).await, 0);
}
