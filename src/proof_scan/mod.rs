mod address;
mod dates;
mod extract;
mod names;
mod service;
mod store;

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use unicode_general_category::{GeneralCategory, get_general_category};
use uuid::Uuid;

use crate::auth::BoxError;
use crate::object_store;

pub use address::address_matches;
pub use dates::latest_date;
pub use extract::{CommandExtractor, CommandRunner, ToolRunner, missing_tools, tool_installed};
pub use names::{compare_names, find_name};
pub use service::{Service, auto_approve_enabled, enabled};
pub use store::PostgresStore;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Address {
    pub line1: String,
    pub city: String,
    pub postal_code: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NameVerdict {
    Match,
    LookCloser,
    NoMatch,
    #[default]
    NotFound,
}

impl NameVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            NameVerdict::Match => "match",
            NameVerdict::LookCloser => "look-closer",
            NameVerdict::NoMatch => "no-match",
            NameVerdict::NotFound => "not-found",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Due {
    pub proof_id: Uuid,
    pub object_key: String,
    pub content_type: String,
    pub owner_name: String,
    pub id_name: String,
    pub address: Address,
}

impl Due {
    pub fn expected_name(&self) -> &str {
        if self.owner_name.trim().is_empty() {
            &self.id_name
        } else {
            &self.owner_name
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanResult {
    pub proof_id: Uuid,
    pub found_name: String,
    pub name_verdict: NameVerdict,
    pub address_matched: bool,
    pub excerpt: String,
    pub error: String,
    pub scanned_at: DateTime<Utc>,
    pub document_date: Option<NaiveDate>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("this file type cannot be read")]
    UnsupportedType,
    #[error("no text was found in the document")]
    NoText,
    #[error("{0}")]
    Tool(String),
    #[error("{0}: {1}")]
    Context(&'static str, #[source] BoxError),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn due_for_scan(&self, limit: i32) -> Result<Vec<Due>, Error>;
    async fn record(&self, result: &ScanResult) -> Result<bool, Error>;
    async fn record_failure(&self, proof_id: Uuid) -> Result<(), Error>;
    async fn forget_deleted_text(&self) -> Result<i32, Error>;
}

#[async_trait]
pub trait DocumentReader: Send + Sync {
    async fn read(&self, key: &str, max_bytes: u64) -> Result<Vec<u8>, BoxError>;
}

#[async_trait]
pub trait TextExtractor: Send + Sync {
    async fn extract(&self, data: &[u8], content_type: &str) -> Result<String, Error>;
}

pub struct StoredDocuments(Arc<dyn object_store::Store>);

impl StoredDocuments {
    pub fn new(store: Arc<dyn object_store::Store>) -> Self {
        Self(store)
    }
}

#[async_trait]
impl DocumentReader for StoredDocuments {
    async fn read(&self, key: &str, max_bytes: u64) -> Result<Vec<u8>, BoxError> {
        Ok(self.0.read(key, max_bytes).await?)
    }
}

fn is_letter(character: char) -> bool {
    matches!(
        get_general_category(character),
        GeneralCategory::UppercaseLetter
            | GeneralCategory::LowercaseLetter
            | GeneralCategory::TitlecaseLetter
            | GeneralCategory::ModifierLetter
            | GeneralCategory::OtherLetter
    )
}

#[cfg(test)]
mod tests;
