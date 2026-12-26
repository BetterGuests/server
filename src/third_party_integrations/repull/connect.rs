use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use chrono::{TimeDelta, Utc};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::time::Instant;
use uuid::Uuid;

use super::client::{DOLLARS, FoundPlaces};
use super::service::stops_every_place;
use super::{ConnectionRecord, Error, Link, Place, Syncer};
use crate::third_party_integrations::pms::{
    HostState, ImportService, Outcome, ProviderName, State as Arrival, safe_web_address,
};
use crate::web::{self, MaybeUser};

const LONGEST_REQUEST_BYTES: usize = 32 << 10;
const MOST_PLACES: usize = 100;
const LONGEST_IMPORT_WAIT: Duration = Duration::from_secs(20);
const CHECK_IMPORT_EVERY: Duration = Duration::from_secs(4);
const STATE_LIFETIME: TimeDelta = TimeDelta::hours(1);
const STATE_LABEL: &[u8] = b"better-guests repull connect";
const STATE_PURPOSE: &str = "repull-connect";
const CONNECTED: &str = "connected";
const NOT_IN_DOLLARS: &str = "Only places priced in US dollars can come in for now";
const UNREADABLE: &str = "We could not read this place, try again";
const SYSTEMS: [System; 2] = [
    System {
        provider: ProviderName::HOSPITABLE,
        name: "Hospitable",
    },
    System {
        provider: ProviderName::GUESTY,
        name: "Guesty",
    },
];

struct System {
    provider: ProviderName,
    name: &'static str,
}

pub struct ConnectService {
    link: Arc<Link>,
    syncer: Arc<Syncer>,
    drafts: Arc<ImportService>,
    states: HostState,
    web_url: String,
    longest_wait: Duration,
    check_every: Duration,
}

pub struct BroughtIn {
    pub results: Vec<Outcome>,
    pub webhook_url: Option<String>,
    pub importing: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StartRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    provider: String,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConnectReturn {
    #[serde(deserialize_with = "web::null_as_default")]
    pub provider: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub status: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub connection_id: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub state: String,
}

fn system_named(provider: &str) -> Result<System, Error> {
    SYSTEMS
        .into_iter()
        .find(|system| system.provider.as_str() == provider)
        .ok_or(Error::UnknownSystem)
}

fn outcome_for(place: &Place, state: Arrival, message: &str) -> Outcome {
    Outcome {
        id: place.id.to_string(),
        title: place.name.clone(),
        state,
        message: message.to_owned(),
        ..Outcome::default()
    }
}

impl ConnectService {
    pub fn new(
        link: Arc<Link>,
        syncer: Arc<Syncer>,
        drafts: Arc<ImportService>,
        web_url: &str,
    ) -> Option<Self> {
        let web_url = web_url.trim().trim_end_matches('/');
        if !safe_web_address(web_url) {
            tracing::error!(
                "Connecting through Repull is off: APP_WEB_URL must be an https address, or localhost"
            );
            return None;
        }
        Some(Self {
            states: HostState::new(
                link.settings.api_key.expose(),
                STATE_LABEL,
                STATE_PURPOSE,
                STATE_LIFETIME,
            ),
            link,
            syncer,
            drafts,
            web_url: web_url.to_owned(),
            longest_wait: LONGEST_IMPORT_WAIT,
            check_every: CHECK_IMPORT_EVERY,
        })
    }

    pub fn with_import_wait(mut self, longest: Duration, every: Duration) -> Self {
        self.longest_wait = longest;
        self.check_every = every;
        self
    }

    pub fn providers_for(&self, host_id: Uuid) -> Vec<ProviderName> {
        if !self.link.settings.on_for(host_id) {
            return Vec::new();
        }
        SYSTEMS.into_iter().map(|system| system.provider).collect()
    }

