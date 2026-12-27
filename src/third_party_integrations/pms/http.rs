use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;

use super::personal_tokens::PersonalTokens;
use super::{
    Answer, ConnectionBook, Credentials, Error, Importer, Pair, ProviderName, Selection, SignIns,
    Syncer,
};
use crate::listings::HostPms;
use crate::web::{self, MaybeUser};

const MAX_REQUEST_BYTES: usize = 32 << 10;

pub struct PmsApi {
    importer: Arc<dyn Importer>,
    sign_ins: Option<Arc<dyn SignIns>>,
    linked: Option<Arc<dyn HostPms>>,
    personal: Option<Arc<PersonalTokens>>,
    book: Option<Arc<dyn ConnectionBook>>,
    syncer: Option<Arc<dyn Syncer>>,
}

impl PmsApi {
    pub fn new(importer: Arc<dyn Importer>) -> Self {
        Self {
            importer,
            sign_ins: None,
            linked: None,
            personal: None,
            book: None,
            syncer: None,
        }
    }

    pub fn with_sign_ins(mut self, sign_ins: Arc<dyn SignIns>) -> Self {
        self.sign_ins = Some(sign_ins);
        self
    }

    pub fn with_personal_tokens(mut self, personal: Arc<PersonalTokens>) -> Self {
        self.personal = Some(personal);
        self
    }

    pub fn with_connection_check(mut self, checker: Arc<dyn HostPms>) -> Self {
        self.linked = Some(checker);
        self
    }

    pub fn with_connection_book(mut self, book: Arc<dyn ConnectionBook>) -> Self {
        self.book = Some(book);
        self
    }

    pub fn with_sync(mut self, syncer: Arc<dyn Syncer>) -> Self {
        self.syncer = Some(syncer);
        self
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SyncRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    provider: ProviderName,
    #[serde(deserialize_with = "web::null_as_default")]
    account: String,
    #[serde(deserialize_with = "web::null_as_default")]
    secret: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pairs: Vec<Pair>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AuthorizeRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    provider: ProviderName,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SignInRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    provider: ProviderName,
    #[serde(deserialize_with = "web::null_as_default")]
    code: String,
    #[serde(deserialize_with = "web::null_as_default")]
    state: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ConnectionRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    provider: ProviderName,
    #[serde(deserialize_with = "web::null_as_default")]
    account: String,
    #[serde(deserialize_with = "web::null_as_default")]
    secret: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ImportRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    provider: ProviderName,
    #[serde(deserialize_with = "web::null_as_default")]
    account: String,
    #[serde(deserialize_with = "web::null_as_default")]
    secret: String,
    #[serde(deserialize_with = "web::null_as_default")]
    property_ids: Vec<Option<String>>,
    #[serde(deserialize_with = "web::null_as_default")]
    answers: HashMap<String, Value>,
}

fn invalid_request() -> Response {
    web::error(StatusCode::BAD_REQUEST, "invalid JSON request")
}

async fn accept<T: DeserializeOwned + Default>(
    user: Option<Uuid>,
    body: Body,
) -> Result<(Uuid, T), Response> {
    let Some(host_id) = user else {
        return Err(web::error(
            StatusCode::UNAUTHORIZED,
            web::AUTHENTICATION_REQUIRED,
        ));
    };
    web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .and_then(|bytes| web::decode(&bytes))
        .map(|request| (host_id, request))
        .ok_or_else(invalid_request)
}

fn status_for(error: &Error) -> (StatusCode, Option<String>) {
    let status = match error.kind() {
        Error::UnknownProvider
        | Error::CredentialsRequired
        | Error::NothingSelected
        | Error::TooManySelected
        | Error::PairedTwice => StatusCode::BAD_REQUEST,
        Error::SignInExpired | Error::CredentialsRefused | Error::DirectBookingRefused => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        Error::DatesUnavailable | Error::AgainstRule(_) => StatusCode::CONFLICT,
        Error::ProviderBusy => StatusCode::SERVICE_UNAVAILABLE,
        Error::ProviderFailed(_) => StatusCode::BAD_GATEWAY,
        Error::Context(..) | Error::Other(_) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, None);
        }
    };
    let message = match error.kind() {
        Error::ProviderFailed(_) => Error::ProviderFailed(String::new()).to_string(),
        known => known.to_string(),
    };
    (status, Some(message))
}

