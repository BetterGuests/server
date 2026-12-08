use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use uuid::Uuid;

use super::super::service::{TYPING_MEMBERSHIP_TTL, TYPING_THROTTLE, preview};
use super::super::*;
use crate::realtime::FocusListener;
use crate::stays::Clock;

#[derive(Default)]
struct State {
    open_id: Uuid,
    open_refused: bool,
    opened_target: OpenTarget,
    summary: Summary,
    page: Vec<Message>,
    asked_limit: i64,
    asked_before: Option<DateTime<Utc>>,
    participants: Participants,
    insert_refused: bool,
    insert_calls: usize,
    insert_exists: bool,
    inserted_draft: Draft,
    delete_refused: bool,
    reactions: Vec<Reaction>,
    reacted: String,
    outsider: bool,
    participant_calls: usize,
}

#[derive(Default)]
struct StoreStub(Mutex<State>);

#[async_trait]
impl Store for StoreStub {
    async fn open(
        &self,
        _: Uuid,
        _: Uuid,
        target: OpenTarget,
        _: DateTime<Utc>,
    ) -> Result<Uuid, Error> {
        let mut state = self.0.lock().unwrap();
        state.opened_target = target;
        if state.open_refused {
            return Err(Error::ConversationNotFound);
        }
        Ok(state.open_id)
    }

    async fn get(&self, _: Uuid, _: Uuid) -> Result<Summary, Error> {
        Ok(self.0.lock().unwrap().summary.clone())
    }

    async fn list(&self, _: Uuid) -> Result<Vec<Summary>, Error> {
        Ok(vec![self.0.lock().unwrap().summary.clone()])
    }

    async fn messages(
        &self,
        _: Uuid,
        _: Uuid,
        before: Option<DateTime<Utc>>,
        limit: i64,
    ) -> Result<Vec<Message>, Error> {
        let mut state = self.0.lock().unwrap();
        state.asked_limit = limit;
        state.asked_before = before;
        Ok(state.page.clone())
    }

    async fn insert(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        draft: &Draft,
        now: DateTime<Utc>,
    ) -> Result<(Message, Participants, bool), Error> {
        let mut state = self.0.lock().unwrap();
        state.insert_calls += 1;
        state.inserted_draft = draft.clone();
        if state.insert_refused {
            return Err(Error::ConversationNotFound);
        }
        let inserted = Message {
            id: draft.id,
            conversation_id,
            sender_id: actor_id,
            body: draft.body.clone(),
            created_at: now,
            ..Message::default()
        };
        Ok((inserted, state.participants, !state.insert_exists))
    }

    async fn delete(&self, _: Uuid, _: Uuid, _: Uuid) -> Result<(Participants, String), Error> {
        let state = self.0.lock().unwrap();
        if state.delete_refused {
            return Err(Error::MessageNotFound);
        }
        Ok((state.participants, String::new()))
    }

    async fn toggle_reaction(
        &self,
        _: Uuid,
        _: Uuid,
        _: Uuid,
        _: Uuid,
        emoji: &str,
        _: DateTime<Utc>,
    ) -> Result<(Vec<Reaction>, Participants), Error> {
        let mut state = self.0.lock().unwrap();
        state.reacted = emoji.to_owned();
        Ok((state.reactions.clone(), state.participants))
    }

    async fn participants(&self, _: Uuid, _: Uuid) -> Result<Participants, Error> {
        let mut state = self.0.lock().unwrap();
        state.participant_calls += 1;
        if state.outsider {
            return Err(Error::ConversationNotFound);
        }
        Ok(state.participants)
    }

    async fn mark_read(&self, _: Uuid, _: Uuid, _: DateTime<Utc>) -> Result<(), Error> {
        Ok(())
    }

    async fn hide(&self, _: Uuid, _: Uuid, _: DateTime<Utc>) -> Result<(), Error> {
        Ok(())
    }

