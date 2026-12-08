use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    Draft, Error, Inbox, MessageService, OpenTarget, Opener, Reaction, Sender, Summary,
    TypingUpdate, Typist,
};
use crate::auth::BoxError;
use crate::contact_info;
use crate::realtime::Receiver;
use crate::web::{self, CurrentUser};

const MAX_REQUEST_BYTES: usize = 1 << 16;
const STAY_STILL_OPEN: &str = "You can delete this conversation once the stay is over.";

static RFC3339: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([0-9]{4}-[0-9]{2}-[0-9]{2}T)([0-9]{1,2})(:[0-5][0-9]:[0-5][0-9])(?:[.,]([0-9]+))?(Z|[+\-][0-9]{2}:[0-9]{2})$")
        .expect("timestamp pattern")
});

pub struct MessageApi {
    inbox: Arc<dyn Inbox>,
    opener: Arc<dyn Opener>,
    sender: Arc<dyn Sender>,
}

impl MessageApi {
    pub fn new(inbox: Arc<dyn Inbox>, opener: Arc<dyn Opener>, sender: Arc<dyn Sender>) -> Self {
        Self {
            inbox,
            opener,
            sender,
        }
    }

    pub fn from_service(service: Arc<MessageService>) -> Self {
        Self::new(service.clone(), service.clone(), service)
    }
}

type Api = State<Arc<MessageApi>>;

#[derive(Serialize)]
struct ConversationList {
    conversations: Vec<Summary>,
}

#[derive(Serialize)]
struct ReactionList {
    reactions: Vec<Reaction>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct OpenRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    booking_id: Uuid,
    #[serde(deserialize_with = "web::null_as_default")]
    listing_id: Uuid,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SendRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    id: Uuid,
    #[serde(deserialize_with = "web::null_as_default")]
    body: String,
    #[serde(deserialize_with = "web::null_as_default")]
    reply_to_id: Uuid,
    #[serde(deserialize_with = "web::null_as_default")]
    image_key: String,
    #[serde(deserialize_with = "web::null_as_default")]
    sticker: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ImageUploadRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    content_type: String,
    #[serde(deserialize_with = "web::null_as_default")]
    size_bytes: i64,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PinRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    pinned: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ReactRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    emoji: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct TypingFrame {
    #[serde(deserialize_with = "web::null_as_default")]
    conversation_id: Uuid,
    #[serde(deserialize_with = "web::null_as_default")]
    draft: String,
    #[serde(deserialize_with = "web::null_as_default")]
    idle: bool,
}

pub struct TypingReceiver {
    typist: Arc<dyn Typist>,
}

impl TypingReceiver {
    pub fn new(typist: Arc<dyn Typist>) -> Self {
        Self { typist }
    }
}

#[async_trait]
impl Receiver for TypingReceiver {
    async fn receive(&self, user_id: Uuid, data: &str) -> Result<(), BoxError> {
        let frame = web::decode::<TypingFrame>(data.as_bytes())
            .filter(|frame| !frame.conversation_id.is_nil())
            .ok_or_else(|| {
                Error::InvalidConversation("typing frames need a conversation_id".to_owned())
            })?;
        let update = TypingUpdate {
            draft: frame.draft,
            idle: frame.idle,
        };
        self.typist
            .typing(user_id, frame.conversation_id, update)
            .await?;
        Ok(())
    }
}

fn refuse(status: StatusCode, message: &str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        web::encode(&serde_json::json!({ "error": message })),
    )
        .into_response()
}

fn service_error(operation: &'static str, error: Error) -> Response {
    match error {
        Error::ConversationNotFound => refuse(StatusCode::NOT_FOUND, "conversation not found"),
        Error::MessageNotFound => refuse(StatusCode::NOT_FOUND, "message not found"),
        Error::ContactDetails => refuse(StatusCode::UNPROCESSABLE_ENTITY, contact_info::NOTICE),
        Error::ImageRefused(reason) => refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("We could not send that photo: {reason}."),
        ),
        Error::ImagesOff => refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Photos are not available right now.",
        ),
        Error::ImageStorage(source) => {
            tracing::error!(error = %source, "{operation}");
            refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                "We could not check that photo. Try again.",
            )
        }
        Error::StayStillOpen => refuse(StatusCode::CONFLICT, STAY_STILL_OPEN),
        Error::InvalidConversation(_) | Error::InvalidMessage(_) | Error::InvalidReaction(_) => {
            refuse(StatusCode::BAD_REQUEST, &error.to_string())
        }
        Error::PrivateBodies(_) | Error::Database { .. } => {
            tracing::error!(%error, "{operation}");
            refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not complete the request",
            )
        }
    }
}

