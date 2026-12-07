mod http;
mod service;
mod store;

use std::borrow::Cow;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::BoxError;
use crate::web;

pub use http::{ReportApi, file_report, list_reports, resolve_report};
pub use service::ReportService;
pub use store::PostgresReportStore;

macro_rules! text_value {
    ($name:ident { $($constant:ident = $value:literal,)+ }) => {
        #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Cow<'static, str>);

        impl $name {
            $(pub const $constant: Self = Self(Cow::Borrowed($value));)+

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(Cow::Owned(value))
            }
        }
    };
}

text_value!(Target {
    LISTING = "listing",
    HOST = "host",
    GUEST = "guest",
});

text_value!(Reason {
    INACCURATE = "inaccurate",
    NOT_REAL = "not_real",
    SCAM = "scam",
    UNSAFE = "unsafe",
    OFF_PLATFORM_PAYMENT = "off_platform_payment",
    HARASSMENT = "harassment",
    DISCRIMINATION = "discrimination",
    PROPERTY_DAMAGE = "property_damage",
    OTHER = "other",
});

text_value!(Status {
    OPEN = "open",
    ACTIONED = "actioned",
    DISMISSED = "dismissed",
});

pub const MAX_DETAILS_RUNES: usize = 4000;
pub const MAX_NOTE_RUNES: usize = 1000;
const LIST_LIMIT: i64 = 100;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Submission {
    #[serde(deserialize_with = "web::null_as_default")]
    pub target: Target,
    #[serde(deserialize_with = "web::null_as_default")]
    pub reason: Reason,
    #[serde(deserialize_with = "web::null_as_default")]
    pub details: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub listing_id: Uuid,
    #[serde(deserialize_with = "web::null_as_default")]
    pub booking_id: Uuid,
    #[serde(deserialize_with = "web::null_as_default")]
    pub conversation_id: Uuid,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Receipt {
    pub id: Uuid,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    pub id: Uuid,
    pub target: Target,
    pub reason: Reason,
    pub details: String,
    pub status: Status,
    pub reporter_id: Uuid,
    pub reporter_name: String,
    pub subject_id: Uuid,
    pub subject_name: String,
    pub subject_reports: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listing_id: Option<Uuid>,
    pub listing_title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub booking_id: Option<Uuid>,
    pub from_conversation: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub resolved_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Decision {
    #[serde(deserialize_with = "web::null_as_default")]
    pub outcome: Status,
    #[serde(deserialize_with = "web::null_as_default")]
    pub note: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("that report is not valid")]
    InvalidReport,
    #[error("tell us what happened in 4000 characters or fewer")]
    InvalidDetails,
    #[error("you cannot report yourself or your own listing")]
    OwnReport,
    #[error("we could not find what you are reporting")]
    TargetNotFound,
    #[error("you already reported this and our team is reviewing it")]
    AlreadyReported,
    #[error("you can report damage once their stay has started")]
    StayNotStarted,
    #[error("choose an outcome and keep the note to 1000 characters or fewer")]
    InvalidDecision,
    #[error("that report is not open")]
    ReportNotFound,
    #[error("not found")]
    NotAdmin,
    #[error("check admin: {0}")]
    AdminCheck(BoxError),
    #[error("{0}: {1}")]
    Database(String, #[source] sqlx::Error),
}

impl Error {
    fn during(self, operation: &str) -> Self {
        match self {
            Self::Database(context, source) => {
                Self::Database(format!("{operation}: {context}"), source)
            }
            other => other,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(source: sqlx::Error) -> Self {
        Self::Database("report storage".to_owned(), source)
    }
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn create(
        &self,
        reporter_id: Uuid,
        report_id: Uuid,
        submission: &Submission,
        at: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn list(&self, admin_id: Uuid, open: bool, limit: i64) -> Result<Vec<Report>, Error>;
    async fn resolve(
        &self,
        admin_id: Uuid,
        report_id: Uuid,
        decision: &Decision,
        at: DateTime<Utc>,
    ) -> Result<(), Error>;
}

#[async_trait]
pub trait AdminChecker: Send + Sync {
    async fn is_admin(&self, account_id: Uuid) -> Result<bool, BoxError>;
}

#[async_trait]
pub trait Filer: Send + Sync {
    async fn file(&self, reporter_id: Uuid, submission: Submission) -> Result<Receipt, Error>;
}

#[async_trait]
pub trait Desk: Send + Sync {
    async fn list(&self, admin_id: Uuid, open: bool) -> Result<Vec<Report>, Error>;
    async fn resolve(
        &self,
        admin_id: Uuid,
        report_id: Uuid,
        decision: Decision,
    ) -> Result<(), Error>;
}

#[cfg(test)]
mod tests;