    async fn set_pinned(&self, _: Uuid, _: Uuid, _: bool, _: DateTime<Utc>) -> Result<(), Error> {
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct Published {
    user_id: Uuid,
    kind: String,
    event: Event,
    topic: String,
}

#[derive(Default)]
struct PublisherStub {
    events: Mutex<Vec<Published>>,
    focused: HashMap<Uuid, String>,
}

impl PublisherStub {
    fn events(&self) -> Vec<Published> {
        self.events.lock().unwrap().clone()
    }

    fn record(&self, user_id: Uuid, topic: &str, kind: &str, event: &Event) {
        self.events.lock().unwrap().push(Published {
            user_id,
            kind: kind.to_owned(),
            event: event.clone(),
            topic: topic.to_owned(),
        });
    }
}

impl Publisher for PublisherStub {
    fn publish(&self, user_id: Uuid, kind: &str, event: &Event) {
        self.record(user_id, "", kind, event);
    }
}

impl FocusTracker for PublisherStub {
    fn publish_focused(&self, user_id: Uuid, topic: &str, kind: &str, event: &Event) {
        self.record(user_id, topic, kind, event);
    }

    fn focused(&self, user_id: Uuid, topic: &str) -> bool {
        self.focused.get(&user_id).is_some_and(|open| open == topic)
    }
}

fn typing_event(published: &Published) -> &TypingEvent {
    match &published.event {
        Event::Typing(event) => event,
        other => panic!("not a typing event: {other:?}"),
    }
}

fn presence_event(published: &Published) -> PresenceEvent {
    match published.event {
        Event::Presence(event) => event,
        ref other => panic!("not a presence event: {other:?}"),
    }
}

fn pair() -> Participants {
    Participants {
        guest_id: Uuid::new_v4(),
        host_id: Uuid::new_v4(),
    }
}

struct Setup {
    service: MessageService,
    store: Arc<StoreStub>,
    publisher: Arc<PublisherStub>,
}

impl Setup {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.store.0.lock().unwrap()
    }
}

fn setup_with(state: State, publisher: PublisherStub) -> Setup {
    let store = Arc::new(StoreStub(Mutex::new(state)));
    let publisher = Arc::new(publisher);
    let service = MessageService::new(store.clone())
        .with_publisher(publisher.clone())
        .with_focus(publisher.clone());
    Setup {
        service,
        store,
        publisher,
    }
}

fn setup(state: State) -> Setup {
    setup_with(state, PublisherStub::default())
}

fn with_participants(participants: Participants) -> State {
    State {
        participants,
        ..State::default()
    }
}

fn body(text: &str) -> Draft {
    Draft {
        body: text.to_owned(),
        ..Draft::default()
    }
}

fn update(draft: &str) -> TypingUpdate {
    TypingUpdate {
        draft: draft.to_owned(),
        idle: false,
    }
}

fn settable_clock() -> (Clock, Arc<Mutex<DateTime<Utc>>>) {
    let moment = Arc::new(Mutex::new(
        Utc.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap(),
    ));
    let shared = moment.clone();
    (Arc::new(move || *shared.lock().unwrap()), moment)
}

fn advance(moment: &Mutex<DateTime<Utc>>, by: Duration) {
    *moment.lock().unwrap() += by;
}

#[tokio::test]
async fn send_stores_trimmed_body_and_tells_both_participants() {
    let people = pair();
    let setup = setup(with_participants(people));
    let conversation_id = Uuid::new_v4();

    let message = setup
        .service
        .send(
            people.guest_id,
            conversation_id,
            body("  Is early check-in possible?  \n"),
        )
        .await
        .unwrap();

    assert_eq!(message.body, "Is early check-in possible?");
    let events = setup.publisher.events();
    assert_eq!(events.len(), 2);
    for published in &events {
        assert_eq!(published.kind, MESSAGE_EVENT_KIND);
        let Event::Message(event) = &published.event else {
            panic!("unexpected event {published:?}");
        };
        assert_eq!(event.conversation_id, conversation_id);
        assert_eq!(event.message.id, message.id);
    }
    let recipients: Vec<Uuid> = events.iter().map(|published| published.user_id).collect();
    assert_eq!(recipients, [people.guest_id, people.host_id]);
}

#[tokio::test]
async fn send_rejects_bad_bodies_without_touching_the_store() {
    for text in [
        String::new(),
        " \n\t ".to_owned(),
        "a".repeat(MAX_BODY_RUNES + 1),
    ] {
        let setup = setup(State::default());

        let outcome = setup
            .service
            .send(Uuid::new_v4(), Uuid::new_v4(), body(&text))
            .await;

        assert!(matches!(outcome, Err(Error::InvalidMessage(_))));
        assert_eq!(setup.state().insert_calls, 0);
        assert!(setup.publisher.events().is_empty());
    }
}

#[tokio::test]
async fn send_allows_a_message_of_exactly_the_limit() {
    let setup = setup(State::default());
    let outcome = setup
        .service
        .send(
            Uuid::new_v4(),
            Uuid::new_v4(),
            body(&"é".repeat(MAX_BODY_RUNES)),
        )
        .await;
    assert!(outcome.is_ok());
}

#[tokio::test]
async fn send_to_a_conversation_the_person_is_not_in() {
    let setup = setup(State {
        insert_refused: true,
        ..State::default()
    });

    let outcome = setup
        .service
        .send(Uuid::new_v4(), Uuid::new_v4(), body("hello"))
        .await;

    assert!(matches!(outcome, Err(Error::ConversationNotFound)));
    assert!(setup.publisher.events().is_empty());
}

fn message_at(minute: u32) -> Message {
    Message {
        id: Uuid::new_v4(),
        created_at: Utc.with_ymd_and_hms(2026, 6, 1, 12, minute, 0).unwrap(),
        ..Message::default()
    }
}

#[tokio::test]
async fn messages_returns_oldest_first_and_flags_more_history() {
    let (newest, middle, oldest) = (message_at(30), message_at(20), message_at(10));
    let setup = setup(State {
        page: vec![newest.clone(), middle.clone(), oldest],
        ..State::default()
    });

    let page = setup
        .service
        .messages(Uuid::new_v4(), Uuid::new_v4(), None, 2)
        .await
        .unwrap();

    assert_eq!(setup.state().asked_limit, 3);
    assert!(page.has_more);
    assert_eq!(page.messages, [middle, newest]);
}

#[tokio::test]
async fn messages_without_more_history() {
    let setup = setup(State {
        page: vec![message_at(20), message_at(10)],
        ..State::default()
    });
    let page = setup
        .service
        .messages(Uuid::new_v4(), Uuid::new_v4(), None, 5)
        .await
        .unwrap();
    assert!(!page.has_more);
    assert_eq!(page.messages.len(), 2);
}

#[tokio::test]
async fn messages_clamps_the_page_size() {
    for (asked, wanted) in [(0, 51), (-4, 51), (500, 101), (7, 8)] {
        let setup = setup(State::default());
        setup
            .service
            .messages(Uuid::new_v4(), Uuid::new_v4(), None, asked)
            .await
            .unwrap();
        assert_eq!(setup.state().asked_limit, wanted, "limit {asked}");
    }
}

#[tokio::test]
async fn messages_empty_page_is_an_empty_list_not_null() {
    let setup = setup(State::default());
    let page = setup
        .service
        .messages(Uuid::new_v4(), Uuid::new_v4(), None, 10)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_string(&page).unwrap(),
        r#"{"messages":[],"has_more":false}"#
    );
}

