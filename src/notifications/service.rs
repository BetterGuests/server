use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tokio::sync::Notify;
use tokio::time::{Instant, MissedTickBehavior};
use uuid::Uuid;

use super::render::{clock_label, picks_text, render_letter};
use super::{
    Alert, AlertEvent, AutomaticMessages, BookingDetails, BookingReader, BookingUpkeep,
    CATEGORY_PICKS, CHECK_OUT_REMINDER_LEAD, DAY_FORMAT, Digest, EMAIL_BATCH_SIZE, Email,
    EmailAddresses, EmailPreferences, EmailQueue, EmailSender, Error, Event, INTEREST_SEARCH,
    INTEREST_VIEW, Inbox, InboxReader, InboxStore, Interest, JOURNEY_PAGE_SIZE, Journey,
    JourneyStore, Kind, MAX_LISTED, MAX_PLACE_BYTES, MISSING_GUEST_NAME, NOTIFICATION_EVENT_KIND,
    OutboundMail, PICKS_BATCH_SIZE, PendingEmail, PicksQueue, Plan, PreferenceManager,
    PreferenceStore, Publisher, ReviewPublisher, Role, STATUS_CONFIRMED, STATUS_REQUESTED,
    StayCompleter, TeamAlertQueue, ThreadEvent, ThreadMessage, ThreadNote, UNSUBSCRIBE_PATH,
};
use crate::messages::MESSAGE_EVENT_KIND;
use crate::reviews::REVIEW_WINDOW;
use crate::stays::{Clock, Nudger, arrival_opens_at, moment};

const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
const SWEEP_TIMEOUT: Duration = Duration::from_secs(45);
const SYSTEM_SENDER_ROLE: &str = "system";
const STATUS_DECLINED: &str = "declined";
const STATUS_CANCELLED: &str = "cancelled";
const STATUS_COMPLETED: &str = "completed";
const CANCELLED_BY_GUEST: &str = "guest";
const CANCELLED_BY_HOST: &str = "host";
const CANCELLED_BY_TEAM: &str = "team";
const CANCELLED_EXPIRED: &str = "expired";
const CANCELLED_PAYMENT_FAILED: &str = "payment_failed";
const CANCELLED_DATES_TAKEN: &str = "dates_taken";
const REPORT_OPEN: &str = "open";
const REPORT_RESOLVED: &str = "resolved";

pub struct NotificationService {
    store: Arc<dyn InboxStore>,
    now: Clock,
}

impl NotificationService {
    pub fn new(store: Arc<dyn InboxStore>) -> Self {
        Self {
            store,
            now: Arc::new(Utc::now),
        }
    }
}

#[async_trait]
impl InboxReader for NotificationService {
    async fn list(&self, actor_id: Uuid) -> Result<Inbox, Error> {
        self.store.list(actor_id, MAX_LISTED).await
    }

    async fn mark_read(&self, actor_id: Uuid, notification_id: Uuid) -> Result<(), Error> {
        self.store
            .mark_read(actor_id, notification_id, (self.now)())
            .await
    }

    async fn mark_all_read(&self, actor_id: Uuid) -> Result<(), Error> {
        self.store.mark_all_read(actor_id, (self.now)()).await
    }
}

struct Lifecycle {
    stays: Arc<dyn StayCompleter>,
    reviews: Arc<dyn ReviewPublisher>,
}

pub struct JourneyService {
    store: Arc<dyn JourneyStore>,
    publisher: Arc<dyn Publisher>,
    lifecycle: OnceLock<Lifecycle>,
    upkeep: OnceLock<Arc<dyn BookingUpkeep>>,
    team: OnceLock<Arc<dyn TeamAlertQueue>>,
    mail: OnceLock<Arc<dyn OutboundMail>>,
    automatic: OnceLock<Arc<dyn AutomaticMessages>>,
    nudges: Notify,
    now: Clock,
}

fn attach<T>(slot: &OnceLock<T>, value: T, name: &str) {
    if slot.set(value).is_err() {
        tracing::error!(name, "Trip updates dependency is already set");
    }
}

