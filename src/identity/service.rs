use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::barcode_law::{barcode_scan_allowed, is_license};
use super::face::{us_state, with_face_comparison};
use super::{
    AccountName, Action, BIOMETRIC_POLICY_VERSION, DecisionReason, Document, DocumentType, Error,
    FaceComparer, Issuer, LicenseFacts, MAX_UPLOAD_BYTES, Outcome, POLICY_VERSION, PassportFacts,
    Quality, Requirements, ReviewItem, ReviewReason, Session, Side, Started, State, Store, accept,
    assess,
};

const PROCESSING_DEADLINE: Duration = Duration::from_secs(20);
const SAVE_DEADLINE: Duration = Duration::from_secs(15);
const MAX_HANDOFF_TOKEN_BYTES: usize = 128;
const MAX_HOLD_REASON_BYTES: usize = 200;

#[async_trait]
pub trait Objects: Send + Sync {
    async fn write(&self, key: &str, content_type: &str, data: &[u8]) -> anyhow::Result<()>;
    async fn read(&self, key: &str, max_bytes: i64) -> anyhow::Result<Vec<u8>>;
    async fn remove(&self, key: &str) -> anyhow::Result<()>;
}

#[async_trait]
pub trait Reader: Send + Sync {
    async fn read_license(&self, back: &[u8]) -> Result<LicenseFacts, Error>;
    async fn read_passport(&self, page: &[u8]) -> Result<PassportFacts, Error>;
}

type Cleanup = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct Service {
    pub(super) store: Arc<dyn Store>,
    pub(super) objects: Option<Arc<dyn Objects>>,
    reader: Option<Arc<dyn Reader>>,
    pub(super) faces: Option<Arc<dyn FaceComparer>>,
    pub(super) face_states: Vec<String>,
    auto_approve: bool,
    cleanup: Option<Cleanup>,
    now: fn() -> DateTime<Utc>,
}

async fn detached<T: Send + 'static>(
    work: impl Future<Output = Result<T, Error>> + Send + 'static,
) -> Result<T, Error> {
    tokio::spawn(work)
        .await
        .unwrap_or_else(|error| Err(Error::Internal(format!("task stopped: {error}"))))
}

async fn ended(deadline: Instant, abandoned: &CancellationToken) {
    tokio::select! {
        () = tokio::time::sleep_until(deadline) => {}
        () = abandoned.cancelled() => {}
    }
}

pub(super) fn document_key(session_id: Uuid, document_id: Uuid) -> String {
    format!("identity/{session_id}/{document_id}.jpg")
}

impl Service {
    pub fn new(
        store: Arc<dyn Store>,
        objects: Option<Arc<dyn Objects>>,
        reader: Option<Arc<dyn Reader>>,
    ) -> Self {
        Self {
            store,
            objects,
            reader,
            faces: None,
            face_states: Vec::new(),
            auto_approve: false,
            cleanup: None,
            now: Utc::now,
        }
    }

    pub fn with_cleanup(mut self, cleanup: impl Fn() + Send + Sync + 'static) -> Self {
        self.cleanup = Some(Arc::new(cleanup));
        self
    }

    pub fn with_auto_approve(mut self, on: bool) -> Self {
        self.auto_approve = on;
        self
    }

    pub fn with_face_comparer(mut self, faces: Arc<dyn FaceComparer>, states: Vec<String>) -> Self {
        self.faces = Some(faces);
        self.face_states = states;
        self
    }

    fn erase_now(&self) {
        if let Some(cleanup) = &self.cleanup {
            cleanup();
        }
    }

    pub fn requirements(&self, state: &str) -> Requirements {
        let offered = self.faces.is_some();
        Requirements {
            policy_version: POLICY_VERSION,
            selfie_policy_version: (offered
                && self.face_states.iter().any(|listed| listed == state))
            .then_some(BIOMETRIC_POLICY_VERSION),
            ask_state: offered,
        }
    }

    pub(super) fn offers(&self, policy_version: &str, state: &str) -> bool {
        let offered = self.requirements(state);
        !policy_version.is_empty()
            && (policy_version == offered.policy_version
                || Some(policy_version) == offered.selfie_policy_version)
    }

