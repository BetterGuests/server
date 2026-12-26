use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};
use async_trait::async_trait;
use betterguests::accounts::{AccountService, Identity, PostgresAccountStore};
use betterguests::availability::{AvailabilityService, PostgresAvailabilityStore};
use betterguests::bookings::{
    Booking, BookingService, CreateBookingInput, Error, PostgresBookingStore,
};
use betterguests::cancellations::{CancellationService, PostgresCancellationStore};
use betterguests::guest_payments;
use betterguests::host_payouts::{self, GuestPayments, HostEmails, SignUp};
use betterguests::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, MediaStore,
    PostgresListingStore, PropertyType,
};
use betterguests::notifications::{
    InboxReader, JourneyService, NotificationService, PostgresNotificationStore,
};
use betterguests::realtime::RealtimeService;
use betterguests::stay_payouts;
use betterguests::stripe_api::{Client, is_test_key};
use chrono::{Days, NaiveDate, Utc};
use serde_json::Value;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tokio::time::Instant;
use uuid::Uuid;

use crate::TOTAL;
use crate::sandbox::{ACCOUNTS, STABLE_VERSION, WORKING_BANK_ACCOUNT, bank_account, scripted_host};

const WEB_URL: &str = "http://localhost:5173";
const CONNECTIONS: u32 = 4;
const NIGHTS: u64 = 2;
const LOOK_EVERY: Duration = Duration::from_secs(2);
const HOST_READY_WITHIN: Duration = Duration::from_secs(180);

struct NoEmails;

#[async_trait]
impl HostEmails for NoEmails {
    async fn verified_email(&self, _: Uuid) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
}

pub struct App {
    admin: PgPool,
    accounts: AccountService,
    payments: guest_payments::Service,
    payouts: stay_payouts::Service,
    bookings: BookingService,
    trip_updates: JourneyService,
    inbox: NotificationService,
    calendar: AvailabilityService,
    host_id: Uuid,
    listing_id: Uuid,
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
        clerk_user_id: format!("user_proof_{}", Uuid::new_v4().simple()),
        original_clerk_user_id: String::new(),
    };
    Ok(accounts.ensure_account(&identity).await?)
}

async fn new_stripe_host(client: &Client) -> anyhow::Result<String> {
    let client = client.with_version(STABLE_VERSION);
    let account: Value = client.post_json(ACCOUNTS, &scripted_host(), None).await?;
    ensure!(
        account["livemode"] == false,
        "Stripe did not say this is a sandbox"
    );
    let account_id = account["id"]
        .as_str()
        .context("Stripe's reply had no account id")?
        .to_owned();
    let _: Value = client
        .post(
            &format!("/v1/accounts/{account_id}/external_accounts"),
            &bank_account(WORKING_BANK_ACCOUNT),
            None,
        )
        .await?;
    Ok(account_id)
}

async fn save_when_ready(
    pool: &PgPool,
    client: &Client,
    switch: &GuestPayments,
    host_id: Uuid,
    account_id: &str,
) -> anyhow::Result<host_payouts::Service> {
    let store = host_payouts::PostgresStore::new(pool.clone());
    store.claim(host_id).await?;
    store.save_account(host_id, account_id).await?;
    let sign_up = host_payouts::Service::new(
        store.clone(),
        host_payouts::StripeGateway::new(client),
        Arc::new(NoEmails),
        switch.clone(),
        WEB_URL,
    );
    let give_up_at = Instant::now() + HOST_READY_WITHIN;
    while sign_up.status(host_id).await?.status != SignUp::Ready {
        ensure!(
            Instant::now() < give_up_at,
            "{account_id} did not become ready: {:?}",
            store.account(host_id).await?.map(|saved| saved.state)
        );
        tokio::time::sleep(LOOK_EVERY).await;
    }
    Ok(sign_up)
}

