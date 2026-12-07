use tokio::time::{MissedTickBehavior, interval};
use uuid::Uuid;

use super::{CLOSURE_BATCH, CLOSURE_INTERVAL, Closure, Dependencies, Error, Preview, SignIn};

struct Plan {
    preview: Preview,
    cancel: Vec<Uuid>,
}

#[derive(Clone)]
pub struct AccountDeletionService {
    deps: Dependencies,
}

impl AccountDeletionService {
    pub fn new(deps: Dependencies) -> Self {
        Self { deps }
    }

    pub async fn preview(&self, account_id: Uuid) -> Result<Preview, Error> {
        Ok(self.plan(account_id).await?.preview)
    }

    pub async fn delete(&self, account_id: Uuid) -> Result<Preview, Error> {
        let (sign_in, clerk_user_id) = self.sign_in(account_id).await?;
        if !sign_in.can_delete {
            return Err(Error::TurnedOff);
        }
        let planned = self.plan(account_id).await?;
        if !planned.preview.allowed {
            return Err(Error::Blocked(Some(planned.preview.blockers)));
        }
        for booking_id in &planned.cancel {
            self.deps
                .canceller
                .cancel(account_id, *booking_id)
                .await
                .map_err(|error| {
                    Error::Step(format!("cancel hosted stay {booking_id}"), error.into())
                })?;
        }
        self.deps
            .id_data
            .delete_id_data(account_id)
            .await
            .map_err(|error| Error::Step("delete ID data".to_owned(), error.into()))?;
        self.deps
            .store
            .delete_data(account_id, &sign_in.emails)
            .await?;
        self.deps.disconnector.disconnect(account_id);
        let service = self.clone();
        let removal = tokio::spawn(async move {
            service
                .remove_sign_in(Closure {
                    account_id,
                    clerk_user_id,
                })
                .await;
        });
        if let Err(failure) = removal.await {
            std::panic::resume_unwind(failure.into_panic());
        }
        Ok(planned.preview)
    }

    async fn sign_in(&self, account_id: Uuid) -> Result<(SignIn, String), Error> {
        let clerk_user_id = self.deps.store.clerk_user_id(account_id).await?;
        if clerk_user_id.is_empty() {
            return Err(Error::NoSuchLogin);
        }
        let sign_in = self
            .deps
            .sign_ins
            .sign_in(&clerk_user_id)
            .await
            .map_err(|error| Error::Step("read sign-in".to_owned(), error))?;
        Ok((sign_in, clerk_user_id))
    }

    async fn plan(&self, account_id: Uuid) -> Result<Plan, Error> {
        let ahead = self.deps.store.hosted_stays_ahead(account_id).await?;
        let mut cancel = Vec::new();
        for booking_id in ahead {
            let options = self
                .deps
                .canceller
                .options(account_id, booking_id)
                .await
                .map_err(|error| {
                    Error::Step(format!("read hosted stay {booking_id}"), error.into())
                })?;
            if options.can_cancel {
                cancel.push(booking_id);
            }
        }
        let blockers = self.deps.store.blockers(account_id).await?;
        let trips_ahead = self.deps.store.trips_ahead(account_id).await?;
        Ok(Plan {
            preview: Preview {
                allowed: blockers.is_empty(),
                blockers,
                hosted_stays_to_void: cancel.len(),
                trips_ahead,
            },
            cancel,
        })
    }

    async fn remove_sign_in(&self, closure: Closure) {
        let account_id = closure.account_id;
        if let Err(error) = self
            .deps
            .sign_ins
            .remove_sign_in(&closure.clerk_user_id)
            .await
        {
            tracing::error!(%account_id, %error, "Sign-in removal failed and will retry");
            return;
        }
        if let Err(error) = self.deps.store.mark_sign_in_removed(account_id).await {
            tracing::error!(%account_id, %error, "Sign-in removal not recorded and will retry");
        }
    }

    pub async fn finish_pending(&self) -> Result<(), Error> {
        self.deps.store.remove_finished_stay_data().await?;
        for closure in self.deps.store.closures(CLOSURE_BATCH).await? {
            self.remove_sign_in(closure).await;
        }
        Ok(())
    }

    pub async fn run(&self) {
        let mut ticker = interval(CLOSURE_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(error) = self.finish_pending().await {
                tracing::error!(%error, "Account deletion follow-up failed");
            }
        }
    }
}
