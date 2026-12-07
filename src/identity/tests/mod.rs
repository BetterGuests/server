mod assess;
mod auto_approve;
mod barcode_law;
mod barcode_law_integration;
mod core;
mod face;
mod face_guards;
mod face_store;
mod intake;
mod mrz;
mod mrz_repair;
mod name;
mod reader_real_tools;
mod service_http;
mod store;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, Months, NaiveDate, TimeZone, Utc};
use jpeg_encoder::{ColorType, Encoder};
use sqlx::PgPool;
use tokio::sync::MutexGuard;
use uuid::Uuid;

use super::*;
use crate::testing;

pub(super) const TEST_SECRET: &[u8] = b"0123456789abcdef0123456789abcdef-test-only";

pub(super) fn day(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("valid date")
}

pub(super) fn instant(year: i32, month: u32, day: u32, hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, hour, 0, 0)
        .single()
        .expect("valid instant")
}

pub(super) fn years_from(from: DateTime<Utc>, years: u32) -> NaiveDate {
    from.date_naive()
        .checked_add_months(Months::new(years * 12))
        .expect("valid date")
}

#[derive(Default)]
pub(super) struct MemoryObjects {
    pub objects: Mutex<HashMap<String, Vec<u8>>>,
}

impl MemoryObjects {
    pub fn count(&self) -> usize {
        self.objects.lock().expect("objects").len()
    }

    pub fn has(&self, key: &str) -> bool {
        self.objects.lock().expect("objects").contains_key(key)
    }
}

#[async_trait]
impl Objects for MemoryObjects {
    async fn write(&self, key: &str, _: &str, data: &[u8]) -> anyhow::Result<()> {
        self.objects
            .lock()
            .expect("objects")
            .insert(key.to_owned(), data.to_vec());
        Ok(())
    }

    async fn read(&self, key: &str, _: i64) -> anyhow::Result<Vec<u8>> {
        self.objects
            .lock()
            .expect("objects")
            .get(key)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no such object"))
    }

    async fn remove(&self, key: &str) -> anyhow::Result<()> {
        self.objects.lock().expect("objects").remove(key);
        Ok(())
    }
}

#[derive(Clone, Default)]
pub(super) struct ScriptedReader {
    pub license: LicenseFacts,
    pub passport: PassportFacts,
    pub failure: Option<&'static str>,
    pub license_reads: Arc<AtomicUsize>,
}

impl ScriptedReader {
    fn answer<T>(&self, facts: T) -> Result<T, Error> {
        match self.failure {
            Some(message) => Err(Error::Internal(message.to_owned())),
            None => Ok(facts),
        }
    }

