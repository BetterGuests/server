use async_trait::async_trait;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{Address, Due, Error, ScanResult, Store};

const AUTO_APPROVED_OUTCOME: &str = "approved";

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Context(context, Box::new(error))
}

#[derive(Clone)]
pub struct PostgresStore {
    pool: PgPool,
    auto_approve: bool,
}

impl PostgresStore {
    pub fn new(pool: PgPool, auto_approve: bool) -> Self {
        Self { pool, auto_approve }
    }
}

#[async_trait]
impl Store for PostgresStore {
    async fn due_for_scan(&self, limit: i32) -> Result<Vec<Due>, Error> {
        let rows = sqlx::query(
            "
		SELECT id, object_key, content_type, owner_name, id_name, address_line1, city, postal_code
		FROM app.property_proofs_due_for_scan($1)",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(failed("query proofs due for scan"))?;
        rows.iter()
            .map(|row| {
                Ok(Due {
                    proof_id: row.try_get(0)?,
                    object_key: row.try_get(1)?,
                    content_type: row.try_get(2)?,
                    owner_name: row.try_get(3)?,
                    id_name: row.try_get(4)?,
                    address: Address {
                        line1: row.try_get(5)?,
                        city: row.try_get(6)?,
                        postal_code: row.try_get(7)?,
                    },
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(failed("scan proof due for scan"))
    }

    async fn record(&self, result: &ScanResult) -> Result<bool, Error> {
        let outcome: String = sqlx::query_scalar(
            "SELECT app.record_property_proof_scan($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(result.proof_id)
        .bind(&result.found_name)
        .bind(result.name_verdict.as_str())
        .bind(result.address_matched)
        .bind(&result.excerpt)
        .bind(&result.error)
        .bind(result.scanned_at)
        .bind(result.document_date)
        .bind(self.auto_approve)
        .fetch_one(&self.pool)
        .await
        .map_err(failed("record proof scan"))?;
        Ok(outcome == AUTO_APPROVED_OUTCOME)
    }

    async fn record_failure(&self, proof_id: Uuid) -> Result<(), Error> {
        sqlx::query("SELECT app.record_property_proof_scan_failure($1)")
            .bind(proof_id)
            .execute(&self.pool)
            .await
            .map_err(failed("record failed proof scan"))?;
        Ok(())
    }

    async fn forget_deleted_text(&self) -> Result<i32, Error> {
        sqlx::query_scalar("SELECT app.forget_property_proof_scan_text()")
            .fetch_one(&self.pool)
            .await
            .map_err(failed("forget scan text"))
    }
}