impl JourneyService {
    pub fn new(store: Arc<dyn JourneyStore>, publisher: Arc<dyn Publisher>) -> Self {
        Self {
            store,
            publisher,
            lifecycle: OnceLock::new(),
            upkeep: OnceLock::new(),
            team: OnceLock::new(),
            mail: OnceLock::new(),
            automatic: OnceLock::new(),
            nudges: Notify::new(),
            now: Arc::new(Utc::now),
        }
    }

    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }

    pub fn with_lifecycle(
        &self,
        stays: Arc<dyn StayCompleter>,
        reviews: Arc<dyn ReviewPublisher>,
    ) -> &Self {
        attach(&self.lifecycle, Lifecycle { stays, reviews }, "lifecycle");
        self
    }

    pub fn with_upkeep(&self, upkeep: Arc<dyn BookingUpkeep>) -> &Self {
        attach(&self.upkeep, upkeep, "upkeep");
        self
    }

    pub fn with_team_alerts(&self, team: Arc<dyn TeamAlertQueue>) -> &Self {
        attach(&self.team, team, "team alerts");
        self
    }

    pub fn with_mail(&self, mail: Arc<dyn OutboundMail>) -> &Self {
        attach(&self.mail, mail, "mail");
        self
    }

    pub fn with_automatic_messages(&self, automatic: Arc<dyn AutomaticMessages>) -> &Self {
        attach(&self.automatic, automatic, "automatic messages");
        self
    }

    pub async fn run(&self) {
        let mut ticker = tokio::time::interval_at(Instant::now() + SWEEP_INTERVAL, SWEEP_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            match tokio::time::timeout(SWEEP_TIMEOUT, self.sweep()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::error!(%error, "Trip updates"),
                Err(error) => tracing::error!(%error, "Trip updates"),
            }
            tokio::select! {
                _ = ticker.tick() => {}
                () = self.nudges.notified() => {}
            }
        }
    }

    pub async fn sweep(&self) -> Result<(), Error> {
        let mut failures = Vec::new();
        if let Some(upkeep) = self.upkeep.get()
            && let Err(error) = upkeep.expire_requests().await
        {
            failures.push(Error::Other(error));
        }
        if let Some(lifecycle) = self.lifecycle.get() {
            if let Err(error) = lifecycle.stays.complete_finished().await {
                failures.push(Error::Other(error));
            }
            if let Err(error) = lifecycle.reviews.publish_due().await {
                failures.push(Error::Other(error));
            }
        }
        let mut after = Uuid::nil();
        loop {
            let journeys = match self.store.journeys(after, JOURNEY_PAGE_SIZE).await {
                Ok(journeys) => journeys,
                Err(error) => {
                    failures.push(Error::context("list journeys", error));
                    return Error::join(failures);
                }
            };
            for journey in &journeys {
                if let Err(error) = self.advance(journey).await {
                    failures.push(Error::context(
                        format!("booking {}", journey.booking_id),
                        error,
                    ));
                }
            }
            match journeys.last() {
                Some(last) if journeys.len() >= JOURNEY_PAGE_SIZE as usize => {
                    after = last.booking_id;
                }
                _ => break,
            }
        }
        self.announce(&mut failures).await;
        Error::join(failures)
    }

    async fn announce(&self, failures: &mut Vec<Error>) {
        if let Some(automatic) = self.automatic.get()
            && let Err(error) = automatic.send_due().await
        {
            failures.push(Error::Other(error));
        }
        if let Some(team) = self.team.get() {
            match team.queue_team_alerts().await {
                Ok(alerts) => {
                    for alert in alerts {
                        let event = Event::Alert(AlertEvent {
                            booking_id: alert.booking_id,
                            kind: alert.kind,
                            title: alert.title,
                            body: alert.body,
                            role: alert.for_team.then_some(Role::Team),
                        });
                        self.publisher
                            .publish(alert.recipient, NOTIFICATION_EVENT_KIND, &event);
                    }
                }
                Err(error) => failures.push(error),
            }
        }
        if let Some(mail) = self.mail.get()
            && let (_, Err(error)) = mail.send_due().await
        {
            failures.push(error);
        }
    }

    async fn advance(&self, journey: &Journey) -> Result<(), Error> {
        let plan = plan_for(journey, (self.now)())?;
        for note in &plan.notes {
            let message_id = Uuid::new_v4();
            let posted = self
                .store
                .post_note(journey.booking_id, message_id, Uuid::new_v4(), note)
                .await
                .map_err(|error| Error::context(format!("post {}", note.kind), error))?;
            let Some(posted) = posted else {
                continue;
            };
            let event = Event::Thread(ThreadEvent {
                conversation_id: posted.conversation_id,
                message: ThreadMessage {
                    id: message_id,
                    conversation_id: posted.conversation_id,
                    sender_role: SYSTEM_SENDER_ROLE,
                    body: note.body.clone(),
                    booking_id: journey.booking_id,
                    created_at: posted.created_at,
                },
            });
            self.publisher
                .publish(posted.guest_id, MESSAGE_EVENT_KIND, &event);
            self.publisher
                .publish(posted.host_id, MESSAGE_EVENT_KIND, &event);
        }
        for alert in plan.alerts {
            let fresh = self
                .store
                .deliver_alert(journey.booking_id, Uuid::new_v4(), &alert)
                .await
                .map_err(|error| Error::context(format!("deliver {}", alert.kind), error))?;
            if fresh {
                let event = Event::Alert(AlertEvent {
                    booking_id: journey.booking_id,
                    kind: alert.kind,
                    title: alert.title,
                    body: alert.body,
                    role: None,
                });
                self.publisher
                    .publish(alert.recipient, NOTIFICATION_EVENT_KIND, &event);
            }
        }
        Ok(())
    }
}

