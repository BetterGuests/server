use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::{
    Error, FOCUS_NOTICE_TIMEOUT, FocusListener, MAX_CONNECTIONS_PER_USER, OUTBOUND_BUFFER,
};

pub struct Connection {
    id: u64,
    user_id: Uuid,
    focus: Mutex<String>,
}

impl Connection {
    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    fn focus(&self) -> MutexGuard<'_, String> {
        self.focus.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Subscription {
    pub connection: Arc<Connection>,
    pub outbound: mpsc::Receiver<String>,
}

struct Slot {
    connection: Arc<Connection>,
    sender: mpsc::Sender<String>,
}

type Connections = HashMap<Uuid, HashMap<u64, Slot>>;

#[derive(Serialize)]
pub(super) struct Frame<'a> {
    #[serde(rename = "type")]
    pub(super) kind: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) data: Option<Box<RawValue>>,
}

struct FocusChange {
    topic: String,
    present: bool,
}

#[derive(Default)]
pub struct RealtimeService {
    connections: Mutex<Connections>,
    focus_listener: OnceLock<Arc<dyn FocusListener>>,
    next_id: AtomicU64,
}

fn focus_count(connections: &Connections, user_id: Uuid, topic: &str) -> usize {
    connections.get(&user_id).map_or(0, |open| {
        open.values()
            .filter(|slot| *slot.connection.focus() == topic)
            .count()
    })
}

fn remove(connections: &mut Connections, user_id: Uuid, id: u64) {
    let Some(open) = connections.get_mut(&user_id) else {
        return;
    };
    if open.remove(&id).is_some() && open.is_empty() {
        connections.remove(&user_id);
    }
}

impl RealtimeService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_focus_listener(&self, listener: Arc<dyn FocusListener>) {
        if self.focus_listener.set(listener).is_err() {
            tracing::error!("Realtime focus listener is already set");
        }
    }

    fn lock(&self) -> MutexGuard<'_, Connections> {
        self.connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn subscribe(&self, user_id: Uuid) -> Result<Subscription, Error> {
        let mut connections = self.lock();
        if connections
            .get(&user_id)
            .is_some_and(|open| open.len() >= MAX_CONNECTIONS_PER_USER)
        {
            return Err(Error::TooManyConnections);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, outbound) = mpsc::channel(OUTBOUND_BUFFER);
        let connection = Arc::new(Connection {
            id,
            user_id,
            focus: Mutex::new(String::new()),
        });
        connections.entry(user_id).or_default().insert(
            id,
            Slot {
                connection: connection.clone(),
                sender,
            },
        );
        Ok(Subscription {
            connection,
            outbound,
        })
    }

    pub async fn unsubscribe(&self, connection: &Connection) {
        self.set_focus(connection, "").await;
        remove(&mut self.lock(), connection.user_id, connection.id);
    }

    pub async fn set_focus(&self, connection: &Connection, topic: &str) {
        let user_id = connection.user_id;
        let changes = {
            let connections = self.lock();
            let previous = {
                let mut focus = connection.focus();
                if *focus == topic {
                    return;
                }
                std::mem::replace(&mut *focus, topic.to_owned())
            };
            let mut changes = Vec::new();
            if !previous.is_empty() && focus_count(&connections, user_id, &previous) == 0 {
                changes.push(FocusChange {
                    topic: previous,
                    present: false,
                });
            }
            if !topic.is_empty() && focus_count(&connections, user_id, topic) == 1 {
                changes.push(FocusChange {
                    topic: topic.to_owned(),
                    present: true,
                });
            }
            changes
        };
        let Some(listener) = self.focus_listener.get() else {
            return;
        };
        for change in changes {
            let notice = listener.focus_changed(user_id, &change.topic, change.present);
            let _ = tokio::time::timeout(FOCUS_NOTICE_TIMEOUT, notice).await;
        }
    }

    pub fn focused(&self, user_id: Uuid, topic: &str) -> bool {
        !topic.is_empty() && focus_count(&self.lock(), user_id, topic) > 0
    }

    pub fn publish<T: Serialize + ?Sized>(&self, user_id: Uuid, kind: &str, payload: &T) {
        self.publish_where(user_id, kind, payload, |_| true);
    }

    pub fn publish_focused<T: Serialize + ?Sized>(
        &self,
        user_id: Uuid,
        topic: &str,
        kind: &str,
        payload: &T,
    ) {
        if topic.is_empty() {
            return;
        }
        self.publish_where(user_id, kind, payload, |connection| {
            *connection.focus() == topic
        });
    }

    fn publish_where<T: Serialize + ?Sized>(
        &self,
        user_id: Uuid,
        kind: &str,
        payload: &T,
        wanted: impl Fn(&Connection) -> bool,
    ) {
        let encoded = to_raw_value(payload).and_then(|data| {
            serde_json::to_string(&Frame {
                kind,
                data: Some(data).filter(|data| data.get() != "null"),
            })
        });
        let encoded = match encoded {
            Ok(encoded) => encoded,
            Err(error) => {
                tracing::error!(kind, %error, "Encode realtime frame");
                return;
            }
        };
        let mut connections = self.lock();
        let Some(open) = connections.get(&user_id) else {
            return;
        };
        let slow: Vec<u64> = open
            .iter()
            .filter(|(_, slot)| wanted(&slot.connection))
            .filter(|(_, slot)| slot.sender.try_send(encoded.clone()).is_err())
            .map(|(id, _)| *id)
            .collect();
        for id in slow {
            tracing::warn!(kind, "Dropping slow realtime connection");
            remove(&mut connections, user_id, id);
        }
    }

    pub fn open_connections(&self, user_id: Uuid) -> usize {
        self.lock().get(&user_id).map_or(0, HashMap::len)
    }

    pub fn disconnect(&self, user_id: Uuid) {
        self.lock().remove(&user_id);
    }
}
