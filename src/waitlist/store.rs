use async_trait::async_trait;
use sqlx::PgPool;

use super::{Error, Signup, Store};

pub struct PostgresWaitlistStore {
    pool: PgPool,
}

impl PostgresWaitlistStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl Store for PostgresWaitlistStore {
    async fn add(&self, signup: &Signup) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO app.waitlist_signups (id, email, country) VALUES ($1, $2, NULLIF($3, '')) ON CONFLICT DO NOTHING",
        )
        .bind(signup.id)
        .bind(&signup.email)
        .bind(&signup.country)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
