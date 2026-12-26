use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};
use async_trait::async_trait;
use betterguests::accounts::{AccountService, Identity, PostgresAccountStore};
use betterguests::availability::{AvailabilityService, PostgresAvailabilityStore};
use betterguests::bookings::{self, BookingService, CreateBookingInput, PostgresBookingStore};
use betterguests::cancellations::{CancellationService, PostgresCancellationStore};
use betterguests::direct_checkout::GuestContacts;
use betterguests::guest_payments;
use betterguests::host_payouts::GuestPayments;
use betterguests::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, MediaStore,
    PostgresListingStore, PropertyType,
};
use betterguests::notifications::{
    InboxReader, JourneyService, NotificationService, PostgresNotificationStore,
};
use betterguests::pricing::{self, Dates, PostgresPricingStore};
use betterguests::realtime::RealtimeService;
use betterguests::stripe_api;
use betterguests::third_party_integrations::pms::GuestDetails;
use betterguests::third_party_integrations::repull::{
    Client, Guest, Link, Place, PostgresStore, Sender, Settings, Synced, Syncer,
};
use chrono::NaiveDate;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tokio::time::Instant;
use uuid::Uuid;

use crate::limits::MOST_CALLS_BEFORE_CLEANUP;
use crate::playground::Stay;
use crate::pretend::PretendStripe;

const WEB_URL: &str = "http://localhost:5173";
const STRIPE_KEY: &str = "sk_test_pretend";
const CONNECTIONS: u32 = 8;
const PRICE_BEFORE_THE_FIRST_SYNC: i64 = 10_000;
const LOOK_EVERY: Duration = Duration::from_millis(250);
const ENDS_WITHIN: Duration = Duration::from_secs(30);

pub struct RepullAccess {
    pub key: String,
    pub address: String,
}

struct ExampleGuests;

pub fn guest_of(account_id: Uuid) -> Guest {
    Guest {
        first_name: "Playground".to_owned(),
        last_name: format!("Guest {}", &account_id.simple().to_string()[..8]),
        email: format!("{account_id}@example.com"),
        phone: None,
    }
}

