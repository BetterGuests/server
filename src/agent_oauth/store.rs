use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{Client, CodeRecord, Connection, Error, Store, TokenRecord};

pub struct PostgresOAuthStore {
    pool: PgPool,
}

impl PostgresOAuthStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn token_from(row: &sqlx::postgres::PgRow) -> Result<TokenRecord, sqlx::Error> {
    Ok(TokenRecord {
        hash: row.try_get(0)?,
        kind: row.try_get(1)?,
        client_id: row.try_get(2)?,
        account_id: row.try_get(3)?,
        family_id: row.try_get(4)?,
        expires_at: row.try_get(5)?,
    })
}

#[async_trait]
impl Store for PostgresOAuthStore {
    async fn create_client(&self, client: &Client) -> Result<(), Error> {
        sqlx::query("INSERT INTO app.oauth_clients (id, name, redirect_uris) VALUES ($1, $2, $3)")
            .bind(&client.id)
            .bind(&client.name)
            .bind(&client.redirect_uris)
            .execute(&self.pool)
            .await
            .map_err(|error| Error::Database("insert oauth client", error))?;
        Ok(())
    }

    async fn client(&self, id: &str) -> Result<Client, Error> {
        let failed = |error| Error::Database("select oauth client", error);
        let row =
            sqlx::query("SELECT id, name, redirect_uris FROM app.oauth_clients WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await
                .map_err(failed)?
                .ok_or(Error::NotFound)?;
        Ok(Client {
            id: row.try_get(0).map_err(failed)?,
            name: row.try_get(1).map_err(failed)?,
            redirect_uris: row.try_get(2).map_err(failed)?,
        })
    }

    async fn save_code(&self, code: &CodeRecord) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO app.oauth_codes (code_hash, client_id, account_id, redirect_uri, code_challenge, family_id, expires_at)
		VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(&code.hash)
        .bind(&code.client_id)
        .bind(code.account_id)
        .bind(&code.redirect_uri)
        .bind(&code.code_challenge)
        .bind(code.family_id)
        .bind(code.expires_at)
        .execute(&self.pool)
        .await
        .map_err(|error| Error::Database("insert oauth code", error))?;
        Ok(())
    }

    async fn consume_code(&self, hash: &str, now: DateTime<Utc>) -> Result<CodeRecord, Error> {
        let failed = |error| Error::Database("consume oauth code", error);
        let row = sqlx::query(
            "UPDATE app.oauth_codes SET used_at = $2
		WHERE code_hash = $1 AND used_at IS NULL AND expires_at > $2
		RETURNING code_hash, client_id, account_id, redirect_uri, code_challenge, family_id, expires_at",
        )
        .bind(hash)
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(failed)?
        .ok_or(Error::NotFound)?;
        Ok(CodeRecord {
            hash: row.try_get(0).map_err(failed)?,
            client_id: row.try_get(1).map_err(failed)?,
            account_id: row.try_get(2).map_err(failed)?,
            redirect_uri: row.try_get(3).map_err(failed)?,
            code_challenge: row.try_get(4).map_err(failed)?,
            family_id: row.try_get(5).map_err(failed)?,
            expires_at: row.try_get(6).map_err(failed)?,
        })
    }

