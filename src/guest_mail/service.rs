use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use tokio::time::{Instant, MissedTickBehavior};
use uuid::Uuid;

use super::Error;
use super::settings::Settings;
use super::store::{Incoming, Outgoing, PostgresStore, Said};
use super::text::{self, mailbox};
use crate::direct_checkout::{BookingEmails, GuestContacts, Stay};
use crate::email::{Letter, ReceivedEmail, ResendClient};
use crate::messages::Publisher;
use crate::site_bookings::{announce, without_contact_details};
use crate::third_party_integrations::pms::HospitableBookings;
use crate::web;

const LOOK_FOR_WORK_EVERY: Duration = Duration::from_secs(10);
const FORGET_EVERY: Duration = Duration::from_secs(60 * 60);
const MOST_TRIES: i32 = 12;
const TRIES_WITH_FILES: i32 = 3;
const LONGEST_NAME: usize = 80;
const ADDRESS_LETTERS: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
const RECEIVED_EVENT: &str = "email.received";
const HOSPITABLE_DOMAIN: &str = "hospitable.com";
const HOSPITABLE_CHAT_DOMAIN: &str = "messaging.hospitable.com";
const FILE_LEFT_OUT: &str = "[A file came with this email. We could not pass it on.]";
const NO_SUBJECT: &str = "(no subject)";
const NO_TEXT: &str = "(This email has no text.)";

fn new_address(domain: &str) -> String {
    let letters: String = rand::random::<[u8; 16]>()
        .iter()
        .map(|byte| char::from(ADDRESS_LETTERS[usize::from(byte % 32)]))
        .collect();
    format!("stay-{letters}@{domain}")
}

fn from_line(name: &str, address: &str) -> String {
    let (name, _) = mailbox(&format!("{name}<{address}>"));
    let name: String = name.chars().take(LONGEST_NAME).collect();
    format!("\"{}\" <{address}>", name.trim())
}

pub struct BookingAddresses {
    store: PostgresStore,
    settings: Settings,
}

impl BookingAddresses {
    pub fn new(store: PostgresStore, settings: Settings) -> Self {
        Self { store, settings }
    }
}