impl Nudger for JourneyService {
    fn nudge(&self) {
        self.nudges.notify_one();
    }
}

pub struct MailService {
    queue: Arc<dyn EmailQueue>,
    sender: Arc<dyn EmailSender>,
    addresses: Arc<dyn EmailAddresses>,
    pub(super) web_url: String,
    pub(super) api_url: String,
    bookings: Option<Arc<dyn BookingReader>>,
    picks: Option<Arc<dyn PicksQueue>>,
    now: Clock,
}

impl MailService {
    pub fn new(
        queue: Arc<dyn EmailQueue>,
        sender: Arc<dyn EmailSender>,
        addresses: Arc<dyn EmailAddresses>,
        web_url: &str,
    ) -> Self {
        Self {
            queue,
            sender,
            addresses,
            web_url: web_url.trim_end_matches('/').to_owned(),
            api_url: String::new(),
            bookings: None,
            picks: None,
            now: Arc::new(Utc::now),
        }
    }

    pub fn with_picks(mut self, picks: Arc<dyn PicksQueue>) -> Self {
        self.picks = Some(picks);
        self
    }

    pub fn with_booking_details(mut self, bookings: Arc<dyn BookingReader>) -> Self {
        self.bookings = Some(bookings);
        self
    }

    pub fn with_unsubscribe_links(mut self, api_url: &str) -> Self {
        self.api_url = api_url.trim_end_matches('/').to_owned();
        self
    }

    async fn send_picks(&self, failures: &mut Vec<Error>) -> usize {
        let Some(picks) = self.picks.as_ref().filter(|_| !self.api_url.is_empty()) else {
            return 0;
        };
        let digests = match picks.picks_due(PICKS_BATCH_SIZE).await {
            Ok(digests) => digests,
            Err(error) => {
                failures.push(Error::context("list waiting picks", error));
                return 0;
            }
        };
        let mut sent = 0;
        for digest in digests {
            let outcome = self.send_digest(&digest).await;
            let delivered = outcome.is_ok();
            match outcome {
                Ok(()) => sent += 1,
                Err(error) => failures.push(Error::context(
                    format!("email picks to {}", digest.account_id),
                    error,
                )),
            }
            if let Err(error) = picks
                .record_picks_attempt(digest.account_id, delivered)
                .await
            {
                failures.push(error);
            }
        }
        sent
    }

    async fn address_of(&self, account_id: Uuid) -> Result<String, Error> {
        self.addresses
            .verified_email(account_id)
            .await
            .map_err(|error| Error::context("find address", error))
    }

    async fn send_digest(&self, digest: &Digest) -> Result<(), Error> {
        let address = self.address_of(digest.account_id).await?;
        let unsubscribe = self.unsubscribe_url(digest.unsubscribe, CATEGORY_PICKS);
        let content = self.picks_letter(digest, unsubscribe.clone());
        let email = Email {
            to: address,
            subject: content.subject.clone(),
            text: picks_text(&content),
            html: render_letter(&content),
            idempotency_key: format!(
                "picks/{}/{}",
                digest.account_id,
                (self.now)().format("%Y-%m-%d")
            ),
            unsubscribe_url: unsubscribe,
        };
        self.sender.send(&email).await.map_err(Error::Other)
    }