    async fn save_token(&self, token: &TokenRecord) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO app.oauth_tokens (token_hash, kind, client_id, account_id, family_id, expires_at)
		VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(&token.hash)
        .bind(&token.kind)
        .bind(&token.client_id)
        .bind(token.account_id)
        .bind(token.family_id)
        .bind(token.expires_at)
        .execute(&self.pool)
        .await
        .map_err(|error| Error::Database("insert oauth token", error))?;
        Ok(())
    }

    async fn token(&self, hash: &str, now: DateTime<Utc>) -> Result<TokenRecord, Error> {
        let failed = |error| Error::Database("select oauth token", error);
        let row = sqlx::query(
            "SELECT token_hash, kind, client_id, account_id, family_id, expires_at FROM app.oauth_tokens
		WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > $2",
        )
        .bind(hash)
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(failed)?
        .ok_or(Error::NotFound)?;
        token_from(&row).map_err(failed)
    }

    async fn consume_refresh(&self, hash: &str, now: DateTime<Utc>) -> Result<TokenRecord, Error> {
        let failed = |error| Error::Database("consume oauth refresh token", error);
        let row = sqlx::query(
            "UPDATE app.oauth_tokens SET revoked_at = $2
		WHERE token_hash = $1 AND kind = 'refresh' AND revoked_at IS NULL AND expires_at > $2
		RETURNING token_hash, kind, client_id, account_id, family_id, expires_at",
        )
        .bind(hash)
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(failed)?
        .ok_or(Error::NotFound)?;
        token_from(&row).map_err(failed)
    }

    async fn revoke_family_of(&self, hash: &str, now: DateTime<Utc>) -> Result<(), Error> {
        sqlx::query(
            "UPDATE app.oauth_tokens SET revoked_at = $2
		WHERE revoked_at IS NULL AND family_id = (SELECT family_id FROM app.oauth_tokens WHERE token_hash = $1)",
        )
        .bind(hash)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|error| Error::Database("revoke oauth family", error))?;
        Ok(())
    }

    async fn touch(&self, hash: &str, now: DateTime<Utc>) -> Result<(), Error> {
        sqlx::query(
            "UPDATE app.oauth_tokens SET last_used_at = $2::timestamptz
		WHERE token_hash = $1 AND (last_used_at IS NULL OR last_used_at < $2::timestamptz - interval '5 minutes')",
        )
        .bind(hash)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|error| Error::Database("touch oauth token", error))?;
        Ok(())
    }

    async fn connections(
        &self,
        account_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<Vec<Connection>, Error> {
        let failed = |error| Error::Database("list oauth connections", error);
        let rows = sqlx::query(
            "
		SELECT c.id, c.name, max(t.last_used_at), max(t.expires_at) FILTER (WHERE t.kind = 'refresh')
		FROM app.oauth_tokens t JOIN app.oauth_clients c ON c.id = t.client_id
		WHERE t.account_id = $1 AND t.revoked_at IS NULL
		GROUP BY c.id, c.name
		HAVING bool_or(t.kind = 'refresh' AND t.expires_at > $2)
		ORDER BY max(t.created_at) DESC",
        )
        .bind(account_id)
        .bind(now)
        .fetch_all(&self.pool)
        .await
        .map_err(failed)?;
        rows.iter()
            .map(|row| {
                Ok(Connection {
                    client_id: row.try_get(0)?,
                    name: row.try_get(1)?,
                    last_used_at: row.try_get(2)?,
                    expires_at: row.try_get(3)?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(failed)
    }

    async fn revoke_client(
        &self,
        account_id: Uuid,
        client_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), Error> {
        sqlx::query("DELETE FROM app.oauth_codes WHERE account_id = $1 AND client_id = $2")
            .bind(account_id)
            .bind(client_id)
            .execute(&self.pool)
            .await
            .map_err(|error| Error::Database("revoke oauth codes", error))?;
        sqlx::query(
            "UPDATE app.oauth_tokens SET revoked_at = $3
		WHERE account_id = $1 AND client_id = $2 AND revoked_at IS NULL",
        )
        .bind(account_id)
        .bind(client_id)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|error| Error::Database("revoke oauth client", error))?;
        Ok(())
    }

    async fn delete_account(&self, account_id: Uuid) -> Result<(), Error> {
        sqlx::query("DELETE FROM app.oauth_tokens WHERE account_id = $1")
            .bind(account_id)
            .execute(&self.pool)
            .await
            .map_err(|error| Error::Database("delete oauth tokens", error))?;
        sqlx::query("DELETE FROM app.oauth_codes WHERE account_id = $1")
            .bind(account_id)
            .execute(&self.pool)
            .await
            .map_err(|error| Error::Database("delete oauth codes", error))?;
        Ok(())
    }
}