#[tokio::test]
async fn messages_passes_the_cursor_through() {
    let setup = setup(State::default());
    let cursor = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
    setup
        .service
        .messages(Uuid::new_v4(), Uuid::new_v4(), Some(cursor), 10)
        .await
        .unwrap();
    assert_eq!(setup.state().asked_before, Some(cursor));
}

#[tokio::test]
async fn open_needs_a_booking_or_a_listing() {
    let setup = setup(State::default());
    let outcome = setup
        .service
        .open(Uuid::new_v4(), OpenTarget::default())
        .await;
    assert_eq!(
        outcome.unwrap_err().to_string(),
        "invalid conversation: booking_id or listing_id is required"
    );
}

#[tokio::test]
async fn open_returns_the_summary_of_the_opened_conversation() {
    let wanted = Summary {
        id: Uuid::new_v4(),
        counterparty_name: "Coast to Coast Getaways".to_owned(),
        ..Summary::default()
    };
    let setup = setup(State {
        open_id: wanted.id,
        summary: wanted.clone(),
        ..State::default()
    });
    let target = OpenTarget {
        listing_id: Uuid::new_v4(),
        ..OpenTarget::default()
    };

    let opened = setup.service.open(Uuid::new_v4(), target).await.unwrap();

    assert_eq!(opened, wanted);
    assert_eq!(setup.state().opened_target, target);
}

#[tokio::test]
async fn open_surfaces_store_refusals() {
    let setup = setup(State {
        open_refused: true,
        ..State::default()
    });
    let target = OpenTarget {
        booking_id: Uuid::new_v4(),
        ..OpenTarget::default()
    };
    let outcome = setup.service.open(Uuid::new_v4(), target).await;
    assert!(matches!(outcome, Err(Error::ConversationNotFound)));
}

#[test]
fn preview_cuts_long_bodies_on_a_character_boundary() {
    assert_eq!(preview(&"é".repeat(250)).chars().count(), 200);
    assert_eq!(preview("short"), "short");
}

