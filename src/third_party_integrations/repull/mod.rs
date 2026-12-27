mod client;
mod connect;
mod events;
mod sender;
mod service;
mod settings;
mod signature;
mod store;

#[cfg(test)]
pub(crate) mod fake_repull;
#[cfg(test)]
mod tests;

use std::time::Duration;

use sqlx::PgPool;

use crate::pricing;
use crate::third_party_integrations::pms;

pub use client::{
    Client, Connection, ConnectionRecord, FoundPlaces, Guest, HospitableConnection, ImportStart,
    NewPlace, NewReservation, Night, NightChange, Place, Reservation, ReservationStatus,
};
pub use connect::{
    BroughtIn, ConnectReturn, ConnectService, connect_providers, finish_connect, start_connect,
};
pub use events::{EventReceiver, webhook};
pub use sender::Sender;
pub(crate) use sender::{came_from_a_channel, our_code};
pub use service::{Synced, Syncer};
pub use settings::{ApiKey, Settings, WebhookSecret};
pub use signature::{BadSignature, SIGNATURE_HEADER, verify_signature};
pub use store::{
    BlockedDates, ClaimedPlace, ClaimedSend, DateRange, LinkedPlace, PostgresStore, SendClaim,
    SendState,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("that place is inactive at Repull")]
    ListingInactive,
    #[error("Repull already saw that key with a different booking")]
    KeyReused,
    #[error("Repull is limiting our calls")]
    RateLimited { retry_after: Option<Duration> },
    #[error("those dates are taken at Repull")]
    DatesTaken,
    #[error("Repull does not have that record")]
    NotFound,
    #[error("Repull did not accept our key")]
    KeyRefused,
    #[error("Repull did not accept that Hospitable token")]
    InvalidCredentials,
    #[error("Repull refused the call: status {status}, code {code:?}")]
    Refused { status: u16, code: String },
    #[error("stopped before calling Repull: the limit of {most} calls is used up")]
    CallCapReached { most: u32 },
    #[error("no clear answer from Repull, so the call may have worked: {0}")]
    NoClearAnswer(String),
    #[error("the booking was made, but Repull does not show it yet")]
    BookedOutOfSight,
    #[error("another booking of ours still holds those nights at Repull")]
    LeftoverHoldsNights,
    #[error("our copy of the Repull calendar could not be refreshed")]
    CalendarNotRefreshed,
    #[error("the guest's contact details could not be read: {0}")]
    NoGuestDetails(anyhow::Error),
    #[error("the Repull record moved on")]
    MovedOn,
    #[error("that listing or booking cannot be linked to Repull")]
    NothingToChange,
    #[error("that Repull place is already linked to another listing")]
    PlaceAlreadyLinked,
    #[error("Repull is not on for that host")]
    HostNotOn,
    #[error("only places priced in US dollars can come in from Repull")]
    NotInDollars,
    #[error("working with Repull took too long")]
    TookTooLong,
    #[error("bring in Repull prices: {0}")]
    Prices(#[from] pricing::Error),
    #[error("save the Repull places as drafts: {0}")]
    Drafts(#[source] pms::Error),
    #[error("that property system cannot be connected through Repull yet")]
    UnknownSystem,
    #[error("that Connect sign-in belongs to someone else or ran out")]
    ConnectExpired,
    #[error("Repull did not say the account is connected")]
    NotConnected,
    #[error("that connection was not made in this Connect sign-in")]
    NotThisSignIn,
    #[error("{action}: {source}")]
    Database {
        action: &'static str,
        source: sqlx::Error,
    },
}

#[derive(Clone)]
pub struct Link {
    pub settings: Settings,
    pub client: Client,
    pub store: PostgresStore,
}

impl Link {
    pub fn from_lookup(lookup: impl Fn(&str) -> String, pool: &PgPool) -> Option<Self> {
        let settings = Settings::from_lookup(lookup)?;
        Some(Self {
            client: Client::new(&settings),
            store: PostgresStore::new(pool.clone()),
            settings,
        })
    }
}
