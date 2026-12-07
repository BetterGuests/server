use std::sync::Arc;

use chrono::Utc;
use uuid::Uuid;

use super::{AdminChecker, EmailLookup, Error, PASS_PREFIX, PassRecorder, Request, Store};
use crate::identity;

pub struct ManualIdService {
    store: Arc<dyn Store>,
    passes: Arc<dyn PassRecorder>,
    admins: Arc<dyn AdminChecker>,
    emails: Arc<dyn EmailLookup>,
}

impl ManualIdService {
    pub fn new(
        store: Arc<dyn Store>,
        passes: Arc<dyn PassRecorder>,
        admins: Arc<dyn AdminChecker>,
        emails: Arc<dyn EmailLookup>,
    ) -> Self {
        Self {
            store,
            passes,
            admins,
            emails,
        }
    }

    pub async fn ask(&self, account_id: Uuid, issuer: &str) -> Result<(), Error> {
        let issuer = issuer.trim().to_uppercase();
        if !identity::passport_only(&issuer) {
            return Err(Error::NotPassportOnly);
        }
        self.store.request(account_id, &issuer, Utc::now()).await?;
        tracing::info!(account_id = %account_id, issuer = %issuer, "Manual ID check requested");
        Ok(())
    }

    pub async fn open(&self, admin_id: Uuid) -> Result<Vec<Request>, Error> {
        self.require_admin(admin_id).await?;
        let mut open = self.store.open(admin_id).await?;
        for request in &mut open {
            match self.emails.verified_email(request.account_id).await {
                Ok(email) => request.email = email,
                Err(error) => tracing::warn!(
                    account_id = %request.account_id,
                    %error,
                    "Manual ID check email lookup"
                ),
            }
        }
        Ok(open)
    }

    pub async fn verify(&self, admin_id: Uuid, account_id: Uuid) -> Result<(), Error> {
        self.require_admin(admin_id).await?;
        let open = self.store.open(admin_id).await?;
        if !open.iter().any(|request| request.account_id == account_id) {
            return Err(Error::NotFound);
        }
        let at = Utc::now();
        let reference = format!("{PASS_PREFIX}{}", Uuid::new_v4().simple());
        self.passes
            .record_pass(account_id, &reference, at)
            .await
            .map_err(Error::RecordPass)?;
        self.store.mark_verified(admin_id, account_id, at).await?;
        tracing::info!(
            account_id = %account_id,
            admin_id = %admin_id,
            reference = %reference,
            "Manual ID check passed on a live call"
        );
        Ok(())
    }

    async fn require_admin(&self, account_id: Uuid) -> Result<(), Error> {
        let admin = self
            .admins
            .is_admin(account_id)
            .await
            .map_err(Error::CheckAdmin)?;
        if !admin {
            return Err(Error::NotFound);
        }
        Ok(())
    }
}
