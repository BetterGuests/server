use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Days, NaiveTime, SubsecRound, TimeDelta, Utc};
use uuid::Uuid;

use super::{
    AutoMessage, Candidate, Error, FILL_CHECK_IN_TIME, FILL_CHECK_OUT_TIME,
    FILL_CHECKOUT_INSTRUCTIONS, FILL_ENTRY_CODE, FILL_ENTRY_INSTRUCTIONS, FILL_GUEST_NAME,
    FILL_LISTING_TITLE, FILL_WIFI_NAME, FILL_WIFI_PASSWORD, Input, Manager, Outbox, Outgoing,
    Overview, PRIVATE_NOTICE, Posted, Sealed, Store, Trigger, Vault,
};
use crate::auth::BoxError;
use crate::contact_info;
use crate::messages::{
    self, Event, MAX_BODY_RUNES, MESSAGE_EVENT_KIND, Message, MessageEvent, PrivateBodies,
};
use crate::stays::{self, ARRIVAL_LEAD_TIME, Clock, Nudger, Schedule, arrival_opens_at};

const CHECK_IN_DAY_HOUR: &str = "08:00";
const CHECK_OUT_EVE_HOUR: &str = "18:00";
const CHECK_OUT_DAY_LEAD: TimeDelta = TimeDelta::hours(3);
pub(super) const MAX_NAME_RUNES: usize = 60;
pub(super) const MAX_TEMPLATE_RUNES: usize = 2000;
const CANDIDATE_PAGE_SIZE: i32 = 200;
const CLOCK_FORMAT: &str = "%-I:%M %p";
const TIME_OF_DAY_FORMAT: &str = "%H:%M";
const MISSING_GUEST_NAME: &str = "there";
const STATUS_CONFIRMED: &str = "confirmed";
const EMPTY_PRIVATE_DETAILS: &str = "Your host has not added these details yet. Ask them here.";

pub(super) const TRIGGERS: [Trigger; 5] = [
    Trigger::BOOKING_CONFIRMED,
    Trigger::BEFORE_CHECK_IN,
    Trigger::CHECK_IN_DAY,
    Trigger::CHECK_OUT_EVE,
    Trigger::CHECK_OUT_DAY,
];

const ARRIVAL_FILLS: [&str; 5] = [
    FILL_ENTRY_INSTRUCTIONS,
    FILL_ENTRY_CODE,
    FILL_WIFI_NAME,
    FILL_WIFI_PASSWORD,
    FILL_CHECKOUT_INSTRUCTIONS,
];

pub struct AutoMessageService {
    store: Arc<dyn Store>,
    outbox: Arc<dyn Outbox>,
    vault: Arc<dyn Vault>,
    publisher: Option<Arc<dyn messages::Publisher>>,
    nudger: Option<Arc<dyn Nudger>>,
    now: Clock,
}

struct Scheduled {
    candidate: Candidate,
    send_at: DateTime<Utc>,
}

impl AutoMessageService {
    pub fn new(store: Arc<dyn Store>, outbox: Arc<dyn Outbox>, vault: Arc<dyn Vault>) -> Self {
        Self {
            store,
            outbox,
            vault,
            publisher: None,
            nudger: None,
            now: Arc::new(Utc::now),
        }
    }

    pub fn with_publisher(mut self, publisher: Arc<dyn messages::Publisher>) -> Self {
        self.publisher = Some(publisher);
        self
    }