#[async_trait]
impl BookingEmails for BookingAddresses {
    async fn address_for(
        &self,
        guest_id: Uuid,
        host_id: Uuid,
        stay: &Stay,
        own_email: &str,
    ) -> Option<String> {
        if !self.settings.on_for(host_id)
            || own_email.is_empty()
            || self.settings.is_ours(own_email)
        {
            return None;
        }
        let opened = self
            .store
            .open_address(
                guest_id,
                stay.listing_id,
                stay.starts_on,
                stay.ends_on,
                &new_address(&self.settings.domain),
            )
            .await;
        opened.unwrap_or_else(|error| {
            tracing::error!(listing_id = %stay.listing_id, %error, "A guest books with their own email");
            None
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum Refusal {
    #[error("the signature is missing, too old or wrong")]
    Signature,
    #[error("the event could not be read: {0}")]
    Unreadable(serde_json::Error),
    #[error("save the event: {0}")]
    NotSaved(Error),
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    data: serde_json::Value,
}

#[derive(Deserialize)]
struct Received {
    email_id: String,
    #[serde(default, deserialize_with = "web::null_as_default")]
    to: Vec<String>,
    #[serde(default, deserialize_with = "web::null_as_default")]
    cc: Vec<String>,
    #[serde(default, deserialize_with = "web::null_as_default")]
    bcc: Vec<String>,
    #[serde(default, deserialize_with = "web::null_as_default")]
    received_for: Vec<String>,
}

pub struct Receiver {
    store: PostgresStore,
    settings: Settings,
}

impl Receiver {
    pub fn new(store: PostgresStore, settings: Settings) -> Self {
        Self { store, settings }
    }

    pub(super) async fn receive(
        &self,
        id: &str,
        timestamp: &str,
        signatures: &str,
        body: &[u8],
        now: DateTime<Utc>,
    ) -> Result<(), Refusal> {
        if !self
            .settings
            .secret
            .signed(id, timestamp, signatures, body, now)
        {
            return Err(Refusal::Signature);
        }
        let event: Event = serde_json::from_slice(body).map_err(Refusal::Unreadable)?;
        if event.kind != RECEIVED_EVENT {
            return Ok(());
        }
        let received: Received = serde_json::from_value(event.data).map_err(Refusal::Unreadable)?;
        let recipients: BTreeSet<String> = [
            received.received_for,
            received.to,
            received.cc,
            received.bcc,
        ]
        .iter()
        .flatten()
        .map(|recipient| mailbox(recipient).1)
        .filter(|address| self.settings.is_ours(address))
        .collect();
        if recipients.is_empty() {
            return Ok(());
        }
        let recipients: Vec<String> = recipients.into_iter().collect();
        let saved = self
            .store
            .receive(&received.email_id, &recipients)
            .await
            .map_err(Refusal::NotSaved)?;
        if saved == 0 {
            tracing::warn!(
                email_id = received.email_id,
                "An email came for no current booking, or came twice"
            );
        }
        Ok(())
    }
}

pub struct Relay {
    store: PostgresStore,
    settings: Settings,
    mail: Arc<ResendClient>,
    contacts: Arc<dyn GuestContacts>,
    hospitable: HospitableBookings,
    publisher: Arc<dyn Publisher>,
}

impl Relay {
    pub fn new(
        store: PostgresStore,
        settings: Settings,
        mail: Arc<ResendClient>,
        contacts: Arc<dyn GuestContacts>,
        hospitable: HospitableBookings,
        publisher: Arc<dyn Publisher>,
    ) -> Self {
        Self {
            store,
            settings,
            mail,
            contacts,
            hospitable,
            publisher,
        }
    }

    pub async fn run(&self) {
        let mut ticker = tokio::time::interval(LOOK_FOR_WORK_EVERY);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut forgot_at: Option<Instant> = None;
        loop {
            ticker.tick().await;
            if let Err(error) = self.sweep().await {
                tracing::error!(%error, "Pass on booking emails");
            }
            if forgot_at.is_none_or(|forgot| forgot.elapsed() >= FORGET_EVERY) {
                match self.store.forget_old().await {
                    Ok(()) => forgot_at = Some(Instant::now()),
                    Err(error) => tracing::error!(%error, "Forget old booking emails"),
                }
            }
        }
    }

    pub async fn sweep(&self) -> Result<(), Error> {
        while let Some(incoming) = self.store.claim_incoming().await? {
            match self.pass_on(&incoming).await {
                Ok(()) => self.store.finish_incoming(&incoming).await?,
                Err(error @ Error::Database { .. }) => return Err(error),
                Err(error) if incoming.tried >= MOST_TRIES => {
                    tracing::error!(email_id = incoming.email_id, %error, "A booking email was never passed on");
                    self.store.finish_incoming(&incoming).await?;
                }
                Err(error) => {
                    tracing::warn!(email_id = incoming.email_id, %error, "A booking email will be tried again");
                }
            }
        }
        while let Some(outgoing) = self.store.claim_outgoing().await? {
            self.send_to_hospitable(&outgoing).await?;
        }
        let missed = self.store.give_up_on_old_messages().await?;
        if missed > 0 {
            tracing::error!(
                missed,
                "Guest messages did not show up in Hospitable, so the hosts get our own email"
            );
        }
        Ok(())
    }

    async fn pass_on(&self, incoming: &Incoming) -> Result<(), Error> {
        let mail = self.mail.received(&incoming.email_id).await?;
        let (name, from) = mailbox(&mail.from);
        if self.settings.is_ours(&from) {
            return Ok(());
        }
        let guest = self
            .contacts
            .contact(incoming.guest_id)
            .await
            .map_err(Error::Contact)?;
        let own_email = guest.email.trim();
        if own_email.is_empty() || self.settings.is_ours(own_email) {
            return Err(Error::NowhereToForward);
        }
        if from.eq_ignore_ascii_case(own_email) {
            if !mail.authentication.is_proven() {
                tracing::warn!(
                    email_id = incoming.email_id,
                    "An email could not be proven to come from the guest, so it was dropped"
                );
                return Ok(());
            }
            return self.guest_answered(incoming, &mail).await;
        }
        let domain = text::domain(&from);
        if domain == HOSPITABLE_DOMAIN || domain.ends_with(&format!(".{HOSPITABLE_DOMAIN}")) {
            if mail.authentication.is_forged() {
                tracing::warn!(
                    email_id = incoming.email_id,
                    "An email only claimed to come from Hospitable, so it was dropped"
                );
                return Ok(());
            }
            if mail.authentication.is_proven() {
                self.hospitable_wrote(incoming, &mail, &from).await?;
            } else {
                tracing::warn!(
                    email_id = incoming.email_id,
                    "An email could not be proven to come from Hospitable, so it was only forwarded"
                );
            }
        }
        self.forward(incoming, mail, &name, own_email).await
    }

    async fn guest_answered(&self, incoming: &Incoming, mail: &ReceivedEmail) -> Result<(), Error> {
        if text::sent_by_a_machine(&mail.headers) {
            return Ok(());
        }
        let mut body = without_contact_details(&text::new_part(&mail.text, &mail.html));
        if body.is_empty() {
            if mail.attachments.is_empty() {
                return Ok(());
            }
            FILE_LEFT_OUT.clone_into(&mut body);
        }
        self.post(incoming, false, &text::key(&body), &body).await
    }

    async fn hospitable_wrote(
        &self,
        incoming: &Incoming,
        mail: &ReceivedEmail,
        from: &str,
    ) -> Result<(), Error> {
        let is_chat = |address: &str| text::domain(address) == HOSPITABLE_CHAT_DOMAIN;
        let answer_to = mail
            .reply_to
            .iter()
            .map(|reply_to| mailbox(reply_to).1)
            .find(|address| is_chat(address))
            .or_else(|| is_chat(from).then(|| from.to_owned()));
        self.store
            .hear_from_hospitable(
                &incoming.address,
                answer_to.as_deref(),
                &mail.subject,
                &mail.message_id,
            )
            .await?;
        if !is_chat(from) {
            return Ok(());
        }
        let Some(body) = text::host_message(&mail.text, &mail.html) else {
            tracing::warn!(
                email_id = incoming.email_id,
                "A Hospitable message could not be read, so it was only forwarded"
            );
            return Ok(());
        };
        let shown = without_contact_details(&body);
        self.post(incoming, true, &text::key(&body), &shown).await
    }

    async fn post(
        &self,
        incoming: &Incoming,
        by_host: bool,
        key: &[u8],
        body: &str,
    ) -> Result<(), Error> {
        let message_id = Uuid::new_v4();
        let posted = self
            .store
            .post(Said {
                address: &incoming.address,
                email_id: &incoming.email_id,
                by_host,
                key,
                body,
                message_id,
            })
            .await?;
        if let Some(posted) = posted {
            announce(
                self.publisher.as_ref(),
                posted,
                message_id,
                by_host,
                false,
                body.to_owned(),
            );
        }
        Ok(())
    }

    async fn forward(
        &self,
        incoming: &Incoming,
        mail: ReceivedEmail,
        name: &str,
        own_email: &str,
    ) -> Result<(), Error> {
        let with_files = incoming.tried <= TRIES_WITH_FILES;
        let attachments = if mail.attachments.is_empty() || !with_files {
            Vec::new()
        } else {
            self.mail.received_files(&incoming.email_id).await?
        };
        let name = if name.is_empty() { "Your host" } else { name };
        let text = if mail.text.trim().is_empty() && mail.html.trim().is_empty() {
            NO_TEXT.to_owned()
        } else {
            mail.text
        };
        let letter = Letter {
            from: from_line(name, &incoming.address),
            to: own_email.to_owned(),
            subject: if mail.subject.trim().is_empty() {
                NO_SUBJECT.to_owned()
            } else {
                mail.subject
            },
            text,
            html: mail.html,
            headers: BTreeMap::new(),
            attachments,
            idempotency_key: format!(
                "booking-email/{}/{}{}",
                incoming.email_id,
                incoming.address,
                if with_files { "" } else { "/without-files" }
            ),
        };
        Ok(self.mail.send_letter(&letter).await?)
    }

    async fn booking_has_another_email(&self, outgoing: &Outgoing) -> Result<bool, Error> {
        let Some(reservation_id) = &outgoing.reservation_id else {
            return Ok(false);
        };
        let there = match self
            .hospitable
            .reservation(outgoing.host_id, reservation_id)
            .await
        {
            Ok(there) => there,
            Err(error) => {
                tracing::warn!(relay_message_id = %outgoing.id, %error, "Send a message without checking the booking's email");
                return Ok(false);
            }
        };
        let used = there
            .and_then(|there| there.guest)
            .map(|guest| guest.email.trim().to_lowercase())
            .unwrap_or_default();
        self.store.note_email(&outgoing.address, &used).await?;
        Ok(!used.is_empty() && used != outgoing.address)
    }

    async fn send_to_hospitable(&self, outgoing: &Outgoing) -> Result<(), Error> {
        let Some(reply_to) = &outgoing.reply_to else {
            return self.store.mark_missed(outgoing.id).await;
        };
        if self.booking_has_another_email(outgoing).await? {
            return self.store.mark_missed(outgoing.id).await;
        }
        let name = match self.contacts.contact(outgoing.guest_id).await {
            Ok(guest) => format!("{} {}", guest.first_name, guest.last_name),
            Err(error) => {
                tracing::warn!(%error, "Send a message to Hospitable without the guest's name");
                String::new()
            }
        };
        let name = if name.trim().is_empty() {
            "Guest"
        } else {
            &name
        };
        let subject = outgoing.subject.as_deref().unwrap_or_default().trim();
        let mut headers = BTreeMap::new();
        if let Some(id) = &outgoing.reply_message_id {
            let id = id.trim().trim_matches(['<', '>']);
            if !id.is_empty() {
                headers.insert("In-Reply-To".to_owned(), format!("<{id}>"));
                headers.insert("References".to_owned(), format!("<{id}>"));
            }
        }
        let letter = Letter {
            from: from_line(name, &outgoing.address),
            to: reply_to.clone(),
            subject: if subject.to_lowercase().starts_with("re:") {
                subject.to_owned()
            } else {
                format!("Re: {subject}")
            },
            text: outgoing.body.clone(),
            headers,
            idempotency_key: format!("guest-message/{}", outgoing.message_id),
            ..Letter::default()
        };
        match self.mail.send_letter(&letter).await {
            Ok(()) => self.store.mark_sent(outgoing.id).await,
            Err(error) => {
                tracing::warn!(relay_message_id = %outgoing.id, %error, "A message for Hospitable will be tried again");
                Ok(())
            }
        }
    }
}
