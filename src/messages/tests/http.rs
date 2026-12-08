use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::routing::{get, post, put};
use chrono::{DateTime, Timelike, Utc};
use tower::ServiceExt;
use uuid::Uuid;

use super::super::*;
use crate::realtime::Receiver;
use crate::web::CurrentUser;

#[derive(Clone, Copy, Default)]
enum Failure {
    #[default]
    None,
    NotFound,
    MessageNotFound,
    InvalidMessage,
    InvalidConversation,
    InvalidReaction,
    StayStillOpen,
    Unexpected,
}

impl Failure {
    fn check(self) -> Result<(), Error> {
        Err(match self {
            Failure::None => return Ok(()),
            Failure::NotFound => Error::ConversationNotFound,
            Failure::MessageNotFound => Error::MessageNotFound,
            Failure::InvalidMessage => Error::InvalidMessage(String::new()),
            Failure::InvalidConversation => Error::InvalidConversation(String::new()),
            Failure::InvalidReaction => Error::InvalidReaction(String::new()),
            Failure::StayStillOpen => Error::StayStillOpen,
            Failure::Unexpected => Error::PrivateBodies("database down".into()),
        })
    }
}

#[derive(Default)]
struct Calls {
    asked_before: Option<DateTime<Utc>>,
    asked_limit: i64,
    marked_read: bool,
    hidden: bool,
    pinned: Option<bool>,
    target: OpenTarget,
    draft: Option<Draft>,
    deleted: Uuid,
    emoji: String,
    typed: Option<(Uuid, TypingUpdate)>,
}

#[derive(Default)]
struct Stub {
    failure: Failure,
    summaries: Vec<Summary>,
    reactions: Vec<Reaction>,
    calls: Mutex<Calls>,
}

impl Stub {
    fn failing(failure: Failure) -> Self {
        Self {
            failure,
            ..Self::default()
        }
    }

    fn calls(&self) -> std::sync::MutexGuard<'_, Calls> {
        self.calls.lock().unwrap()
    }
}

#[async_trait]
impl Inbox for Stub {
    async fn list(&self, _: Uuid) -> Result<Vec<Summary>, Error> {
        self.failure.check()?;
        Ok(self.summaries.clone())
    }

    async fn get(&self, _: Uuid, _: Uuid) -> Result<Summary, Error> {
        self.failure.check()?;
        Ok(Summary::default())
    }

    async fn messages(
        &self,
        _: Uuid,
        _: Uuid,
        before: Option<DateTime<Utc>>,
        limit: i64,
    ) -> Result<MessagePage, Error> {
        let mut calls = self.calls();
        calls.asked_before = before;
        calls.asked_limit = limit;
        self.failure.check()?;
        Ok(MessagePage::default())
    }

    async fn mark_read(&self, _: Uuid, _: Uuid) -> Result<(), Error> {
        self.failure.check()?;
        self.calls().marked_read = true;
        Ok(())
    }

    async fn hide(&self, _: Uuid, _: Uuid) -> Result<(), Error> {
        self.failure.check()?;
        self.calls().hidden = true;
        Ok(())
    }

    async fn set_pinned(&self, _: Uuid, _: Uuid, pinned: bool) -> Result<(), Error> {
        self.calls().pinned = Some(pinned);
        self.failure.check()
    }
}

#[async_trait]
impl Opener for Stub {
    async fn open(&self, _: Uuid, target: OpenTarget) -> Result<Summary, Error> {
        self.calls().target = target;
        self.failure.check()?;
        Ok(Summary::default())
    }
}

#[async_trait]
impl Typist for Stub {
    async fn typing(
        &self,
        _: Uuid,
        conversation_id: Uuid,
        update: TypingUpdate,
    ) -> Result<(), Error> {
        self.failure.check()?;
        self.calls().typed = Some((conversation_id, update));
        Ok(())
    }
}

#[async_trait]
impl Sender for Stub {
    async fn image_upload(&self, _: Uuid, _: Uuid, _: &str, _: i64) -> Result<ImageUpload, Error> {
        self.failure.check()?;
        Ok(ImageUpload {
            upload_url: "https://storage.example/put".to_owned(),
            image_key: "messages/a/b/c.upload".to_owned(),
        })
    }