    pub fn reads(&self) -> usize {
        self.license_reads.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Reader for ScriptedReader {
    async fn read_license(&self, _: &[u8]) -> Result<LicenseFacts, Error> {
        self.license_reads.fetch_add(1, Ordering::SeqCst);
        self.answer(self.license.clone())
    }

    async fn read_passport(&self, _: &[u8]) -> Result<PassportFacts, Error> {
        self.answer(self.passport.clone())
    }
}

pub(super) struct NoStore;

#[async_trait]
impl Store for NoStore {
    async fn start(&self, _: Uuid, _: &str) -> Result<Started, Error> {
        unimplemented!("no store")
    }

    async fn claim(&self, _: Uuid, _: &str) -> Result<Session, Error> {
        unimplemented!("no store")
    }

    async fn session(&self, _: Uuid, _: Uuid) -> Result<Session, Error> {
        unimplemented!("no store")
    }

    async fn latest(&self, _: Uuid) -> Result<Session, Error> {
        unimplemented!("no store")
    }

    async fn save_document(
        &self,
        _: Uuid,
        _: Uuid,
        _: DocumentType,
        _: &Document,
    ) -> Result<Option<String>, Error> {
        unimplemented!("no store")
    }

    async fn submit(&self, _: Uuid, _: Uuid, _: &Issuer) -> Result<Submission, Error> {
        unimplemented!("no store")
    }

    async fn record_outcome(
        &self,
        _: Uuid,
        _: Uuid,
        _: Action,
        _: &Outcome,
    ) -> Result<Session, Error> {
        unimplemented!("no store")
    }

    async fn cancel(&self, _: Uuid, _: Uuid) -> Result<Session, Error> {
        unimplemented!("no store")
    }

    async fn review_queue(&self, _: Uuid, _: i64) -> Result<Vec<Session>, Error> {
        unimplemented!("no store")
    }

    async fn review_item(&self, _: Uuid, _: Uuid) -> Result<ReviewItem, Error> {
        unimplemented!("no store")
    }

    async fn review_document(&self, _: Uuid, _: Uuid, _: Uuid) -> Result<Document, Error> {
        unimplemented!("no store")
    }

    async fn decide(
        &self,
        _: Uuid,
        _: Uuid,
        _: Action,
        _: DecisionReason,
    ) -> Result<Session, Error> {
        unimplemented!("no store")
    }

    async fn auto_approve(&self, _: Uuid, _: Uuid) -> Result<Session, Error> {
        unimplemented!("no store")
    }
}

pub(super) fn storeless(objects: Option<Arc<MemoryObjects>>) -> Service {
    Service::new(
        Arc::new(NoStore),
        objects.map(|objects| objects as Arc<dyn Objects>),
        None,
    )
}

pub(super) fn synthetic_photo() -> Vec<u8> {
    let (width, height) = (1000u16, 700u16);
    let mut pixels = Vec::new();
    for y in 0..u32::from(height) {
        for x in 0..u32::from(width) {
            let shade = ((x * 7 + y * 3) % 200) as u8;
            pixels.extend_from_slice(&[shade, shade, 255 - shade]);
        }
    }
    let mut out = Vec::new();
    Encoder::new(&mut out, 85)
        .encode(&pixels, width, height, ColorType::Rgb)
        .expect("encode photo");
    out
}

static DATABASE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) struct Fixture {
    pub pool: PgPool,
    pub admin: PgPool,
    pub store: Arc<PostgresStore>,
    pub objects: Arc<MemoryObjects>,
    admins: Mutex<Vec<Uuid>>,
    notified: Mutex<Vec<Uuid>>,
    _serial: MutexGuard<'static, ()>,
}

impl Fixture {
    pub async fn new() -> Option<Self> {
        let pool = testing::pool().await?;
        let admin = testing::superuser_pool().await?;
        let serial = DATABASE.lock().await;
        Some(Self {
            store: Arc::new(PostgresStore::new(pool.clone())),
            pool,
            admin,
            objects: Arc::default(),
            admins: Mutex::default(),
            notified: Mutex::default(),
            _serial: serial,
        })
    }

    pub async fn account(&self) -> Uuid {
        testing::signed_up_account(&self.pool).await
    }

    pub fn service(&self, reader: ScriptedReader) -> Service {
        Service::new(
            self.store.clone(),
            Some(self.objects.clone()),
            Some(Arc::new(reader)),
        )
    }

    pub async fn make_admin(&self, account_id: Uuid) {
        sqlx::query("INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)")
            .bind(account_id)
            .bind(format!("{account_id}@team.test"))
            .execute(&self.admin)
            .await
            .expect("make admin");
        self.admins.lock().expect("admins").push(account_id);
    }

    pub fn forget_notifications_of(&self, account_ids: &[Uuid]) {
        self.notified
            .lock()
            .expect("notified")
            .extend_from_slice(account_ids);
    }

    pub async fn passed_verification(&self, account_id: Uuid) -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM app.identity_verifications
		WHERE account_id = $1 AND status = 'completed' AND revoked_at IS NULL
		  AND (review_state IS NULL OR review_state = 'cleared'))",
        )
        .bind(account_id)
        .fetch_one(&self.admin)
        .await
        .expect("verification")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let admins = std::mem::take(self.admins.get_mut().expect("admins"));
        let notified = std::mem::take(self.notified.get_mut().expect("notified"));
        if admins.is_empty() && notified.is_empty() {
            return;
        }
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("cleanup runtime");
            runtime.block_on(async {
                let Some(admin) = testing::superuser_pool().await else {
                    return;
                };
                for statement in [
                    "DELETE FROM app.notifications WHERE account_id = ANY($1)",
                    "DELETE FROM app.admin_accounts WHERE account_id = ANY($1)",
                ] {
                    let ids = if statement.contains("notifications") {
                        &notified
                    } else {
                        &admins
                    };
                    let _ = sqlx::query(statement).bind(ids).execute(&admin).await;
                }
            });
        })
        .join()
        .expect("cleanup thread");
    }
}