#[async_trait]
impl GuestContacts for ExampleGuests {
    async fn contact(&self, account_id: Uuid) -> anyhow::Result<GuestDetails> {
        let guest = guest_of(account_id);
        Ok(GuestDetails {
            first_name: guest.first_name,
            last_name: guest.last_name,
            email: guest.email,
            phone: String::new(),
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Booked {
    pub booking_id: Uuid,
    pub guest_id: Uuid,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Send {
    pub state: String,
    pub send_key: String,
    pub reservation_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Ending {
    pub booking: String,
    pub payment: String,
    pub cancelled_by: Option<String>,
}

pub struct App {
    admin: PgPool,
    accounts: AccountService,
    listings: PostgresListingStore,
    payments: guest_payments::Service,
    bookings: BookingService,
    cancellations: CancellationService,
    trip_updates: JourneyService,
    inbox: NotificationService,
    calendar: AvailabilityService,
    prices: Arc<PostgresPricingStore>,
    link: Arc<Link>,
    syncer: Arc<Syncer>,
    sender: Arc<Sender>,
    stripe: PretendStripe,
    host_id: Uuid,
}

async fn connect(options: PgConnectOptions) -> anyhow::Result<PgPool> {
    PgPoolOptions::new()
        .max_connections(CONNECTIONS)
        .connect_with(options)
        .await
        .context("connect to the throwaway database")
}

async fn new_account(accounts: &AccountService) -> anyhow::Result<Uuid> {
    let identity = Identity {
        clerk_user_id: format!("user_playground_{}", Uuid::new_v4().simple()),
        original_clerk_user_id: String::new(),
    };
    Ok(accounts.ensure_account(&identity).await?)
}

async fn refuse_unfinished_bookings(admin: &PgPool) -> anyhow::Result<()> {
    let unfinished: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.repull_sends WHERE state IN ('sending', 'sent')",
    )
    .fetch_one(admin)
    .await
    .context("look for unfinished Repull bookings")?;
    ensure!(
        unfinished == 0,
        "this database holds {unfinished} unfinished Repull bookings from something else, so use a fresh one"
    );
    Ok(())
}

async fn make_payout_ready(admin: &PgPool, host_id: Uuid) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO app.host_stripe_accounts
             (host_id, account_id, transfers_status, payouts_status, details_needed, manual_payouts_set)
         VALUES ($1, $2, 'active', 'active', false, true)",
    )
    .bind(host_id)
    .bind(format!("acct_{}", host_id.simple()))
    .execute(admin)
    .await
    .context("make the host ready to be paid")?;
    Ok(())
}

fn payments_on_for(host_id: Uuid) -> GuestPayments {
    GuestPayments::from_lookup(
        |name| match name {
            "GUEST_PAYMENTS_ENABLED" => "true".to_owned(),
            "GUEST_PAYMENTS_HOSTS" => host_id.to_string(),
            "APP_WEB_URL" => WEB_URL.to_owned(),
            _ => String::new(),
        },
        STRIPE_KEY,
    )
}

fn repull_on_for(host_id: Uuid, access: &RepullAccess) -> anyhow::Result<Settings> {
    Settings::from_lookup(|name| match name {
        "REPULL_ENABLED" => "true".to_owned(),
        "REPULL_API_KEY" => access.key.clone(),
        "REPULL_API_URL" => access.address.clone(),
        "REPULL_HOSTS" => host_id.to_string(),
        _ => String::new(),
    })
    .context("the Repull settings were not accepted")
}

impl App {
    pub async fn start(
        [app_database, admin_database]: [PgConnectOptions; 2],
        access: &RepullAccess,
    ) -> anyhow::Result<(Self, Client)> {
        let pool = connect(app_database).await?;
        let admin = connect(admin_database).await?;
        refuse_unfinished_bookings(&admin).await?;
        let accounts = AccountService::new(Arc::new(PostgresAccountStore::new(pool.clone())));
        let host_id = new_account(&accounts).await?;
        make_payout_ready(&admin, host_id).await?;

        let stripe = PretendStripe::start().await;
        let mut stripe_client = stripe_api::Client::new(STRIPE_KEY.to_owned());
        stripe_client.set_base_url(stripe.url());
        stripe_client.set_max_network_retries(0);
        let realtime = Arc::new(RealtimeService::new());
        let payments = guest_payments::Service::new(
            guest_payments::PostgresStore::new(pool.clone()),
            guest_payments::StripeGateway::new(&stripe_client, WEB_URL),
            payments_on_for(host_id),
            realtime.clone(),
            true,
        );

        let settings = repull_on_for(host_id, access)?;
        let client = Client::new(&settings);
        let link = Arc::new(Link {
            settings,
            client: client.clone().with_call_cap(MOST_CALLS_BEFORE_CLEANUP),
            store: PostgresStore::new(pool.clone()),
        });
        let prices = Arc::new(PostgresPricingStore::new(pool.clone()));
        let syncer = Arc::new(Syncer::new(link.clone(), prices.clone()));
        let sender = Arc::new(Sender::new(
            link.clone(),
            syncer.clone(),
            Arc::new(ExampleGuests),
        ));

        let booking_store = Arc::new(PostgresBookingStore::new(pool.clone()));
        let bookings = BookingService::new(booking_store.clone())
            .with_details(booking_store)
            .with_publisher(realtime.clone())
            .with_guest_payments(Arc::new(payments.clone()))
            .with_booking_system(sender.clone());
        let cancellations = CancellationService::new(
            Arc::new(PostgresCancellationStore::new(pool.clone())),
            realtime.clone(),
        )
        .with_guest_payments(Arc::new(payments.clone()))
        .with_booking_system(sender.clone());
        let notices = Arc::new(PostgresNotificationStore::new(pool.clone()));
        let trip_updates = JourneyService::new(notices.clone(), realtime);
        trip_updates.with_upkeep(Arc::new(cancellations.clone()));
        let app = Self {
            accounts,
            listings: PostgresListingStore::new(pool.clone()),
            payments,
            bookings,
            cancellations,
            trip_updates,
            inbox: NotificationService::new(notices),
            calendar: AvailabilityService::new(Arc::new(PostgresAvailabilityStore::new(pool))),
            prices,
            link,
            syncer,
            sender,
            stripe,
            admin,
            host_id,
        };
        Ok((app, client))
    }

    pub fn stripe(&self) -> &PretendStripe {
        &self.stripe
    }

    pub async fn add_place(&self, place_id: i64, title: &str) -> anyhow::Result<(Uuid, Place)> {
        let listing = ListingService::new(Arc::new(self.listings.clone()))
            .create_listing(
                self.host_id,
                CreateListingInput {
                    title: title.to_owned(),
                    description: "A made-up place for test bookings at Repull.".to_owned(),
                    address: Address {
                        line1: format!("{} Playground Way", Uuid::new_v4().as_u128() % 1_000_000),
                        city: "Phoenix".to_owned(),
                        country_code: "US".to_owned(),
                        latitude: 33.4,
                        longitude: -112.1,
                        ..Address::default()
                    },
                    listing_type: ListingType::ENTIRE_PLACE,
                    property_type: PropertyType::HOUSE,
                    max_guests: 4,
                    minimum_age_to_book: 21,
                    bedrooms: 2,
                    beds: 2,
                    bathrooms: 1.0,
                    amenities: vec![Amenity::WIFI],
                    ..CreateListingInput::default()
                },
            )
            .await?;
        sqlx::query("UPDATE app.listings SET status = 'published' WHERE id = $1")
            .bind(listing.id)
            .execute(&self.admin)
            .await?;
        self.listings
            .set_price(self.host_id, listing.id, PRICE_BEFORE_THE_FIRST_SYNC)
            .await?;
        sqlx::query("DELETE FROM app.repull_places WHERE place_id = $1")
            .bind(place_id)
            .execute(&self.admin)
            .await
            .context("unlink the place from an earlier run")?;
        let place = self
            .syncer
            .link_place(self.host_id, listing.id, place_id)
            .await?;
        Ok((listing.id, place))
    }

    pub async fn title(&self, listing_id: Uuid) -> anyhow::Result<String> {
        Ok(
            sqlx::query_scalar("SELECT title FROM app.listings WHERE id = $1")
                .bind(listing_id)
                .fetch_one(&self.admin)
                .await?,
        )
    }

    pub async fn prices(
        &self,
        listing_id: Uuid,
        from: NaiveDate,
        to: NaiveDate,
    ) -> anyhow::Result<HashMap<NaiveDate, i64>> {
        let rates =
            pricing::Store::rates(&*self.prices, self.host_id, listing_id, Dates { from, to })
                .await?;
        let mut prices: HashMap<NaiveDate, i64> = from
            .iter_days()
            .take_while(|night| *night < to)
            .map(|night| (night, rates.base_price_cents))
            .collect();
        for rate in rates.rates {
            if let Some(price) = rate.price_cents {
                prices.insert(rate.date.parse()?, price);
            }
        }
        Ok(prices)
    }

    pub async fn closed_here(
        &self,
        listing_id: Uuid,
    ) -> anyhow::Result<Vec<(NaiveDate, NaiveDate)>> {
        let closed = self.calendar.booked_ranges(listing_id).await?;
        closed
            .iter()
            .map(|range| Ok((range.starts_on.parse()?, range.ends_on.parse()?)))
            .collect()
    }

    pub async fn is_open_here(&self, stay: &Stay) -> anyhow::Result<bool> {
        let closed = self.closed_here(stay.listing_id).await?;
        Ok(closed
            .iter()
            .all(|(from, to)| *to <= stay.check_in || *from >= stay.check_out))
    }

    pub async fn sync(&self, listing_id: Uuid) -> anyhow::Result<()> {
        let give_up_at = Instant::now() + ENDS_WITHIN;
        loop {
            match self.syncer.sync_listing(listing_id).await? {
                Synced::UpToDate => return Ok(()),
                Synced::PlaceInactive => anyhow::bail!("the place is inactive at Repull"),
                Synced::NotClaimed => {
                    ensure!(
                        Instant::now() < give_up_at,
                        "another sync of the place did not finish"
                    );
                    tokio::time::sleep(LOOK_EVERY).await;
                }
            }
        }
    }

    pub async fn new_guest(&self) -> anyhow::Result<Uuid> {
        new_account(&self.accounts).await
    }

    pub async fn book(
        &self,
        guest_id: Uuid,
        stay: &Stay,
    ) -> Result<bookings::Booking, bookings::Error> {
        self.bookings
            .create_booking(
                guest_id,
                CreateBookingInput {
                    listing_id: stay.listing_id,
                    starts_on: stay.check_in,
                    ends_on: stay.check_out,
                    expected_total_cents: Some(stay.total_cents),
                    can_take_payment: true,
                },
            )
            .await
    }

    pub async fn request(&self, guest_id: Uuid, stay: &Stay) -> anyhow::Result<Booked> {
        let booking = self
            .book(guest_id, stay)
            .await
            .context("the guest could not request the stay")?;
        self.stripe.place_hold(booking.id)?;
        self.payments.settle(booking.id, false).await?;
        let now = self.ending(booking.id).await?;
        ensure!(
            now.booking == "requested" && now.payment == "held",
            "the request is {} and the payment is {}, expected requested and held",
            now.booking,
            now.payment
        );
        Ok(Booked {
            booking_id: booking.id,
            guest_id,
        })
    }

    pub async fn approve(&self, booking_id: Uuid) -> Result<(), bookings::Error> {
        self.bookings.approve(self.host_id, booking_id).await?;
        Ok(())
    }

    pub async fn decline(&self, booking_id: Uuid) -> anyhow::Result<()> {
        self.bookings.decline(self.host_id, booking_id, "").await?;
        Ok(())
    }

    pub async fn cancel(&self, booked: Booked) -> anyhow::Result<()> {
        self.cancellations
            .cancel(booked.guest_id, booked.booking_id)
            .await?;
        Ok(())
    }

    pub async fn ending(&self, booking_id: Uuid) -> anyhow::Result<Ending> {
        Ok(sqlx::query_as(
            "SELECT b.status AS booking, p.status AS payment,
                    (SELECT c.cancelled_by FROM app.booking_cancellations c WHERE c.booking_id = b.id) AS cancelled_by
             FROM app.bookings b JOIN app.guest_payments p ON p.booking_id = b.id
             WHERE b.id = $1",
        )
        .bind(booking_id)
        .fetch_one(&self.admin)
        .await?)
    }

    pub async fn ended_as(
        &self,
        booking_id: Uuid,
        booking: &str,
        payment: &str,
    ) -> anyhow::Result<Ending> {
        let give_up_at = Instant::now() + ENDS_WITHIN;
        loop {
            let now = self.ending(booking_id).await?;
            if now.booking == booking && now.payment == payment {
                return Ok(now);
            }
            ensure!(
                Instant::now() < give_up_at,
                "our database says booking {} and payment {}, expected {booking} and {payment}",
                now.booking,
                now.payment
            );
            tokio::time::sleep(LOOK_EVERY).await;
        }
    }

    pub async fn send_of(&self, booking_id: Uuid) -> anyhow::Result<Option<Send>> {
        Ok(sqlx::query_as(
            "SELECT state, send_key, reservation_id FROM app.repull_sends WHERE booking_id = $1",
        )
        .bind(booking_id)
        .fetch_optional(&self.admin)
        .await?)
    }

    pub async fn trip_updates_job(&self) -> anyhow::Result<()> {
        self.trip_updates.sweep().await?;
        Ok(())
    }

    pub async fn notice(
        &self,
        account_id: Uuid,
        booking_id: Uuid,
    ) -> anyhow::Result<Option<String>> {
        let inbox = self.inbox.list(account_id).await?;
        Ok(inbox
            .notifications
            .into_iter()
            .find(|notice| {
                notice.booking_id == booking_id && notice.kind.as_str() == "booking_cancelled"
            })
            .map(|notice| notice.body))
    }

    pub async fn repull_job(&self) -> anyhow::Result<()> {
        self.sender.sweep().await?;
        Ok(())
    }

    pub async fn end_every_booking(&self) -> anyhow::Result<()> {
        let live: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
            "SELECT b.id, b.guest_id, b.status
             FROM app.bookings b JOIN app.listings l ON l.id = b.listing_id
             WHERE l.host_id = $1 AND b.status IN ('requested', 'confirmed')",
        )
        .bind(self.host_id)
        .fetch_all(&self.admin)
        .await?;
        for (booking_id, guest_id, status) in live {
            if status == "requested" {
                self.decline(booking_id).await?;
            } else {
                self.cancel(Booked {
                    booking_id,
                    guest_id,
                })
                .await?;
            }
        }
        Ok(())
    }

    pub async fn open_sends(&self) -> anyhow::Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT count(*)
             FROM app.repull_sends s
             JOIN app.bookings b ON b.id = s.booking_id
             JOIN app.listings l ON l.id = b.listing_id
             WHERE l.host_id = $1 AND s.state IN ('sending', 'sent')",
        )
        .bind(self.host_id)
        .fetch_one(&self.admin)
        .await?)
    }

    pub async fn every_reservation(&self) -> anyhow::Result<Vec<i64>> {
        let rows: Vec<(Option<i64>, Vec<i64>)> = sqlx::query_as(
            "SELECT s.reservation_id, s.past_reservations
             FROM app.repull_sends s
             JOIN app.bookings b ON b.id = s.booking_id
             JOIN app.listings l ON l.id = b.listing_id
             WHERE l.host_id = $1",
        )
        .bind(self.host_id)
        .fetch_all(&self.admin)
        .await?;
        Ok(rows
            .into_iter()
            .flat_map(|(current, past)| current.into_iter().chain(past))
            .collect())
    }

    pub async fn background_syncs_done(&self) -> anyhow::Result<()> {
        let give_up_at = Instant::now() + ENDS_WITHIN;
        loop {
            let busy: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                     SELECT 1 FROM app.repull_places
                     WHERE host_id = $1 AND (lease IS NOT NULL OR sync_asked_at IS NOT NULL)
                 )",
            )
            .bind(self.host_id)
            .fetch_one(&self.admin)
            .await?;
            if !busy {
                return Ok(());
            }
            ensure!(
                Instant::now() < give_up_at,
                "a sync after a booking change did not finish"
            );
            tokio::time::sleep(LOOK_EVERY).await;
        }
    }

    pub fn stories_client(&self) -> Client {
        self.link.client.clone()
    }
}