    fn compares_faces(&self, session: &Session) -> bool {
        self.faces.is_some() && session.policy_version == BIOMETRIC_POLICY_VERSION
    }

    fn described(&self, found: Result<Session, Error>) -> Result<Session, Error> {
        found.map(|mut session| {
            session.selfie_required = self.compares_faces(&session);
            session
        })
    }

    pub async fn start(
        &self,
        account_id: Uuid,
        consented: bool,
        policy_version: &str,
        state: &str,
    ) -> Result<Started, Error> {
        if !consented {
            return Err(Error::ConsentRequired);
        }
        if !self.offers(policy_version, state) {
            return Err(Error::PolicyOutdated);
        }
        let mut started = self.store.start(account_id, policy_version).await?;
        started.session.selfie_required = self.compares_faces(&started.session);
        Ok(started)
    }

    pub async fn claim(&self, account_id: Uuid, token: &str) -> Result<Session, Error> {
        if token.is_empty() || token.len() > MAX_HANDOFF_TOKEN_BYTES {
            return Err(Error::HandoffInvalid);
        }
        self.described(self.store.claim(account_id, token).await)
    }

    pub async fn status(&self, account_id: Uuid, session_id: Uuid) -> Result<Session, Error> {
        self.described(self.store.session(account_id, session_id).await)
    }

    pub async fn latest(&self, account_id: Uuid) -> Result<Session, Error> {
        self.described(self.store.latest(account_id).await)
    }

    pub async fn upload(
        &self,
        account_id: Uuid,
        session_id: Uuid,
        kind: DocumentType,
        side: Side,
        data: Bytes,
        issuer: Option<Issuer>,
    ) -> Result<(Session, Quality), Error> {
        let service = self.clone();
        detached(async move {
            service
                .store_upload(account_id, session_id, kind, side, data, issuer)
                .await
        })
        .await
    }

    async fn store_upload(
        &self,
        account_id: Uuid,
        session_id: Uuid,
        kind: DocumentType,
        side: Side,
        data: Bytes,
        issuer: Option<Issuer>,
    ) -> Result<(Session, Quality), Error> {
        let objects = self.objects.as_deref().ok_or(Error::StorageNotSetUp)?;
        if !kind.valid() {
            return Err(Error::UnknownDocument);
        }
        if let Some(issuer) = issuer.filter(|_| is_license(Some(kind))) {
            if issuer.passport_only() {
                return Err(Error::PassportOnly);
            }
            if side == Side::Back && !issuer.barcode_allowed() {
                return Err(Error::WrongSide);
            }
        }
        if side == Side::Selfie {
            self.allow_selfie(account_id, session_id).await?;
        } else if !side.fits(kind) {
            return Err(Error::WrongSide);
        }
        let accepted = tokio::task::spawn_blocking(move || accept(&data))
            .await
            .map_err(|error| Error::Internal(format!("intake stopped: {error}")))??;
        let id = Uuid::new_v4();
        let document = Document {
            id,
            session_id,
            side,
            object_key: document_key(session_id, id),
            size_bytes: accepted.jpeg.len() as i32,
            width: accepted.quality.width,
            height: accepted.quality.height,
            quality: accepted.quality.clone(),
            created_at: (self.now)(),
            deleted: false,
        };
        objects
            .write(&document.object_key, "image/jpeg", &accepted.jpeg)
            .await
            .map_err(|error| Error::Storage("store document", error))?;
        let replaced = match self
            .store
            .save_document(account_id, session_id, kind, &document)
            .await
        {
            Ok(replaced) => replaced,
            Err(error) => {
                self.remove(&document.object_key).await;
                return Err(error);
            }
        };
        if let Some(replaced) = replaced.filter(|key| !key.is_empty()) {
            self.remove(&replaced).await;
        }
        let session = self.status(account_id, session_id).await?;
        Ok((session, accepted.quality))
    }

    async fn allow_selfie(&self, account_id: Uuid, session_id: Uuid) -> Result<(), Error> {
        if self.faces.is_none() {
            return Err(Error::SideNotOffered);
        }
        let session = self.store.session(account_id, session_id).await?;
        if !self.compares_faces(&session) {
            return Err(Error::BiometricConsent);
        }
        Ok(())
    }

