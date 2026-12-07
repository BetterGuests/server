use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderName, StatusCode, Version, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::value::RawValue;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep_until, timeout, timeout_at};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::origin::{authenticate_origin, origin_hosts};
use super::service::Frame;
use super::{
    Authenticator, Connection, FRAME_AUTH, FRAME_FOCUS, FRAME_READY, INBOUND_WINDOW,
    MAX_INBOUND_FRAME_BYTES, MAX_INBOUND_PER_WINDOW, MAX_TOPIC_BYTES, RECEIVE_TIMEOUT,
    RealtimeService, Receiver, Subscription,
};
use crate::agent_oauth::go_json;
use crate::auth::is_agent_token;
use crate::web;

const STATUS_NORMAL_CLOSURE: u16 = 1000;
const STATUS_POLICY_VIOLATION: u16 = 1008;
const STATUS_MESSAGE_TOO_BIG: u16 = 1009;
const STATUS_TRY_AGAIN_LATER: u16 = 1013;
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub(super) struct Timing {
    pub(super) auth: Duration,
    pub(super) ping_interval: Duration,
    pub(super) ping: Duration,
    pub(super) write: Duration,
    pub(super) max_connection_age: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            auth: Duration::from_secs(10),
            ping_interval: Duration::from_secs(30),
            ping: Duration::from_secs(10),
            write: Duration::from_secs(10),
            max_connection_age: Duration::from_secs(60 * 60),
        }
    }
}

pub struct RealtimeHandler {
    service: Arc<RealtimeService>,
    authenticator: Arc<dyn Authenticator>,
    origin_patterns: Vec<String>,
    receivers: HashMap<String, Arc<dyn Receiver>>,
    pub(super) timing: Timing,
}

#[derive(Default)]
pub(super) struct InboundBudget {
    window_start: Option<Instant>,
    used: usize,
}

impl InboundBudget {
    pub(super) fn spend(&mut self, now: Instant) -> bool {
        if self
            .window_start
            .is_none_or(|start| now.saturating_duration_since(start) >= INBOUND_WINDOW)
        {
            self.window_start = Some(now);
            self.used = 0;
        }
        if self.used >= MAX_INBOUND_PER_WINDOW {
            return false;
        }
        self.used += 1;
        true
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct AuthFrame {
    #[serde(rename = "type", deserialize_with = "web::null_as_default")]
    kind: String,
    #[serde(deserialize_with = "web::null_as_default")]
    token: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FocusFrame {
    #[serde(deserialize_with = "web::null_as_default")]
    topic: String,
}

enum SignIn {
    Accepted(Uuid),
    Refused,
    TooBig,
    Gone,
}

fn tokens<'a>(parts: &'a Parts, name: &HeaderName) -> impl Iterator<Item = &'a str> {
    parts
        .headers
        .get_all(name)
        .into_iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
}

fn first<'a>(parts: &'a Parts, name: &HeaderName) -> &'a str {
    parts
        .headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

struct Rejection {
    status: StatusCode,
    message: String,
    headers: Vec<(HeaderName, &'static str)>,
}

impl Rejection {
    fn new(status: StatusCode, message: String) -> Self {
        Self {
            status,
            message,
            headers: Vec::new(),
        }
    }

    fn upgrade_required(message: String) -> Self {
        Self {
            status: StatusCode::UPGRADE_REQUIRED,
            message,
            headers: vec![
                (header::CONNECTION, "Upgrade"),
                (header::UPGRADE, "websocket"),
            ],
        }
    }

