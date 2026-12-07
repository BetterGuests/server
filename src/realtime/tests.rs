use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use super::http::{InboundBudget, Timing};
use super::origin::{authenticate_origin, glob_match, origin_hosts};
use super::*;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const ORIGIN: &str = "https://app.example.test";
const SIGN_IN: &str = r#"{"type":"auth","token":"good"}"#;
const PATIENCE: Duration = Duration::from_secs(5);

struct Tokens(HashMap<String, Uuid>);

#[async_trait]
impl Authenticator for Tokens {
    async fn authenticate(&self, authorization: &str) -> Result<Uuid, BoxError> {
        let token = authorization
            .strip_prefix("Bearer ")
            .unwrap_or(authorization);
        self.0
            .get(token)
            .copied()
            .ok_or_else(|| "unknown token".into())
    }
}

struct Recording(mpsc::UnboundedSender<(Uuid, String)>);

#[async_trait]
impl Receiver for Recording {
    async fn receive(&self, user_id: Uuid, data: &str) -> Result<(), BoxError> {
        self.0.send((user_id, data.to_owned()))?;
        Ok(())
    }
}

struct Fixture {
    url: String,
    service: Arc<RealtimeService>,
    user_id: Uuid,
    received: mpsc::UnboundedReceiver<(Uuid, String)>,
}

async fn fixture_with(adjust: impl FnOnce(&mut Timing)) -> Fixture {
    let user_id = Uuid::new_v4();
    let service = Arc::new(RealtimeService::new());
    let (sender, received) = mpsc::unbounded_channel();
    let mut handler = RealtimeHandler::new(
        service.clone(),
        Arc::new(Tokens(HashMap::from([("good".to_owned(), user_id)]))),
        &[ORIGIN.to_owned()],
    )
    .with_receiver("typing", Arc::new(Recording(sender)));
    adjust(&mut handler.timing);
    let app = Router::new()
        .route("/", get(connect))
        .with_state(Arc::new(handler));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Fixture {
        url,
        service,
        user_id,
        received,
    }
}

async fn fixture() -> Fixture {
    fixture_with(|_| {}).await
}

impl Fixture {
    async fn dial(&self, origin: &str) -> Result<Socket, tokio_tungstenite::tungstenite::Error> {
        let mut request = self.url.as_str().into_client_request()?;
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
        Ok(connect_async(request).await?.0)
    }

    async fn signed_in(&self) -> Socket {
        let mut socket = self.dial(ORIGIN).await.unwrap();
        send_text(&mut socket, SIGN_IN).await;
        assert_eq!(read_frame(&mut socket).await, json!({ "type": "ready" }));
        socket
    }
}

async fn send_text(socket: &mut Socket, text: &str) {
    socket.send(Message::text(text.to_owned())).await.unwrap();
}

async fn next_message(socket: &mut Socket) -> Option<Message> {
    timeout(PATIENCE, socket.next())
        .await
        .expect("the server answered in time")
        .and_then(Result::ok)
}

async fn read_frame(socket: &mut Socket) -> Value {
    loop {
        match next_message(socket).await {
            Some(Message::Text(text)) => return serde_json::from_str(text.as_str()).unwrap(),
            Some(Message::Ping(_) | Message::Pong(_)) => {}
            other => panic!("expected a frame, got {other:?}"),
        }
    }
}

async fn close_of(socket: &mut Socket) -> (u16, String) {
    loop {
        match next_message(socket).await {
            Some(Message::Close(Some(frame))) => {
                return (frame.code.into(), frame.reason.as_str().to_owned());
            }
            Some(Message::Text(_) | Message::Ping(_) | Message::Pong(_)) => {}
            other => panic!("expected a close frame, got {other:?}"),
        }
    }
}