    pub async fn start(&self, host_id: Uuid, provider: &str) -> Result<String, Error> {
        let system = self.system_for(host_id, provider)?;
        let state = self
            .states
            .issue(host_id, &system.provider, Utc::now())
            .map_err(Error::Drafts)?;
        let provider = system.provider.as_str();
        let return_url = format!("{}/hosting/connect/{provider}", self.web_url);
        self.link
            .client
            .open_hosted_connect(provider, &return_url, &state)
            .await
    }

    pub async fn finish(
        &self,
        host_id: Uuid,
        returned: &ConnectReturn,
    ) -> Result<BroughtIn, Error> {
        let system = self.system_for(host_id, &returned.provider)?;
        let started_at = self
            .states
            .issued_at(host_id, &system.provider, &returned.state, Utc::now())
            .ok_or(Error::ConnectExpired)?;
        if returned.status != CONNECTED {
            return Err(Error::NotConnected);
        }
        let connection = self
            .link
            .client
            .connection_record(&returned.connection_id)
            .await?
            .filter(|connection| connection.provider == system.provider.as_str())
            .ok_or(Error::NotThisSignIn)?;
        let linked: HashSet<i64> = self
            .link
            .store
            .linked_places(host_id)
            .await?
            .into_iter()
            .collect();
        let made_now = connection
            .created_at
            .is_some_and(|created_at| created_at >= started_at);
        if !made_now && !self.is_already_theirs(&connection, &linked).await? {
            return Err(Error::NotThisSignIn);
        }
        self.bring_in(host_id, &system, connection, &linked).await
    }

    fn system_for(&self, host_id: Uuid, provider: &str) -> Result<System, Error> {
        if !self.link.settings.on_for(host_id) {
            return Err(Error::HostNotOn);
        }
        system_named(provider)
    }

    async fn is_already_theirs(
        &self,
        connection: &ConnectionRecord,
        linked: &HashSet<i64>,
    ) -> Result<bool, Error> {
        if linked.is_empty() {
            return Ok(false);
        }
        let found = self
            .link
            .client
            .connection_places(&connection.handle)
            .await?;
        Ok(found.places.iter().any(|place| linked.contains(&place.id)))
    }

    async fn bring_in(
        &self,
        host_id: Uuid,
        system: &System,
        connection: ConnectionRecord,
        linked: &HashSet<i64>,
    ) -> Result<BroughtIn, Error> {
        let client = &self.link.client;
        client.import_listings(&connection.handle).await?;
        let found = self.places_of(&connection.handle).await?;
        let places: Vec<&Place> = found.places.iter().take(MOST_PLACES).collect();
        let mut settled: HashMap<i64, Outcome> = HashMap::new();
        let mut properties = Vec::new();
        for place in &places {
            if linked.contains(&place.id) {
                settled.insert(place.id, outcome_for(place, Arrival::AlreadyAdded, ""));
                continue;
            }
            if place.currency != DOLLARS {
                settled.insert(
                    place.id,
                    outcome_for(place, Arrival::Failed, NOT_IN_DOLLARS),
                );
                continue;
            }
            match client.place_sheet(place.id).await {
                Ok(property) => properties.push(property),
                Err(error) if stops_every_place(&error) => return Err(error),
                Err(error) => {
                    tracing::warn!(place_id = place.id, %error, "Read a place from Repull");
                    settled.insert(place.id, outcome_for(place, Arrival::Failed, UNREADABLE));
                }
            }
        }
        let drafted = self
            .drafts
            .import_all(host_id, &system.provider, properties)
            .await
            .map_err(Error::Drafts)?;
        for mut outcome in drafted {
            let Ok(place_id) = outcome.id.parse::<i64>() else {
                continue;
            };
            if let (Arrival::Imported, Some(listing_id)) = (outcome.state, outcome.listing_id)
                && !self.link_draft(host_id, listing_id, place_id).await
            {
                outcome.message = format!(
                    "Saved as a draft, but it is not linked to {} yet",
                    system.name
                );
            }
            settled.insert(place_id, outcome);
        }
        Ok(BroughtIn {
            results: places
                .iter()
                .filter_map(|place| settled.remove(&place.id))
                .collect(),
            webhook_url: connection.webhook_url,
            importing: found.importing,
        })
    }

