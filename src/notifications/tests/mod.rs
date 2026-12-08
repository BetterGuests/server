mod database;
mod mail;
mod planning;
mod trip;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use uuid::Uuid;

use super::*;
use crate::auth::BoxError;

#[derive(Default)]
struct MailQueue {
    pending: Vec<PendingEmail>,
    attempts: Mutex<HashMap<Uuid, bool>>,
}

impl MailQueue {
    fn holding(pending: Vec<PendingEmail>) -> Arc<Self> {
        Arc::new(Self {
            pending,
            attempts: Mutex::default(),
        })
    }

    fn attempts(&self) -> HashMap<Uuid, bool> {
        self.attempts.lock().unwrap().clone()
    }
}

#[async_trait]
impl EmailQueue for MailQueue {
    async fn awaiting_email(&self, _: i32, _: bool) -> Result<Vec<PendingEmail>, Error> {
        Ok(self.pending.clone())
    }

    async fn record_email_attempt(&self, id: Uuid, delivered: bool) -> Result<(), Error> {
        self.attempts.lock().unwrap().insert(id, delivered);
        Ok(())
    }
}

#[derive(Default)]
struct Sender {
    sent: Mutex<Vec<Email>>,
    fail: &'static str,
}

impl Sender {
    fn sent(&self) -> Vec<Email> {
        self.sent.lock().unwrap().clone()
    }
}

#[async_trait]
impl EmailSender for Sender {
    async fn send(&self, email: &Email) -> Result<(), BoxError> {
        if email.to == self.fail {
            return Err("rejected".into());
        }
        self.sent.lock().unwrap().push(email.clone());
        Ok(())
    }
}

struct Addresses;

#[async_trait]
impl EmailAddresses for Addresses {
    async fn verified_email(&self, _: Uuid) -> Result<String, BoxError> {
        Ok("host@example.com".to_owned())
    }
}