async fn eventually(condition: impl Fn() -> bool, failure: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !condition() {
        assert!(Instant::now() < deadline, "{failure}");
        sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn an_authenticated_socket_receives_published_frames() {
    let fixture = fixture().await;
    let mut socket = fixture.signed_in().await;

    fixture
        .service
        .publish(fixture.user_id, "message", &json!({ "body": "hello" }));

    assert_eq!(
        read_frame(&mut socket).await,
        json!({ "type": "message", "data": { "body": "hello" } })
    );
}

#[tokio::test]
async fn a_socket_with_a_bad_token_is_closed_without_subscribing() {
    let fixture = fixture().await;
    let mut socket = fixture.dial(ORIGIN).await.unwrap();

    send_text(&mut socket, r#"{"type":"auth","token":"stolen"}"#).await;

    assert_eq!(
        close_of(&mut socket).await,
        (1008, "authentication required".to_owned())
    );
    assert_eq!(fixture.service.open_connections(fixture.user_id), 0);
}

#[tokio::test]
async fn a_socket_refuses_agent_tokens() {
    let fixture = fixture().await;
    let mut socket = fixture.dial(ORIGIN).await.unwrap();

    send_text(&mut socket, r#"{"type":"auth","token":"bgat_good"}"#).await;

    assert_eq!(
        close_of(&mut socket).await,
        (1008, "authentication required".to_owned())
    );
    assert_eq!(fixture.service.open_connections(fixture.user_id), 0);
}

#[tokio::test]
async fn a_socket_that_skips_the_auth_frame_is_closed() {
    let fixture = fixture().await;
    let mut socket = fixture.dial(ORIGIN).await.unwrap();

    send_text(&mut socket, r#"{"type":"subscribe"}"#).await;

    assert_eq!(close_of(&mut socket).await.0, 1008);
}

#[tokio::test]
async fn a_socket_from_an_unlisted_origin_is_refused() {
    let fixture = fixture().await;

    let refused = fixture.dial("https://evil.example.test").await;

    let Err(tokio_tungstenite::tungstenite::Error::Http(response)) = refused else {
        panic!("a cross-site origin must not be able to open a socket");
    };
    assert_eq!(response.status(), 403);
}

#[tokio::test]
async fn closing_the_socket_unsubscribes_the_user() {
    let fixture = fixture().await;
    let mut socket = fixture.signed_in().await;
    assert_eq!(fixture.service.open_connections(fixture.user_id), 1);

    socket.close(None).await.unwrap();
    while next_message(&mut socket).await.is_some() {}

    eventually(
        || fixture.service.open_connections(fixture.user_id) == 0,
        "connection was never released after close",
    )
    .await;
}

#[test]
fn origin_hosts_keeps_only_parsable_origins() {
    let origins = [
        "https://app.example.test",
        "http://localhost:5173",
        "not a url",
        "",
    ]
    .map(str::to_owned);
    assert_eq!(
        origin_hosts(&origins),
        ["app.example.test", "localhost:5173"]
    );
}

#[test]
fn origins_are_matched_like_the_previous_server() {
    let patterns = ["app.example.test".to_owned(), "*.preview.test".to_owned()];
    for (origin, host, allowed) in [
        ("", "api.test", true),
        ("https://API.test", "api.test", true),
        ("https://APP.example.test", "api.test", true),
        ("https://a.preview.test", "api.test", true),
        ("https://app.example.test:444", "api.test", false),
        ("https://app.example.test.evil.test", "api.test", false),
        ("null", "api.test", false),
    ] {
        assert_eq!(
            authenticate_origin(origin, host, &patterns).is_ok(),
            allowed,
            "{origin}"
        );
    }
    assert_eq!(
        authenticate_origin("https://evil.test", "api.test", &patterns),
        Err("request Origin \"evil.test\" is not authorized for Host \"api.test\"".to_owned())
    );
    assert_eq!(glob_match("[a-c]?*", "bxyz"), Some(true));
    assert_eq!(glob_match("[^a]", "a"), Some(false));
    assert_eq!(glob_match("[", "a"), None);
}

#[tokio::test]
async fn typing_frames_reach_their_receiver_as_the_signed_in_user() {
    let mut fixture = fixture().await;
    let mut socket = fixture.signed_in().await;

    send_text(
        &mut socket,
        r#"{"type":"typing","data":{"conversation_id":"c1","draft":"hi"}}"#,
    )
    .await;

    let (user_id, data) = timeout(PATIENCE, fixture.received.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(user_id, fixture.user_id);
    assert!(data.contains(r#""draft":"hi""#), "{data}");
}

#[tokio::test]
async fn frames_with_no_receiver_are_ignored_and_the_socket_stays_open() {
    let mut fixture = fixture().await;
    let mut socket = fixture.signed_in().await;

    send_text(
        &mut socket,
        r#"{"type":"message.send","data":{"body":"nope"}}"#,
    )
    .await;
    send_text(&mut socket, "not json").await;
    send_text(&mut socket, r#"{"type":"typing","data":{}}"#).await;

    timeout(PATIENCE, fixture.received.recv())
        .await
        .expect("socket stopped reading after an unknown frame");
    fixture
        .service
        .publish(fixture.user_id, "message", &Value::Null);
    assert_eq!(read_frame(&mut socket).await, json!({ "type": "message" }));
}

#[tokio::test]
async fn a_flood_of_frames_is_capped_per_connection() {
    let mut fixture = fixture().await;
    let mut socket = fixture.signed_in().await;

    for _ in 0..MAX_INBOUND_PER_WINDOW + 40 {
        send_text(&mut socket, r#"{"type":"typing","data":{}}"#).await;
    }
    fixture.service.publish(fixture.user_id, "message", &());
    read_frame(&mut socket).await;
    sleep(Duration::from_millis(100)).await;

    let mut handled = 0;
    while fixture.received.try_recv().is_ok() {
        handled += 1;
    }
    assert!(
        handled > 0 && handled <= MAX_INBOUND_PER_WINDOW,
        "{handled}"
    );
}

#[test]
fn the_inbound_budget_refills_each_window() {
    let mut budget = InboundBudget::default();
    let start = Instant::now();
    for _ in 0..MAX_INBOUND_PER_WINDOW {
        assert!(budget.spend(start), "budget ran out early");
    }
    assert!(!budget.spend(start), "budget must refuse past the cap");
    assert!(budget.spend(start + INBOUND_WINDOW));
}

#[tokio::test]
async fn a_focus_frame_sets_the_connections_open_chat() {
    let fixture = fixture().await;
    let mut socket = fixture.signed_in().await;

    send_text(
        &mut socket,
        r#"{"type":"focus","data":{"topic":"conversation:a"}}"#,
    )
    .await;

    eventually(
        || fixture.service.focused(fixture.user_id, "conversation:a"),
        "focus frame was not applied",
    )
    .await;
    let oversized = "x".repeat(MAX_TOPIC_BYTES + 1);
    send_text(
        &mut socket,
        &format!(r#"{{"type":"focus","data":{{"topic":"{oversized}"}}}}"#),
    )
    .await;
    sleep(Duration::from_millis(100)).await;
    assert!(
        fixture.service.focused(fixture.user_id, "conversation:a"),
        "an oversized topic must be ignored"
    );
}

#[tokio::test]
async fn an_oversized_frame_closes_the_socket() {
    let fixture = fixture().await;
    let mut socket = fixture.signed_in().await;

    send_text(&mut socket, &"x".repeat(MAX_INBOUND_FRAME_BYTES + 1)).await;

    assert_eq!(
        close_of(&mut socket).await,
        (1009, "read limited at 24577 bytes".to_owned())
    );
}

#[tokio::test]
async fn a_banned_account_is_told_to_reconnect() {
    let fixture = fixture().await;
    let mut socket = fixture.signed_in().await;

    fixture.service.disconnect(fixture.user_id);

    assert_eq!(close_of(&mut socket).await, (1013, "reconnect".to_owned()));
}

#[tokio::test]
async fn the_ninth_connection_is_told_to_try_later() {
    let fixture = fixture().await;
    let mut open = Vec::new();
    for _ in 0..MAX_CONNECTIONS_PER_USER {
        open.push(fixture.signed_in().await);
    }
    let mut socket = fixture.dial(ORIGIN).await.unwrap();

    send_text(&mut socket, SIGN_IN).await;

    assert_eq!(
        close_of(&mut socket).await,
        (
            1013,
            "too many open connections for this account".to_owned()
        )
    );
}

#[tokio::test]
async fn a_silent_socket_is_dropped_when_sign_in_times_out() {
    let fixture = fixture_with(|timing| timing.auth = Duration::from_millis(100)).await;
    let mut socket = fixture.dial(ORIGIN).await.unwrap();

    assert_eq!(next_message(&mut socket).await, None);
}

#[tokio::test]
async fn an_answered_ping_keeps_the_socket_open_until_its_age_limit() {
    let fixture = fixture_with(|timing| {
        timing.ping_interval = Duration::from_millis(50);
        timing.ping = Duration::from_millis(500);
        timing.max_connection_age = Duration::from_millis(400);
    })
    .await;
    let mut socket = fixture.signed_in().await;
    let mut pings = 0;
    let code = loop {
        match next_message(&mut socket).await {
            Some(Message::Ping(_)) => pings += 1,
            Some(Message::Close(Some(frame))) => break u16::from(frame.code),
            other => panic!("unexpected {other:?}"),
        }
    };
    assert!(pings >= 2, "{pings}");
    assert_eq!(code, 1000);
}

#[tokio::test]
async fn an_unanswered_ping_drops_the_socket() {
    let fixture = fixture_with(|timing| {
        timing.ping_interval = Duration::from_millis(50);
        timing.ping = Duration::from_millis(100);
    })
    .await;
    let socket = fixture.signed_in().await;

    eventually(
        || fixture.service.open_connections(fixture.user_id) == 0,
        "a socket that never answers pings must be released",
    )
    .await;
    drop(socket);
}

fn receive(subscription: &mut Subscription) -> Value {
    let frame = subscription
        .outbound
        .try_recv()
        .expect("expected a queued frame");
    serde_json::from_str(&frame).unwrap()
}

#[tokio::test]
async fn publish_reaches_every_connection_of_that_user_only() {
    let service = RealtimeService::new();
    let (alice, bob) = (Uuid::new_v4(), Uuid::new_v4());
    let mut phone = service.subscribe(alice).unwrap();
    let mut laptop = service.subscribe(alice).unwrap();
    let mut other = service.subscribe(bob).unwrap();

    service.publish(alice, "message", &json!({ "body": "hi" }));

    assert_eq!(receive(&mut phone)["type"], "message");
    assert_eq!(receive(&mut laptop)["type"], "message");
    assert!(other.outbound.try_recv().is_err());
}

#[test]
fn publish_to_an_offline_user_is_a_no_op() {
    RealtimeService::new().publish(Uuid::new_v4(), "message", &());
}

#[tokio::test]
async fn unsubscribe_stops_delivery_and_forgets_the_user() {
    let service = RealtimeService::new();
    let user_id = Uuid::new_v4();
    let mut subscription = service.subscribe(user_id).unwrap();

    service.unsubscribe(&subscription.connection).await;
    service.unsubscribe(&subscription.connection).await;
    service.publish(user_id, "message", &());

    assert_eq!(subscription.outbound.recv().await, None);
    assert_eq!(service.open_connections(user_id), 0);
}

#[tokio::test]
async fn a_slow_connection_is_dropped_instead_of_blocking_publishers() {
    let service = RealtimeService::new();
    let user_id = Uuid::new_v4();
    let mut slow = service.subscribe(user_id).unwrap();
    let mut healthy = service.subscribe(user_id).unwrap();

    for _ in 0..OUTBOUND_BUFFER {
        service.publish(user_id, "message", &());
        healthy.outbound.recv().await.unwrap();
    }
    service.publish(user_id, "message", &());

    assert_eq!(service.open_connections(user_id), 1);
    let mut drained = 0;
    while slow.outbound.recv().await.is_some() {
        drained += 1;
    }
    assert_eq!(drained, OUTBOUND_BUFFER);
    assert_eq!(receive(&mut healthy)["type"], "message");
}

#[test]
fn subscribe_refuses_too_many_connections_for_one_user() {
    let service = RealtimeService::new();
    let user_id = Uuid::new_v4();
    let open: Vec<_> = (0..MAX_CONNECTIONS_PER_USER)
        .map(|_| service.subscribe(user_id).unwrap())
        .collect();
    assert_eq!(
        service.subscribe(user_id).err(),
        Some(Error::TooManyConnections)
    );
    assert!(service.subscribe(Uuid::new_v4()).is_ok());
    drop(open);
}

#[test]
fn disconnect_closes_every_connection_of_that_account_only() {
    let service = RealtimeService::new();
    let (banned, other) = (Uuid::new_v4(), Uuid::new_v4());
    for account in [banned, banned, other] {
        service.subscribe(account).unwrap();
    }
    service.disconnect(banned);
    service.disconnect(banned);
    assert_eq!(service.open_connections(banned), 0);
    assert_eq!(service.open_connections(other), 1);
}

type Changes = Arc<Mutex<Vec<(Uuid, String, bool)>>>;

struct FocusRecorder(Changes);

#[async_trait]
impl FocusListener for FocusRecorder {
    async fn focus_changed(&self, user_id: Uuid, topic: &str, present: bool) {
        self.0
            .lock()
            .unwrap()
            .push((user_id, topic.to_owned(), present));
    }
}

fn recording_service() -> (RealtimeService, Changes) {
    let changes = Changes::default();
    let service = RealtimeService::new();
    service.with_focus_listener(Arc::new(FocusRecorder(changes.clone())));
    (service, changes)
}

#[tokio::test]
async fn focused_publish_only_reaches_connections_with_that_chat_open() {
    let service = RealtimeService::new();
    let user_id = Uuid::new_v4();
    let mut in_chat = service.subscribe(user_id).unwrap();
    let mut elsewhere = service.subscribe(user_id).unwrap();
    service
        .set_focus(&in_chat.connection, "conversation:a")
        .await;
    service
        .set_focus(&elsewhere.connection, "conversation:b")
        .await;

    service.publish_focused(
        user_id,
        "conversation:a",
        "typing",
        &json!({ "draft": "hi" }),
    );

    assert_eq!(receive(&mut in_chat)["type"], "typing");
    assert!(elsewhere.outbound.try_recv().is_err());
}

#[test]
fn focused_publish_with_no_topic_goes_nowhere() {
    let service = RealtimeService::new();
    let user_id = Uuid::new_v4();
    let mut idle = service.subscribe(user_id).unwrap();

    service.publish_focused(user_id, "", "typing", &());

    assert!(idle.outbound.try_recv().is_err());
}

#[tokio::test]
async fn arrive_and_leave_are_reported_once_per_person_across_tabs() {
    let (service, changes) = recording_service();
    let user_id = Uuid::new_v4();
    let first = service.subscribe(user_id).unwrap();
    let second = service.subscribe(user_id).unwrap();

    service.set_focus(&first.connection, "conversation:a").await;
    service
        .set_focus(&second.connection, "conversation:a")
        .await;
    service.set_focus(&first.connection, "").await;
    assert_eq!(
        *changes.lock().unwrap(),
        [(user_id, "conversation:a".to_owned(), true)]
    );

    service.set_focus(&second.connection, "").await;
    assert_eq!(
        changes.lock().unwrap().last(),
        Some(&(user_id, "conversation:a".to_owned(), false))
    );
    assert_eq!(changes.lock().unwrap().len(), 2);
    assert!(!service.focused(user_id, "conversation:a"));
}

#[tokio::test]
async fn disconnecting_counts_as_leaving_the_chat() {
    let (service, changes) = recording_service();
    let user_id = Uuid::new_v4();
    let subscription = service.subscribe(user_id).unwrap();
    service
        .set_focus(&subscription.connection, "conversation:a")
        .await;

    service.unsubscribe(&subscription.connection).await;

    assert_eq!(
        changes.lock().unwrap().last(),
        Some(&(user_id, "conversation:a".to_owned(), false))
    );
}

#[tokio::test]
async fn switching_chats_leaves_one_and_arrives_in_the_other() {
    let (service, changes) = recording_service();
    let user_id = Uuid::new_v4();
    let subscription = service.subscribe(user_id).unwrap();
    service
        .set_focus(&subscription.connection, "conversation:a")
        .await;

    service
        .set_focus(&subscription.connection, "conversation:b")
        .await;

    assert_eq!(
        changes.lock().unwrap()[1..],
        [
            (user_id, "conversation:a".to_owned(), false),
            (user_id, "conversation:b".to_owned(), true)
        ]
    );
}
