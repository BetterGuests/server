use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio::time::Instant;
use url::Url;

use super::{Config, Error, Message, address};

const RESEND_ENDPOINT: &str = "https://api.resend.com/emails";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MIN_SEND_SPACING: Duration = Duration::from_millis(600);
const MAX_ERROR_BODY_BYTES: usize = 2 << 10;
const IDEMPOTENCY_HEADER: &str = "Idempotency-Key";
const CONTENT_TYPE_JSON: &str = "application/json";
const API_USER_AGENT: &str = "betterguests-api";

#[derive(Serialize)]
struct Payload<'a> {
    from: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    headers: Option<BTreeMap<&'static str, String>>,
    #[serde(skip_serializing_if = "str::is_empty")]
    html: &'a str,
    subject: &'a str,
    text: &'a str,
    to: [&'a str; 1],
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Failure {
    #[serde(deserialize_with = "crate::web::null_as_default")]
    name: String,
}

pub struct ResendClient {
    config: Config,
    http: reqwest::Client,
    endpoint: String,
    spacing: Duration,
    last_sent: Mutex<Option<Instant>>,
}

pub fn config_from_env() -> Result<Option<Config>, Error> {
    config_from_lookup(|name| std::env::var(name).unwrap_or_default().trim().to_owned())
}

fn is_public_address(value: &str) -> bool {
    if !value.contains("://") {
        return false;
    }
    Url::parse(value).is_ok_and(|parsed| {
        parsed.host_str().is_some_and(|host| !host.is_empty())
            && (parsed.scheme() == "https" || parsed.host_str() == Some("localhost"))
    })
}

pub(super) fn config_from_lookup(lookup: impl Fn(&str) -> String) -> Result<Option<Config>, Error> {
    let config = Config {
        api_key: lookup("RESEND_API_KEY"),
        from: lookup("EMAIL_FROM"),
        web_url: lookup("APP_WEB_URL"),
        api_url: lookup("API_PUBLIC_URL"),
    };
    if config.api_key.is_empty() {
        return Ok(None);
    }
    if !address::is_valid(&config.from) {
        return Err(Error::InvalidFrom);
    }
    if !is_public_address(&config.web_url) {
        return Err(Error::InvalidWebUrl);
    }
    if !config.api_url.is_empty() && !is_public_address(&config.api_url) {
        return Err(Error::InvalidApiUrl);
    }
    Ok(Some(config))
}

impl ResendClient {
    pub fn new(config: Config) -> Self {
        Self::with_endpoint(config, RESEND_ENDPOINT)
    }

    pub fn with_endpoint(config: Config, endpoint: impl Into<String>) -> Self {
        Self {
            config,
            http: reqwest::Client::new(),
            endpoint: endpoint.into(),
            spacing: MIN_SEND_SPACING,
            last_sent: Mutex::new(None),
        }
    }

    pub async fn send(&self, message: &Message) -> Result<(), Error> {
        let headers = (!message.unsubscribe_url.is_empty()).then(|| {
            BTreeMap::from([
                ("List-Unsubscribe", format!("<{}>", message.unsubscribe_url)),
                (
                    "List-Unsubscribe-Post",
                    "List-Unsubscribe=One-Click".to_owned(),
                ),
            ])
        });
        let payload = Payload {
            from: &self.config.from,
            headers,
            html: &message.html,
            subject: &message.subject,
            text: &message.text,
            to: [&message.to],
        };
        let body = serde_json::to_vec(&payload).unwrap_or_default();
        self.pace().await;
        let mut response = self
            .http
            .post(&self.endpoint)
            .timeout(REQUEST_TIMEOUT)
            .header(AUTHORIZATION, format!("Bearer {}", self.config.api_key))
            .header(CONTENT_TYPE, CONTENT_TYPE_JSON)
            .header(USER_AGENT, API_USER_AGENT)
            .header(IDEMPOTENCY_HEADER, &message.idempotency_key)
            .body(body)
            .send()
            .await?;
        let status = response.status().as_u16();
        if status < 300 {
            return Ok(());
        }
        let mut failure_body = Vec::new();
        while failure_body.len() < MAX_ERROR_BODY_BYTES {
            let Ok(Some(chunk)) = response.chunk().await else {
                break;
            };
            failure_body.extend_from_slice(&chunk);
        }
        failure_body.truncate(MAX_ERROR_BODY_BYTES);
        let failure = serde_json::Deserializer::from_slice(&failure_body)
            .into_iter::<Failure>()
            .next()
            .and_then(Result::ok)
            .unwrap_or_default();
        Err(Error::Rejected {
            status,
            name: failure.name,
        })
    }

    async fn pace(&self) {
        let mut last_sent = self.last_sent.lock().await;
        if let Some(previous) = *last_sent {
            tokio::time::sleep_until(previous + self.spacing).await;
        }
        *last_sent = Some(Instant::now());
    }
}
