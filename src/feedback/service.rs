use std::sync::Arc;

use chrono::Utc;
use uuid::Uuid;

use super::{
    AdminChecker, Entry, Error, Item, KIND_BUG, KIND_IDEA, MAX_MESSAGE_RUNES, MAX_PAGE_RUNES,
    MAX_SCREENSHOT_BYTES, PLATFORM_IOS, PLATFORM_WEB, Receipt, STEP_ARRIVAL, STEP_BOOKING,
    STEP_CHECKOUT, STEP_GENERAL, STEP_HOST_APPROVAL, STEP_PAYOUT, STEP_REVIEWS, Screenshot, Store,
    Submission,
};

const LIST_LIMIT: i64 = 200;
const KINDS: [&str; 2] = [KIND_BUG, KIND_IDEA];
const STEPS: [&str; 7] = [
    STEP_GENERAL,
    STEP_BOOKING,
    STEP_HOST_APPROVAL,
    STEP_ARRIVAL,
    STEP_CHECKOUT,
    STEP_REVIEWS,
    STEP_PAYOUT,
];
const PLATFORMS: [&str; 2] = [PLATFORM_WEB, PLATFORM_IOS];
const IMAGE_SIGNATURES: [(&[u8], &str); 2] = [
    (b"\x89PNG\r\n\x1a\n", "image/png"),
    (b"\xff\xd8\xff", "image/jpeg"),
];

pub struct FeedbackService {
    store: Arc<dyn Store>,
    admins: Arc<dyn AdminChecker>,
}

impl FeedbackService {
    pub fn new(store: Arc<dyn Store>, admins: Arc<dyn AdminChecker>) -> Self {
        Self { store, admins }
    }

    pub async fn send(
        &self,
        sender_id: Uuid,
        mut submission: Submission,
    ) -> Result<Receipt, Error> {
        submission.message = submission.message.trim().to_owned();
        submission.page = path_only(&submission.page);
        let screenshot_type = validate(&submission)?;
        let entry = Entry {
            id: Uuid::new_v4(),
            sender_id,
            submission,
            screenshot_type,
            created_at: Utc::now(),
        };
        self.store.create(&entry).await?;
        Ok(Receipt {
            id: entry.id,
            created_at: entry.created_at,
        })
    }

    pub async fn list(&self, admin_id: Uuid, open: bool) -> Result<Vec<Item>, Error> {
        self.require_admin(admin_id).await?;
        self.store.list(admin_id, open, LIST_LIMIT).await
    }

    pub async fn screenshot(&self, admin_id: Uuid, feedback_id: Uuid) -> Result<Screenshot, Error> {
        self.require_admin(admin_id).await?;
        self.store.screenshot(admin_id, feedback_id).await
    }

    pub async fn resolve(&self, admin_id: Uuid, feedback_id: Uuid) -> Result<(), Error> {
        self.require_admin(admin_id).await?;
        self.store.resolve(admin_id, feedback_id, Utc::now()).await
    }

    async fn require_admin(&self, account_id: Uuid) -> Result<(), Error> {
        let admin = self
            .admins
            .is_admin(account_id)
            .await
            .map_err(Error::CheckAdmin)?;
        if !admin {
            return Err(Error::NotAdmin);
        }
        Ok(())
    }
}

fn validate(submission: &Submission) -> Result<&'static str, Error> {
    let known = KINDS.contains(&submission.kind.as_str())
        && STEPS.contains(&submission.step.as_str())
        && PLATFORMS.contains(&submission.platform.as_str());
    if !known || submission.page.chars().count() > MAX_PAGE_RUNES {
        return Err(Error::InvalidFeedback);
    }
    if submission.message.is_empty() || submission.message.chars().count() > MAX_MESSAGE_RUNES {
        return Err(Error::InvalidMessage);
    }
    if submission.screenshot.is_empty() {
        return Ok("");
    }
    IMAGE_SIGNATURES
        .iter()
        .find(|(signature, _)| submission.screenshot.starts_with(signature))
        .filter(|_| submission.screenshot.len() <= MAX_SCREENSHOT_BYTES)
        .map(|(_, content_type)| *content_type)
        .ok_or(Error::InvalidScreenshot)
}

fn path_only(page: &str) -> String {
    page.trim()
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .to_owned()
}