    pub fn with_nudger(mut self, nudger: Arc<dyn Nudger>) -> Self {
        self.nudger = Some(nudger);
        self
    }

    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }

    fn now(&self) -> DateTime<Utc> {
        (self.now)()
    }

    pub async fn overview(
        &self,
        host_id: Uuid,
        listing_id: Option<Uuid>,
    ) -> Result<Overview, Error> {
        let mut overview = self.store.overview(host_id, listing_id).await?;
        overview.suggestions = unused_suggestions(&overview.messages);
        Ok(overview)
    }

    pub async fn create(
        &self,
        host_id: Uuid,
        listing_id: Option<Uuid>,
        input: Input,
    ) -> Result<AutoMessage, Error> {
        let input = clean_input(input)?;
        let at = self.timestamp();
        let message = AutoMessage {
            id: Uuid::new_v4(),
            listing_id,
            input,
            updated_at: at,
        };
        self.store.create(host_id, &message, at).await?;
        self.nudge();
        Ok(message)
    }

    pub async fn update(
        &self,
        host_id: Uuid,
        listing_id: Option<Uuid>,
        message_id: Uuid,
        input: Input,
    ) -> Result<AutoMessage, Error> {
        let input = clean_input(input)?;
        let at = self.timestamp();
        let message = AutoMessage {
            id: message_id,
            listing_id,
            input,
            updated_at: at,
        };
        self.store.update(host_id, &message, at).await?;
        self.nudge();
        Ok(message)
    }

    pub async fn delete(
        &self,
        host_id: Uuid,
        listing_id: Option<Uuid>,
        message_id: Uuid,
    ) -> Result<(), Error> {
        self.store.delete(host_id, listing_id, message_id).await
    }

    fn timestamp(&self) -> DateTime<Utc> {
        self.now().trunc_subsecs(6)
    }

    fn nudge(&self) {
        if let Some(nudger) = &self.nudger {
            nudger.nudge();
        }
    }

    pub async fn send_due(&self) -> Result<usize, Error> {
        let (mut due, mut failures) = self.due_now().await;
        due.sort_by_key(|item| {
            (
                item.send_at,
                TRIGGERS
                    .iter()
                    .position(|trigger| *trigger == item.candidate.trigger),
            )
        });
        let mut sent = 0;
        for item in due {
            match self.post(&item.candidate).await {
                Ok(true) => sent += 1,
                Ok(false) => {}
                Err(error) => failures.push(format!(
                    "automatic message {} for booking {}: {error}",
                    item.candidate.auto_message_id, item.candidate.booking_id
                )),
            }
        }
        if failures.is_empty() {
            Ok(sent)
        } else {
            Err(Error::Send(failures.join("\n")))
        }
    }

    async fn due_now(&self) -> (Vec<Scheduled>, Vec<String>) {
        let mut due = Vec::new();
        let mut failures = Vec::new();
        let (mut after_booking, mut after_message) = (Uuid::nil(), Uuid::nil());
        let now = self.now();
        loop {
            let candidates = match self
                .outbox
                .candidates(after_booking, after_message, CANDIDATE_PAGE_SIZE)
                .await
            {
                Ok(candidates) => candidates,
                Err(error) => {
                    failures.push(format!("list automatic messages: {error}"));
                    return (due, failures);
                }
            };
            let full_page = candidates.len() >= CANDIDATE_PAGE_SIZE as usize;
            let last = candidates
                .last()
                .map(|last| (last.booking_id, last.auto_message_id));
            for candidate in candidates {
                match schedule(&candidate, now) {
                    Ok((send_at, true)) => due.push(Scheduled { candidate, send_at }),
                    Ok((_, false)) => {}
                    Err(error) => failures.push(format!(
                        "schedule booking {}: {error}",
                        candidate.booking_id
                    )),
                }
            }
            match last {
                Some(last) if full_page => (after_booking, after_message) = last,
                _ => return (due, failures),
            }
        }
    }

    async fn post(&self, candidate: &Candidate) -> Result<bool, Error> {
        let mut outgoing = Outgoing {
            message_id: Uuid::new_v4(),
            conversation_id: Uuid::new_v4(),
            ..Outgoing::default()
        };
        if is_private(candidate) {
            outgoing.body = PRIVATE_NOTICE.to_owned();
            outgoing.private_body = candidate.body.clone();
        } else {
            let values = stay_values(
                &candidate.guest_name,
                &candidate.listing_title,
                &candidate.schedule,
            )?;
            outgoing.body = render(&candidate.body, &values)
                .chars()
                .take(MAX_BODY_RUNES)
                .collect();
            if outgoing.body.is_empty() {
                return Ok(false);
            }
        }
        let Some(posted) = self.outbox.post(candidate, &outgoing).await? else {
            return Ok(false);
        };
        self.publish(posted, &outgoing);
        Ok(true)
    }

    fn publish(&self, posted: Posted, outgoing: &Outgoing) {
        let Some(publisher) = &self.publisher else {
            return;
        };
        let event = Event::Message(Box::new(MessageEvent {
            conversation_id: posted.conversation_id,
            message: Message {
                id: outgoing.message_id,
                conversation_id: posted.conversation_id,
                sender_role: messages::Role::Host,
                body: outgoing.body.clone(),
                created_at: posted.created_at,
                reactions: Vec::new(),
                automatic: true,
                private: !outgoing.private_body.is_empty(),
                ..Message::default()
            },
        }));
        publisher.publish(posted.guest_id, MESSAGE_EVENT_KIND, &event);
        publisher.publish(posted.host_id, MESSAGE_EVENT_KIND, &event);
    }

    pub async fn unseal(
        &self,
        viewer_id: Uuid,
        message_ids: &[Uuid],
    ) -> Result<HashMap<Uuid, String>, Error> {
        let sealed = self.vault.sealed(viewer_id, message_ids).await?;
        let now = self.now();
        let mut details = HashMap::with_capacity(sealed.len());
        for item in sealed {
            if !readable(&item, now)? {
                continue;
            }
            let mut values = stay_values(&item.guest_name, &item.listing_title, &item.schedule)?;
            let arrival = item.arrival;
            values.extend([
                (FILL_ENTRY_INSTRUCTIONS, arrival.entry_instructions),
                (FILL_ENTRY_CODE, arrival.entry_code),
                (FILL_WIFI_NAME, arrival.wifi_name),
                (FILL_WIFI_PASSWORD, arrival.wifi_password),
                (FILL_CHECKOUT_INSTRUCTIONS, arrival.checkout_instructions),
            ]);
            let mut body = render(&item.template, &values);
            if body.is_empty() {
                body = EMPTY_PRIVATE_DETAILS.to_owned();
            }
            details.insert(item.message_id, body);
        }
        Ok(details)
    }
}

