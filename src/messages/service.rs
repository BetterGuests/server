use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

use super::{
    ChatImages, DEFAULT_PAGE_SIZE, Draft, Error, Event, FocusTracker, ImageUpload, Inbox,
    MAX_BODY_RUNES, MAX_PAGE_SIZE, MESSAGE_DELETED_EVENT_KIND, MESSAGE_EVENT_KIND, Message,
    MessageDeletedEvent, MessageEvent, MessagePage, OpenTarget, Opener, PRESENCE_EVENT_KIND,
    PREVIEW_RUNES, Participants, PresenceEvent, PrivateBodies, Publisher, REACTIONS_EVENT_KIND,
    Reaction, ReactionsEvent, Role, Sender, Store, Summary, TYPING_EVENT_KIND, TypingEvent,
    TypingUpdate, Typist,
};
use crate::contact_info;
use crate::realtime::FocusListener;
use crate::stays::Clock;

const CONVERSATION_TOPIC_PREFIX: &str = "conversation:";
pub(super) const TYPING_THROTTLE: Duration = Duration::from_millis(100);
pub(super) const TYPING_MEMBERSHIP_TTL: Duration = Duration::from_secs(30);
const MAX_TRACKED_TYPISTS: usize = 10_000;
const SPLIT_NUMBER_LOOKBACK: i64 = 10;
const SPLIT_NUMBER_WINDOW: TimeDelta = TimeDelta::minutes(15);
const MISSING_TARGET_MESSAGE: &str = "booking_id or listing_id is required";
const REACTION_EMOJI: [&str; 6] = ["👍", "❤️", "😂", "😮", "😢", "🙏"];
const STICKERS: [&str; 8] = [
    "wave", "laugh", "jump", "shrug", "worry", "joy", "point", "hat_tip",
];

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct TypistKey {
    actor_id: Uuid,
    conversation_id: Uuid,
}

#[derive(Clone, Copy, Default)]
struct TypingSeen {
    last_sent: Option<DateTime<Utc>>,
    participants: Participants,
    checked_at: Option<DateTime<Utc>>,
}

fn within(since: Option<DateTime<Utc>>, now: DateTime<Utc>, limit: Duration) -> bool {
    since.is_some_and(|since| {
        (now - since)
            .to_std()
            .map_or(true, |elapsed| elapsed < limit)
    })
}

pub struct MessageService {
    store: Arc<dyn Store>,
    publisher: Option<Arc<dyn Publisher>>,
    focus: Option<Arc<dyn FocusTracker>>,
    private: Option<Arc<dyn PrivateBodies>>,
    images: Option<ChatImages>,
    now: Clock,
    typing: Mutex<HashMap<TypistKey, TypingSeen>>,
}

pub fn conversation_topic(conversation_id: Uuid) -> String {
    format!("{CONVERSATION_TOPIC_PREFIX}{conversation_id}")
}

fn conversation_from_topic(topic: &str) -> Option<Uuid> {
    Uuid::parse_str(topic.strip_prefix(CONVERSATION_TOPIC_PREFIX)?).ok()
}

fn sides(participants: Participants, actor_id: Uuid) -> (Role, Uuid, Role) {
    if participants.host_id == actor_id {
        (Role::Host, participants.guest_id, Role::Guest)
    } else {
        (Role::Guest, participants.host_id, Role::Host)
    }
}

impl MessageService {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self {
            store,
            publisher: None,
            focus: None,
            private: None,
            images: None,
            now: Arc::new(Utc::now),
            typing: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_publisher(mut self, publisher: Arc<dyn Publisher>) -> Self {
        self.publisher = Some(publisher);
        self
    }

    pub fn with_focus(mut self, focus: Arc<dyn FocusTracker>) -> Self {
        self.focus = Some(focus);
        self
    }

    pub fn with_private_bodies(mut self, private: Arc<dyn PrivateBodies>) -> Self {
        self.private = Some(private);
        self
    }

    pub fn with_images(mut self, images: ChatImages) -> Self {
        self.images = Some(images);
        self
    }

    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }

    fn now(&self) -> DateTime<Utc> {
        (self.now)()
    }

    fn typists(&self) -> MutexGuard<'_, HashMap<TypistKey, TypingSeen>> {
        self.typing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub async fn open(&self, actor_id: Uuid, target: OpenTarget) -> Result<Summary, Error> {
        if target.booking_id.is_nil() && target.listing_id.is_nil() {
            return Err(Error::InvalidConversation(
                MISSING_TARGET_MESSAGE.to_owned(),
            ));
        }
        let conversation_id = self
            .store
            .open(actor_id, Uuid::new_v4(), target, self.now())
            .await?;
        self.store.get(actor_id, conversation_id).await
    }

    pub async fn list(&self, actor_id: Uuid) -> Result<Vec<Summary>, Error> {
        self.store.list(actor_id).await
    }

