use std::panic::AssertUnwindSafe;

use async_trait::async_trait;
use futures_util::FutureExt;
use serde::{Serialize, Serializer};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::assess::country_from_barcode;
use super::intake::go_float;
use super::service::{Objects, Service};
use super::{
    Assurance, BIOMETRIC_POLICY_VERSION, Document, DocumentType, Error, LicenseFacts,
    MAX_UPLOAD_BYTES, Outcome, SUGGESTED_FACE_THRESHOLD, Side, Started, text_enum,
};

const FACE_SCORE_PRECISION: f64 = 1000.0;
const US_STATE_CODES: &str = "AL AK AZ AR CA CO CT DE DC FL GA HI ID IL IN IA KS KY LA ME MD MA MI MN MS MO MT NE NV NH NJ NM NY NC ND OH OK OR PA RI SC SD TN TX UT VT VA WA WV WI WY";

pub const NEVER_FACE_STATES: [&str; 2] = ["MD", "OR"];
pub const DEFAULT_BLOCKED_FACE_STATES: [&str; 4] = ["CO", "IL", "TX", "WA"];

text_enum!(FaceMatchStatus {
    Compared => "compared",
    NotFoundOnDocument => "no_face_on_document",
    NotFoundInSelfie => "no_face_in_selfie",
    Unavailable => "unavailable",
});

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FaceComparison {
    pub status: FaceMatchStatus,
    pub score: f64,
    pub several_faces_in_selfie: bool,
}

#[async_trait]
pub trait FaceComparer: Send + Sync {
    async fn compare(&self, document_photo: &[u8], selfie: &[u8])
    -> anyhow::Result<FaceComparison>;
}

fn optional_float<S: Serializer>(value: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => go_float(value, serializer),
        None => serializer.serialize_none(),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FaceMatch {
    pub status: FaceMatchStatus,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "optional_float"
    )]
    pub score: Option<f64>,
    #[serde(serialize_with = "go_float")]
    pub suggested_threshold: f64,
    pub several_faces_in_selfie: bool,
}

impl FaceMatch {
    fn without_score(status: FaceMatchStatus) -> Self {
        Self {
            status,
            score: None,
            suggested_threshold: 0.0,
            several_faces_in_selfie: false,
        }
    }

    pub(super) fn unavailable() -> Self {
        Self::without_score(FaceMatchStatus::Unavailable)
    }

    pub(super) fn stored(
        status: FaceMatchStatus,
        score: Option<f64>,
        several_faces_in_selfie: bool,
    ) -> Self {
        Self {
            status,
            score,
            suggested_threshold: SUGGESTED_FACE_THRESHOLD,
            several_faces_in_selfie,
        }
    }
}

pub fn offered_face_states(blocked: &str) -> Result<Vec<String>, Error> {
    let listed = blocked_face_states(blocked)?;
    Ok(US_STATE_CODES
        .split_whitespace()
        .filter(|code| {
            !listed.iter().any(|blocked| blocked == code) && !NEVER_FACE_STATES.contains(code)
        })
        .map(str::to_owned)
        .collect())
}

fn blocked_face_states(raw: &str) -> Result<Vec<String>, Error> {
    match raw.trim().to_lowercase().as_str() {
        "" => return Ok(DEFAULT_BLOCKED_FACE_STATES.map(str::to_owned).to_vec()),
        "none" => return Ok(Vec::new()),
        _ => {}
    }
    let mut states = Vec::new();
    for entry in raw.split(',') {
        let code = entry.trim().to_uppercase();
        if code.is_empty() {
            continue;
        }
        if !US_STATE_CODES.split_whitespace().any(|known| known == code) {
            return Err(Error::FaceStates);
        }
        states.push(code);
    }
    if states.is_empty() {
        return Err(Error::FaceStates);
    }
    Ok(states)
}

pub(super) fn us_state(license: &LicenseFacts) -> &str {
    if !license.read || country_from_barcode(&license.country) != "USA" {
        return "";
    }
    &license.jurisdiction
}

fn photographed_side(kind: DocumentType) -> Side {
    if kind == DocumentType::Passport {
        Side::Passport
    } else {
        Side::Front
    }
}

pub(super) fn with_face_comparison(mut outcome: Outcome, found: FaceMatch) -> Outcome {
    if found.status == FaceMatchStatus::Compared && outcome.assurance == Assurance::FormatValidated
    {
        outcome.assurance = Assurance::SelfieCompared;
    }
    outcome.face = Some(found);
    outcome
}