    fn response(self) -> Response {
        let mut response = (
            self.status,
            [
                (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            format!("{}\n", self.message),
        )
            .into_response();
        for (name, value) in self.headers {
            if let Ok(value) = value.parse() {
                response.headers_mut().insert(name, value);
            }
        }
        response
    }
}

fn verify_client_request(parts: &Parts) -> Result<(), Rejection> {
    if parts.version < Version::HTTP_11 {
        return Err(Rejection::new(
            StatusCode::UPGRADE_REQUIRED,
            format!(
                "WebSocket protocol violation: handshake request must be at least HTTP/1.1: \"{:?}\"",
                parts.version
            ),
        ));
    }
    if !tokens(parts, &header::CONNECTION).any(|token| token.eq_ignore_ascii_case("upgrade")) {
        return Err(Rejection::upgrade_required(format!(
            "WebSocket protocol violation: Connection header {:?} does not contain Upgrade",
            first(parts, &header::CONNECTION)
        )));
    }
    if !tokens(parts, &header::UPGRADE).any(|token| token.eq_ignore_ascii_case("websocket")) {
        return Err(Rejection::upgrade_required(format!(
            "WebSocket protocol violation: Upgrade header {:?} does not contain websocket",
            first(parts, &header::UPGRADE)
        )));
    }
    if parts.method != axum::http::Method::GET {
        return Err(Rejection::new(
            StatusCode::METHOD_NOT_ALLOWED,
            format!(
                "WebSocket protocol violation: handshake request method is not GET but {:?}",
                parts.method.as_str()
            ),
        ));
    }
    let version = first(parts, &header::SEC_WEBSOCKET_VERSION);
    if version != "13" {
        let mut rejection = Rejection::new(
            StatusCode::BAD_REQUEST,
            format!("unsupported WebSocket protocol version (only 13 is supported): {version:?}"),
        );
        rejection
            .headers
            .push((header::SEC_WEBSOCKET_VERSION, "13"));
        return Err(rejection);
    }
    let mut keys = parts.headers.get_all(header::SEC_WEBSOCKET_KEY).iter();
    let violation = |message: String| {
        Rejection::new(
            StatusCode::BAD_REQUEST,
            format!("WebSocket protocol violation: {message}"),
        )
    };
    let Some(key) = keys.next() else {
        return Err(violation("missing Sec-WebSocket-Key".into()));
    };
    if keys.next().is_some() {
        return Err(violation("multiple Sec-WebSocket-Key headers".into()));
    }
    let key = String::from_utf8_lossy(key.as_bytes()).trim().to_owned();
    if !STANDARD.decode(&key).is_ok_and(|bytes| bytes.len() == 16) {
        return Err(violation(format!(
            "invalid Sec-WebSocket-Key {key:?}, must be a 16 byte base64 encoded string"
        )));
    }
    Ok(())
}

pub async fn connect(State(handler): State<Arc<RealtimeHandler>>, request: Request) -> Response {
    let (mut parts, _) = request.into_parts();
    match handler.accept(&mut parts).await {
        Ok(upgrade) => upgrade
            .max_message_size(MAX_INBOUND_FRAME_BYTES)
            .max_frame_size(MAX_INBOUND_FRAME_BYTES)
            .on_upgrade(move |socket| async move { handler.serve(socket).await }),
        Err(response) => {
            let remote_addr = parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|info| info.0.to_string())
                .unwrap_or_default();
            let (error, response) = *response;
            tracing::warn!(
                error = %format!("failed to accept WebSocket connection: {error}"),
                remote_addr,
                "Realtime upgrade rejected"
            );
            response
        }
    }
}

fn is_too_big(error: axum::Error) -> bool {
    error
        .into_inner()
        .downcast_ref::<tungstenite::Error>()
        .is_some_and(|error| matches!(error, tungstenite::Error::Capacity(_)))
}

fn close_message(code: u16, reason: &str) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }))
}

fn too_big_reason() -> String {
    format!("read limited at {} bytes", MAX_INBOUND_FRAME_BYTES + 1)
}

async fn drain<S>(stream: &mut S)
where
    S: futures_util::Stream<Item = Result<Message, axum::Error>> + Unpin,
{
    let _ = timeout(CLOSE_TIMEOUT, async {
        while let Some(Ok(_)) = stream.next().await {}
    })
    .await;
}

async fn close(mut socket: WebSocket, code: u16, reason: &str) {
    let sent = timeout(CLOSE_TIMEOUT, socket.send(close_message(code, reason))).await;
    if matches!(sent, Ok(Ok(()))) {
        drain(&mut socket).await;
    }
}

struct Session {
    stop: CancellationToken,
    too_big: AtomicBool,
    deadline: Instant,
}

#[derive(PartialEq, Eq)]
enum Ending {
    Closing,
    Abrupt,
}

impl RealtimeHandler {
    pub fn new(
        service: Arc<RealtimeService>,
        authenticator: Arc<dyn Authenticator>,
        allowed_origins: &[String],
    ) -> Self {
        Self {
            service,
            authenticator,
            origin_patterns: origin_hosts(allowed_origins),
            receivers: HashMap::new(),
            timing: Timing::default(),
        }
    }

    pub fn with_receiver(mut self, kind: impl Into<String>, receiver: Arc<dyn Receiver>) -> Self {
        self.receivers.insert(kind.into(), receiver);
        self
    }

    async fn accept(&self, parts: &mut Parts) -> Result<WebSocketUpgrade, Box<(String, Response)>> {
        verify_client_request(parts)
            .map_err(|rejection| Box::new((rejection.message.clone(), rejection.response())))?;
        let request_host = match first(parts, &header::HOST) {
            "" => parts
                .uri
                .authority()
                .map(|authority| authority.as_str())
                .unwrap_or_default(),
            host => host,
        };
        let origin = parts
            .headers
            .get(header::ORIGIN)
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
            .unwrap_or_default();
        authenticate_origin(&origin, request_host, &self.origin_patterns).map_err(|message| {
            let response = Rejection::new(StatusCode::FORBIDDEN, message.clone()).response();
            Box::new((message, response))
        })?;
        WebSocketUpgrade::from_request_parts(parts, &())
            .await
            .map_err(|rejection| Box::new((rejection.body_text(), rejection.into_response())))
    }