    pub async fn get(&self, actor_id: Uuid, conversation_id: Uuid) -> Result<Summary, Error> {
        self.store.get(actor_id, conversation_id).await
    }

    pub async fn messages(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        before: Option<DateTime<Utc>>,
        limit: i64,
    ) -> Result<MessagePage, Error> {
        let limit = clamp_page_size(limit);
        let mut fetched = self
            .store
            .messages(actor_id, conversation_id, before, limit + 1)
            .await?;
        let kept = usize::try_from(limit).unwrap_or_default();
        let has_more = fetched.len() > kept;
        fetched.truncate(kept);
        self.unseal(actor_id, &mut fetched).await?;
        for message in &mut fetched {
            self.sign_image(message).await?;
        }
        fetched.reverse();
        Ok(MessagePage {
            messages: fetched,
            has_more,
        })
    }

    async fn unseal(&self, actor_id: Uuid, fetched: &mut [Message]) -> Result<(), Error> {
        let Some(private) = &self.private else {
            return Ok(());
        };
        let sealed: Vec<Uuid> = fetched
            .iter()
            .filter(|message| message.private)
            .map(|message| message.id)
            .collect();
        if sealed.is_empty() {
            return Ok(());
        }
        let mut details = private
            .unseal(actor_id, &sealed)
            .await
            .map_err(Error::PrivateBodies)?;
        for message in fetched {
            message.details = details.remove(&message.id).unwrap_or_default();
        }
        Ok(())
    }

    pub async fn send(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        mut draft: Draft,
    ) -> Result<Message, Error> {
        draft.body = clean_body(&draft)?;
        if !draft.sticker.is_empty() && !STICKERS.contains(&draft.sticker.as_str()) {
            return Err(Error::InvalidMessage(
                "that sticker does not exist".to_owned(),
            ));
        }
        if !draft.body.is_empty() {
            self.keep_on_platform(actor_id, conversation_id, &draft.body)
                .await?;
        }
        if !draft.image_key.is_empty() {
            let images = self.images.as_ref().ok_or(Error::ImagesOff)?;
            let participants = self.membership(actor_id, conversation_id).await?;
            draft.image_key = images
                .check(
                    conversation_id,
                    actor_id,
                    &draft.image_key,
                    participants.host_id == actor_id,
                )
                .await?;
        }
        if draft.id.is_nil() {
            draft.id = Uuid::new_v4();
        }
        let (mut message, participants, created) = self
            .store
            .insert(actor_id, conversation_id, &draft, self.now())
            .await?;
        self.sign_image(&mut message).await?;
        if created {
            self.forget_typing(actor_id, conversation_id);
            let event = Event::Message(Box::new(MessageEvent {
                conversation_id: message.conversation_id,
                message: message.clone(),
            }));
            self.publish_to_both(participants, MESSAGE_EVENT_KIND, &event);
        }
        Ok(message)
    }

    async fn sign_image(&self, message: &mut Message) -> Result<(), Error> {
        if message.image_key.is_empty() {
            return Ok(());
        }
        if let Some(images) = &self.images {
            message.image_url = images.url(&message.image_key).await?;
        }
        Ok(())
    }

    pub async fn image_upload(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        content_type: &str,
        size_bytes: i64,
    ) -> Result<ImageUpload, Error> {
        let images = self.images.as_ref().ok_or(Error::ImagesOff)?;
        self.membership(actor_id, conversation_id).await?;
        images
            .upload(conversation_id, actor_id, content_type, size_bytes)
            .await
    }

    async fn keep_on_platform(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        body: &str,
    ) -> Result<(), Error> {
        let participants = self.membership(actor_id, conversation_id).await?;
        if participants.host_id != actor_id {
            return Ok(());
        }
        if contact_info::found(body) {
            return Err(Error::ContactDetails);
        }
        if !contact_info::is_number_piece(body) {
            return Ok(());
        }
        let recent = self
            .store
            .messages(actor_id, conversation_id, None, SPLIT_NUMBER_LOOKBACK)
            .await?;
        let earlier = recently_typed(&recent, actor_id, self.now() - SPLIT_NUMBER_WINDOW);
        if contact_info::found_across(&earlier, body) {
            return Err(Error::ContactDetails);
        }
        Ok(())
    }

    pub async fn delete(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        message_id: Uuid,
    ) -> Result<(), Error> {
        let (participants, image_key) = self
            .store
            .delete(actor_id, conversation_id, message_id)
            .await?;
        if let Some(images) = self.images.as_ref().filter(|_| !image_key.is_empty()) {
            images.discard(&image_key).await;
        }
        let event = Event::MessageDeleted(MessageDeletedEvent {
            conversation_id,
            message_id,
        });
        self.publish_to_both(participants, MESSAGE_DELETED_EVENT_KIND, &event);
        Ok(())
    }