async fn read_photo(
    objects: &dyn Objects,
    side: Side,
    documents: &[Document],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let mut photo = Zeroizing::new(Vec::new());
    for document in documents {
        if document.side != side || document.deleted {
            continue;
        }
        photo = Zeroizing::new(
            objects
                .read(&document.object_key, MAX_UPLOAD_BYTES as i64)
                .await
                .map_err(|error| Error::Storage("read photo", error))?,
        );
    }
    if photo.is_empty() {
        return Err(Error::Internal("a photo to compare is missing".to_owned()));
    }
    Ok(photo)
}

impl Service {
    pub(super) fn face_offered(&self, state: &str, current: &str) -> bool {
        let listed = |code: &str| self.face_states.iter().any(|offered| offered == code);
        self.faces.is_some()
            && !state.is_empty()
            && !current.is_empty()
            && listed(state)
            && listed(current)
    }

    pub async fn start_at(
        &self,
        account_id: Uuid,
        consented: bool,
        policy_version: &str,
        state: &str,
        current: &str,
    ) -> Result<Started, Error> {
        if !consented {
            return Err(Error::ConsentRequired);
        }
        if policy_version == BIOMETRIC_POLICY_VERSION && self.faces.is_some() {
            if current.is_empty() {
                return Err(Error::FaceLocationRequired);
            }
            if !self.face_offered(state, current) {
                return Err(Error::PolicyOutdated);
            }
            let ages = self.store.adult_checker().ok_or(Error::FaceAdultsOnly)?;
            if !ages.adult_confirmed(account_id).await? {
                return Err(Error::FaceAdultsOnly);
            }
        }
        self.start(account_id, consented, policy_version, state)
            .await
    }

    fn may_measure(&self, kind: DocumentType, license_state: &str) -> bool {
        kind == DocumentType::Passport
            || self.face_states.iter().any(|state| state == license_state)
    }

    pub(super) async fn face_outcome(
        &self,
        kind: DocumentType,
        license_state: &str,
        documents: &[Document],
        deadline: impl Future<Output = ()> + Send,
    ) -> FaceMatch {
        if !self.may_measure(kind, license_state) {
            self.delete_unmeasured_selfie(documents).await;
            return FaceMatch::unavailable();
        }
        tokio::select! {
            biased;
            () = deadline => {
                warn_comparison_unavailable(&Error::Deadline);
                FaceMatch::unavailable()
            }
            found = self.compare_faces(kind, documents) => found,
        }
    }

    pub(super) async fn compare_faces(
        &self,
        kind: DocumentType,
        documents: &[Document],
    ) -> FaceMatch {
        let comparison = AssertUnwindSafe(self.run_comparison(kind, documents))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err(Error::Internal("face comparison stopped".to_owned())));
        let comparison = match comparison {
            Ok(comparison) => comparison,
            Err(error) => {
                warn_comparison_unavailable(&error);
                return FaceMatch::unavailable();
            }
        };
        match comparison.status {
            FaceMatchStatus::Compared => {
                if comparison.score.is_nan() || !(-1.0..=1.0).contains(&comparison.score) {
                    return FaceMatch::unavailable();
                }
                let score =
                    (comparison.score * FACE_SCORE_PRECISION).round() / FACE_SCORE_PRECISION;
                FaceMatch {
                    score: Some(score),
                    several_faces_in_selfie: comparison.several_faces_in_selfie,
                    ..FaceMatch::without_score(FaceMatchStatus::Compared)
                }
            }
            status => FaceMatch::without_score(status),
        }
    }

    async fn run_comparison(
        &self,
        kind: DocumentType,
        documents: &[Document],
    ) -> Result<FaceComparison, Error> {
        let objects = self.objects.as_deref().ok_or(Error::StorageNotSetUp)?;
        let faces = self.faces.as_deref().ok_or(Error::StorageNotSetUp)?;
        let printed = read_photo(objects, photographed_side(kind), documents).await?;
        let selfie = read_photo(objects, Side::Selfie, documents).await?;
        faces
            .compare(&printed, &selfie)
            .await
            .map_err(|error| Error::Storage("compare faces", error))
    }

    async fn delete_unmeasured_selfie(&self, documents: &[Document]) {
        let Some(objects) = &self.objects else {
            return;
        };
        let marker = self.store.document_marker();
        for document in documents {
            if document.side != Side::Selfie || document.deleted {
                continue;
            }
            if objects.remove(&document.object_key).await.is_err() {
                continue;
            }
            if let Some(marker) = marker {
                let _ = marker.mark_deleted(document.id).await;
            }
        }
    }
}

fn warn_comparison_unavailable(error: &Error) {
    tracing::warn!(
        error_kind = error.kind(),
        "Face comparison unavailable; the reviewer gets no score"
    );
}
