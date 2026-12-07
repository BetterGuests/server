use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::{Directory, Member, MemberActivity, Place, SignIn};
use crate::auth::BoxError;
use crate::web;

const CLERK_API_URL: &str = "https://api.clerk.com/v1";
const CLERK_API_VERSION: &str = "2026-05-12";
const CLERK_TIMEOUT: Duration = Duration::from_secs(5);
const PAGE_SIZE: usize = 100;
const SESSIONS_PER_LOOKUP: &str = "100";
const NEWEST_FIRST_ORDERING: &str = "-created_at";
const UNNAMED_MEMBER: &str = "Unnamed member";

#[derive(Default, Deserialize)]
#[serde(default)]
struct ClerkUser {
    #[serde(deserialize_with = "web::null_as_default")]
    id: String,
    external_id: Option<String>,
    first_name: Option<String>,
    last_name: Option<String>,
    username: Option<String>,
    image_url: Option<String>,
    #[serde(deserialize_with = "web::null_as_default")]
    created_at: i64,
    last_active_at: Option<i64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct UserCount {
    #[serde(deserialize_with = "web::null_as_default")]
    total_count: i64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SessionActivity {
    device_type: Option<String>,
    browser_name: Option<String>,
    city: Option<String>,
    country: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Session {
    latest_activity: Option<SessionActivity>,
    #[serde(deserialize_with = "web::null_as_default")]
    last_active_at: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    created_at: i64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SessionList {
    #[serde(deserialize_with = "web::null_as_default")]
    data: Vec<Session>,
}

pub struct ClerkDirectory {
    client: reqwest::Client,
    secret_key: String,
    base_url: String,
}

impl ClerkDirectory {
    pub fn new(secret_key: &str) -> anyhow::Result<Self> {
        Self::with_base_url(secret_key, CLERK_API_URL)
    }

    pub fn with_base_url(secret_key: &str, base_url: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(!secret_key.is_empty(), "clerk secret key is required");
        Ok(Self {
            client: reqwest::Client::builder().timeout(CLERK_TIMEOUT).build()?,
            secret_key: secret_key.to_owned(),
            base_url: base_url.trim_end_matches('/').to_owned(),
        })
    }

    async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, BoxError> {
        let response = self
            .client
            .get(format!("{}{path}", self.base_url))
            .query(query)
            .bearer_auth(&self.secret_key)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header("Clerk-API-Version", CLERK_API_VERSION)
            .send()
            .await?;
        let status = response.status();
        let body = response.bytes().await?;
        if status.as_u16() >= 400 {
            return Err(format!("{status}: {}", String::from_utf8_lossy(&body)).into());
        }
        Ok(serde_json::from_slice(&body)?)
    }
}

#[async_trait]
impl Directory for ClerkDirectory {
    async fn members(&self, limit: usize) -> Result<(Vec<Member>, i64), BoxError> {
        let failed = |error: BoxError| BoxError::from(format!("list clerk users: {error}"));
        let mut members = Vec::with_capacity(limit);
        let mut total = 0;
        for offset in (0..limit).step_by(PAGE_SIZE) {
            let page_size = PAGE_SIZE.min(limit - offset);
            let (size, from) = (page_size.to_string(), offset.to_string());
            let query = [
                ("limit", size.as_str()),
                ("offset", from.as_str()),
                ("order_by", NEWEST_FIRST_ORDERING),
            ];
            let page: Vec<ClerkUser> = self.get("/users", &query).await.map_err(failed)?;
            let count: UserCount = self.get("/users/count", &query).await.map_err(failed)?;
            total = count.total_count;
            let found = page.len();
            members.extend(page.into_iter().map(member_from));
            if found < page_size {
                break;
            }
        }
        Ok((members, total))
    }

    async fn activity(&self, clerk_user_id: &str) -> Result<MemberActivity, BoxError> {
        let query = [
            ("limit", SESSIONS_PER_LOOKUP),
            ("paginated", "true"),
            ("user_id", clerk_user_id),
        ];
        let list: SessionList = self
            .get("/sessions", &query)
            .await
            .map_err(|error| BoxError::from(format!("list clerk sessions: {error}")))?;
        Ok(activity_from(list.data))
    }
}

fn instant(milliseconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(milliseconds).unwrap_or_default()
}

fn trimmed(value: Option<&String>) -> String {
    value.map(|text| text.trim().to_owned()).unwrap_or_default()
}

fn activity_from(sessions: Vec<Session>) -> MemberActivity {
    let mut activity = MemberActivity::default();
    let mut newest = 0;
    for session in sessions {
        let latest = session.latest_activity.unwrap_or_default();
        let place = Place {
            city: trimmed(latest.city.as_ref()),
            country: trimmed(latest.country.as_ref()),
        };
        activity.sign_ins.push(SignIn {
            at: instant(session.created_at),
            last_active_at: instant(session.last_active_at),
            place: place.clone(),
            device: trimmed(latest.device_type.as_ref()),
            browser: trimmed(latest.browser_name.as_ref()),
        });
        if !place.country.is_empty() && session.last_active_at > newest {
            newest = session.last_active_at;
            activity.place = place;
        }
    }
    activity
}

fn member_from(user: ClerkUser) -> Member {
    Member {
        name: display_name(&user),
        original_clerk_user_id: user.external_id.unwrap_or_default(),
        image_url: user.image_url.unwrap_or_default(),
        joined_at: instant(user.created_at),
        last_active_at: user.last_active_at.map(instant),
        clerk_user_id: user.id,
    }
}

fn display_name(user: &ClerkUser) -> String {
    let full = format!(
        "{} {}",
        user.first_name.as_deref().unwrap_or_default(),
        user.last_name.as_deref().unwrap_or_default()
    );
    let name = full.trim();
    if !name.is_empty() {
        return name.to_owned();
    }
    let username = trimmed(user.username.as_ref());
    if !username.is_empty() {
        return username;
    }
    UNNAMED_MEMBER.to_owned()
}
