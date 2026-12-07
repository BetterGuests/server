use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::instructions::{AFTER_AUDIENCE, BEFORE_AUDIENCE, GUEST_AUDIENCE, LISTING_AUDIENCE};
use crate::auth::BoxError;
use crate::reviews::{Review, Summarizer, SummaryAnswer, SummaryRequest, SummarySubject};
use crate::screening::{ApiError, MessageRequest, MessagesClient};
use crate::web;

const MAX_DIGEST_TOKENS: u32 = 16000;
const DIGEST_RETRIES: u32 = 1;
const DIGEST_DEADLINE: Duration = Duration::from_secs(40);
const DIGEST_EFFORT: &str = "medium";
const NO_SUMMARY: &str = "review digest returned no summary";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("summarize reviews: {0}")]
    Request(#[from] ApiError),
    #[error("summarize reviews: context deadline exceeded")]
    Deadline,
    #[error("summary stopped early ({0}): {NO_SUMMARY}")]
    StoppedEarly(String),
    #[error("{NO_SUMMARY}")]
    NoSummary,
    #[error("decode summary: invalid JSON")]
    Undecodable,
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

#[derive(Serialize)]
struct DigestReview<'a> {
    rating: i64,
    comment: &'a str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    new: bool,
}

#[derive(Serialize)]
struct DigestInput<'a> {
    #[serde(skip_serializing_if = "str::is_empty")]
    current_summary: &'a str,
    reviews: Vec<DigestReview<'a>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DigestPayload {
    #[serde(deserialize_with = "web::null_as_default")]
    current_summary_still_accurate: bool,
    #[serde(deserialize_with = "web::null_as_default")]
    summary: String,
}

pub struct ReviewDigestService {
    client: MessagesClient,
}

impl ReviewDigestService {
    pub fn new(config: &Config) -> Self {
        Self::with_client(MessagesClient::new(
            &config.api_key,
            &config.workspace_id,
            DIGEST_RETRIES,
        ))
    }

    pub fn with_client(client: MessagesClient) -> Self {
        Self { client }
    }

    pub async fn digest(&self, request: &SummaryRequest) -> Result<SummaryAnswer, Error> {
        let message = tokio::time::timeout(
            DIGEST_DEADLINE,
            self.client.create(&digest_request(request)),
        )
        .await
        .map_err(|_| Error::Deadline)??;
        if message.stop_reason != "end_turn" {
            return Err(Error::StoppedEarly(message.stop_reason));
        }
        let text = message.first_text().ok_or(Error::NoSummary)?;
        answer_from(text, !request.current.is_empty())
    }
}

#[async_trait]
impl Summarizer for ReviewDigestService {
    async fn summarize(&self, request: SummaryRequest) -> Result<SummaryAnswer, BoxError> {
        Ok(self.digest(&request).await?)
    }
}

fn escaped_like_go(json: &str) -> String {
    json.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn digest_request(request: &SummaryRequest) -> MessageRequest {
    let audience = match request.subject {
        SummarySubject::Listing => LISTING_AUDIENCE,
        SummarySubject::Guest => GUEST_AUDIENCE,
    };
    let input = DigestInput {
        current_summary: &request.current,
        reviews: request
            .reviews
            .iter()
            .map(|review| DigestReview {
                rating: review.rating,
                comment: &review.comment,
                new: arrived_after(review, request.current_since),
            })
            .collect(),
    };
    let encoded = serde_json::to_string(&input).unwrap_or_default();
    MessageRequest::structured(
        MAX_DIGEST_TOKENS,
        &[BEFORE_AUDIENCE, audience, AFTER_AUDIENCE].concat(),
        json!([{ "text": escaped_like_go(&encoded), "type": "text" }]),
        answer_schema(),
    )
    .with_effort(DIGEST_EFFORT)
}

fn arrived_after(review: &Review, since: Option<DateTime<Utc>>) -> bool {
    since.is_some_and(|since| review.published_at.unwrap_or(review.created_at) > since)
}

fn answer_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "current_summary_still_accurate": { "type": "boolean" },
            "summary": { "type": "string" },
        },
        "required": ["current_summary_still_accurate", "summary"],
        "additionalProperties": false,
    })
}

fn answer_from(text: &str, had_summary: bool) -> Result<SummaryAnswer, Error> {
    let payload: DigestPayload = web::decode(text.as_bytes()).ok_or(Error::Undecodable)?;
    let answer = SummaryAnswer {
        summary: payload.summary.trim().to_owned(),
        still_accurate: had_summary && payload.current_summary_still_accurate,
    };
    if !answer.still_accurate && answer.summary.is_empty() {
        return Err(Error::NoSummary);
    }
    Ok(answer)
}
