use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::de::DeserializeOwned;
use uuid::Uuid;

use super::{
    CATEGORY_MESSAGES, CATEGORY_PICKS, CATEGORY_REMINDERS, EmailPreferences, Error, InboxReader,
    Interest, PreferenceManager, UNSUBSCRIBE_PATH, Unsubscriber,
};
use crate::web::{self, MaybeUser};

const MAX_BODY_BYTES: usize = 1 << 10;
const DEAD_LINK_PAGE: &str =
    "<h1>This link does not work.</h1><p>Open the newest email and try again.</p>";
const PAGE_HEAD: &str = "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Better Guests email</title><body>";
const SOMETHING_WRONG: &str = "something went wrong with notifications";

#[derive(Default)]
pub struct NotificationApi {
    inbox: Option<Arc<dyn InboxReader>>,
    unsubscriber: Option<Arc<dyn Unsubscriber>>,
    preferences: Option<Arc<dyn PreferenceManager>>,
}

impl NotificationApi {
    pub fn new(inbox: Arc<dyn InboxReader>) -> Self {
        Self {
            inbox: Some(inbox),
            ..Self::default()
        }
    }

    pub fn with_unsubscriber(mut self, unsubscriber: Arc<dyn Unsubscriber>) -> Self {
        self.unsubscriber = Some(unsubscriber);
        self
    }

    pub fn with_preferences(mut self, preferences: Arc<dyn PreferenceManager>) -> Self {
        self.preferences = Some(preferences);
        self
    }
}

type Api = State<Arc<NotificationApi>>;

fn message(status: StatusCode, message: &str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        web::encode(&serde_json::json!({ "error": message })),
    )
        .into_response()
}

fn unauthenticated() -> Response {
    message(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED)
}

fn unavailable() -> Response {
    message(StatusCode::INTERNAL_SERVER_ERROR, SOMETHING_WRONG)
}

fn failed(error: Error) -> Response {
    match error {
        Error::InvalidInterest => message(StatusCode::BAD_REQUEST, &error.to_string()),
        Error::NotificationNotFound => message(StatusCode::NOT_FOUND, &error.to_string()),
        _ => {
            tracing::error!(%error, "Notification request");
            unavailable()
        }
    }
}

async fn decoded<T: DeserializeOwned + Default>(body: Body) -> Result<T, Response> {
    web::read_body(body, MAX_BODY_BYTES)
        .await
        .and_then(|bytes| web::decode(&bytes))
        .ok_or_else(|| message(StatusCode::BAD_REQUEST, "invalid request body"))
}

pub async fn email_preferences(State(api): Api, MaybeUser(user): MaybeUser) -> Response {
    let Some(actor_id) = user else {
        return unauthenticated();
    };
    let Some(preferences) = &api.preferences else {
        return unavailable();
    };
    match preferences.preferences(actor_id).await {
        Ok(found) => web::json(StatusCode::OK, &found),
        Err(error) => failed(error),
    }
}

pub async fn save_email_preferences(
    State(api): Api,
    MaybeUser(user): MaybeUser,
    body: Body,
) -> Response {
    let Some(actor_id) = user else {
        return unauthenticated();
    };
    let wanted: EmailPreferences = match decoded(body).await {
        Ok(wanted) => wanted,
        Err(response) => return response,
    };
    let Some(preferences) = &api.preferences else {
        return unavailable();
    };
    match preferences.save_preferences(actor_id, wanted).await {
        Ok(()) => web::no_content(),
        Err(error) => failed(error),
    }
}

pub async fn record_interest(State(api): Api, MaybeUser(user): MaybeUser, body: Body) -> Response {
    let Some(actor_id) = user else {
        return unauthenticated();
    };
    let interest: Interest = match decoded(body).await {
        Ok(interest) => interest,
        Err(response) => return response,
    };
    let Some(preferences) = &api.preferences else {
        return unavailable();
    };
    match preferences.record_interest(actor_id, interest).await {
        Ok(()) => web::no_content(),
        Err(error) => failed(error),
    }
}

pub async fn list_notifications(State(api): Api, MaybeUser(user): MaybeUser) -> Response {
    let Some(actor_id) = user else {
        return unauthenticated();
    };
    let Some(inbox) = &api.inbox else {
        return unavailable();
    };
    match inbox.list(actor_id).await {
        Ok(found) => web::json(StatusCode::OK, &found),
        Err(error) => failed(error),
    }
}

pub async fn mark_notification_read(
    State(api): Api,
    MaybeUser(user): MaybeUser,
    Path(notification_id): Path<String>,
) -> Response {
    let Some(actor_id) = user else {
        return unauthenticated();
    };
    let Ok(notification_id) = Uuid::parse_str(&notification_id) else {
        return failed(Error::NotificationNotFound);
    };
    let Some(inbox) = &api.inbox else {
        return unavailable();
    };
    match inbox.mark_read(actor_id, notification_id).await {
        Ok(()) => web::no_content(),
        Err(error) => failed(error),
    }
}

pub async fn mark_all_notifications_read(State(api): Api, MaybeUser(user): MaybeUser) -> Response {
    let Some(actor_id) = user else {
        return unauthenticated();
    };
    let Some(inbox) = &api.inbox else {
        return unavailable();
    };
    match inbox.mark_all_read(actor_id).await {
        Ok(()) => web::no_content(),
        Err(error) => failed(error),
    }
}

fn page(status: StatusCode, body: &str) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        format!("{PAGE_HEAD}{body}"),
    )
        .into_response()
}

fn unsubscribe_request(query: Option<&str>) -> Option<(Uuid, &'static str)> {
    let first = |name: &str| {
        url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default()
    };
    let token = Uuid::parse_str(&first("token"))
        .ok()
        .filter(|token| !token.is_nil())?;
    let wanted = first("category");
    let category = [CATEGORY_REMINDERS, CATEGORY_MESSAGES, CATEGORY_PICKS]
        .into_iter()
        .find(|known| *known == wanted)?;
    Some((token, category))
}

pub async fn unsubscribe_page(RawQuery(query): RawQuery) -> Response {
    let Some((token, category)) = unsubscribe_request(query.as_deref()) else {
        return page(StatusCode::NOT_FOUND, DEAD_LINK_PAGE);
    };
    let action = format!("{UNSUBSCRIBE_PATH}?category={category}&amp;token={token}");
    page(
        StatusCode::OK,
        &format!(
            "<h1>Stop these emails?</h1><p>You will still get emails about your bookings.</p><form method=\"post\" action=\"{action}\"><button>Unsubscribe</button></form>"
        ),
    )
}

pub async fn unsubscribe(State(api): Api, RawQuery(query): RawQuery) -> Response {
    let (Some((token, category)), Some(unsubscriber)) =
        (unsubscribe_request(query.as_deref()), &api.unsubscriber)
    else {
        return page(StatusCode::NOT_FOUND, DEAD_LINK_PAGE);
    };
    match unsubscriber.unsubscribe(token, category).await {
        Err(error) => {
            tracing::error!(%error, "Unsubscribe email");
            page(
                StatusCode::INTERNAL_SERVER_ERROR,
                "<h1>That did not work.</h1><p>Please try again.</p>",
            )
        }
        Ok(false) => page(StatusCode::NOT_FOUND, DEAD_LINK_PAGE),
        Ok(true) => page(
            StatusCode::OK,
            "<h1>You are unsubscribed.</h1><p>You will no longer get these emails.</p>",
        ),
    }
}
