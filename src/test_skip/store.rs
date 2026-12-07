use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use super::{Booking, Error, Move, Store};
use crate::db;

const EXCLUSION_VIOLATION: &str = "23P01";

pub struct PostgresTimeSkipStore {
    pool: PgPool,
}

impl PostgresTimeSkipStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl Store for PostgresTimeSkipStore {
    async fn booking(&self, member_id: Uuid, booking_id: Uuid) -> Result<Booking, Error> {
        let found = async {
            let mut tx = db::user_tx(&self.pool, member_id).await?;
            let found: Option<(String, i32, String)> =
                sqlx::query_as("SELECT status, nights, time_zone FROM app.test_booking($1)")
                    .bind(booking_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            tx.commit().await?;
            Ok(found)
        };
        let (status, nights, time_zone) = found
            .await
            .map_err(|error| Error::Database("read test booking: select test booking", error))?
            .ok_or(Error::NotTestBooking)?;
        Ok(Booking {
            status,
            nights,
            time_zone,
        })
    }

    async fn move_booking(
        &self,
        member_id: Uuid,
        booking_id: Uuid,
        to: &Move,
    ) -> Result<(), Error> {
        let moved = async {
            let mut tx = db::user_tx(&self.pool, member_id).await?;
            let moved: bool =
                sqlx::query_scalar("SELECT app.move_test_booking($1, $2, $3, $4::time)")
                    .bind(booking_id)
                    .bind(to.starts_on)
                    .bind(to.ends_on)
                    .bind(&to.check_out_time)
                    .fetch_one(&mut *tx)
                    .await?;
            tx.commit().await?;
            Ok(moved)
        };
        match moved.await {
            Ok(true) => Ok(()),
            Ok(false) => Err(Error::NotTestBooking),
            Err(error) if db::error_code(&error).as_deref() == Some(EXCLUSION_VIOLATION) => {
                Err(Error::DatesTaken)
            }
            Err(error) => Err(Error::Database(
                "move test booking: update test booking dates",
                error,
            )),
        }
    }
}