async fn new_listing(pool: &PgPool, admin: &PgPool, host_id: Uuid) -> anyhow::Result<Uuid> {
    let store = PostgresListingStore::new(pool.clone());
    let listing = ListingService::new(Arc::new(store.clone()))
        .create_listing(
            host_id,
            CreateListingInput {
                title: "Sandbox proof house".to_owned(),
                description: "A made-up place for test bookings in the sandbox.".to_owned(),
                address: Address {
                    line1: "1 Proof Way".to_owned(),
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
        .execute(admin)
        .await?;
    store
        .set_price(host_id, listing.id, TOTAL / NIGHTS as i64)
        .await?;
    Ok(listing.id)
}

fn switch_for(host_id: Uuid, key: &str) -> GuestPayments {
    GuestPayments::from_lookup(
        |name| match name {
            "GUEST_PAYMENTS_ENABLED" => "true".to_owned(),
            "GUEST_PAYMENTS_HOSTS" => host_id.to_string(),
            "APP_WEB_URL" => WEB_URL.to_owned(),
            _ => String::new(),
        },
        key,
    )
}

impl App {
    pub async fn start(
        key: &str,
        client: &Client,
        app_database: PgConnectOptions,
        admin_database: PgConnectOptions,
    ) -> anyhow::Result<(Self, String)> {
        let pool = connect(app_database).await?;
        let admin = connect(admin_database).await?;
        let accounts = AccountService::new(Arc::new(PostgresAccountStore::new(pool.clone())));
        let host_id = new_account(&accounts).await?;
        let listing_id = new_listing(&pool, &admin, host_id).await?;
        let switch = switch_for(host_id, key);
        let account_id = new_stripe_host(client).await?;
        let sign_up = save_when_ready(&pool, client, &switch, host_id, &account_id).await?;
        let payouts = stay_payouts::Service::new(
            stay_payouts::PostgresStore::new(pool.clone()),
            stay_payouts::StripeGateway::new(client),
            switch.clone(),
            Arc::new(sign_up),
            is_test_key(key),
        );

        let realtime = Arc::new(RealtimeService::new());
        let payments = guest_payments::Service::new(
            guest_payments::PostgresStore::new(pool.clone()),
            guest_payments::StripeGateway::new(client, WEB_URL),
            switch,
            realtime.clone(),
            is_test_key(key),
        );
        let booking_store = Arc::new(PostgresBookingStore::new(pool.clone()));
        let bookings = BookingService::new(booking_store.clone())
            .with_details(booking_store)
            .with_publisher(realtime.clone())
            .with_guest_payments(Arc::new(payments.clone()));
        let cancellations = CancellationService::new(
            Arc::new(PostgresCancellationStore::new(pool.clone())),
            realtime.clone(),
        )
        .with_guest_payments(Arc::new(payments.clone()));
        let notices = Arc::new(PostgresNotificationStore::new(pool.clone()));
        let trip_updates = JourneyService::new(notices.clone(), realtime);
        trip_updates.with_upkeep(Arc::new(cancellations));
        let app = Self {
            accounts,
            payments,
            payouts,
            bookings,
            trip_updates,
            inbox: NotificationService::new(notices),
            calendar: AvailabilityService::new(Arc::new(PostgresAvailabilityStore::new(pool))),
            admin,
            host_id,
            listing_id,
        };
        Ok((app, account_id))
    }

    pub fn host_id(&self) -> Uuid {
        self.host_id
    }

    pub async fn book(&self, days_ahead: u64) -> anyhow::Result<Booking> {
        let guest_id = new_account(&self.accounts).await?;
        let starts_on = Utc::now().date_naive() + Days::new(days_ahead);
        let booking = self
            .bookings
            .create_booking(
                guest_id,
                CreateBookingInput {
                    listing_id: self.listing_id,
                    starts_on,
                    ends_on: starts_on + Days::new(NIGHTS),
                    expected_total_cents: Some(TOTAL),
                    can_take_payment: true,
                },
            )
            .await?;
        Ok(booking)
    }

    pub async fn approve(&self, booking_id: Uuid) -> Result<(), Error> {
        self.bookings.approve(self.host_id, booking_id).await?;
        Ok(())
    }

    pub async fn decline(&self, booking_id: Uuid) -> Result<(), Error> {
        self.bookings.decline(self.host_id, booking_id, "").await?;
        Ok(())
    }

    pub async fn payment_job(&self) -> anyhow::Result<()> {
        self.payments.check_open_payments().await?;
        Ok(())
    }

    pub async fn trip_updates_job(&self) -> anyhow::Result<()> {
        self.trip_updates.sweep().await?;
        Ok(())
    }

    pub async fn dates_taken(&self, starts_on: NaiveDate) -> anyhow::Result<bool> {
        let starts_on = starts_on.to_string();
        let taken = self.calendar.booked_ranges(self.listing_id).await?;
        Ok(taken.iter().any(|range| range.starts_on == starts_on))
    }

    pub async fn notice(
        &self,
        account_id: Uuid,
        booking_id: Uuid,
        kind: &str,
    ) -> anyhow::Result<Option<String>> {
        let inbox = self.inbox.list(account_id).await?;
        Ok(inbox
            .notifications
            .into_iter()
            .find(|notice| notice.booking_id == booking_id && notice.kind.as_str() == kind)
            .map(|notice| notice.title))
    }

    pub async fn row(&self, booking_id: Uuid) -> anyhow::Result<Value> {
        Ok(sqlx::query_scalar(
            "SELECT to_jsonb(p) - 'checked_at' - 'last_error' || jsonb_build_object(
                 'booking_status', b.status,
                 'cancelled_by', (SELECT c.cancelled_by FROM app.booking_cancellations c WHERE c.booking_id = b.id))
             FROM app.guest_payments p JOIN app.bookings b ON b.id = p.booking_id
             WHERE p.booking_id = $1",
        )
        .bind(booking_id)
        .fetch_one(&self.admin)
        .await?)
    }

    pub async fn run_out_of_paying_time(&self, booking_id: Uuid) -> anyhow::Result<()> {
        self.move_clock(
            "UPDATE app.guest_payments SET created_at = created_at - interval '36 minutes' WHERE booking_id = $1",
            booking_id,
        )
        .await
    }

    pub async fn run_out_of_answering_time(&self, booking_id: Uuid) -> anyhow::Result<()> {
        self.move_clock(
            "UPDATE app.bookings SET requested_at = requested_at - interval '13 hours' WHERE id = $1",
            booking_id,
        )
        .await
    }

    pub async fn move_check_in(&self, booking_id: Uuid, days_ago: i32) -> anyhow::Result<()> {
        let moved = sqlx::query(
            "UPDATE app.bookings
             SET starts_on = current_date - $2, ends_on = current_date - $2 + (ends_on - starts_on)
             WHERE id = $1",
        )
        .bind(booking_id)
        .bind(days_ago)
        .execute(&self.admin)
        .await?;
        ensure!(
            moved.rows_affected() == 1,
            "the clock of {booking_id} did not move"
        );
        Ok(())
    }

    pub async fn payout_job(&self, booking_id: Uuid) -> anyhow::Result<()> {
        self.move_clock(
            "UPDATE app.stay_payouts SET checked_at = checked_at - interval '2 days' WHERE booking_id = $1",
            booking_id,
        )
        .await?;
        self.payouts.check_payouts().await?;
        Ok(())
    }

    pub async fn payout_row(&self, booking_id: Uuid) -> anyhow::Result<Value> {
        Ok(
            sqlx::query_scalar(
                "SELECT to_jsonb(p) FROM app.stay_payouts p WHERE p.booking_id = $1",
            )
            .bind(booking_id)
            .fetch_one(&self.admin)
            .await?,
        )
    }

    async fn move_clock(&self, statement: &'static str, booking_id: Uuid) -> anyhow::Result<()> {
        let moved = sqlx::query(statement)
            .bind(booking_id)
            .execute(&self.admin)
            .await?;
        ensure!(
            moved.rows_affected() == 1,
            "the clock of {booking_id} did not move"
        );
        Ok(())
    }

    pub async fn every_page(&self) -> anyhow::Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT checkout_session_id FROM app.guest_payments WHERE checkout_session_id IS NOT NULL",
        )
        .fetch_all(&self.admin)
        .await?)
    }
}