#[tokio::test]
async fn send_keeps_the_client_chosen_id_so_retries_cannot_duplicate() {
    let setup = setup(State::default());
    let chosen = Uuid::new_v4();
    let draft = Draft {
        id: chosen,
        ..body("hi")
    };

    let message = setup
        .service
        .send(Uuid::new_v4(), Uuid::new_v4(), draft)
        .await
        .unwrap();

    assert_eq!(message.id, chosen);
    assert_eq!(setup.state().inserted_draft.id, chosen);
}

#[tokio::test]
async fn send_retry_of_a_stored_message_does_not_notify_again() {
    let setup = setup(State {
        insert_exists: true,
        ..with_participants(pair())
    });
    let draft = Draft {
        id: Uuid::new_v4(),
        ..body("hi")
    };
    setup
        .service
        .send(Uuid::new_v4(), Uuid::new_v4(), draft)
        .await
        .unwrap();
    assert!(setup.publisher.events().is_empty());
}

#[tokio::test]
async fn send_passes_the_reply_target() {
    let setup = setup(State::default());
    let reply_to_id = Uuid::new_v4();
    let draft = Draft {
        reply_to_id,
        ..body("yes")
    };
    setup
        .service
        .send(Uuid::new_v4(), Uuid::new_v4(), draft)
        .await
        .unwrap();
    assert_eq!(setup.state().inserted_draft.reply_to_id, reply_to_id);
}

#[tokio::test]
async fn delete_tells_both_participants_which_message_went() {
    let people = pair();
    let setup = setup(with_participants(people));
    let (conversation_id, message_id) = (Uuid::new_v4(), Uuid::new_v4());

    setup
        .service
        .delete(people.guest_id, conversation_id, message_id)
        .await
        .unwrap();

    let events = setup.publisher.events();
    assert_eq!(events.len(), 2);
    for published in events {
        assert_eq!(published.kind, MESSAGE_DELETED_EVENT_KIND);
        assert_eq!(
            published.event,
            Event::MessageDeleted(MessageDeletedEvent {
                conversation_id,
                message_id
            })
        );
    }
}

#[tokio::test]
async fn delete_of_someone_elses_message_is_refused_quietly() {
    let setup = setup(State {
        delete_refused: true,
        ..State::default()
    });
    let outcome = setup
        .service
        .delete(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4())
        .await;
    assert!(matches!(outcome, Err(Error::MessageNotFound)));
    assert!(setup.publisher.events().is_empty());
}

#[tokio::test]
async fn react_accepts_only_the_offered_emoji() {
    let setup = setup(State::default());
    let outcome = setup
        .service
        .react(Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), "🦄")
        .await;
    assert_eq!(
        outcome.unwrap_err().to_string(),
        "invalid reaction: pick one of 👍 ❤️ 😂 😮 😢 🙏"
    );
    assert!(setup.state().reacted.is_empty());
}

#[tokio::test]
async fn react_broadcasts_the_messages_reactions() {
    let people = pair();
    let wanted = vec![Reaction {
        emoji: "❤️".to_owned(),
        role: Role::Guest,
    }];
    let setup = setup(State {
        reactions: wanted.clone(),
        ..with_participants(people)
    });

    let reactions = setup
        .service
        .react(people.guest_id, Uuid::new_v4(), Uuid::new_v4(), "❤️")
        .await
        .unwrap();

    assert_eq!(reactions, wanted);
    let events = setup.publisher.events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind, REACTIONS_EVENT_KIND);
}

#[tokio::test]
async fn typing_tells_only_the_other_person() {
    let people = pair();
    let setup = setup(with_participants(people));
    let conversation_id = Uuid::new_v4();

    setup
        .service
        .typing(people.host_id, conversation_id, TypingUpdate::default())
        .await
        .unwrap();

    let events = setup.publisher.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].user_id, people.guest_id);
    assert_eq!(events[0].kind, TYPING_EVENT_KIND);
    let event = typing_event(&events[0]);
    assert_eq!(event.role, Role::Host);
    assert_eq!(event.conversation_id, conversation_id);
}