fn refused(error: &Error) -> Response {
    let (status, message) = status_for(error);
    if status.is_server_error() {
        tracing::warn!(%error, "property system import");
    }
    web::error(
        status,
        message.as_deref().unwrap_or("could not import your places"),
    )
}

fn respond<T>(result: Result<T, Error>, body: impl FnOnce(T) -> Value) -> Response {
    match result {
        Ok(value) => web::json(StatusCode::OK, &body(value)),
        Err(error) => refused(&error),
    }
}

pub async fn providers(State(api): State<Arc<PmsApi>>, MaybeUser(user): MaybeUser) -> Response {
    let ready = api
        .sign_ins
        .as_ref()
        .map(|sign_ins| sign_ins.providers())
        .unwrap_or_default();
    let mut connected = false;
    if let (Some(host_id), Some(linked)) = (user, &api.linked) {
        match linked.connected(host_id).await {
            Ok(found) => connected = found,
            Err(error) => tracing::error!(%error, "Check property system connection"),
        }
    }
    let mut token_saved = false;
    if let (Some(host_id), Some(personal)) = (user, &api.personal) {
        match personal.holds(host_id, &ProviderName::HOSPITABLE).await {
            Ok(held) => token_saved = held,
            Err(error) => tracing::error!(%error, "Check personal access token"),
        }
    }
    let personal_token: Vec<ProviderName> = api
        .personal
        .iter()
        .flat_map(|personal| {
            [ProviderName::HOSPITABLE]
                .into_iter()
                .filter(|provider| personal.accepts(provider))
        })
        .collect();
    web::json(
        StatusCode::OK,
        &serde_json::json!({
            "sign_in": ready,
            "connected": connected,
            "personal_token": personal_token,
            "token_saved": if token_saved { personal_token.clone() } else { Vec::new() },
        }),
    )
}