    async fn send(&self, _: Uuid, _: Uuid, draft: Draft) -> Result<Message, Error> {
        self.calls().draft = Some(draft);
        self.failure.check()?;
        Ok(Message {
            id: Uuid::new_v4(),
            sender_id: Uuid::new_v4(),
            body: "hi".to_owned(),
            ..Message::default()
        })
    }

    async fn delete(&self, _: Uuid, _: Uuid, message_id: Uuid) -> Result<(), Error> {
        self.calls().deleted = message_id;
        self.failure.check()
    }

    async fn react(&self, _: Uuid, _: Uuid, _: Uuid, emoji: &str) -> Result<Vec<Reaction>, Error> {
        self.calls().emoji = emoji.to_owned();
        self.failure.check()?;
        Ok(self.reactions.clone())
    }
}

fn app(stub: Arc<Stub>) -> Router {
    let api = Arc::new(MessageApi::new(stub.clone(), stub.clone(), stub));
    Router::new()
        .route(
            "/conversations",
            get(list_conversations).post(open_conversation),
        )
        .route(
            "/conversations/{conversation_id}",
            get(get_conversation).delete(delete_conversation),
        )
        .route(
            "/conversations/{conversation_id}/pin",
            put(pin_conversation),
        )
        .route(
            "/conversations/{conversation_id}/messages",
            get(list_messages).post(send_message),
        )
        .route("/conversations/{conversation_id}/read", post(mark_read))
        .route("/conversations/{conversation_id}/typing", post(typing))
        .route(
            "/conversations/{conversation_id}/messages/{message_id}",
            axum::routing::delete(delete_message),
        )
        .route(
            "/conversations/{conversation_id}/messages/{message_id}/reactions",
            post(react_to_message),
        )
        .with_state(api)
}

struct Answer {
    status: StatusCode,
    body: String,
    cache_control: Option<String>,
}