#[async_trait]
impl PrivateBodies for AutoMessageService {
    async fn unseal(
        &self,
        viewer_id: Uuid,
        message_ids: &[Uuid],
    ) -> Result<HashMap<Uuid, String>, BoxError> {
        Ok(AutoMessageService::unseal(self, viewer_id, message_ids).await?)
    }
}

#[async_trait]
impl Manager for AutoMessageService {
    async fn overview(&self, host_id: Uuid, listing_id: Option<Uuid>) -> Result<Overview, Error> {
        AutoMessageService::overview(self, host_id, listing_id).await
    }

    async fn create(
        &self,
        host_id: Uuid,
        listing_id: Option<Uuid>,
        input: Input,
    ) -> Result<AutoMessage, Error> {
        AutoMessageService::create(self, host_id, listing_id, input).await
    }

    async fn update(
        &self,
        host_id: Uuid,
        listing_id: Option<Uuid>,
        message_id: Uuid,
        input: Input,
    ) -> Result<AutoMessage, Error> {
        AutoMessageService::update(self, host_id, listing_id, message_id, input).await
    }

    async fn delete(
        &self,
        host_id: Uuid,
        listing_id: Option<Uuid>,
        message_id: Uuid,
    ) -> Result<(), Error> {
        AutoMessageService::delete(self, host_id, listing_id, message_id).await
    }
}

