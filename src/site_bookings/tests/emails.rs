use super::*;

impl Site {
    async fn guest_was_quoted_with(&self, email: &str, from: u64, to: u64) {
        let stay = Stay {
            listing_id: self.listing,
            starts_on: day(from),
            ends_on: day(to),
            guests: Guests::default(),
        };
        PostgresCheckoutStore::new(self.pool.clone())
            .record_visit(self.guest, &stay, None, Some(email))
            .await
            .expect("record the visit");
    }

    async fn saved(&self, statement: &'static str) -> i64 {
        sqlx::query_scalar(statement)
            .bind(self.guest)
            .fetch_one(&self.admin)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"))
    }

    async fn sent_emails(&self) -> i64 {
        self.saved(
            "SELECT count(*) FROM app.site_booking_emails e
             JOIN app.site_bookings s ON s.id = e.site_booking_id WHERE s.guest_id = $1",
        )
        .await
    }

    async fn remembered_emails(&self) -> i64 {
        self.saved("SELECT count(*) FROM app.guest_booking_emails WHERE guest_id = $1")
            .await
    }

    async fn host_confirms_a_booking_made_with(&self, email: &str) -> Uuid {
        self.guest_opens_the_page(30, 33).await;
        let same_name = json!({ "first_name": "Maria", "last_name": "Stone", "email": email });
        self.reserved_at_the_host(30, 33, "direct", same_name);
        self.look_a_day_later().await;
        let asked = self.the_booking().await;
        assert_eq!(asked.status, "asked");
        assert_eq!(self.remembered_emails().await, 0);
        self.store()
            .answer(self.host, asked.id, true)
            .await
            .unwrap();
        self.look_now().await;
        asked.id
    }

    async fn latest(&self) -> (String, String) {
        sqlx::query_as(
            "SELECT status, coalesce(matched_by, '') FROM app.site_bookings
             WHERE listing_id = $1 ORDER BY starts_on DESC LIMIT 1",
        )
        .bind(self.listing)
        .fetch_one(&self.admin)
        .await
        .expect("read the latest site booking")
    }
}

fn someone(email: &str) -> Value {
    json!({ "first_name": "Someone", "last_name": "Else", "email": email })
}

fn new_email() -> String {
    format!("{}@example.com", Uuid::new_v4())
}

#[tokio::test]
async fn the_email_sent_with_the_quote_matches_after_the_guest_changes_theirs() {
    let Some(site) = Site::start().await else {
        return;
    };
    let (first, second) = (new_email(), new_email());
    site.guest_was_quoted_with(&format!(" {} ", first.to_uppercase()), 30, 33)
        .await;
    site.guest_was_quoted_with(&second, 30, 33).await;
    assert_eq!(site.sent_emails().await, 2);
    site.reserved_at_the_host(30, 33, "direct", someone(&first));
    site.look_a_day_later().await;
    assert_eq!(site.latest().await, ("booked".into(), "email".into()));
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);
}

#[tokio::test]
async fn sent_emails_are_forgotten_after_30_days() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_was_quoted_with(&new_email(), 60, 63).await;
    for (days, left) in [(29, 1), (31, 0)] {
        sqlx::query(
            "UPDATE app.site_booking_emails e SET sent_at = now() - make_interval(days => $2)
             FROM app.site_bookings s WHERE s.id = e.site_booking_id AND s.guest_id = $1",
        )
        .bind(site.guest)
        .bind(days)
        .execute(&site.admin)
        .await
        .unwrap();
        site.look_now().await;
        assert_eq!(site.sent_emails().await, left, "{days} days");
    }
}

#[tokio::test]
async fn an_email_the_host_confirmed_matches_the_next_booking() {
    let Some(site) = Site::start().await else {
        return;
    };
    let email = new_email();
    site.host_confirms_a_booking_made_with(&email).await;
    assert_eq!(site.remembered_emails().await, 1);

    site.guest_opens_the_page(60, 63).await;
    site.reserved_at_the_host(60, 63, "direct", someone(&email));
    site.look_a_day_later().await;
    assert_eq!(site.latest().await, ("booked".into(), "email".into()));
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS, FEE_CENTS]);
}

#[tokio::test]
async fn a_remembered_email_on_other_dates_asks_the_host() {
    let Some(site) = Site::start().await else {
        return;
    };
    let email = new_email();
    site.host_confirms_a_booking_made_with(&email).await;

    site.guest_opens_the_page(60, 63).await;
    site.reserved_at_the_host(62, 65, "direct", someone(&email));
    site.look_a_day_later().await;
    assert_eq!(site.latest().await, ("asked".into(), "email".into()));
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);
}

#[tokio::test]
async fn a_remembered_email_is_not_used_once_refunded_or_shared_by_two_guests() {
    let Some(site) = Site::start().await else {
        return;
    };
    let email = new_email();
    let first = site.host_confirms_a_booking_made_with(&email).await;
    site.guest_opens_the_page(60, 63).await;
    let next: Uuid = sqlx::query_scalar(
        "SELECT id FROM app.site_bookings WHERE guest_id = $1 AND status = 'opened'",
    )
    .bind(site.guest)
    .fetch_one(&site.admin)
    .await
    .unwrap();
    let known = async || site.store().known_emails(next).await.unwrap().from_before;
    assert_eq!(known().await, std::slice::from_ref(&email));

    let other_guest = testing::signed_up_account(&site.pool).await;
    sqlx::query("INSERT INTO app.guest_booking_emails VALUES ($1, $2, $3)")
        .bind(other_guest)
        .bind(&email)
        .bind(first)
        .execute(&site.admin)
        .await
        .unwrap();
    assert!(known().await.is_empty());
    sqlx::query("DELETE FROM app.guest_booking_emails WHERE guest_id = $1")
        .bind(other_guest)
        .execute(&site.admin)
        .await
        .unwrap();
    assert_eq!(known().await, [email]);

    let store = site.store();
    store
        .dispute(site.host, first, "Not from you")
        .await
        .unwrap();
    store
        .settle_dispute(site.admin().await, first, true)
        .await
        .unwrap();
    assert!(known().await.is_empty());
}

#[tokio::test]
async fn an_email_match_the_host_never_confirmed_is_not_remembered() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    site.reserved_at_the_host(30, 33, "direct", site.our_guest());
    site.look_a_day_later().await;
    site.look_a_day_later().await;
    assert_eq!(site.latest().await, ("booked".into(), "email".into()));
    assert_eq!(site.remembered_emails().await, 0);
}

#[tokio::test]
async fn deleting_the_account_erases_the_guests_emails() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.host_confirms_a_booking_made_with(&new_email()).await;
    site.guest_was_quoted_with(&new_email(), 60, 63).await;
    sqlx::query("INSERT INTO app.account_deletions (account_id) VALUES ($1)")
        .bind(site.guest)
        .execute(&site.admin)
        .await
        .unwrap();
    assert_eq!(
        (site.sent_emails().await, site.remembered_emails().await),
        (0, 0)
    );
}