    async fn serve(&self, mut socket: WebSocket) {
        let deadline = Instant::now() + self.timing.max_connection_age;
        let user_id = match self.sign_in(&mut socket, deadline).await {
            SignIn::Accepted(user_id) => user_id,
            SignIn::Refused => {
                return close(
                    socket,
                    STATUS_POLICY_VIOLATION,
                    web::AUTHENTICATION_REQUIRED,
                )
                .await;
            }
            SignIn::TooBig => {
                return close(socket, STATUS_MESSAGE_TOO_BIG, &too_big_reason()).await;
            }
            SignIn::Gone => return,
        };
        let Subscription {
            connection,
            outbound,
        } = match self.service.subscribe(user_id) {
            Ok(subscription) => subscription,
            Err(error) => {
                return close(socket, STATUS_TRY_AGAIN_LATER, &error.to_string()).await;
            }
        };
        self.run(socket, &connection, outbound, deadline).await;
        self.service.unsubscribe(&connection).await;
    }

    async fn sign_in(&self, socket: &mut WebSocket, deadline: Instant) -> SignIn {
        let deadline = deadline.min(Instant::now() + self.timing.auth);
        let first_message = timeout_at(deadline, async {
            loop {
                match socket.next().await {
                    Some(Ok(Message::Text(text))) => return Ok(Bytes::from(text)),
                    Some(Ok(Message::Binary(data))) => return Ok(data),
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) => {
                        drain(socket).await;
                        return Err(SignIn::Gone);
                    }
                    Some(Err(error)) => {
                        return Err(if is_too_big(error) {
                            SignIn::TooBig
                        } else {
                            SignIn::Gone
                        });
                    }
                    None => return Err(SignIn::Gone),
                }
            }
        })
        .await;
        let data = match first_message {
            Ok(Ok(data)) => data,
            Ok(Err(outcome)) => return outcome,
            Err(_) => return SignIn::Gone,
        };
        let token = go_json::object::<AuthFrame>(&data)
            .filter(|frame| frame.kind == FRAME_AUTH && !frame.token.is_empty())
            .map(|frame| frame.token);
        let Some(token) = token else {
            return SignIn::Refused;
        };
        let authorization = format!("Bearer {token}");
        if is_agent_token(&authorization) {
            tracing::warn!(
                error = "agent tokens cannot open a realtime connection",
                "Realtime authentication rejected"
            );
            return SignIn::Refused;
        }
        let authenticated =
            timeout_at(deadline, self.authenticator.authenticate(&authorization)).await;
        match authenticated {
            Ok(Ok(user_id)) => SignIn::Accepted(user_id),
            Ok(Err(error)) => {
                tracing::warn!(%error, "Realtime authentication rejected");
                SignIn::Refused
            }
            Err(error) => {
                tracing::warn!(%error, "Realtime authentication rejected");
                SignIn::Refused
            }
        }
    }

    async fn run(
        &self,
        mut socket: WebSocket,
        connection: &Connection,
        outbound: mpsc::Receiver<String>,
        deadline: Instant,
    ) {
        let Ok(ready) = serde_json::to_string(&Frame {
            kind: FRAME_READY,
            data: None,
        }) else {
            return;
        };
        if !self.write(&mut socket, Message::Text(ready.into())).await {
            return;
        }
        let (mut sink, mut stream) = socket.split();
        let session = Session {
            stop: CancellationToken::new(),
            too_big: AtomicBool::new(false),
            deadline,
        };
        let (pong_sender, pongs) = watch::channel(Bytes::new());
        let ((), ending) = tokio::join!(
            self.listen(&session, &mut stream, connection, pong_sender),
            self.pump(&session, &mut sink, outbound, pongs),
        );
        if ending == Ending::Closing {
            finish(sink, stream).await;
        }
    }

    async fn listen(
        &self,
        session: &Session,
        stream: &mut SplitStream<WebSocket>,
        connection: &Connection,
        pongs: watch::Sender<Bytes>,
    ) {
        let mut budget = InboundBudget::default();
        loop {
            let message = tokio::select! {
                () = session.stop.cancelled() => break,
                message = stream.next() => message,
            };
            match message {
                Some(Ok(Message::Text(text))) => {
                    if budget.spend(Instant::now()) {
                        self.receive(session, connection, text.as_str()).await;
                    }
                }
                Some(Ok(Message::Pong(payload))) => {
                    let _ = pongs.send(payload);
                }
                Some(Ok(Message::Ping(_) | Message::Binary(_))) => {}
                Some(Err(error)) => {
                    session.too_big.store(is_too_big(error), Ordering::Release);
                    break;
                }
                Some(Ok(Message::Close(_))) | None => break,
            }
        }
        session.stop.cancel();
    }

    async fn receive(&self, session: &Session, connection: &Connection, text: &str) {
        let Some((kind, data)) = inbound_frame(text) else {
            return;
        };
        if kind == FRAME_FOCUS {
            self.focus(connection, data.as_deref()).await;
            return;
        }
        let Some(receiver) = self.receivers.get(&kind) else {
            return;
        };
        let data = data.as_deref().map(RawValue::get).unwrap_or_default();
        let received = tokio::select! {
            () = session.stop.cancelled() => return,
            received = timeout(RECEIVE_TIMEOUT, receiver.receive(connection.user_id(), data)) => received,
        };
        match received {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::debug!("type" = %kind, %error, "Realtime frame refused"),
            Err(error) => tracing::debug!("type" = %kind, %error, "Realtime frame refused"),
        }
    }

    async fn focus(&self, connection: &Connection, data: Option<&RawValue>) {
        let frame = data.and_then(|data| go_json::object::<FocusFrame>(data.get().as_bytes()));
        if let Some(frame) = frame
            && frame.topic.len() <= MAX_TOPIC_BYTES
        {
            self.service.set_focus(connection, &frame.topic).await;
        }
    }

    async fn pump(
        &self,
        session: &Session,
        sink: &mut SplitSink<WebSocket, Message>,
        mut outbound: mpsc::Receiver<String>,
        mut pongs: watch::Receiver<Bytes>,
    ) -> Ending {
        let interval = self.timing.ping_interval;
        let mut ticker = interval_at(Instant::now() + interval, interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let age_limit = sleep_until(session.deadline);
        tokio::pin!(age_limit);
        let mut pings: u64 = 0;
        let closing = loop {
            tokio::select! {
                () = session.stop.cancelled() => {
                    break if session.too_big.load(Ordering::Acquire) {
                        close_message(STATUS_MESSAGE_TOO_BIG, &too_big_reason())
                    } else {
                        close_message(STATUS_NORMAL_CLOSURE, "")
                    };
                }
                () = &mut age_limit => break close_message(STATUS_NORMAL_CLOSURE, ""),
                message = outbound.recv() => {
                    let Some(message) = message else {
                        break close_message(STATUS_TRY_AGAIN_LATER, "reconnect");
                    };
                    if !self.write(sink, Message::Text(message.into())).await {
                        session.stop.cancel();
                        return Ending::Abrupt;
                    }
                }
                _ = ticker.tick() => {
                    pings += 1;
                    if !self.ping(session, sink, &mut pongs, pings).await {
                        session.stop.cancel();
                        return Ending::Abrupt;
                    }
                }
            }
        };
        let _ = timeout(CLOSE_TIMEOUT, sink.send(closing)).await;
        session.stop.cancel();
        Ending::Closing
    }

    async fn ping(
        &self,
        session: &Session,
        sink: &mut SplitSink<WebSocket, Message>,
        pongs: &mut watch::Receiver<Bytes>,
        sequence: u64,
    ) -> bool {
        let payload = Bytes::from(sequence.to_string());
        let answered = async {
            sink.send(Message::Ping(payload.clone())).await.is_ok()
                && pongs.wait_for(|pong| *pong == payload).await.is_ok()
        };
        tokio::select! {
            () = session.stop.cancelled() => false,
            answered = timeout(self.timing.ping, answered) => answered.unwrap_or(false),
        }
    }

    async fn write<S>(&self, sink: &mut S, message: Message) -> bool
    where
        S: futures_util::Sink<Message, Error = axum::Error> + Unpin,
    {
        match timeout(self.timing.write, sink.send(message)).await {
            Ok(Ok(())) => true,
            Ok(Err(error)) => {
                tracing::debug!(%error, "Realtime write failed");
                false
            }
            Err(error) => {
                tracing::debug!(%error, "Realtime write failed");
                false
            }
        }
    }
}

async fn finish(sink: SplitSink<WebSocket, Message>, stream: SplitStream<WebSocket>) {
    if let Ok(mut socket) = sink.reunite(stream) {
        drain(&mut socket).await;
    }
}

fn inbound_frame(text: &str) -> Option<(String, Option<Box<RawValue>>)> {
    let fields = serde_json::from_str::<Option<HashMap<String, Box<RawValue>>>>(text).ok()?;
    let mut kind = String::new();
    let mut data = None;
    for (name, value) in fields.unwrap_or_default() {
        match name.to_lowercase().as_str() {
            "type" => {
                kind = serde_json::from_str::<Option<String>>(value.get())
                    .ok()?
                    .unwrap_or_default();
            }
            "data" => data = Some(value),
            _ => {}
        }
    }
    Some((kind, data))
}