    async fn require_selfie(&self, account_id: Uuid, session_id: Uuid) -> Result<(), Error> {
        if self.faces.is_none() {
            return Ok(());
        }
        let session = self.store.session(account_id, session_id).await?;
        let open = matches!(
            session.state,
            State::AwaitingDocument | State::DocumentReceived
        );
        if open && self.compares_faces(&session) && !session.sides_uploaded.contains(&Side::Selfie)
        {
            return Err(Error::SelfieMissing);
        }
        Ok(())
    }

    pub async fn submit(
        &self,
        account_id: Uuid,
        session_id: Uuid,
        issuer: Issuer,
        name: AccountName,
    ) -> Result<Session, Error> {
        let service = self.clone();
        let abandoned = CancellationToken::new();
        let _abandon_on_drop = abandoned.clone().drop_guard();
        detached(async move {
            service
                .check_submission(account_id, session_id, issuer, name, abandoned)
                .await
        })
        .await
    }

    async fn check_submission(
        &self,
        account_id: Uuid,
        session_id: Uuid,
        issuer: Issuer,
        name: AccountName,
        abandoned: CancellationToken,
    ) -> Result<Session, Error> {
        self.require_selfie(account_id, session_id).await?;
        let submission = self.store.submit(account_id, session_id, &issuer).await?;
        if !submission.started {
            return self.described(Ok(submission.session));
        }
        let (session, documents) = (submission.session, submission.documents);
        let kind = session.document_type.unwrap_or(DocumentType::Unknown);
        let deadline = Instant::now() + PROCESSING_DEADLINE;
        let processed = tokio::select! {
            biased;
            () = ended(deadline, &abandoned) => Err(Error::Deadline),
            processed = self.process(kind, &documents, &issuer, &name) => processed,
        };
        let (action, mut outcome, license_state) = match processed {
            Ok((outcome, license_state)) => (Action::Processed, outcome, license_state),
            Err(error) => {
                tracing::warn!(
                    session_id = %session_id,
                    error_kind = error.kind(),
                    "ID check processing failed; sending to manual review"
                );
                let mut outcome = Outcome::received();
                outcome.reasons.push(ReviewReason::ProcessingError);
                (Action::ProcessError, outcome, String::new())
            }
        };
        if self.compares_faces(&session) {
            let found = self
                .face_outcome(
                    kind,
                    &license_state,
                    &documents,
                    ended(deadline, &abandoned),
                )
                .await;
            outcome = with_face_comparison(outcome, found);
        }
        let save_deadline = Instant::now() + SAVE_DEADLINE;
        let mut recorded = tokio::time::timeout_at(
            save_deadline,
            self.store
                .record_outcome(account_id, session_id, action, &outcome),
        )
        .await
        .map_err(|_| Error::Deadline)??;
        if self.auto_approve && action == Action::Processed && outcome.clean_match() {
            let approved = tokio::time::timeout_at(
                save_deadline,
                self.store.auto_approve(account_id, session_id),
            )
            .await
            .unwrap_or(Err(Error::Deadline));
            match approved {
                Ok(approved) => recorded = approved,
                Err(error) => tracing::warn!(
                    session_id = %session_id,
                    error_kind = error.kind(),
                    "ID check could not be approved automatically; left for review"
                ),
            }
        }
        if recorded.state.terminal() {
            self.erase_now();
        }
        self.described(Ok(recorded))
    }