fn identify(path_value: &str, name: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(path_value)
        .map_err(|_| refuse(StatusCode::BAD_REQUEST, &format!("{name} must be a UUID")))
}

fn conversation(path_value: &str) -> Result<Uuid, Response> {
    identify(path_value, "conversation_id")
}

fn conversation_and_message(
    (conversation_id, message_id): &(String, String),
) -> Result<(Uuid, Uuid), Response> {
    Ok((
        conversation(conversation_id)?,
        identify(message_id, "message_id")?,
    ))
}

async fn request_body<T: DeserializeOwned + Default>(body: Body) -> Result<T, Response> {
    let invalid = || refuse(StatusCode::BAD_REQUEST, "invalid JSON request");
    let bytes = web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .ok_or_else(invalid)?;
    let (request, rest) = web::decode_first(&bytes).ok_or_else(invalid)?;
    if !rest.is_empty() {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        ));
    }
    Ok(request)
}

fn escapes_are_valid(pair: &str) -> bool {
    let mut bytes = pair.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%'
            && !(bytes.next().is_some_and(|high| high.is_ascii_hexdigit())
                && bytes.next().is_some_and(|low| low.is_ascii_hexdigit()))
        {
            return false;
        }
    }
    true
}

pub(crate) fn query_values(query: &str, wanted: &str) -> Vec<String> {
    query
        .split('&')
        .filter(|pair| !pair.contains(';') && escapes_are_valid(pair))
        .filter_map(|pair| url::form_urlencoded::parse(pair.as_bytes()).next())
        .filter(|(name, _)| name == wanted)
        .map(|(_, value)| value.into_owned())
        .collect()
}

fn timestamp(raw: &str) -> Option<DateTime<Utc>> {
    let parts = RFC3339.captures(raw)?;
    let fraction = parts
        .get(4)
        .map_or(String::new(), |digits| format!(".{:.9}", digits.as_str()));
    let normalized = format!(
        "{}{:0>2}{}{fraction}{}",
        &parts[1], &parts[2], &parts[3], &parts[5]
    );
    DateTime::parse_from_rfc3339(&normalized)
        .ok()
        .map(|parsed| parsed.with_timezone(&Utc))
}

fn page_params(query: &str) -> Result<(Option<DateTime<Utc>>, i64), Response> {
    let first = |name| {
        query_values(query, name)
            .into_iter()
            .next()
            .filter(|value| !value.is_empty())
    };
    let before = match first("before") {
        Some(raw) => Some(timestamp(&raw).ok_or_else(|| {
            refuse(
                StatusCode::BAD_REQUEST,
                "before must be an RFC 3339 timestamp",
            )
        })?),
        None => None,
    };
    let limit = match first("limit") {
        Some(raw) => raw
            .parse::<i64>()
            .ok()
            .filter(|limit| *limit >= 1)
            .ok_or_else(|| refuse(StatusCode::BAD_REQUEST, "limit must be a positive integer"))?,
        None => 0,
    };
    Ok((before, limit))
}

pub async fn list_conversations(State(api): Api, CurrentUser(actor_id): CurrentUser) -> Response {
    match api.inbox.list(actor_id).await {
        Ok(conversations) => web::json(StatusCode::OK, &ConversationList { conversations }),
        Err(error) => service_error("List conversations", error),
    }
}