    async fn send(&self, item: &PendingEmail) -> Result<(), Error> {
        let address = if item.for_team {
            item.team_email.clone()
        } else {
            self.address_of(item.account_id).await?
        };
        let mut message = Email {
            to: address,
            subject: item.title.clone(),
            text: format!("{}\n\n{}{}", item.body, self.web_url, email_path(item)),
            idempotency_key: format!("notification/{}", item.notification_id),
            ..Email::default()
        };
        if !item.category.is_empty() {
            message.unsubscribe_url = self.unsubscribe_url(item.unsubscribe, &item.category);
            message.text.push_str("\n\nStop these emails: ");
            message.text.push_str(&message.unsubscribe_url);
        }
        let booking = self.booking_for(item).await;
        message.html = render_letter(&self.letter_for(
            item,
            booking.as_ref(),
            message.unsubscribe_url.clone(),
        ));
        self.sender.send(&message).await.map_err(Error::Other)
    }

    async fn booking_for(&self, item: &PendingEmail) -> Option<BookingDetails> {
        let bookings = self.bookings.as_ref()?;
        if item.for_team || item.booking_id.is_nil() {
            return None;
        }
        match bookings
            .email_booking(item.booking_id, item.account_id)
            .await
        {
            Ok(details) => details,
            Err(error) => {
                tracing::warn!(
                    notification_id = %item.notification_id,
                    %error,
                    "email sent without booking details"
                );
                None
            }
        }
    }

    fn unsubscribe_url(&self, token: Uuid, category: &str) -> String {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("category", category)
            .append_pair("token", &token.to_string())
            .finish();
        format!("{}{UNSUBSCRIBE_PATH}?{query}", self.api_url)
    }
}

#[async_trait]
impl OutboundMail for MailService {
    async fn send_due(&self) -> (usize, Result<(), Error>) {
        let pending = match self
            .queue
            .awaiting_email(EMAIL_BATCH_SIZE, !self.api_url.is_empty())
            .await
        {
            Ok(pending) => pending,
            Err(error) => return (0, Err(Error::context("list waiting email", error))),
        };
        let mut sent = 0;
        let mut failures = Vec::new();
        for item in pending {
            if !item.category.is_empty() && self.api_url.is_empty() {
                continue;
            }
            let outcome = self.send(&item).await;
            let delivered = outcome.is_ok();
            match outcome {
                Ok(()) => sent += 1,
                Err(error) => failures.push(Error::context(
                    format!("email notification {}", item.notification_id),
                    error,
                )),
            }
            if let Err(error) = self
                .queue
                .record_email_attempt(item.notification_id, delivered)
                .await
            {
                failures.push(error);
            }
        }
        sent += self.send_picks(&mut failures).await;
        (sent, Error::join(failures))
    }
}

pub(super) fn email_path(item: &PendingEmail) -> String {
    let path = match item.kind.as_str() {
        "report_filed" => "/admin/stay-reports",
        "user_report_filed" => "/admin/user-reports",
        "listing_paused" | "listing_unpaused" if item.for_team => "/admin/listings",
        "listing_paused" | "listing_unpaused" => "/hosting",
        "id_expiring" | "identity_in_review" | "native_id_result" => "/verify",
        "identity_review" => "/admin/identity-reviews",
        "native_id_review" => "/admin/identity",
        "site_booking_disputed" | "site_booking_cleaning_unknown" => "/admin/site-bookings",
        "booking_requested" => "/hosting/requests",
        "payout_sent" | "payout_setup_needed" | "payout_on_hold" => "/hosting/payments",
        "site_booking_question" => "/hosting/site-bookings",
        "review_invite" => return format!("/reviews/{}", item.booking_id),
        "new_message" if item.as_host => {
            return format!("/hosting/messages/{}", item.conversation_id);
        }
        "new_message" => return format!("/messages/{}", item.conversation_id),
        _ => return format!("/trips/{}", item.booking_id),
    };
    path.to_owned()
}

struct Planner<'a> {
    journey: &'a Journey,
    plan: Plan,
}

pub(super) fn sent_key(kind: &Kind, recipient: Uuid) -> String {
    format!("{kind}:{recipient}")
}