    pub async fn react(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        message_id: Uuid,
        emoji: &str,
    ) -> Result<Vec<Reaction>, Error> {
        if !REACTION_EMOJI.contains(&emoji) {
            return Err(Error::InvalidReaction(format!(
                "pick one of {}",
                REACTION_EMOJI.join(" ")
            )));
        }
        let (reactions, participants) = self
            .store
            .toggle_reaction(
                actor_id,
                conversation_id,
                message_id,
                Uuid::new_v4(),
                emoji,
                self.now(),
            )
            .await?;
        let event = Event::Reactions(ReactionsEvent {
            conversation_id,
            message_id,
            reactions: reactions.clone(),
        });
        self.publish_to_both(participants, REACTIONS_EVENT_KIND, &event);
        Ok(reactions)
    }

    pub async fn typing(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        update: TypingUpdate,
    ) -> Result<(), Error> {
        let mut draft = clean_draft(update.draft);
        let key = TypistKey {
            actor_id,
            conversation_id,
        };
        let now = self.now();
        let Some(seen) = self.claim_typing_slot(key, now, update.idle) else {
            return Ok(());
        };
        let mut participants = seen.participants;
        if !within(seen.checked_at, now, TYPING_MEMBERSHIP_TTL) {
            participants = match self.store.participants(actor_id, conversation_id).await {
                Ok(participants) => participants,
                Err(error) => {
                    self.forget_typing(actor_id, conversation_id);
                    return Err(error);
                }
            };
            self.remember_membership(key, participants, now);
        }
        let Some(focus) = &self.focus else {
            return Ok(());
        };
        let (role, counterparty, _) = sides(participants, actor_id);
        if role == Role::Host && contact_info::leaks_while_typing(&draft) {
            draft.clear();
        }
        let event = Event::Typing(TypingEvent {
            conversation_id,
            role,
            draft,
            idle: update.idle,
        });
        focus.publish_focused(
            counterparty,
            &conversation_topic(conversation_id),
            TYPING_EVENT_KIND,
            &event,
        );
        Ok(())
    }

    async fn membership(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
    ) -> Result<Participants, Error> {
        let key = TypistKey {
            actor_id,
            conversation_id,
        };
        let now = self.now();
        let seen = self.typists().get(&key).copied();
        if let Some(seen) = seen
            && within(seen.checked_at, now, TYPING_MEMBERSHIP_TTL)
        {
            return Ok(seen.participants);
        }
        let participants = self.store.participants(actor_id, conversation_id).await?;
        self.remember_membership(key, participants, now);
        Ok(participants)
    }

    fn claim_typing_slot(
        &self,
        key: TypistKey,
        now: DateTime<Utc>,
        idle: bool,
    ) -> Option<TypingSeen> {
        let mut typing = self.typists();
        let known = typing.get(&key).copied();
        if known.is_some_and(|seen| !idle && within(seen.last_sent, now, TYPING_THROTTLE)) {
            return None;
        }
        if known.is_none() && typing.len() >= MAX_TRACKED_TYPISTS {
            typing.clear();
        }
        let mut seen = known.unwrap_or_default();
        seen.last_sent = Some(now);
        typing.insert(key, seen);
        Some(seen)
    }

    fn remember_membership(&self, key: TypistKey, participants: Participants, now: DateTime<Utc>) {
        let mut typing = self.typists();
        let seen = typing.entry(key).or_default();
        seen.participants = participants;
        seen.checked_at = Some(now);
    }

    fn forget_typing(&self, actor_id: Uuid, conversation_id: Uuid) {
        self.typists().remove(&TypistKey {
            actor_id,
            conversation_id,
        });
    }

    pub async fn mark_read(&self, actor_id: Uuid, conversation_id: Uuid) -> Result<(), Error> {
        self.store
            .mark_read(actor_id, conversation_id, self.now())
            .await
    }

    pub async fn hide(&self, actor_id: Uuid, conversation_id: Uuid) -> Result<(), Error> {
        self.store.hide(actor_id, conversation_id, self.now()).await
    }

    pub async fn set_pinned(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        pinned: bool,
    ) -> Result<(), Error> {
        self.store
            .set_pinned(actor_id, conversation_id, pinned, self.now())
            .await
    }

    fn publish_to_both(&self, participants: Participants, kind: &str, event: &Event) {
        let Some(publisher) = &self.publisher else {
            return;
        };
        publisher.publish(participants.guest_id, kind, event);
        publisher.publish(participants.host_id, kind, event);
    }
}

fn recently_typed(newest_first: &[Message], sender_id: Uuid, since: DateTime<Utc>) -> Vec<String> {
    newest_first
        .iter()
        .filter(|message| {
            message.sender_id == sender_id && !message.automatic && message.created_at > since
        })
        .map(|message| message.body.clone())
        .collect()
}