#[tokio::test]
async fn typing_is_throttled_per_person_and_conversation() {
    let people = pair();
    let mut setup = setup(with_participants(people));
    let (clock, moment) = settable_clock();
    setup.service = setup.service.with_clock(clock);
    let conversation_id = Uuid::new_v4();

    for _ in 0..5 {
        setup
            .service
            .typing(people.guest_id, conversation_id, TypingUpdate::default())
            .await
            .unwrap();
    }
    assert_eq!(setup.state().participant_calls, 1);
    assert_eq!(setup.publisher.events().len(), 1);

    advance(&moment, TYPING_THROTTLE);
    setup
        .service
        .typing(people.guest_id, conversation_id, TypingUpdate::default())
        .await
        .unwrap();
    assert_eq!(setup.publisher.events().len(), 2);
}

#[tokio::test]
async fn sending_clears_the_typing_throttle_so_the_next_draft_shows_at_once() {
    let people = pair();
    let setup = setup(with_participants(people));
    let conversation_id = Uuid::new_v4();

    let typing = || {
        setup
            .service
            .typing(people.guest_id, conversation_id, TypingUpdate::default())
    };
    typing().await.unwrap();
    setup
        .service
        .send(people.guest_id, conversation_id, body("done"))
        .await
        .unwrap();
    typing().await.unwrap();

    assert_eq!(setup.state().participant_calls, 2);
}

#[tokio::test]
async fn typing_in_a_conversation_the_person_is_not_in_fails() {
    let setup = setup(State {
        outsider: true,
        ..State::default()
    });
    let outcome = setup
        .service
        .typing(Uuid::new_v4(), Uuid::new_v4(), TypingUpdate::default())
        .await;
    assert!(matches!(outcome, Err(Error::ConversationNotFound)));
    assert!(setup.publisher.events().is_empty());
}

#[tokio::test]
async fn typing_forwards_the_live_draft_to_the_other_person() {
    let people = pair();
    let setup = setup(with_participants(people));
    setup
        .service
        .typing(
            people.guest_id,
            Uuid::new_v4(),
            update("Can we check in at"),
        )
        .await
        .unwrap();
    let events = setup.publisher.events();
    assert_eq!(events[0].user_id, people.host_id);
    assert_eq!(typing_event(&events[0]).draft, "Can we check in at");
}

#[tokio::test]
async fn stopping_is_never_throttled_so_the_bubble_clears_at_once() {
    let people = pair();
    let mut setup = setup(with_participants(people));
    setup.service = setup.service.with_clock(settable_clock().0);
    let conversation_id = Uuid::new_v4();
    let idle = TypingUpdate {
        idle: true,
        ..TypingUpdate::default()
    };

    for change in [update("hel"), idle] {
        setup
            .service
            .typing(people.guest_id, conversation_id, change)
            .await
            .unwrap();
    }

    let events = setup.publisher.events();
    assert_eq!(events.len(), 2);
    assert!(typing_event(&events[1]).idle);
}

#[tokio::test]
async fn long_drafts_are_cut_to_the_message_limit() {
    let people = pair();
    let setup = setup(with_participants(people));
    setup
        .service
        .typing(
            people.guest_id,
            Uuid::new_v4(),
            update(&"a".repeat(MAX_BODY_RUNES + 50)),
        )
        .await
        .unwrap();
    let events = setup.publisher.events();
    assert_eq!(
        typing_event(&events[0]).draft.chars().count(),
        MAX_BODY_RUNES
    );
}

#[tokio::test]
async fn membership_is_checked_once_and_rechecked_after_it_expires() {
    let people = pair();
    let mut setup = setup(with_participants(people));
    let (clock, moment) = settable_clock();
    setup.service = setup.service.with_clock(clock);
    let conversation_id = Uuid::new_v4();

    for _ in 0..20 {
        advance(&moment, TYPING_THROTTLE);
        setup
            .service
            .typing(people.guest_id, conversation_id, update("x"))
            .await
            .unwrap();
    }
    assert_eq!(setup.state().participant_calls, 1);

    advance(&moment, TYPING_MEMBERSHIP_TTL);
    setup
        .service
        .typing(people.guest_id, conversation_id, update("xy"))
        .await
        .unwrap();
    assert_eq!(setup.state().participant_calls, 2);
}

#[tokio::test]
async fn typing_only_goes_to_the_other_persons_open_chat() {
    let people = pair();
    let setup = setup(with_participants(people));
    let conversation_id = Uuid::new_v4();
    setup
        .service
        .typing(people.guest_id, conversation_id, update("hi"))
        .await
        .unwrap();
    let events = setup.publisher.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].topic, conversation_topic(conversation_id));
}

