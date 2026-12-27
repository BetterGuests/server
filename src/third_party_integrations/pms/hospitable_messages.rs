use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::client::{Payload, detail_address, failed};
use super::markup::plain_text;
use super::{Error, HospitableBookings};

const PHOTO: &str = "[Photo]";
const VIDEO: &str = "[Video]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteMessage {
    pub from_host: bool,
    pub automatic: bool,
    pub body: String,
    pub sent_at: DateTime<Utc>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Attachment {
    r#type: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Reply {
    content_type: String,
    body: String,
    attachments: Vec<Attachment>,
    sender_type: String,
    source: String,
    created_at: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Thread {
    data: Vec<Value>,
}

impl Payload for Thread {}

impl Reply {
    fn message(self) -> Result<SiteMessage, Error> {
        let from_host = match self.sender_type.as_str() {
            "host" => true,
            "guest" => false,
            _ => return Err(failed("a message without a known sender")),
        };
        let sent_at = DateTime::parse_from_rfc3339(&self.created_at)
            .map_err(|_| failed("a message without its time"))?
            .with_timezone(&Utc);
        let text = if self.content_type.contains("html") {
            plain_text(&self.body)
        } else {
            self.body.replace("\r\n", "\n").replace('\0', "")
        };
        let media = self.attachments.iter().map(|attachment| {
            if attachment.r#type == "video" {
                VIDEO
            } else {
                PHOTO
            }
        });
        let body = std::iter::once(text.trim())
            .chain(media)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        Ok(SiteMessage {
            from_host,
            automatic: self.source == "automated",
            body,
            sent_at,
        })
    }
}

impl HospitableBookings {
    pub async fn messages(
        &self,
        host_id: Uuid,
        reservation_id: &str,
    ) -> Result<Vec<SiteMessage>, Error> {
        let address = detail_address(
            self.address(),
            "/v2/reservations/",
            reservation_id,
            "/messages",
        )
        .ok_or_else(|| failed("unusable booking id"))?;
        let there: Option<Thread> = self.read(host_id, &address).await?;
        let mut found = Vec::new();
        for reply in there.unwrap_or_default().data {
            let read = serde_json::from_value::<Reply>(reply)
                .map_err(|_| failed("unexpected fields"))
                .and_then(Reply::message);
            match read {
                Ok(message) if message.body.is_empty() => {}
                Ok(message) => found.push(message),
                Err(error) => {
                    tracing::warn!(%error, reservation_id, "Skip an unreadable Hospitable message");
                }
            }
        }
        found.sort_by_key(|message| message.sent_at);
        Ok(found)
    }
}