    pub(super) async fn process(
        &self,
        kind: DocumentType,
        documents: &[Document],
        issuer: &Issuer,
        name: &AccountName,
    ) -> Result<(Outcome, String), Error> {
        let (Some(objects), Some(reader)) = (&self.objects, &self.reader) else {
            return Err(Error::StorageNotSetUp);
        };
        let mut qualities = Vec::with_capacity(documents.len());
        let mut photos: HashMap<Side, Vec<u8>> = HashMap::new();
        for document in documents {
            if document.deleted || document.side == Side::Selfie {
                continue;
            }
            qualities.push(document.quality.clone());
            let data = objects
                .read(&document.object_key, MAX_UPLOAD_BYTES as i64)
                .await
                .map_err(|error| Error::Storage("read document", error))?;
            photos.insert(document.side, data);
        }
        let photo = |side: Side| photos.get(&side).map(Vec::as_slice).unwrap_or_default();
        let mut license = LicenseFacts::default();
        let mut passport = PassportFacts::default();
        let mut failure = None;
        let mut barcode_withheld = false;
        match kind {
            DocumentType::DriversLicense | DocumentType::StateId => {
                if issuer.barcode_allowed() && !photo(Side::Back).is_empty() {
                    match reader.read_license(photo(Side::Back)).await {
                        Ok(read) => license = read,
                        Err(error) => failure = Some(error),
                    }
                }
                if !issuer.barcode_allowed()
                    || (license.read && !barcode_scan_allowed(&license.jurisdiction))
                {
                    license = LicenseFacts::default();
                    failure = None;
                    barcode_withheld = true;
                }
            }
            DocumentType::Passport => match reader.read_passport(photo(Side::Passport)).await {
                Ok(read) => passport = read,
                Err(error) => failure = Some(error),
            },
            DocumentType::Unknown => {}
        }
        if let Some(error) = failure
            && !matches!(error, Error::Unreadable)
        {
            return Err(error);
        }
        let mut outcome = assess(kind, &qualities, &license, &passport, (self.now)())
            .with_name_check(kind, &license, &passport, name);
        if barcode_withheld {
            outcome
                .signals
                .insert("barcode_not_scanned".to_owned(), "issuing_state_law".into());
        }
        let license_state = us_state(&license).to_owned();
        Ok((outcome, license_state))
    }

    pub async fn cancel(&self, account_id: Uuid, session_id: Uuid) -> Result<Session, Error> {
        let session = self.described(self.store.cancel(account_id, session_id).await)?;
        self.erase_now();
        Ok(session)
    }

    pub async fn review_queue(&self, reviewer_id: Uuid, limit: i64) -> Result<Vec<Session>, Error> {
        self.store.review_queue(reviewer_id, limit).await
    }

    pub async fn review_item(
        &self,
        reviewer_id: Uuid,
        session_id: Uuid,
    ) -> Result<ReviewItem, Error> {
        let mut item = self.store.review_item(reviewer_id, session_id).await?;
        item.session.selfie_required = self.compares_faces(&item.session);
        Ok(item)
    }

    pub async fn review_photo(
        &self,
        reviewer_id: Uuid,
        session_id: Uuid,
        document_id: Uuid,
    ) -> Result<Vec<u8>, Error> {
        let objects = self.objects.as_deref().ok_or(Error::StorageNotSetUp)?;
        let document = self
            .store
            .review_document(reviewer_id, session_id, document_id)
            .await?;
        objects
            .read(&document.object_key, MAX_UPLOAD_BYTES as i64)
            .await
            .map_err(|error| Error::Storage("read photo", error))
    }

    pub async fn decide(
        &self,
        reviewer_id: Uuid,
        session_id: Uuid,
        action: Action,
        reason: DecisionReason,
    ) -> Result<Session, Error> {
        let session = self
            .store
            .decide(reviewer_id, session_id, action, reason)
            .await?;
        self.erase_now();
        Ok(session)
    }

    pub async fn set_legal_hold(
        &self,
        reviewer_id: Uuid,
        session_id: Uuid,
        hold: bool,
        reason: &str,
    ) -> Result<(), Error> {
        let holder = self.store.legal_holder().ok_or(Error::ServiceDisabled)?;
        if hold && (reason.is_empty() || reason.len() > MAX_HOLD_REASON_BYTES) {
            return Err(Error::DecisionReason);
        }
        holder
            .set_legal_hold(reviewer_id, session_id, hold, reason)
            .await
    }

    async fn remove(&self, key: &str) {
        let Some(objects) = &self.objects else {
            return;
        };
        if let Err(error) = objects.remove(key).await {
            let error = Error::Storage("remove photo", error);
            tracing::warn!(
                error_kind = error.kind(),
                "Could not delete a replaced ID photo"
            );
        }
    }
}