    async fn places_of(&self, connection_id: &str) -> Result<FoundPlaces, Error> {
        let started = Instant::now();
        loop {
            let found = self.link.client.connection_places(connection_id).await?;
            if !found.importing || started.elapsed() + self.check_every > self.longest_wait {
                return Ok(found);
            }
            tokio::time::sleep(self.check_every).await;
        }
    }

    async fn link_draft(&self, host_id: Uuid, listing_id: Uuid, place_id: i64) -> bool {
        let Err(error) = self.syncer.link_place(host_id, listing_id, place_id).await else {
            return true;
        };
        let stored = self.link.store.place_of(listing_id).await;
        if matches!(stored, Ok(Some(found)) if found.place_id == place_id) {
            tracing::warn!(%listing_id, %error, "Bring in the calendar of a new Repull place");
            return true;
        }
        tracing::error!(%listing_id, %error, "Link an imported place to Repull");
        false
    }
}

fn refused(error: &Error) -> Response {
    let (status, message) = match error {
        Error::UnknownSystem => (
            StatusCode::BAD_REQUEST,
            "we cannot connect that property system yet",
        ),
        Error::HostNotOn => (
            StatusCode::FORBIDDEN,
            "connecting this way is not on for your account yet",
        ),
        Error::NotConnected | Error::ConnectExpired | Error::NotThisSignIn => (
            StatusCode::CONFLICT,
            "the sign in did not finish, connect again to continue",
        ),
        Error::RateLimited { .. } => (
            StatusCode::SERVICE_UNAVAILABLE,
            "your property system is asking us to slow down, try again in a few minutes",
        ),
        Error::Database { .. } | Error::Drafts(_) | Error::Prices(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not import your places",
        ),
        _ => (
            StatusCode::BAD_GATEWAY,
            "we could not reach your property system, try again",
        ),
    };
    tracing::warn!(%error, "Connect a property system through Repull");
    web::error(status, message)
}

async fn request_from<T: DeserializeOwned + Default>(
    user: Option<Uuid>,
    body: Body,
) -> Result<(Uuid, T), Response> {
    let host_id =
        user.ok_or_else(|| web::error(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED))?;
    web::read_body(body, LONGEST_REQUEST_BYTES)
        .await
        .and_then(|bytes| web::decode(&bytes))
        .map(|request| (host_id, request))
        .ok_or_else(|| web::error(StatusCode::BAD_REQUEST, "invalid JSON request"))
}

pub async fn connect_providers(
    State(api): State<Arc<ConnectService>>,
    MaybeUser(user): MaybeUser,
) -> Response {
    let Some(host_id) = user else {
        return web::error(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    web::json(
        StatusCode::OK,
        &json!({ "providers": api.providers_for(host_id) }),
    )
}

pub async fn start_connect(
    State(api): State<Arc<ConnectService>>,
    MaybeUser(user): MaybeUser,
    body: Body,
) -> Response {
    let (host_id, request) = match request_from::<StartRequest>(user, body).await {
        Ok(asked) => asked,
        Err(response) => return response,
    };
    match api.start(host_id, &request.provider).await {
        Ok(url) => web::json(StatusCode::OK, &json!({ "url": url })),
        Err(error) => refused(&error),
    }
}

pub async fn finish_connect(
    State(api): State<Arc<ConnectService>>,
    MaybeUser(user): MaybeUser,
    body: Body,
) -> Response {
    let (host_id, returned) = match request_from::<ConnectReturn>(user, body).await {
        Ok(asked) => asked,
        Err(response) => return response,
    };
    match api.finish(host_id, &returned).await {
        Ok(brought) => web::json(
            StatusCode::OK,
            &json!({
                "results": brought.results,
                "webhook_url": brought.webhook_url,
                "importing": brought.importing,
            }),
        ),
        Err(error) => refused(&error),
    }
}
