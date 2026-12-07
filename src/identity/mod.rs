mod assess;
mod barcode_law;
mod face;
mod http;
mod intake;
mod mrz;
mod mrz_repair;
mod name;
pub(crate) mod query;
mod reader;
mod service;
mod signature;
mod state;
mod store;
mod token;
mod worker;

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Serialize, Serializer};
use uuid::Uuid;

use crate::web;

pub use assess::{LicenseFacts, Outcome, PassportFacts, assess};
pub use barcode_law::{Issuer, passport_only};
pub use face::{
    DEFAULT_BLOCKED_FACE_STATES, FaceComparer, FaceComparison, FaceMatch, FaceMatchStatus,
    NEVER_FACE_STATES, offered_face_states,
};
pub use http::{HttpHandler, ReadyCheck};
pub use intake::{Accepted, MAX_UPLOAD_BYTES, Quality, accept};
pub use mrz::{Mrz, MrzError, check_digit, parse_td3};
pub use name::{AccountName, NameParts, names_match};
pub use reader::{CommandTool, DocumentReader, ReaderTool};
pub use service::{Objects, Reader, Service};
pub(crate) use signature::MIN_SECRET_BYTES;
pub use signature::{
    HEADER_ACCOUNT, HEADER_NONCE, HEADER_SIGNATURE, HEADER_TIMESTAMP, NonceStore, Verifier, sign,
};
pub use state::{Action, State, transition};
pub use store::PostgresStore;
pub use token::{HANDOFF_LIFETIME, Handoff, hash_handoff_token, new_handoff_token};
pub use worker::{
    AuditPurger, DEFAULT_AUDIT_RETENTION, DeletionCandidate, DocumentMarker, FaceScoreEraser,
    NonceForgetter, RunReport, WORKER_INTERVAL, Worker, WorkerStore,
};

pub const POLICY_VERSION: &str = "native-id-2026-11-29";
pub const BIOMETRIC_POLICY_VERSION: &str = "native-id-face-2026-12-03";
pub const SUGGESTED_FACE_THRESHOLD: f64 = 0.363;
pub const SESSION_LIFETIME: Duration = Duration::from_secs(30 * 60);
pub const DEFAULT_REVIEW_LIMIT: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const ADULT_AGE: i32 = 18;

macro_rules! text_enum {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text),+
                }
            }

            pub fn parse(value: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|item| item.as_str() == value)
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(self.as_str())
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }
    };
}
pub(crate) use text_enum;

text_enum!(DocumentType {
    DriversLicense => "drivers_license",
    StateId => "state_id",
    Passport => "passport",
    Unknown => "",
});

impl DocumentType {
    pub fn valid(self) -> bool {
        self != DocumentType::Unknown
    }

    pub fn sides(self) -> &'static [Side] {
        if self == DocumentType::Passport {
            &[Side::Passport]
        } else {
            &[Side::Front, Side::Back]
        }
    }
}

text_enum!(Side {
    Front => "front",
    Back => "back",
    Passport => "passport",
    Selfie => "selfie",
    Unknown => "",
});

impl Side {
    fn fits(self, kind: DocumentType) -> bool {
        kind.sides().contains(&self)
    }
}

text_enum!(Assurance {
    None => "none",
    DocumentReceived => "document_received",
    DocumentReadable => "document_readable",
    FormatValidated => "format_validated",
    SelfieCompared => "selfie_compared",
});

text_enum!(ReviewReason {
    BarcodeUnreadable => "barcode_unreadable",
    MrzUnreadable => "mrz_unreadable",
    MrzCheckFailed => "mrz_check_failed",
    DocumentExpired => "document_expired",
    FieldsInconsistent => "fields_inconsistent",
    QualityLow => "quality_low",
    ProcessingError => "processing_error",
    UnsupportedDocument => "unsupported_document",
    UnderAge => "under_age",
    NameMismatch => "name_mismatch",
    NameMissing => "name_missing",
});

text_enum!(DecisionReason {
    DocumentReviewed => "document_reviewed",
    Unreadable => "unreadable",
    Expired => "expired",
    Mismatch => "mismatch",
    SuspectedTampering => "suspected_tampering",
    UnsupportedDocument => "unsupported_document",
    RevokedByTeam => "revoked_by_team",
    AutoChecked => "auto_checked",
    AccountDeleted => "account_deleted",
    Unknown => "",
});

