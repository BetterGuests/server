use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};

use super::anthropic::{ApiError, MessageRequest, MessagesClient};
use super::instructions::SCREENING_INSTRUCTIONS;
use crate::listings::{BoxError, PhotoRefusal, PhotoScreener};
use crate::web;

const MAX_VERDICT_TOKENS: u32 = 4096;
const SCREENING_DEADLINE: Duration = Duration::from_secs(22);
const SCREENING_RETRIES: u32 = 1;
const PROPERTY_CATEGORY: &str = "property";
const NO_VERDICT: &str = "screening returned no verdict";

const REFUSAL_REASONS: [(&str, PhotoRefusal); 6] = [
    ("contact_details", PhotoRefusal::CONTACT_DETAILS),
    ("explicit", PhotoRefusal::EXPLICIT),
    ("hateful", PhotoRefusal::HATEFUL),
    ("personal_information", PhotoRefusal::PERSONAL_INFORMATION),
    ("unrelated", PhotoRefusal::UNRELATED),
    ("violent", PhotoRefusal::VIOLENT),
];

#[derive(Debug, thiserror::Error)]
pub enum ScreeningError {
    #[error("screen photo: {0}")]
    Request(#[from] ApiError),
    #[error("screen photo: deadline exceeded")]
    Deadline,
    #[error("screening stopped early ({0}): {NO_VERDICT}")]
    StoppedEarly(String),
    #[error("{NO_VERDICT}")]
    NoVerdict,
    #[error("decode verdict: invalid JSON")]
    Undecodable,
    #[error("unknown category {0:?}: {NO_VERDICT}")]
    UnknownCategory(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub api_key: String,
    pub workspace_id: String,
}

pub fn config_from_lookup(lookup: impl Fn(&str) -> String) -> Option<Config> {
    let config = Config {
        api_key: lookup("ANTHROPIC_API_KEY").trim().to_owned(),
        workspace_id: lookup("ANTHROPIC_WORKSPACE_ID").trim().to_owned(),
    };
    (!config.api_key.is_empty()).then_some(config)
}

pub struct ScreeningService {
    client: MessagesClient,
}

impl ScreeningService {
    pub fn new(config: &Config) -> Self {
        Self {
            client: MessagesClient::new(&config.api_key, &config.workspace_id, SCREENING_RETRIES),
        }
    }

    pub fn with_client(client: MessagesClient) -> Self {
        Self { client }
    }

    pub async fn screen(
        &self,
        photo: &[u8],
        content_type: &str,
    ) -> Result<Option<PhotoRefusal>, ScreeningError> {
        let request = screening_request(photo, content_type);
        let message = tokio::time::timeout(SCREENING_DEADLINE, self.client.create(&request))
            .await
            .map_err(|_| ScreeningError::Deadline)??;
        match message.stop_reason.as_str() {
            "refusal" => Ok(Some(PhotoRefusal::UNSAFE)),
            "end_turn" => refusal_from(message.first_text().ok_or(ScreeningError::NoVerdict)?),
            other => Err(ScreeningError::StoppedEarly(other.to_owned())),
        }
    }
}

#[async_trait]
impl PhotoScreener for ScreeningService {
    async fn screen(
        &self,
        photo: &[u8],
        content_type: &str,
    ) -> Result<Option<PhotoRefusal>, BoxError> {
        Ok(ScreeningService::screen(self, photo, content_type).await?)
    }
}

fn screening_request(photo: &[u8], content_type: &str) -> MessageRequest {
    let content = json!([
        {
            "source": {
                "data": STANDARD.encode(photo),
                "media_type": content_type,
                "type": "base64",
            },
            "type": "image",
        },
        { "text": "Categorize this photo.", "type": "text" },
    ]);
    MessageRequest::structured(
        MAX_VERDICT_TOKENS,
        SCREENING_INSTRUCTIONS,
        content,
        verdict_schema(),
    )
}

pub(super) fn verdict_schema() -> Value {
    let mut categories = vec![PROPERTY_CATEGORY];
    categories.extend(REFUSAL_REASONS.iter().map(|(category, _)| *category));
    categories.sort_unstable();
    json!({
        "type": "object",
        "properties": { "category": { "type": "string", "enum": categories } },
        "required": ["category"],
        "additionalProperties": false,
    })
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Verdict {
    #[serde(deserialize_with = "web::null_as_default")]
    category: String,
}

fn refusal_from(answer: &str) -> Result<Option<PhotoRefusal>, ScreeningError> {
    let verdict: Verdict =
        web::decode(answer.trim().as_bytes()).ok_or(ScreeningError::Undecodable)?;
    if verdict.category == PROPERTY_CATEGORY {
        return Ok(None);
    }
    REFUSAL_REASONS
        .into_iter()
        .find(|(category, _)| *category == verdict.category)
        .map(|(_, refusal)| Some(refusal))
        .ok_or(ScreeningError::UnknownCategory(verdict.category))
}
