use std::collections::BTreeMap;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio::time::Instant;
use url::Url;

use super::{Attachment, Config, Error, Letter, Message, ReceivedEmail, address};

const RESEND_ENDPOINT: &str = "https://api.resend.com/emails";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MIN_SEND_SPACING: Duration = Duration::from_millis(600);
const MAX_ERROR_BODY_BYTES: usize = 2 << 10;
const IDEMPOTENCY_HEADER: &str = "Idempotency-Key";
const CONTENT_TYPE_JSON: &str = "application/json";
const MAX_RECEIVED_BYTES: usize = 20 << 20;
const UNNAMED_FILE: &str = "attachment";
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

#[derive(Serialize)]
struct LetterPayload<'a> {
    from: &'a str,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    headers: &'a BTreeMap<String, String>,
    #[serde(skip_serializing_if = "str::is_empty")]
    html: &'a str,
    subject: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    text: &'a str,
    to: [&'a str; 1],
    #[serde(skip_serializing_if = "<[Attachment]>::is_empty")]
    attachments: &'a [Attachment],
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StoredFile {
    #[serde(deserialize_with = "crate::web::null_as_default")]
    filename: String,
    #[serde(deserialize_with = "crate::web::null_as_default")]
    content_id: String,
    #[serde(deserialize_with = "crate::web::null_as_default")]
    download_url: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct StoredFiles {
    data: Vec<StoredFile>,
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

fn is_public_address(value: &str) -> bool {
    if !value.contains("://") {
        return false;
    }
    Url::parse(value).is_ok_and(|parsed| {
        parsed.host_str().is_some_and(|host| !host.is_empty())
            && (parsed.scheme() == "https" || parsed.host_str() == Some("localhost"))
    })
}

pub fn config_from_lookup(lookup: impl Fn(&str) -> String) -> Result<Option<Config>, Error> {
    let setting = |name: &str| lookup(name).trim().to_owned();
    let config = Config {
        api_key: setting("RESEND_API_KEY"),
        from: setting("EMAIL_FROM"),
        web_url: setting("APP_WEB_URL"),
        api_url: setting("API_PUBLIC_URL"),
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

async fn refusal(mut response: reqwest::Response) -> Error {
    let status = response.status().as_u16();
    let mut body = Vec::new();
    while body.len() < MAX_ERROR_BODY_BYTES {
        let Ok(Some(chunk)) = response.chunk().await else {
            break;
        };
        body.extend_from_slice(&chunk);
    }
    body.truncate(MAX_ERROR_BODY_BYTES);
    let failure = serde_json::Deserializer::from_slice(&body)
        .into_iter::<Failure>()
        .next()
        .and_then(Result::ok)
        .unwrap_or_default();
    Error::Rejected {
        status,
        name: failure.name,
    }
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
        self.post(&payload, &message.idempotency_key).await
    }

    pub async fn send_letter(&self, letter: &Letter) -> Result<(), Error> {
        let payload = LetterPayload {
            from: &letter.from,
            headers: &letter.headers,
            html: &letter.html,
            subject: &letter.subject,
            text: &letter.text,
            to: [&letter.to],
            attachments: &letter.attachments,
        };
        self.post(&payload, &letter.idempotency_key).await
    }

    pub async fn received(&self, email_id: &str) -> Result<ReceivedEmail, Error> {
        let mut address = self.received_address(email_id)?;
        address.query_pairs_mut().append_pair("html_format", "cid");
        self.read(address).await
    }

    pub async fn received_files(&self, email_id: &str) -> Result<Vec<Attachment>, Error> {
        let mut address = self.received_address(email_id)?;
        address
            .path_segments_mut()
            .map_err(|()| Error::Unreadable)?
            .push("attachments");
        let files: StoredFiles = self.read(address).await?;
        Ok(files
            .data
            .into_iter()
            .filter(|file| !file.download_url.is_empty())
            .map(|file| Attachment {
                filename: if file.filename.is_empty() {
                    UNNAMED_FILE.to_owned()
                } else {
                    file.filename
                },
                path: file.download_url,
                content_id: Some(file.content_id.trim_matches(['<', '>']).to_owned())
                    .filter(|id| !id.is_empty()),
            })
            .collect())
    }

    fn received_address(&self, email_id: &str) -> Result<Url, Error> {
        let mut address = Url::parse(&self.endpoint).map_err(|_| Error::Unreadable)?;
        address
            .path_segments_mut()
            .map_err(|()| Error::Unreadable)?
            .extend(["receiving", email_id]);
        Ok(address)
    }

    async fn read<T: DeserializeOwned>(&self, address: Url) -> Result<T, Error> {
        self.pace().await;
        let mut response = self
            .http
            .get(address)
            .timeout(REQUEST_TIMEOUT)
            .header(AUTHORIZATION, format!("Bearer {}", self.config.api_key))
            .header(USER_AGENT, API_USER_AGENT)
            .send()
            .await?;
        if response.status().as_u16() >= 300 {
            return Err(refusal(response).await);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if body.len() + chunk.len() > MAX_RECEIVED_BYTES {
                return Err(Error::Unreadable);
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|_| Error::Unreadable)
    }

    async fn post(&self, payload: &impl Serialize, idempotency_key: &str) -> Result<(), Error> {
        let body = serde_json::to_vec(payload).unwrap_or_default();
        self.pace().await;
        let response = self
            .http
            .post(&self.endpoint)
            .timeout(REQUEST_TIMEOUT)
            .header(AUTHORIZATION, format!("Bearer {}", self.config.api_key))
            .header(CONTENT_TYPE, CONTENT_TYPE_JSON)
            .header(USER_AGENT, API_USER_AGENT)
            .header(IDEMPOTENCY_HEADER, idempotency_key)
            .body(body)
            .send()
            .await?;
        if response.status().as_u16() < 300 {
            return Ok(());
        }
        Err(refusal(response).await)
    }

    async fn pace(&self) {
        let mut last_sent = self.last_sent.lock().await;
        if let Some(previous) = *last_sent {
            tokio::time::sleep_until(previous + self.spacing).await;
        }
        *last_sent = Some(Instant::now());
    }
}