pub(super) fn plan_for(journey: &Journey, now: DateTime<Utc>) -> Result<Plan, Error> {
    let at = |date, time_of_day: &str| {
        moment(date, time_of_day, &journey.time_zone).map_err(|error| Error::Other(error.into()))
    };
    let check_in_at = at(journey.starts_on, &journey.check_in_time)?;
    let check_out_at = at(journey.ends_on, &journey.check_out_time)?;
    let mut planner = Planner {
        journey,
        plan: Plan::default(),
    };
    match journey.status.as_str() {
        STATUS_REQUESTED => planner.requested(),
        STATUS_DECLINED => planner.declined(),
        STATUS_CANCELLED => planner.cancelled(),
        STATUS_CONFIRMED => {
            planner.confirmed(now, check_in_at, check_out_at);
            planner.problem();
        }
        STATUS_COMPLETED => {
            planner.completed(now);
            planner.problem();
        }
        _ => {}
    }
    Ok(planner.plan)
}

impl Planner<'_> {
    fn sent(&self, kind: &Kind, recipient: Uuid) -> bool {
        self.journey
            .sent_notifications
            .contains(&sent_key(kind, recipient))
    }

    fn alert(&mut self, kind: Kind, recipient: Uuid, title: &str, body: String) {
        if self.sent(&kind, recipient) {
            return;
        }
        self.plan.alerts.push(Alert {
            kind,
            recipient,
            title: title.to_owned(),
            body,
        });
    }

    fn note(&mut self, kind: Kind, body: String) {
        if self
            .journey
            .posted_events
            .iter()
            .any(|posted| posted == kind.as_str())
        {
            return;
        }
        self.plan.notes.push(ThreadNote { kind, body });
    }

    fn dates(&self) -> String {
        format!(
            "{} to {}",
            self.journey.starts_on.format(DAY_FORMAT),
            self.journey.ends_on.format(DAY_FORMAT)
        )
    }

    fn guest_name(&self) -> String {
        if self.journey.guest_name.is_empty() {
            MISSING_GUEST_NAME.to_owned()
        } else {
            self.journey.guest_name.clone()
        }
    }

    fn requested(&mut self) {
        let body = format!(
            "{} wants to stay at {}, {}.",
            self.guest_name(),
            self.journey.listing_title,
            self.dates()
        );
        self.alert(
            Kind::BOOKING_REQUESTED,
            self.journey.host_id,
            "New booking request",
            body,
        );
    }

    fn declined(&mut self) {
        let body = format!(
            "The host could not take your stay at {}, {}.",
            self.journey.listing_title,
            self.dates()
        );
        self.alert(
            Kind::BOOKING_DECLINED,
            self.journey.guest_id,
            "Request declined",
            body,
        );
    }

    fn cancelled(&mut self) {
        let (guest, host) = (self.journey.guest_id, self.journey.host_id);
        let title = &self.journey.listing_title;
        let dates = self.dates();
        let by_guest = format!(
            "{} cancelled the stay at {title}, {dates}.",
            self.guest_name()
        );
        match self.journey.cancelled_by.as_str() {
            CANCELLED_EXPIRED => self.expired(),
            CANCELLED_PAYMENT_FAILED => self.payment_failed(),
            CANCELLED_DATES_TAKEN => self.dates_taken(),
            CANCELLED_BY_HOST => {
                self.alert(
                    Kind::BOOKING_CANCELLED,
                    guest,
                    "Your host cancelled",
                    format!("The stay at {title}, {dates}, is off."),
                );
                self.note(
                    Kind::BOOKING_CANCELLED,
                    "The host cancelled this booking.".to_owned(),
                );
            }
            CANCELLED_BY_TEAM => {
                let body = format!("Better Guests cancelled the stay at {title}, {dates}.");
                self.alert(
                    Kind::BOOKING_CANCELLED,
                    guest,
                    "Booking cancelled",
                    body.clone(),
                );
                self.alert(Kind::BOOKING_CANCELLED, host, "Booking cancelled", body);
                self.note(
                    Kind::BOOKING_CANCELLED,
                    "Better Guests cancelled this booking.".to_owned(),
                );
            }
            CANCELLED_BY_GUEST => {
                self.alert(
                    Kind::BOOKING_CANCELLED,
                    guest,
                    "Booking cancelled",
                    format!("You cancelled {title}, {dates}. "),
                );
                self.alert(Kind::BOOKING_CANCELLED, host, "Booking cancelled", by_guest);
                self.note(
                    Kind::BOOKING_CANCELLED,
                    "The guest cancelled this booking.".to_owned(),
                );
            }
            _ if self.sent(&Kind::BOOKING_REQUESTED, host) => {
                self.alert(Kind::BOOKING_CANCELLED, host, "Booking cancelled", by_guest);
            }
            _ => {}
        }
    }

    fn payment_failed(&mut self) {
        let (guest, host) = (self.journey.guest_id, self.journey.host_id);
        let title = &self.journey.listing_title;
        let dates = self.dates();
        self.alert(
            Kind::BOOKING_CANCELLED,
            guest,
            "Your payment did not go through",
            format!(
                "We could not take payment for {title}, {dates}, so the booking is cancelled. You were not charged."
            ),
        );
        self.alert(
            Kind::BOOKING_CANCELLED,
            host,
            "The guest's payment did not go through",
            format!(
                "We could not take {}'s payment for {title}, {dates}, so the booking is cancelled.",
                self.guest_name()
            ),
        );
        self.note(
            Kind::BOOKING_CANCELLED,
            "The payment did not go through, so this booking is cancelled.".to_owned(),
        );
    }

    fn dates_taken(&mut self) {
        let (guest, host) = (self.journey.guest_id, self.journey.host_id);
        let title = &self.journey.listing_title;
        let dates = self.dates();
        self.alert(
            Kind::BOOKING_CANCELLED,
            guest,
            "Those dates were just taken",
            format!(
                "{title} was booked somewhere else for {dates} before the host could accept, so your request is closed. You were not charged."
            ),
        );
        self.alert(
            Kind::BOOKING_CANCELLED,
            host,
            "Those dates were already taken",
            format!(
                "{title} is already taken for {dates} in your booking system, so the request from {} is closed. This does not count as a cancellation by you.",
                self.guest_name()
            ),
        );
        self.note(
            Kind::BOOKING_CANCELLED,
            "The dates were taken somewhere else, so this request is closed.".to_owned(),
        );
    }

    fn expired(&mut self) {
        let (guest, host) = (self.journey.guest_id, self.journey.host_id);
        let title = &self.journey.listing_title;
        let dates = self.dates();
        self.alert(
            Kind::BOOKING_EXPIRED,
            guest,
            "Request expired",
            format!("The host did not answer in time for {title}, {dates}."),
        );
        if self.sent(&Kind::BOOKING_REQUESTED, host) {
            let body = format!(
                "The request from {} for {title}, {dates}, ran out of time.",
                self.guest_name()
            );
            self.alert(Kind::BOOKING_EXPIRED, host, "Request expired", body);
        }
    }

    fn problem(&mut self) {
        let (guest, host) = (self.journey.guest_id, self.journey.host_id);
        let title = &self.journey.listing_title;
        match self.journey.report_status.as_str() {
            REPORT_OPEN => {
                let body = format!(
                    "{} reported a problem at {title}. Our team will review it.",
                    self.guest_name()
                );
                self.alert(Kind::PROBLEM_REPORTED, host, "A problem was reported", body);
            }
            REPORT_RESOLVED => {
                self.alert(
                    Kind::PROBLEM_RESOLVED,
                    guest,
                    "Your report was reviewed",
                    format!("Our team reviewed your report about {title}."),
                );
                self.alert(
                    Kind::PROBLEM_RESOLVED,
                    host,
                    "A report was reviewed",
                    format!("Our team reviewed a report about {title}."),
                );
            }
            _ => {}
        }
    }

    fn confirmed(
        &mut self,
        now: DateTime<Utc>,
        check_in_at: DateTime<Utc>,
        check_out_at: DateTime<Utc>,
    ) {
        if now >= check_out_at {
            return;
        }
        let journey = self.journey;
        let (guest, host) = (journey.guest_id, journey.host_id);
        let title = &journey.listing_title;
        let dates = self.dates();
        let name = self.guest_name();
        self.alert(
            Kind::BOOKING_CONFIRMED,
            guest,
            "You are booked",
            format!("Your stay at {title} is confirmed for {dates}."),
        );
        self.alert(
            Kind::BOOKING_CONFIRMED,
            host,
            "Booking confirmed",
            format!("{name} is booked at {title} for {dates}."),
        );
        self.note(
            Kind::BOOKING_CONFIRMED,
            format!("Booking confirmed for {dates}."),
        );

        if now >= arrival_opens_at(check_in_at, journey.approved_at) {
            if journey.has_arrival_guide {
                self.alert(
                    Kind::ARRIVAL_READY,
                    guest,
                    "Check-in details are ready",
                    format!("See how to get into {title} on your trip page."),
                );
                self.note(
                    Kind::ARRIVAL_READY,
                    "Check-in details are ready on the trip page.".to_owned(),
                );
            } else {
                self.alert(
                    Kind::ARRIVAL_GUIDE_NEEDED,
                    host,
                    "Add check-in details",
                    format!("{name} arrives soon and {title} has no entry instructions yet."),
                );
            }
        }

        if journey.checked_in_at.is_some() {
            self.alert(
                Kind::GUEST_CHECKED_IN,
                host,
                "Your guest checked in",
                format!("{name} checked in at {title}."),
            );
            self.note(Kind::GUEST_CHECKED_IN, format!("{name} checked in."));
        } else if now >= check_in_at {
            self.alert(
                Kind::CHECK_IN_OPEN,
                guest,
                "Check-in is open",
                format!("Tap check in when you arrive at {title}."),
            );
        }

        if journey.checked_out_at.is_some() {
            self.checked_out();
        } else if now >= check_in_at && now >= check_out_at - CHECK_OUT_REMINDER_LEAD {
            self.alert(
                Kind::CHECK_OUT_REMINDER,
                guest,
                "Checkout is coming up",
                format!(
                    "Checkout at {title} is {} on {}.",
                    clock_label(&journey.check_out_time),
                    journey.ends_on.format(DAY_FORMAT)
                ),
            );
        }
    }

    fn checked_out(&mut self) {
        let name = self.guest_name();
        self.alert(
            Kind::GUEST_CHECKED_OUT,
            self.journey.host_id,
            "Your guest checked out",
            format!("{name} checked out of {}.", self.journey.listing_title),
        );
        self.note(Kind::GUEST_CHECKED_OUT, format!("{name} checked out."));
    }

    fn completed(&mut self, now: DateTime<Utc>) {
        let journey = self.journey;
        let (guest, host) = (journey.guest_id, journey.host_id);
        let title = &journey.listing_title;
        let name = self.guest_name();
        if journey.checked_out_at.is_some() {
            self.checked_out();
        }
        if journey.host_review_published {
            self.alert(
                Kind::REVIEW_PUBLISHED,
                guest,
                "You have a new review",
                format!("Your host at {title} reviewed you."),
            );
        }
        if journey.guest_review_published {
            self.alert(
                Kind::REVIEW_PUBLISHED,
                host,
                "You have a new review",
                format!("{name} reviewed {title}."),
            );
        }
        if journey
            .completed_at
            .is_none_or(|completed_at| now >= completed_at + REVIEW_WINDOW)
        {
            return;
        }
        if !journey.guest_reviewed {
            self.alert(
                Kind::REVIEW_INVITE,
                guest,
                "How was your stay?",
                format!(
                    "Review {title} within 14 days. Reviews show once you both write one, or when the 14 days end."
                ),
            );
        }
        if !journey.host_reviewed {
            self.alert(
                Kind::REVIEW_INVITE,
                host,
                "Review your guest",
                format!("Tell other hosts how {name} was. You have 14 days."),
            );
        }
    }
}

