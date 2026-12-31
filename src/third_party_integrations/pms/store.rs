use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::personal_tokens::TokenVault;
use super::{
    Connection, ConnectionBook, ConnectionRecorder, Error, KeptTokens, Link, LinkedProperty,
    PropertyLinks, ProviderName, SealedTokens, SignInVault,
};
use crate::db;
use crate::listings::{BoxError, HostPms};

#[derive(Clone)]
pub struct PostgresConnectionStore {
    pub pool: PgPool,
}

impl PostgresConnectionStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn failed(context: &'static str) -> impl FnOnce(sqlx::Error) -> Error {
    move |error| Error::Context(context.to_owned(), Box::new(Error::Other(error.into())))
}

fn unavailable(error: sqlx::Error) -> Error {
    Error::Other(error.into())
}

async fn ensure_host_account(tx: &mut db::Tx, host_id: Uuid) -> Result<(), Error> {
    sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
        .bind(host_id)
        .execute(&mut **tx)
        .await
        .map_err(failed("ensure host account"))?;
    Ok(())
}

#[async_trait]
impl ConnectionRecorder for PostgresConnectionStore {
    async fn record(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(unavailable)?;
        ensure_host_account(&mut tx, host_id).await?;
        sqlx::query(
            "
			INSERT INTO app.host_pms_connections (host_id, provider) VALUES ($1, $2)
			ON CONFLICT (host_id, provider) DO NOTHING",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .execute(&mut *tx)
        .await
        .map_err(failed("record property system connection"))?;
        tx.commit().await.map_err(unavailable)
    }

    async fn imported(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(unavailable)?;
        sqlx::query(
            "
			UPDATE app.host_pms_connections SET last_imported_at = now()
			WHERE host_id = $1 AND provider = $2",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .execute(&mut *tx)
        .await
        .map_err(failed("record property system import"))?;
        tx.commit().await.map_err(unavailable)
    }
}

fn kept_from(row: &PgRow) -> Result<KeptTokens, sqlx::Error> {
    Ok(KeptTokens {
        tokens: SealedTokens {
            sealed: row.try_get(0)?,
            access_expires_at: row.try_get(1)?,
        },
        generation: row.try_get(2)?,
    })
}

#[async_trait]
impl SignInVault for PostgresConnectionStore {
    async fn keep(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        tokens: &SealedTokens,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(unavailable)?;
        ensure_host_account(&mut tx, host_id).await?;
        sqlx::query(
            "
			INSERT INTO app.host_pms_sign_ins (host_id, provider, sealed_tokens, access_expires_at)
			VALUES ($1, $2, $3, $4)
			ON CONFLICT (host_id, provider) DO UPDATE SET
				sealed_tokens = EXCLUDED.sealed_tokens,
				access_expires_at = EXCLUDED.access_expires_at,
				generation = app.host_pms_sign_ins.generation + 1,
				updated_at = now()",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .bind(&tokens.sealed)
        .bind(tokens.access_expires_at)
        .execute(&mut *tx)
        .await
        .map_err(failed("keep property system sign in"))?;
        tx.commit().await.map_err(unavailable)
    }

    async fn kept(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
    ) -> Result<Option<KeptTokens>, Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(unavailable)?;
        let row = sqlx::query(
            "
			SELECT sealed_tokens, access_expires_at, generation FROM app.host_pms_sign_ins
			WHERE host_id = $1 AND provider = $2",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("read property system sign in"))?;
        tx.commit().await.map_err(unavailable)?;
        row.as_ref()
            .map(kept_from)
            .transpose()
            .map_err(failed("read property system sign in"))
    }

    async fn replace(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        generation: i64,
        tokens: &SealedTokens,
    ) -> Result<bool, Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(unavailable)?;
        let replaced = sqlx::query(
            "
			UPDATE app.host_pms_sign_ins SET
				sealed_tokens = $4,
				access_expires_at = $5,
				generation = generation + 1,
				updated_at = now()
			WHERE host_id = $1 AND provider = $2 AND generation = $3",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .bind(generation)
        .bind(&tokens.sealed)
        .bind(tokens.access_expires_at)
        .execute(&mut *tx)
        .await
        .map_err(failed("replace property system sign in"))?
        .rows_affected()
            == 1;
        tx.commit().await.map_err(unavailable)?;
        Ok(replaced)
    }

    async fn forget(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        generation: i64,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(unavailable)?;
        sqlx::query(
            "
			DELETE FROM app.host_pms_sign_ins
			WHERE host_id = $1 AND provider = $2 AND generation = $3",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .bind(generation)
        .execute(&mut *tx)
        .await
        .map_err(failed("forget property system sign in"))?;
        tx.commit().await.map_err(unavailable)
    }
}

#[async_trait]
impl PropertyLinks for PostgresConnectionStore {
    async fn link(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        links: &[Link],
    ) -> Result<(), Error> {
        let listing_ids: Vec<Uuid> = links.iter().map(|link| link.listing_id).collect();
        let property_ids: Vec<&str> = links.iter().map(|link| link.property_id.as_str()).collect();
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(unavailable)?;
        sqlx::query(
            "
			INSERT INTO app.listing_pms_properties (listing_id, host_id, provider, property_id)
			SELECT l.id, l.host_id, $2, wanted.property_id
			FROM unnest($3::uuid[], $4::text[]) AS wanted (listing_id, property_id)
			JOIN app.listings l ON l.id = wanted.listing_id AND l.host_id = $1
			WHERE length(wanted.property_id) BETWEEN 1 AND 200
			ON CONFLICT DO NOTHING",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .bind(&listing_ids)
        .bind(&property_ids)
        .execute(&mut *tx)
        .await
        .map_err(failed("link listings to their property system"))?;
        tx.commit().await.map_err(unavailable)
    }

    async fn relink(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        links: &[Link],
    ) -> Result<(), Error> {
        let listing_ids: Vec<Uuid> = links.iter().map(|link| link.listing_id).collect();
        let property_ids: Vec<&str> = links.iter().map(|link| link.property_id.as_str()).collect();
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(unavailable)?;
        sqlx::query(
            "
			DELETE FROM app.listing_pms_properties
			WHERE host_id = $1
			  AND (listing_id = ANY($3) OR (provider = $2 AND property_id = ANY($4)))",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .bind(&listing_ids)
        .bind(&property_ids)
        .execute(&mut *tx)
        .await
        .map_err(failed("drop earlier property system links"))?;
        let linked = sqlx::query(
            "
			INSERT INTO app.listing_pms_properties (listing_id, host_id, provider, property_id)
			SELECT l.id, l.host_id, $2, wanted.property_id
			FROM unnest($3::uuid[], $4::text[]) AS wanted (listing_id, property_id)
			JOIN app.listings l ON l.id = wanted.listing_id AND l.host_id = $1",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .bind(&listing_ids)
        .bind(&property_ids)
        .execute(&mut *tx)
        .await
        .map_err(failed("match listings to their property system"))?
        .rows_affected();
        if linked != links.len() as u64 {
            return Err(Error::Other("a matched listing is not the host's".into()));
        }
        tx.commit().await.map_err(unavailable)
    }

    async fn linked(&self, host_id: Uuid, provider: &ProviderName) -> Result<Vec<Link>, Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(unavailable)?;
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "
			SELECT listing_id, property_id FROM app.listing_pms_properties
			WHERE host_id = $1 AND provider = $2",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("list property system links"))?;
        tx.commit().await.map_err(unavailable)?;
        Ok(rows
            .into_iter()
            .map(|(listing_id, property_id)| Link {
                listing_id,
                property_id,
            })
            .collect())
    }

    async fn property_for(&self, listing_id: Uuid) -> Result<Option<LinkedProperty>, Error> {
        let mut tx = db::public_tx(&self.pool).await.map_err(unavailable)?;
        let row: Option<(Uuid, String, String)> = sqlx::query_as(
            "SELECT host_id, provider, property_id FROM app.listing_pms_property($1)",
        )
        .bind(listing_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("read listing property system link"))?;
        tx.commit().await.map_err(unavailable)?;
        Ok(row.map(|(host_id, provider, property_id)| LinkedProperty {
            host_id,
            provider: ProviderName::from(provider.as_str()),
            property_id,
        }))
    }

    async fn awaits_calendar(&self, listing_id: Uuid) -> Result<bool, Error> {
        let mut tx = db::public_tx(&self.pool).await.map_err(unavailable)?;
        let awaits = sqlx::query_scalar("SELECT app.listing_awaits_calendar($1)")
            .bind(listing_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(failed("check whether the listing awaits its calendar"))?;
        tx.commit().await.map_err(unavailable)?;
        Ok(awaits)
    }
}

#[async_trait]
impl ConnectionBook for PostgresConnectionStore {
    async fn list(&self, host_id: Uuid) -> Result<Vec<Connection>, Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(unavailable)?;
        let rows: Vec<(String, DateTime<Utc>, Option<DateTime<Utc>>)> = sqlx::query_as(
            "
			SELECT provider, connected_at, last_imported_at
			FROM app.host_pms_connections
			WHERE host_id = $1
			ORDER BY connected_at, provider",
        )
        .bind(host_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("list property system connections"))?;
        tx.commit().await.map_err(unavailable)?;
        Ok(rows
            .into_iter()
            .map(|(provider, connected_at, last_imported_at)| Connection {
                provider,
                connected_at,
                last_imported_at,
            })
            .collect())
    }

    async fn disconnect(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(unavailable)?;
        sqlx::query(
            "UPDATE app.listings SET left_unlinked_at = now()
             WHERE host_id = $1 AND $2 = 'hospitable' AND app.listing_awaits_calendar(id)",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .execute(&mut *tx)
        .await
        .map_err(failed("keep unlinked listings closed"))?;
        sqlx::query("DELETE FROM app.host_pms_sign_ins WHERE host_id = $1 AND provider = $2")
            .bind(host_id)
            .bind(provider.as_str())
            .execute(&mut *tx)
            .await
            .map_err(failed("delete kept property system sign in"))?;
        sqlx::query("DELETE FROM app.host_pms_connections WHERE host_id = $1 AND provider = $2")
            .bind(host_id)
            .bind(provider.as_str())
            .execute(&mut *tx)
            .await
            .map_err(failed("disconnect property system"))?;
        tx.commit().await.map_err(unavailable)
    }
}

#[async_trait]
impl HostPms for PostgresConnectionStore {
    async fn connected(&self, host_id: Uuid) -> Result<bool, BoxError> {
        let checked = async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let connected: bool = sqlx::query_scalar(
                "
				SELECT EXISTS (
					SELECT 1 FROM app.host_pms_connections
					WHERE host_id = $1 AND provider = ANY($2::text[])
				)",
            )
            .bind(host_id)
            .bind(
                ProviderName::WITH_CHECKOUT_PAGE
                    .map(|provider| provider.as_str().to_owned())
                    .to_vec(),
            )
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok::<_, sqlx::Error>(connected)
        };
        checked
            .await
            .map_err(|error| failed("check property system connection")(error).into())
    }

    async fn has_checkout_page(&self, listing_id: Uuid) -> Result<bool, BoxError> {
        let has_link = async {
            let mut tx = db::public_tx(&self.pool).await?;
            let found: Option<bool> = sqlx::query_scalar(
                "SELECT booking_url IS NOT NULL FROM app.listings WHERE id = $1",
            )
            .bind(listing_id)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok::<_, sqlx::Error>(found.unwrap_or_default())
        };
        if has_link.await.map_err(failed("check booking link"))? {
            return Ok(true);
        }
        let linked = self.property_for(listing_id).await?;
        Ok(linked.is_some_and(|place| place.provider.gives_checkout_page()))
    }
}

#[async_trait]
impl TokenVault for PostgresConnectionStore {
    async fn keep_token(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        sealed: &str,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(unavailable)?;
        ensure_host_account(&mut tx, host_id).await?;
        sqlx::query(
            "
			INSERT INTO app.host_pms_tokens (host_id, provider, sealed_token) VALUES ($1, $2, $3)
			ON CONFLICT (host_id, provider) DO UPDATE SET
				sealed_token = EXCLUDED.sealed_token,
				updated_at = now()",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .bind(sealed)
        .execute(&mut *tx)
        .await
        .map_err(failed("keep personal access token"))?;
        tx.commit().await.map_err(unavailable)
    }

    async fn kept_token(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
    ) -> Result<Option<String>, Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(unavailable)?;
        let sealed: Option<String> = sqlx::query_scalar(
            "SELECT sealed_token FROM app.host_pms_tokens WHERE host_id = $1 AND provider = $2",
        )
        .bind(host_id)
        .bind(provider.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("read personal access token"))?;
        tx.commit().await.map_err(unavailable)?;
        Ok(sealed)
    }

    async fn forget_token(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id)
            .await
            .map_err(unavailable)?;
        sqlx::query("DELETE FROM app.host_pms_tokens WHERE host_id = $1 AND provider = $2")
            .bind(host_id)
            .bind(provider.as_str())
            .execute(&mut *tx)
            .await
            .map_err(failed("forget personal access token"))?;
        tx.commit().await.map_err(unavailable)
    }
}