fn schedule(candidate: &Candidate, now: DateTime<Utc>) -> Result<(DateTime<Utc>, bool), Error> {
    let check_in_at = stays::moment(
        candidate.starts_on,
        &candidate.schedule.check_in_time,
        &candidate.schedule.time_zone,
    )?;
    let check_out_at = stays::moment(
        candidate.ends_on,
        &candidate.schedule.check_out_time,
        &candidate.schedule.time_zone,
    )?;
    let mut send_at =
        trigger_time(candidate, check_in_at, check_out_at)?.max(candidate.confirmed_at);
    if send_at < candidate.active_since {
        return Ok((send_at, false));
    }
    if is_private(candidate) {
        send_at = send_at.max(arrival_opens_at(check_in_at, Some(candidate.confirmed_at)));
    }
    if uses_arrival_details(&candidate.body) && !candidate.has_arrival_guide {
        return Ok((send_at, false));
    }
    if candidate.body.contains(FILL_ENTRY_CODE) && !candidate.has_entry_code {
        return Ok((send_at, false));
    }
    Ok((send_at, now >= send_at && now < check_out_at))
}

fn trigger_time(
    candidate: &Candidate,
    check_in_at: DateTime<Utc>,
    check_out_at: DateTime<Utc>,
) -> Result<DateTime<Utc>, Error> {
    let time_zone = &candidate.schedule.time_zone;
    let trigger = &candidate.trigger;
    if *trigger == Trigger::BOOKING_CONFIRMED {
        Ok(candidate.confirmed_at)
    } else if *trigger == Trigger::BEFORE_CHECK_IN {
        Ok(check_in_at - ARRIVAL_LEAD_TIME)
    } else if *trigger == Trigger::CHECK_IN_DAY {
        Ok(stays::moment(
            candidate.starts_on,
            CHECK_IN_DAY_HOUR,
            time_zone,
        )?)
    } else if *trigger == Trigger::CHECK_OUT_EVE {
        Ok(stays::moment(
            candidate.ends_on - Days::new(1),
            CHECK_OUT_EVE_HOUR,
            time_zone,
        )?)
    } else if *trigger == Trigger::CHECK_OUT_DAY {
        Ok(check_out_at - CHECK_OUT_DAY_LEAD)
    } else {
        Err(Error::InvalidMessage(format!(
            "unknown trigger {:?}",
            trigger.as_str()
        )))
    }
}

fn is_private(candidate: &Candidate) -> bool {
    candidate.private || candidate.quotes_secret || uses_arrival_details(&candidate.body)
}

fn uses_arrival_details(body: &str) -> bool {
    ARRIVAL_FILLS.iter().any(|fill| body.contains(fill))
}

fn readable(sealed: &Sealed, now: DateTime<Utc>) -> Result<bool, Error> {
    if sealed.viewer_is_host {
        return Ok(true);
    }
    if sealed.booking_status != STATUS_CONFIRMED || sealed.checked_out_at.is_some() {
        return Ok(false);
    }
    let check_in_at = stays::moment(
        sealed.starts_on,
        &sealed.schedule.check_in_time,
        &sealed.schedule.time_zone,
    )?;
    let check_out_at = stays::moment(
        sealed.ends_on,
        &sealed.schedule.check_out_time,
        &sealed.schedule.time_zone,
    )?;
    Ok(now >= arrival_opens_at(check_in_at, sealed.approved_at) && now < check_out_at)
}

fn stay_values(
    guest_name: &str,
    listing_title: &str,
    schedule: &Schedule,
) -> Result<HashMap<&'static str, String>, Error> {
    let check_in = clock_label(&schedule.check_in_time)?;
    let check_out = clock_label(&schedule.check_out_time)?;
    let guest_name = if guest_name.is_empty() {
        MISSING_GUEST_NAME
    } else {
        guest_name
    };
    Ok(HashMap::from([
        (FILL_GUEST_NAME, guest_name.to_owned()),
        (FILL_LISTING_TITLE, listing_title.to_owned()),
        (FILL_CHECK_IN_TIME, check_in),
        (FILL_CHECK_OUT_TIME, check_out),
    ]))
}

fn clock_label(time_of_day: &str) -> Result<String, Error> {
    NaiveTime::parse_from_str(time_of_day, TIME_OF_DAY_FORMAT)
        .map(|parsed| parsed.format(CLOCK_FORMAT).to_string())
        .map_err(|error| Error::TimeOfDay(time_of_day.to_owned(), error))
}