pub struct EmailPreferenceService {
    store: Arc<dyn PreferenceStore>,
}

impl EmailPreferenceService {
    pub fn new(store: Arc<dyn PreferenceStore>) -> Self {
        Self { store }
    }
}

fn simple_lowercase(text: &str) -> String {
    text.chars()
        .map(|character| character.to_lowercase().next().unwrap_or(character))
        .collect()
}

#[async_trait]
impl PreferenceManager for EmailPreferenceService {
    async fn preferences(&self, actor_id: Uuid) -> Result<EmailPreferences, Error> {
        self.store.preferences(actor_id).await
    }

    async fn save_preferences(
        &self,
        actor_id: Uuid,
        preferences: EmailPreferences,
    ) -> Result<(), Error> {
        self.store.save_preferences(actor_id, preferences).await
    }

    async fn record_interest(&self, actor_id: Uuid, interest: Interest) -> Result<(), Error> {
        let place = simple_lowercase(interest.place.trim());
        let (searched, viewed) = (!place.is_empty(), !interest.listing_id.is_nil());
        if searched == viewed || place.len() > MAX_PLACE_BYTES {
            return Err(Error::InvalidInterest);
        }
        if viewed {
            let subject = interest.listing_id.to_string();
            return self
                .store
                .save_interest(actor_id, INTEREST_VIEW, &subject)
                .await;
        }
        self.store
            .save_interest(actor_id, INTEREST_SEARCH, &place)
            .await
    }
}