#[tokio::test]
async fn arriving_tells_the_other_person_and_hears_back_when_they_are_already_there() {
    let people = pair();
    let topic = conversation_topic(Uuid::new_v4());
    let setup = setup_with(
        with_participants(people),
        PublisherStub {
            focused: HashMap::from([(people.host_id, topic.clone())]),
            ..PublisherStub::default()
        },
    );

    setup
        .service
        .focus_changed(people.guest_id, &topic, true)
        .await;

    let events = setup.publisher.events();
    assert_eq!(events.len(), 2);
    let (to_host, to_guest) = (presence_event(&events[0]), presence_event(&events[1]));
    assert_eq!(events[0].user_id, people.host_id);
    assert_eq!((to_host.role, to_host.here), (Role::Guest, true));
    assert_eq!(events[1].user_id, people.guest_id);
    assert_eq!((to_guest.role, to_guest.here), (Role::Host, true));
}

#[tokio::test]
async fn arriving_alone_only_tells_the_other_person() {
    let people = pair();
    let setup = setup(with_participants(people));
    setup
        .service
        .focus_changed(people.guest_id, &conversation_topic(Uuid::new_v4()), true)
        .await;
    let events = setup.publisher.events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].user_id, people.host_id);
}

#[tokio::test]
async fn leaving_tells_the_other_person() {
    let people = pair();
    let setup = setup(with_participants(people));
    setup
        .service
        .focus_changed(people.host_id, &conversation_topic(Uuid::new_v4()), false)
        .await;
    let events = setup.publisher.events();
    assert_eq!(events[0].user_id, people.guest_id);
    let event = presence_event(&events[0]);
    assert_eq!((event.role, event.here), (Role::Host, false));
}

#[tokio::test]
async fn opening_someone_elses_chat_announces_nothing() {
    let setup = setup(State {
        outsider: true,
        ..State::default()
    });
    setup
        .service
        .focus_changed(Uuid::new_v4(), &conversation_topic(Uuid::new_v4()), true)
        .await;
    setup
        .service
        .focus_changed(Uuid::new_v4(), "listing:abc", true)
        .await;
    assert!(setup.publisher.events().is_empty());
}

#[tokio::test]
async fn send_blocks_contact_details_from_both_sides() {
    let people = pair();
    for (sender, text, blocked) in [
        (people.host_id, "Text me at 865-555-1234", true),
        (people.host_id, "Venmo me", true),
        (people.host_id, "The code is 4821", false),
        (people.guest_id, "I am on 865-555-1234", true),
        (people.guest_id, "480-826-2272", true),
        (people.guest_id, "48982622727", true),
        (people.guest_id, "Check-in is at 4:00 PM", false),
    ] {
        let setup = setup(with_participants(people));
        let outcome = setup.service.send(sender, Uuid::new_v4(), body(text)).await;
        if blocked {
            assert!(matches!(outcome, Err(Error::ContactDetails)), "{text}");
            assert_eq!(setup.state().insert_calls, 0, "{text}");
        } else {
            assert!(outcome.is_ok(), "{text}");
        }
    }
}

#[tokio::test]
async fn send_blocks_the_last_piece_of_a_split_number() {
    let people = pair();
    let typed = |text: &str, minutes: i64| Message {
        sender_id: people.host_id,
        body: text.to_owned(),
        created_at: Utc::now() - chrono::TimeDelta::minutes(minutes),
        ..Message::default()
    };
    let setup = setup(State {
        page: vec![typed("555", 1), typed("865", 2)],
        ..with_participants(people)
    });

    let outcome = setup
        .service
        .send(people.host_id, Uuid::new_v4(), body("1234"))
        .await;

    assert!(matches!(outcome, Err(Error::ContactDetails)));
}

#[tokio::test]
async fn typing_hides_a_number_from_the_other_side() {
    let people = pair();
    let setup = setup(with_participants(people));
    setup
        .service
        .typing(people.host_id, Uuid::new_v4(), update("call 865-555-12"))
        .await
        .unwrap();
    assert_eq!(typing_event(&setup.publisher.events()[0]).draft, "");
}

#[test]
fn events_are_written_like_the_previous_server() {
    let conversation_id = Uuid::nil();
    let typing = Event::Typing(TypingEvent {
        conversation_id,
        role: Role::Host,
        draft: String::new(),
        idle: false,
    });
    assert_eq!(
        serde_json::to_string(&typing).unwrap(),
        r#"{"conversation_id":"00000000-0000-0000-0000-000000000000","role":"host"}"#
    );
}