pub async fn open_conversation(
    State(api): Api,
    CurrentUser(actor_id): CurrentUser,
    body: Body,
) -> Response {
    let request: OpenRequest = match request_body(body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let target = OpenTarget {
        booking_id: request.booking_id,
        listing_id: request.listing_id,
    };
    match api.opener.open(actor_id, target).await {
        Ok(summary) => web::json(StatusCode::OK, &summary),
        Err(error) => service_error("Open conversation", error),
    }
}

pub async fn get_conversation(
    State(api): Api,
    CurrentUser(actor_id): CurrentUser,
    Path(conversation_id): Path<String>,
) -> Response {
    let conversation_id = match conversation(&conversation_id) {
        Ok(conversation_id) => conversation_id,
        Err(response) => return response,
    };
    match api.inbox.get(actor_id, conversation_id).await {
        Ok(summary) => web::json(StatusCode::OK, &summary),
        Err(error) => service_error("Get conversation", error),
    }
}

pub async fn list_messages(
    State(api): Api,
    CurrentUser(actor_id): CurrentUser,
    Path(conversation_id): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let conversation_id = match conversation(&conversation_id) {
        Ok(conversation_id) => conversation_id,
        Err(response) => return response,
    };
    let (before, limit) = match page_params(query.as_deref().unwrap_or_default()) {
        Ok(page) => page,
        Err(response) => return response,
    };
    match api
        .inbox
        .messages(actor_id, conversation_id, before, limit)
        .await
    {
        Ok(page) => web::json(StatusCode::OK, &page),
        Err(error) => service_error("List messages", error),
    }
}

pub async fn send_message(
    State(api): Api,
    CurrentUser(actor_id): CurrentUser,
    Path(conversation_id): Path<String>,
    body: Body,
) -> Response {
    let conversation_id = match conversation(&conversation_id) {
        Ok(conversation_id) => conversation_id,
        Err(response) => return response,
    };
    let request: SendRequest = match request_body(body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let draft = Draft {
        id: request.id,
        body: request.body,
        reply_to_id: request.reply_to_id,
        image_key: request.image_key,
        sticker: request.sticker,
    };
    match api.sender.send(actor_id, conversation_id, draft).await {
        Ok(message) => web::json(StatusCode::CREATED, &message),
        Err(error) => service_error("Send message", error),
    }
}

pub async fn request_image_upload(
    State(api): Api,
    CurrentUser(actor_id): CurrentUser,
    Path(conversation_id): Path<String>,
    body: Body,
) -> Response {
    let conversation_id = match conversation(&conversation_id) {
        Ok(conversation_id) => conversation_id,
        Err(response) => return response,
    };
    let request: ImageUploadRequest = match request_body(body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    match api
        .sender
        .image_upload(
            actor_id,
            conversation_id,
            &request.content_type,
            request.size_bytes,
        )
        .await
    {
        Ok(upload) => web::json(StatusCode::CREATED, &upload),
        Err(error) => service_error("Start chat photo upload", error),
    }
}

pub async fn delete_message(
    State(api): Api,
    CurrentUser(actor_id): CurrentUser,
    Path(path): Path<(String, String)>,
) -> Response {
    let (conversation_id, message_id) = match conversation_and_message(&path) {
        Ok(ids) => ids,
        Err(response) => return response,
    };
    match api
        .sender
        .delete(actor_id, conversation_id, message_id)
        .await
    {
        Ok(()) => web::no_content(),
        Err(error) => service_error("Delete message", error),
    }
}

pub async fn react_to_message(
    State(api): Api,
    CurrentUser(actor_id): CurrentUser,
    Path(path): Path<(String, String)>,
    body: Body,
) -> Response {
    let (conversation_id, message_id) = match conversation_and_message(&path) {
        Ok(ids) => ids,
        Err(response) => return response,
    };
    let request: ReactRequest = match request_body(body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    match api
        .sender
        .react(actor_id, conversation_id, message_id, &request.emoji)
        .await
    {
        Ok(reactions) => web::json(StatusCode::OK, &ReactionList { reactions }),
        Err(error) => service_error("React to message", error),
    }
}

pub async fn typing(
    State(api): Api,
    CurrentUser(actor_id): CurrentUser,
    Path(conversation_id): Path<String>,
) -> Response {
    let conversation_id = match conversation(&conversation_id) {
        Ok(conversation_id) => conversation_id,
        Err(response) => return response,
    };
    match api
        .sender
        .typing(actor_id, conversation_id, TypingUpdate::default())
        .await
    {
        Ok(()) => web::no_content(),
        Err(error) => service_error("Typing", error),
    }
}

pub async fn mark_read(
    State(api): Api,
    CurrentUser(actor_id): CurrentUser,
    Path(conversation_id): Path<String>,
) -> Response {
    let conversation_id = match conversation(&conversation_id) {
        Ok(conversation_id) => conversation_id,
        Err(response) => return response,
    };
    match api.inbox.mark_read(actor_id, conversation_id).await {
        Ok(()) => web::no_content(),
        Err(error) => service_error("Mark conversation read", error),
    }
}

pub async fn delete_conversation(
    State(api): Api,
    CurrentUser(actor_id): CurrentUser,
    Path(conversation_id): Path<String>,
) -> Response {
    let conversation_id = match conversation(&conversation_id) {
        Ok(conversation_id) => conversation_id,
        Err(response) => return response,
    };
    match api.inbox.hide(actor_id, conversation_id).await {
        Ok(()) => web::no_content(),
        Err(error) => service_error("Delete conversation", error),
    }
}

pub async fn pin_conversation(
    State(api): Api,
    CurrentUser(actor_id): CurrentUser,
    Path(conversation_id): Path<String>,
    body: Body,
) -> Response {
    let conversation_id = match conversation(&conversation_id) {
        Ok(conversation_id) => conversation_id,
        Err(response) => return response,
    };
    let request: PinRequest = match request_body(body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    match api
        .inbox
        .set_pinned(actor_id, conversation_id, request.pinned)
        .await
    {
        Ok(()) => web::no_content(),
        Err(error) => service_error("Pin conversation", error),
    }
}