impl DecisionReason {
    fn rejects(self) -> bool {
        matches!(
            self,
            DecisionReason::Unreadable
                | DecisionReason::Expired
                | DecisionReason::Mismatch
                | DecisionReason::SuspectedTampering
                | DecisionReason::UnsupportedDocument
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Requirements {
    pub policy_version: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selfie_policy_version: Option<&'static str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ask_state: bool,
}

fn midnight<S: Serializer>(value: &Option<NaiveDate>, serializer: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(day) => web::rfc3339(&day.and_time(chrono::NaiveTime::MIN).and_utc(), serializer),
        None => serializer.serialize_none(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Session {
    pub id: Uuid,
    #[serde(skip)]
    pub account_id: Uuid,
    pub state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_type: Option<DocumentType>,
    #[serde(serialize_with = "web::rfc3339")]
    pub expires_at: DateTime<Utc>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub submitted_at: Option<DateTime<Utc>>,
    pub assurance: Assurance,
    pub review_reasons: Vec<ReviewReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision_reason: Option<DecisionReason>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub decided_at: Option<DateTime<Utc>>,
    pub sides_uploaded: Vec<Side>,
    pub phone_connected: bool,
    #[serde(rename = "documents_deleted")]
    pub documents_gone: bool,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub issuing_country: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub issuing_region: String,
    #[serde(
        rename = "document_expires_month",
        skip_serializing_if = "Option::is_none",
        serialize_with = "midnight"
    )]
    pub document_expires: Option<NaiveDate>,
    #[serde(skip)]
    pub policy_version: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub selfie_required: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Started {
    pub session: Session,
    pub handoff_token: String,
    #[serde(rename = "handoff_expires_at", serialize_with = "web::rfc3339")]
    pub handoff_until: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Document {
    pub id: Uuid,
    #[serde(skip)]
    pub session_id: Uuid,
    pub side: Side,
    #[serde(skip)]
    pub object_key: String,
    pub size_bytes: i32,
    pub width: i32,
    pub height: i32,
    pub quality: Quality,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
    pub deleted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReviewItem {
    pub session: Session,
    pub documents: Vec<Document>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub face_match: Option<FaceMatch>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no ID check found")]
    NotFound,
    #[error("agree to the ID check terms to continue")]
    ConsentRequired,
    #[error("the ID check terms changed; review them again")]
    PolicyOutdated,
    #[error("that photo isn't needed for this document")]
    WrongSide,
    #[error("choose a driver's license, state ID or passport")]
    UnknownDocument,
    #[error("this check is for a different document type; start over to switch")]
    DocumentChanged,
    #[error("add every side of the document before sending")]
    SidesMissing,
    #[error("only the BetterGuest team can review ID checks")]
    NotReviewer,
    #[error("you can't review your own ID check")]
    OwnReview,
    #[error("choose a reason for this decision")]
    DecisionReason,
    #[error("the ID check isn't available right now")]
    ServiceDisabled,
    #[error("too many tries; wait a few minutes and try again")]
    TooManyAttempts,
    #[error("ID document storage is not set up")]
    StorageNotSetUp,
    #[error("the document photos are no longer stored")]
    DocumentsUnloaded,
    #[error("choose a document type and side")]
    SideNotOffered,
    #[error("agree to the selfie comparison terms before adding a selfie")]
    BiometricConsent,
    #[error("add your selfie before sending")]
    SelfieMissing,
    #[error("IDENTITY_FACE_MATCH_BLOCKED_STATES must be none or list two-letter US state codes")]
    FaceStates,
    #[error("choose the state that issued your license or ID")]
    IssuerRequired,
    #[error(
        "your state's law limits recording driver's licenses, so please use your passport for this check"
    )]
    PassportOnly,
    #[error(
        "for the selfie check, choose the state you're in right now; or continue with your ID only"
    )]
    FaceLocationRequired,
    #[error(
        "the selfie check is only for adults who have confirmed their age; continue with your ID only"
    )]
    FaceAdultsOnly,
    #[error("the photo is larger than 12 MB")]
    UploadTooLarge,
    #[error("only JPEG or PNG photos are accepted")]
    UnsupportedImage,
    #[error("the photo is too small or too large to read")]
    ImageDimensions,
    #[error("the photo couldn't be read")]
    ImageCorrupt,
    #[error("this link has expired or was already used")]
    HandoffInvalid,
    #[error("sign in with the same account you started on")]
    HandoffAccount,
    #[error("that step isn't allowed now: {0}")]
    InvalidTransition(String),
    #[error("no machine-readable data found")]
    Unreadable,
    #[error("IDENTITY_SERVICE_SECRET must be at least 32 bytes")]
    WeakServiceSecret,
    #[error("request signature is missing, stale, replayed or wrong")]
    BadSignature,
    #[error("context deadline exceeded")]
    Deadline,
    #[error("database: {0}")]
    Database(#[from] sqlx::Error),
    #[error("{0}: {1}")]
    Storage(&'static str, #[source] anyhow::Error),
    #[error("{0}")]
    Tool(String),
    #[error("{0}")]
    Internal(String),
}

pub const INVALID_TRANSITION_MESSAGE: &str = "that step isn't allowed now";

impl Error {
    pub fn is_refused(&self) -> bool {
        let Error::Database(error) = self else {
            return false;
        };
        matches!(
            crate::db::error_code(error).as_deref(),
            Some("42501" | "23505")
        )
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Error::Database(sqlx::Error::Database(_)) => "sqlx::Error::Database",
            Error::Database(sqlx::Error::Io(_)) => "sqlx::Error::Io",
            Error::Database(sqlx::Error::PoolTimedOut) => "sqlx::Error::PoolTimedOut",
            Error::Database(_) => "sqlx::Error",
            Error::Storage(..) => "identity::Error::Storage",
            Error::Tool(_) => "identity::Error::Tool",
            Error::Internal(_) => "identity::Error::Internal",
            Error::Deadline => "context.deadlineExceededError",
            _ => "identity::Error",
        }
    }
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn start(&self, account_id: Uuid, policy_version: &str) -> Result<Started, Error>;
    async fn claim(&self, account_id: Uuid, token: &str) -> Result<Session, Error>;
    async fn session(&self, account_id: Uuid, session_id: Uuid) -> Result<Session, Error>;
    async fn latest(&self, account_id: Uuid) -> Result<Session, Error>;
    async fn save_document(
        &self,
        account_id: Uuid,
        session_id: Uuid,
        kind: DocumentType,
        document: &Document,
    ) -> Result<Option<String>, Error>;
    async fn submit(
        &self,
        account_id: Uuid,
        session_id: Uuid,
        issuer: &Issuer,
    ) -> Result<Submission, Error>;
    async fn record_outcome(
        &self,
        account_id: Uuid,
        session_id: Uuid,
        action: Action,
        outcome: &Outcome,
    ) -> Result<Session, Error>;
    async fn cancel(&self, account_id: Uuid, session_id: Uuid) -> Result<Session, Error>;
    async fn review_queue(&self, reviewer_id: Uuid, limit: i64) -> Result<Vec<Session>, Error>;
    async fn review_item(&self, reviewer_id: Uuid, session_id: Uuid) -> Result<ReviewItem, Error>;
    async fn review_document(
        &self,
        reviewer_id: Uuid,
        session_id: Uuid,
        document_id: Uuid,
    ) -> Result<Document, Error>;
    async fn decide(
        &self,
        reviewer_id: Uuid,
        session_id: Uuid,
        action: Action,
        reason: DecisionReason,
    ) -> Result<Session, Error>;
    async fn auto_approve(&self, account_id: Uuid, session_id: Uuid) -> Result<Session, Error>;

    fn adult_checker(&self) -> Option<&dyn AdultChecker> {
        None
    }

    fn document_marker(&self) -> Option<&dyn DocumentMarker> {
        None
    }

    fn legal_holder(&self) -> Option<&dyn LegalHolder> {
        None
    }
}

#[derive(Debug, Clone)]
pub struct Submission {
    pub session: Session,
    pub documents: Vec<Document>,
    pub started: bool,
}

#[async_trait]
pub trait AdultChecker: Send + Sync {
    async fn adult_confirmed(&self, account_id: Uuid) -> Result<bool, Error>;
}

#[async_trait]
pub trait LegalHolder: Send + Sync {
    async fn set_legal_hold(
        &self,
        reviewer_id: Uuid,
        session_id: Uuid,
        hold: bool,
        reason: &str,
    ) -> Result<(), Error>;
}

#[cfg(test)]
mod tests;