fn replace_fills(line: &str, values: &HashMap<&'static str, String>) -> String {
    let mut filled = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(next) = rest.chars().next() {
        match values.iter().find(|(fill, _)| rest.starts_with(*fill)) {
            Some((fill, value)) => {
                filled.push_str(value);
                rest = &rest[fill.len()..];
            }
            None => {
                filled.push(next);
                rest = &rest[next.len_utf8()..];
            }
        }
    }
    filled
}

pub(super) fn render(template: &str, values: &HashMap<&'static str, String>) -> String {
    let mut lines = Vec::new();
    let mut previous_blank = true;
    for line in template.split('\n') {
        if only_empty_fills(line, values) {
            continue;
        }
        let filled = replace_fills(line, values);
        let blank = filled.trim().is_empty();
        if blank && previous_blank {
            continue;
        }
        previous_blank = blank;
        lines.push(filled);
    }
    lines.join("\n").trim().to_owned()
}

fn only_empty_fills(line: &str, values: &HashMap<&'static str, String>) -> bool {
    let mut present = values
        .iter()
        .filter(|(fill, _)| line.contains(*fill))
        .peekable();
    present.peek().is_some() && present.all(|(_, value)| value.is_empty())
}

pub(super) fn clean_input(mut input: Input) -> Result<Input, Error> {
    input.name = input.name.trim().to_owned();
    input.body = input.body.replace("\r\n", "\n").trim().to_owned();
    if !TRIGGERS.contains(&input.trigger) {
        return Err(Error::InvalidMessage("choose when to send it".to_owned()));
    }
    check_text(&input.name, "name", MAX_NAME_RUNES)?;
    check_text(&input.body, "message", MAX_TEMPLATE_RUNES)?;
    if contact_info::found(&input.body) {
        return Err(Error::InvalidMessage(contact_info::NOTICE.to_owned()));
    }
    input.private = input.private || uses_arrival_details(&input.body);
    if input.body.contains(FILL_ENTRY_CODE) {
        input.trigger = Trigger::BEFORE_CHECK_IN;
    }
    Ok(input)
}

fn check_text(value: &str, label: &str, limit: usize) -> Result<(), Error> {
    if value.is_empty() {
        return Err(Error::InvalidMessage(format!("write a {label}")));
    }
    if value.contains('\0') || value.chars().count() > limit {
        return Err(Error::InvalidMessage(format!(
            "the {label} must be at most {limit} characters"
        )));
    }
    Ok(())
}

pub(super) fn unused_suggestions(existing: &[AutoMessage]) -> Vec<Input> {
    suggestions()
        .into_iter()
        .filter(|suggestion| {
            !existing
                .iter()
                .any(|message| message.input.trigger == suggestion.trigger)
        })
        .collect()
}

pub(super) fn suggestions() -> Vec<Input> {
    let suggestion = |name: &str, trigger: Trigger, private: bool, body: &str| Input {
        name: name.to_owned(),
        trigger,
        body: body.to_owned(),
        private,
        enabled: true,
    };
    vec![
        suggestion(
            "Welcome",
            Trigger::BOOKING_CONFIRMED,
            false,
            "Hi {guest_name}, thanks for booking {listing_title}.\nCheck-in is from {check_in_time} and checkout is by {check_out_time}.\nI will send the check-in steps before you arrive.",
        ),
        suggestion(
            "How to get in",
            Trigger::BEFORE_CHECK_IN,
            true,
            "Hi {guest_name}, here is how to get in.\n\n{entry_instructions}\nEntry code: {entry_code}",
        ),
        suggestion(
            "Arrival day",
            Trigger::CHECK_IN_DAY,
            true,
            "Check-in is open from {check_in_time} today.\nWi-Fi: {wifi_name}\nWi-Fi password: {wifi_password}",
        ),
        suggestion(
            "Checkout",
            Trigger::CHECK_OUT_EVE,
            true,
            "Checkout is by {check_out_time} tomorrow.\n\n{checkout_instructions}\n\nThank you for staying.",
        ),
    ]
}