fn clean_draft(draft: String) -> String {
    match draft.char_indices().nth(MAX_BODY_RUNES) {
        Some((end, _)) => draft[..end].to_owned(),
        None => draft,
    }
}

fn clean_body(draft: &Draft) -> Result<String, Error> {
    let body = draft.body.trim();
    let attached = !draft.image_key.is_empty() || !draft.sticker.is_empty();
    if body.is_empty() && !attached {
        return Err(Error::InvalidMessage(
            "a message cannot be empty".to_owned(),
        ));
    }
    if body.chars().count() > MAX_BODY_RUNES {
        return Err(Error::InvalidMessage(format!(
            "a message cannot exceed {MAX_BODY_RUNES} characters"
        )));
    }
    Ok(body.to_owned())
}

fn clamp_page_size(limit: i64) -> i64 {
    if limit <= 0 {
        DEFAULT_PAGE_SIZE
    } else {
        limit.min(MAX_PAGE_SIZE)
    }
}

pub(super) fn preview(body: &str) -> &str {
    match body.char_indices().nth(PREVIEW_RUNES) {
        Some((end, _)) => &body[..end],
        None => body,
    }
}

pub(super) fn draft_preview(draft: &Draft) -> &str {
    if !draft.body.is_empty() {
        preview(&draft.body)
    } else if draft.sticker.is_empty() {
        "Photo"
    } else {
        "Sticker"
    }
}

#[async_trait]
impl FocusListener for MessageService {
    async fn focus_changed(&self, user_id: Uuid, topic: &str, present: bool) {
        let (Some(conversation_id), Some(focus)) = (conversation_from_topic(topic), &self.focus)
        else {
            return;
        };
        let Ok(participants) = self.membership(user_id, conversation_id).await else {
            return;
        };
        let (role, counterparty, counterparty_role) = sides(participants, user_id);
        let arrival = Event::Presence(PresenceEvent {
            conversation_id,
            role,
            here: present,
        });
        focus.publish_focused(counterparty, topic, PRESENCE_EVENT_KIND, &arrival);
        if present && focus.focused(counterparty, topic) {
            let already_there = Event::Presence(PresenceEvent {
                conversation_id,
                role: counterparty_role,
                here: true,
            });
            focus.publish_focused(user_id, topic, PRESENCE_EVENT_KIND, &already_there);
        }
    }
}

#[async_trait]
impl Inbox for MessageService {
    async fn list(&self, actor_id: Uuid) -> Result<Vec<Summary>, Error> {
        MessageService::list(self, actor_id).await
    }

    async fn get(&self, actor_id: Uuid, conversation_id: Uuid) -> Result<Summary, Error> {
        MessageService::get(self, actor_id, conversation_id).await
    }

    async fn messages(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        before: Option<DateTime<Utc>>,
        limit: i64,
    ) -> Result<MessagePage, Error> {
        MessageService::messages(self, actor_id, conversation_id, before, limit).await
    }

    async fn mark_read(&self, actor_id: Uuid, conversation_id: Uuid) -> Result<(), Error> {
        MessageService::mark_read(self, actor_id, conversation_id).await
    }

    async fn hide(&self, actor_id: Uuid, conversation_id: Uuid) -> Result<(), Error> {
        MessageService::hide(self, actor_id, conversation_id).await
    }

    async fn set_pinned(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        pinned: bool,
    ) -> Result<(), Error> {
        MessageService::set_pinned(self, actor_id, conversation_id, pinned).await
    }
}

#[async_trait]
impl Opener for MessageService {
    async fn open(&self, actor_id: Uuid, target: OpenTarget) -> Result<Summary, Error> {
        MessageService::open(self, actor_id, target).await
    }
}

#[async_trait]
impl Typist for MessageService {
    async fn typing(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        update: TypingUpdate,
    ) -> Result<(), Error> {
        MessageService::typing(self, actor_id, conversation_id, update).await
    }
}

#[async_trait]
impl Sender for MessageService {
    async fn image_upload(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        content_type: &str,
        size_bytes: i64,
    ) -> Result<ImageUpload, Error> {
        MessageService::image_upload(self, actor_id, conversation_id, content_type, size_bytes)
            .await
    }

    async fn send(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        draft: Draft,
    ) -> Result<Message, Error> {
        MessageService::send(self, actor_id, conversation_id, draft).await
    }

    async fn delete(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        message_id: Uuid,
    ) -> Result<(), Error> {
        MessageService::delete(self, actor_id, conversation_id, message_id).await
    }

    async fn react(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        message_id: Uuid,
        emoji: &str,
    ) -> Result<Vec<Reaction>, Error> {
        MessageService::react(self, actor_id, conversation_id, message_id, emoji).await
    }
}
