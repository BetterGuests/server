use std::sync::Arc;

use chrono::Utc;
use uuid::Uuid;

use super::{AdminChecker, Ban, Disconnector, Error, LIST_LIMIT, MAX_REASON_RUNES, Request, Store};

pub struct BanService {
    store: Arc<dyn Store>,
    admins: Arc<dyn AdminChecker>,
    connections: Arc<dyn Disconnector>,
}

impl BanService {
    pub fn new(
        store: Arc<dyn Store>,
        admins: Arc<dyn AdminChecker>,
        connections: Arc<dyn Disconnector>,
    ) -> Self {
        Self {
            store,
            admins,
            connections,
        }
    }

    pub async fn ban(&self, admin_id: Uuid, mut request: Request) -> Result<Uuid, Error> {
        self.require_admin(admin_id).await?;
        request.reason = request.reason.trim().to_owned();
        if request.reason.is_empty()
            || request.reason.chars().count() > MAX_REASON_RUNES
            || request.account_id.is_nil()
        {
            return Err(Error::InvalidBan);
        }
        let target_is_admin = self
            .admins
            .is_admin(request.account_id)
            .await
            .map_err(|error| Error::Failed("check target admin", error))?;
        if request.account_id == admin_id || target_is_admin {
            return Err(Error::CannotBanAdmin);
        }
        let ban_id = Uuid::new_v4();
        self.store
            .ban(admin_id, ban_id, &request, Utc::now())
            .await
            .map_err(|error| wrap("ban account", error))?;
        self.connections.disconnect(request.account_id);
        tracing::info!(account_id = %request.account_id, admin_id = %admin_id, "Account banned");
        Ok(ban_id)
    }

    pub async fn lift(&self, admin_id: Uuid, ban_id: Uuid) -> Result<(), Error> {
        self.require_admin(admin_id).await?;
        self.store
            .lift(admin_id, ban_id, Utc::now())
            .await
            .map_err(|error| wrap("lift ban", error))?;
        tracing::info!(ban_id = %ban_id, admin_id = %admin_id, "Ban lifted");
        Ok(())
    }

    pub async fn list(&self, admin_id: Uuid) -> Result<Vec<Ban>, Error> {
        self.require_admin(admin_id).await?;
        self.store
            .list(admin_id, LIST_LIMIT)
            .await
            .map_err(|error| wrap("list bans", error))
    }

    async fn require_admin(&self, account_id: Uuid) -> Result<(), Error> {
        let admin = self
            .admins
            .is_admin(account_id)
            .await
            .map_err(|error| Error::Failed("check admin", error))?;
        if admin { Ok(()) } else { Err(Error::NotAdmin) }
    }
}

fn wrap(context: &'static str, error: Error) -> Error {
    match error {
        Error::Database(..) | Error::Failed(..) => Error::Failed(context, Box::new(error)),
        known => known,
    }
}