async fn send_as(
    stub: &Arc<Stub>,
    signed_in: bool,
    method: Method,
    path: &str,
    body: &str,
) -> Answer {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap();
    if signed_in {
        request.extensions_mut().insert(CurrentUser(Uuid::new_v4()));
    }
    let response = app(stub.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let cache_control = response
        .headers()
        .get(header::CACHE_CONTROL)
        .map(|value| value.to_str().unwrap().to_owned());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    Answer {
        status,
        body: String::from_utf8(bytes.to_vec()).unwrap(),
        cache_control,
    }
}

async fn send(stub: &Arc<Stub>, method: Method, path: &str, body: &str) -> Answer {
    send_as(stub, true, method, path, body).await
}

fn conversation_path(suffix: &str) -> String {
    format!("/conversations/{}{suffix}", Uuid::new_v4())
}

fn message_path(message_id: impl std::fmt::Display, suffix: &str) -> String {
    conversation_path(&format!("/messages/{message_id}{suffix}"))
}

#[tokio::test]
async fn every_route_requires_an_authenticated_user() {
    let stub = Arc::new(Stub::default());
    let id = Uuid::new_v4();
    for (method, path) in [
        (Method::GET, "/conversations".to_owned()),
        (Method::POST, "/conversations".to_owned()),
        (Method::GET, conversation_path("")),
        (Method::GET, conversation_path("/messages")),
        (Method::POST, conversation_path("/messages")),
        (Method::POST, conversation_path("/read")),
        (Method::DELETE, message_path(id, "")),
        (Method::POST, message_path(id, "/reactions")),
        (Method::POST, conversation_path("/typing")),
        (Method::DELETE, conversation_path("")),
        (Method::PUT, conversation_path("/pin")),
    ] {
        let answer = send_as(&stub, false, method, &path, "{}").await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[tokio::test]
async fn conversation_id_must_be_a_uuid() {
    let stub = Arc::new(Stub::default());
    let answer = send(&stub, Method::GET, "/conversations/not-a-uuid", "").await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        answer.body,
        "{\"error\":\"conversation_id must be a UUID\"}\n"
    );
}

#[tokio::test]
async fn send_message_returns_created() {
    let stub = Arc::new(Stub::default());
    let answer = send(
        &stub,
        Method::POST,
        &conversation_path("/messages"),
        r#"{"body":"hi"}"#,
    )
    .await;
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    assert_eq!(answer.cache_control.as_deref(), Some("no-store"));
    assert_eq!(stub.calls().draft.as_ref().unwrap().body, "hi");
    assert!(!answer.body.contains("sender_id"));
}

#[tokio::test]
async fn send_message_rejects_malformed_bodies() {
    let unknown = format!(r#"{{"body":"hi","sender_id":"{}"}}"#, Uuid::new_v4());
    let oversized = format!(r#"{{"body":"{}"}}"#, "a".repeat(1 << 16));
    for body in [
        "nope",
        unknown.as_str(),
        r#"{"body":"hi"}{"body":"again"}"#,
        oversized.as_str(),
    ] {
        let stub = Arc::new(Stub::default());
        let answer = send(&stub, Method::POST, &conversation_path("/messages"), body).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST);
        assert!(stub.calls().draft.is_none());
    }
}

#[tokio::test]
async fn service_errors_map_to_status_codes() {
    for (failure, wanted) in [
        (Failure::NotFound, StatusCode::NOT_FOUND),
        (Failure::InvalidMessage, StatusCode::BAD_REQUEST),
        (Failure::InvalidConversation, StatusCode::BAD_REQUEST),
        (Failure::Unexpected, StatusCode::INTERNAL_SERVER_ERROR),
    ] {
        let stub = Arc::new(Stub::failing(failure));
        let answer = send(
            &stub,
            Method::POST,
            &conversation_path("/messages"),
            r#"{"body":"hi"}"#,
        )
        .await;
        assert_eq!(answer.status, wanted);
        assert_eq!(answer.cache_control, None);
        assert!(!answer.body.contains("database"));
    }
}

#[tokio::test]
async fn list_messages_parses_the_cursor_and_limit() {
    let stub = Arc::new(Stub::default());
    let path = conversation_path("/messages?before=2026-06-01T12:00:00.5Z&limit=20");
    let answer = send(&stub, Method::GET, &path, "").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let calls = stub.calls();
    assert_eq!(calls.asked_limit, 20);
    assert_eq!(calls.asked_before.unwrap().nanosecond(), 500_000_000);
}

#[tokio::test]
async fn list_messages_rejects_bad_paging_parameters() {
    for query in [
        "before=yesterday",
        "before=2026-06-01t12:00:00z",
        "before=2026-06-01%2012:00:00Z",
        "limit=abc",
        "limit=0",
        "limit=-3",
    ] {
        let stub = Arc::new(Stub::default());
        let path = conversation_path(&format!("/messages?{query}"));
        let answer = send(&stub, Method::GET, &path, "").await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{query}");
    }
}

#[tokio::test]
async fn open_conversation_passes_the_target() {
    let stub = Arc::new(Stub::default());
    let listing_id = Uuid::new_v4();
    let body = format!(r#"{{"listing_id":"{listing_id}"}}"#);
    let answer = send(&stub, Method::POST, "/conversations", &body).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(
        stub.calls().target,
        OpenTarget {
            listing_id,
            booking_id: Uuid::nil()
        }
    );
}

#[tokio::test]
async fn summary_json_hides_account_ids() {
    let stub = Arc::new(Stub {
        summaries: vec![Summary {
            id: Uuid::new_v4(),
            counterparty_name: "Host".to_owned(),
            participants: Participants {
                guest_id: Uuid::new_v4(),
                host_id: Uuid::new_v4(),
            },
            ..Summary::default()
        }],
        ..Stub::default()
    });
    let answer = send(&stub, Method::GET, "/conversations", "").await;
    for hidden in ["participants", "guest_id", "host_id"] {
        assert!(!answer.body.contains(hidden), "{}", answer.body);
    }
    assert!(
        answer.body.contains(r#""unread_count":0"#),
        "{}",
        answer.body
    );
}

#[tokio::test]
async fn mark_read_returns_no_content() {
    let stub = Arc::new(Stub::default());
    let answer = send(&stub, Method::POST, &conversation_path("/read"), "").await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    assert!(stub.calls().marked_read);
}

#[tokio::test]
async fn send_message_passes_the_client_id_and_reply_target() {
    let stub = Arc::new(Stub::default());
    let (id, reply_to_id) = (Uuid::new_v4(), Uuid::new_v4());
    let body = format!(r#"{{"id":"{id}","body":"hi","reply_to_id":"{reply_to_id}"}}"#);
    let answer = send(&stub, Method::POST, &conversation_path("/messages"), &body).await;
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    let draft = stub.calls().draft.clone().unwrap();
    assert_eq!((draft.id, draft.reply_to_id), (id, reply_to_id));
}

#[tokio::test]
async fn delete_message_returns_no_content() {
    let stub = Arc::new(Stub::default());
    let message_id = Uuid::new_v4();
    let answer = send(&stub, Method::DELETE, &message_path(message_id, ""), "").await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    assert_eq!(stub.calls().deleted, message_id);
}

#[tokio::test]
async fn delete_message_that_is_not_yours_is_not_found() {
    let stub = Arc::new(Stub::failing(Failure::MessageNotFound));
    let path = message_path(Uuid::new_v4(), "");
    let answer = send(&stub, Method::DELETE, &path, "").await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn message_id_must_be_a_uuid() {
    let stub = Arc::new(Stub::default());
    let path = message_path("nope", "/reactions");
    let answer = send(&stub, Method::POST, &path, r#"{"emoji":"👍"}"#).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn react_to_message_returns_the_reactions() {
    let stub = Arc::new(Stub {
        reactions: vec![Reaction {
            emoji: "👍".to_owned(),
            role: Role::Host,
        }],
        ..Stub::default()
    });
    let path = message_path(Uuid::new_v4(), "/reactions");
    let answer = send(&stub, Method::POST, &path, r#"{"emoji":"👍"}"#).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(stub.calls().emoji, "👍");
    assert!(answer.body.contains(r#""role":"host""#), "{}", answer.body);
}

#[tokio::test]
async fn unknown_reaction_is_a_bad_request() {
    let stub = Arc::new(Stub::failing(Failure::InvalidReaction));
    let path = message_path(Uuid::new_v4(), "/reactions");
    let answer = send(&stub, Method::POST, &path, r#"{"emoji":"🦄"}"#).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn typing_ping_returns_no_content_and_carries_no_draft() {
    let stub = Arc::new(Stub::default());
    let answer = send(&stub, Method::POST, &conversation_path("/typing"), "").await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    let typed = stub.calls().typed.clone().unwrap();
    assert_eq!(typed.1, TypingUpdate::default());
}

#[tokio::test]
async fn typing_frame_from_the_socket_carries_the_draft() {
    let stub = Arc::new(Stub::default());
    let conversation_id = Uuid::new_v4();
    let frame = format!(r#"{{"conversation_id":"{conversation_id}","draft":"See you at 4"}}"#);
    TypingReceiver::new(stub.clone())
        .receive(Uuid::new_v4(), &frame)
        .await
        .unwrap();
    let wanted = TypingUpdate {
        draft: "See you at 4".to_owned(),
        idle: false,
    };
    assert_eq!(stub.calls().typed, Some((conversation_id, wanted)));
}

#[tokio::test]
async fn typing_frame_without_a_conversation_is_refused() {
    let stub = Arc::new(Stub::default());
    let error = TypingReceiver::new(stub.clone())
        .receive(Uuid::new_v4(), r#"{"draft":"hi"}"#)
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "invalid conversation: typing frames need a conversation_id"
    );
    assert!(stub.calls().typed.is_none());
}

#[tokio::test]
async fn delete_conversation_hides_it_for_the_caller() {
    let stub = Arc::new(Stub::default());
    let answer = send(&stub, Method::DELETE, &conversation_path(""), "").await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    assert!(stub.calls().hidden);
}

#[tokio::test]
async fn delete_conversation_during_an_open_stay_is_a_conflict() {
    let stub = Arc::new(Stub::failing(Failure::StayStillOpen));
    let answer = send(&stub, Method::DELETE, &conversation_path(""), "").await;
    assert_eq!(answer.status, StatusCode::CONFLICT);
    assert!(
        answer.body.contains("once the stay is over"),
        "{}",
        answer.body
    );
}

#[tokio::test]
async fn pin_conversation_pins_and_unpins_for_the_caller() {
    for wanted in [true, false] {
        let stub = Arc::new(Stub::default());
        let body = format!(r#"{{"pinned":{wanted}}}"#);
        let answer = send(&stub, Method::PUT, &conversation_path("/pin"), &body).await;
        assert_eq!(answer.status, StatusCode::NO_CONTENT);
        assert_eq!(stub.calls().pinned, Some(wanted));
    }
}
