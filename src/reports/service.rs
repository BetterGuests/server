use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use uuid::Uuid;

use super::{
    AdminChecker, Decision, Desk, Error, Filer, LIST_LIMIT, MAX_DETAILS_RUNES, MAX_NOTE_RUNES,
    Reason, Receipt, Report, Status, Store, Submission, Target,
};
use crate::stays::Clock;

pub struct ReportService {
    store: Arc<dyn Store>,
    admins: Arc<dyn AdminChecker>,
    now: Clock,
}

impl ReportService {
    pub fn new(store: Arc<dyn Store>, admins: Arc<dyn AdminChecker>) -> Self {
        Self {
            store,
            admins,
            now: Arc::new(Utc::now),
        }
    }

    pub async fn file(
        &self,
        reporter_id: Uuid,
        mut submission: Submission,
    ) -> Result<Receipt, Error> {
        submission.details = submission.details.trim().to_owned();
        validate(&submission)?;
        let receipt = Receipt {
            id: Uuid::new_v4(),
            created_at: (self.now)(),
        };
        self.store
            .create(reporter_id, receipt.id, &submission, receipt.created_at)
            .await
            .map_err(|error| error.during("file report"))?;
        Ok(receipt)
    }

    pub async fn list(&self, admin_id: Uuid, open: bool) -> Result<Vec<Report>, Error> {
        self.require_admin(admin_id).await?;
        self.store
            .list(admin_id, open, LIST_LIMIT)
            .await
            .map_err(|error| error.during("list reports"))
    }

    pub async fn resolve(
        &self,
        admin_id: Uuid,
        report_id: Uuid,
        mut decision: Decision,
    ) -> Result<(), Error> {
        self.require_admin(admin_id).await?;
        decision.note = decision.note.trim().to_owned();
        let closes = decision.outcome == Status::ACTIONED || decision.outcome == Status::DISMISSED;
        if !closes || decision.note.chars().count() > MAX_NOTE_RUNES {
            return Err(Error::InvalidDecision);
        }
        self.store
            .resolve(admin_id, report_id, &decision, (self.now)())
            .await
            .map_err(|error| error.during("resolve report"))
    }

    async fn require_admin(&self, account_id: Uuid) -> Result<(), Error> {
        let admin = self
            .admins
            .is_admin(account_id)
            .await
            .map_err(Error::AdminCheck)?;
        if admin { Ok(()) } else { Err(Error::NotAdmin) }
    }
}

#[async_trait]
impl Filer for ReportService {
    async fn file(&self, reporter_id: Uuid, submission: Submission) -> Result<Receipt, Error> {
        ReportService::file(self, reporter_id, submission).await
    }
}

#[async_trait]
impl Desk for ReportService {
    async fn list(&self, admin_id: Uuid, open: bool) -> Result<Vec<Report>, Error> {
        ReportService::list(self, admin_id, open).await
    }

    async fn resolve(
        &self,
        admin_id: Uuid,
        report_id: Uuid,
        decision: Decision,
    ) -> Result<(), Error> {
        ReportService::resolve(self, admin_id, report_id, decision).await
    }
}

fn reasons_for(target: &Target) -> &'static [Reason] {
    if *target == Target::LISTING {
        &[
            Reason::INACCURATE,
            Reason::NOT_REAL,
            Reason::SCAM,
            Reason::OTHER,
        ]
    } else if *target == Target::HOST {
        &[
            Reason::SCAM,
            Reason::OFF_PLATFORM_PAYMENT,
            Reason::HARASSMENT,
            Reason::DISCRIMINATION,
            Reason::UNSAFE,
            Reason::OTHER,
        ]
    } else if *target == Target::GUEST {
        &[
            Reason::PROPERTY_DAMAGE,
            Reason::SCAM,
            Reason::OFF_PLATFORM_PAYMENT,
            Reason::HARASSMENT,
            Reason::DISCRIMINATION,
            Reason::UNSAFE,
            Reason::OTHER,
        ]
    } else {
        &[]
    }
}

fn validate(submission: &Submission) -> Result<(), Error> {
    if !reasons_for(&submission.target).contains(&submission.reason) {
        return Err(Error::InvalidReport);
    }
    if submission.details.is_empty() || submission.details.chars().count() > MAX_DETAILS_RUNES {
        return Err(Error::InvalidDetails);
    }
    if !names_one_subject(submission) {
        return Err(Error::InvalidReport);
    }
    Ok(())
}

fn names_one_subject(submission: &Submission) -> bool {
    let has_listing = !submission.listing_id.is_nil();
    let has_booking = !submission.booking_id.is_nil();
    let has_conversation = !submission.conversation_id.is_nil();
    let contexts = [has_listing, has_booking, has_conversation]
        .into_iter()
        .filter(|present| *present)
        .count();
    if submission.target == Target::LISTING {
        has_listing && contexts == 1
    } else if submission.target == Target::HOST {
        contexts == 1
    } else if submission.target == Target::GUEST {
        !has_listing && contexts == 1
    } else {
        false
    }
}