pub async fn forget_token(
    State(api): State<Arc<PmsApi>>,
    MaybeUser(user): MaybeUser,
    Path(provider): Path<String>,
) -> Response {
    let Some(host_id) = user else {
        return web::error(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    let Some(personal) = &api.personal else {
        return refused(&Error::UnknownProvider);
    };
    match personal
        .forget(host_id, &ProviderName::from(provider.as_str()))
        .await
    {
        Ok(()) => web::no_content(),
        Err(error) => refused(&error),
    }
}

pub async fn authorize(
    State(api): State<Arc<PmsApi>>,
    MaybeUser(user): MaybeUser,
    body: Body,
) -> Response {
    let (host_id, request): (_, AuthorizeRequest) = match accept(user, body).await {
        Ok(accepted) => accepted,
        Err(response) => return response,
    };
    let Some(sign_ins) = &api.sign_ins else {
        return refused(&Error::UnknownProvider);
    };
    respond(
        sign_ins.start(host_id, &request.provider),
        |url| serde_json::json!({ "url": url }),
    )
}

pub async fn connect(
    State(api): State<Arc<PmsApi>>,
    MaybeUser(user): MaybeUser,
    body: Body,
) -> Response {
    let (host_id, request): (_, SignInRequest) = match accept(user, body).await {
        Ok(accepted) => accepted,
        Err(response) => return response,
    };
    let Some(sign_ins) = &api.sign_ins else {
        return refused(&Error::UnknownProvider);
    };
    let pass = sign_ins
        .finish(host_id, &request.provider, &request.code, &request.state)
        .await;
    respond(pass, |pass| serde_json::json!({ "pass": pass }))
}

pub async fn preview(
    State(api): State<Arc<PmsApi>>,
    MaybeUser(user): MaybeUser,
    body: Body,
) -> Response {
    let (host_id, request): (_, ConnectionRequest) = match accept(user, body).await {
        Ok(accepted) => accepted,
        Err(response) => return response,
    };
    let credentials = Credentials {
        account: request.account,
        secret: request.secret,
    };
    match api
        .importer
        .preview(host_id, &request.provider, &credentials)
        .await
    {
        Ok(candidates)
            if candidates
                .iter()
                .all(|candidate| candidate.draft.is_encodable()) =>
        {
            web::json(StatusCode::OK, &HashMap::from([("properties", candidates)]))
        }
        Ok(_) => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            "",
        )
            .into_response(),
        Err(error) => refused(&error),
    }
}

fn answers_from(raw: HashMap<String, Value>) -> Option<HashMap<String, Answer>> {
    raw.into_iter()
        .map(|(id, value)| match value {
            Value::Null => Some((id, Answer::default())),
            Value::Object(_) => serde_json::from_value(value)
                .ok()
                .map(|answer| (id, answer)),
            _ => None,
        })
        .collect()
}

pub async fn import_properties(
    State(api): State<Arc<PmsApi>>,
    MaybeUser(user): MaybeUser,
    body: Body,
) -> Response {
    let (host_id, request): (_, ImportRequest) = match accept(user, body).await {
        Ok(accepted) => accepted,
        Err(response) => return response,
    };
    let Some(answers) = answers_from(request.answers) else {
        return invalid_request();
    };
    let credentials = Credentials {
        account: request.account,
        secret: request.secret,
    };
    let selection = Selection {
        property_ids: request
            .property_ids
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect(),
        answers,
    };
    match api
        .importer
        .import(host_id, &request.provider, &credentials, &selection)
        .await
    {
        Ok(outcomes) => web::json(StatusCode::OK, &HashMap::from([("results", outcomes)])),
        Err(error) => refused(&error),
    }
}

pub async fn sync_preview(
    State(api): State<Arc<PmsApi>>,
    MaybeUser(user): MaybeUser,
    body: Body,
) -> Response {
    let (host_id, request): (_, ConnectionRequest) = match accept(user, body).await {
        Ok(accepted) => accepted,
        Err(response) => return response,
    };
    let Some(syncer) = &api.syncer else {
        return refused(&Error::UnknownProvider);
    };
    let credentials = Credentials {
        account: request.account,
        secret: request.secret,
    };
    let preview = syncer
        .sync_preview(host_id, &request.provider, &credentials)
        .await;
    respond(preview, |preview| serde_json::json!(preview))
}

pub async fn sync_places(
    State(api): State<Arc<PmsApi>>,
    MaybeUser(user): MaybeUser,
    body: Body,
) -> Response {
    let (host_id, request): (_, SyncRequest) = match accept(user, body).await {
        Ok(accepted) => accepted,
        Err(response) => return response,
    };
    let Some(syncer) = &api.syncer else {
        return refused(&Error::UnknownProvider);
    };
    let credentials = Credentials {
        account: request.account,
        secret: request.secret,
    };
    let results = syncer
        .sync(host_id, &request.provider, &credentials, &request.pairs)
        .await;
    respond(results, |results| serde_json::json!({ "results": results }))
}

pub async fn photo_progress(
    State(api): State<Arc<PmsApi>>,
    MaybeUser(user): MaybeUser,
) -> Response {
    let Some(host_id) = user else {
        return web::error(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    web::json(
        StatusCode::OK,
        &serde_json::json!({ "photos": api.importer.photo_progress(host_id) }),
    )
}

pub async fn connections(State(api): State<Arc<PmsApi>>, MaybeUser(user): MaybeUser) -> Response {
    let Some(host_id) = user else {
        return web::error(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    let Some(book) = &api.book else {
        return web::json(
            StatusCode::OK,
            &serde_json::json!({ "connections": Vec::<Value>::new() }),
        );
    };
    match book.list(host_id).await {
        Ok(found) => web::json(StatusCode::OK, &serde_json::json!({ "connections": found })),
        Err(error) => {
            tracing::error!(%error, "list property system connections");
            web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load your property systems",
            )
        }
    }
}

pub async fn disconnect(
    State(api): State<Arc<PmsApi>>,
    MaybeUser(user): MaybeUser,
    Path(provider): Path<String>,
) -> Response {
    let Some(host_id) = user else {
        return web::error(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    let provider = ProviderName::from(provider.as_str());
    if let Some(personal) = api.personal.as_ref().filter(|p| p.accepts(&provider))
        && let Err(error) = personal.forget(host_id, &provider).await
    {
        return refused(&error);
    }
    let Some(book) = &api.book else {
        return web::no_content();
    };
    match book.disconnect(host_id, &provider).await {
        Ok(()) => web::no_content(),
        Err(error) => {
            tracing::error!(%error, "disconnect property system");
            web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not disconnect that system",
            )
        }
    }
}
