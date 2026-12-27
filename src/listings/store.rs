use std::collections::HashMap;

use async_trait::async_trait;
use sqlx::postgres::{PgDatabaseError, PgRow};
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use super::featured::{SEARCH_SPONSORED_LEAD, order_by_boost, promote_sponsored};
use super::service::{MAX_PHOTOS, MIN_PUBLISH_PHOTOS};
use super::{
    Amenity, CardBackfillStore, Error, FeaturedReader, HostListing, HostListingReader, HouseRule,
    Listing, ListingArchiveStore, ListingDeleteStore, ListingPhoto, ListingPrice,
    ListingPublishStore, ListingPurgeStore, ListingRating, ListingStatus, ListingStore,
    ListingSyncStore, MediaStore, PhotoFingerprint, PhotoRefusal, PhotoScreening, PhotoToResize,
    PublicListing, PublicLocation, PublishedListingReader, PublishedListingSearcher,
    ScreeningVerdict, SearchBox, SearchFilter, SearchPoint, SearchResult, Setup,
};
use crate::airbnb_prices::AirbnbPrice;
use crate::db;
use crate::direct_checkout;

const FOREIGN_KEY_VIOLATION: &str = "23503";
const RESTRICT_VIOLATION: &str = "23001";
const UNIQUE_VIOLATION: &str = "23505";
const CONVERSATIONS_TABLE: &str = "conversations";
pub(super) const MAX_HOST_LISTINGS: i64 = 100;
pub(super) const POSITION_SHIFT_DURING_REORDER: i64 = 1000;
const MAX_SEARCH_RESULTS: i64 = 200;
const RANKING_MIN_REVIEWS: i32 = 3;
const RANKING_MIN_RATED_LISTINGS: i64 = 20;
const RANKING_MAX_TOP_PERCENT: i64 = 10;

macro_rules! public_listing_columns {
    () => {
        "
	l.id, coalesce(l.slug, ''), l.title, coalesce(l.summary, ''), l.description,
	coalesce(l.host_name, ''), coalesce(l.host_avatar_url, ''), l.city, coalesce(l.region, ''), l.country_code,
	l.latitude, l.longitude, l.listing_type, l.property_type, l.max_guests,
	l.bedrooms, l.beds, l.bathrooms::float8, l.minimum_nights,
	l.nightly_price_cents, l.currency,
	l.rating_avg::float8, l.rating_count, l.created_at, l.published_at,
	to_char(l.check_in_time, 'HH24:MI'), to_char(l.check_out_time, 'HH24:MI'),
	l.house_rules_set, app.listing_boost_tier(l.id)"
    };
}

#[derive(Clone)]
pub struct PostgresListingStore {
    pub pool: PgPool,
}

impl PostgresListingStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub(super) async fn add_photo_within(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        photo: &ListingPhoto,
        most: usize,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, user_id).await?;
        lock_owned_listing(&mut tx, user_id, listing_id).await?;
        let (count, next, duplicate): (i64, i32, bool) = sqlx::query_as(
            "
			SELECT count(*), coalesce(max(position) + 1, 0), coalesce(bool_or(object_key = $2), false)
			FROM app.listing_photos WHERE listing_id = $1",
        )
        .bind(listing_id)
        .bind(&photo.object_key)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed("count listing photos"))?;
        if duplicate {
            return Err(Error::PhotoAlreadyAdded);
        }
        if count >= most as i64 {
            return Err(Error::TooManyPhotos);
        }
        refuse_listed_lookalike(&mut tx, listing_id, photo.fingerprint).await?;
        let placed = ListingPhoto {
            position: next.into(),
            ..photo.clone()
        };
        insert_listing_photos(&mut tx, listing_id, &[placed]).await?;
        tx.commit().await?;
        Ok(())
    }
}

pub(super) fn failed(context: &'static str) -> impl FnOnce(sqlx::Error) -> Error {
    move |error| Error::context(context, error)
}

pub async fn ensure_host_account(
    connection: &mut PgConnection,
    host_id: Uuid,
) -> Result<(), Error> {
    sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
        .bind(host_id)
        .execute(connection)
        .await
        .map_err(failed("ensure host account"))?;
    Ok(())
}

pub async fn insert_listing_row(
    connection: &mut PgConnection,
    listing: &Listing,
) -> Result<(), Error> {
    sqlx::query(
        "
		INSERT INTO app.listings (
			id,
			host_id,
			title,
			description,
			address_line1,
			address_line2,
			city,
			region,
			postal_code,
			country_code,
			latitude,
			longitude,
			place_id,
			listing_type,
			property_type,
			max_guests,
			minimum_age_to_book,
			bedrooms,
			beds,
			bathrooms,
			status,
			created_at,
			updated_at,
			time_zone
		) VALUES (
			$1,
			$2,
			$3,
			$4,
			$5,
			NULLIF($6,''),
			$7,
			NULLIF($8,''),
			NULLIF($9,''),
			$10,
			$11,
			$12,
			NULLIF($13,''),
			$14,
			$15,
			$16,
			$17,
			$18,
			$19,
			$20,
			$21,
			$22,
			$23,
			$24
		)
	",
    )
    .bind(listing.id)
    .bind(listing.host_id)
    .bind(&listing.title)
    .bind(&listing.description)
    .bind(&listing.address.line1)
    .bind(&listing.address.line2)
    .bind(&listing.address.city)
    .bind(&listing.address.region)
    .bind(&listing.address.postal_code)
    .bind(&listing.address.country_code)
    .bind(listing.address.latitude)
    .bind(listing.address.longitude)
    .bind(&listing.address.place_id)
    .bind(listing.listing_type.as_str())
    .bind(listing.property_type.as_str())
    .bind(listing.max_guests)
    .bind(listing.minimum_age_to_book)
    .bind(listing.bedrooms)
    .bind(listing.beds)
    .bind(listing.bathrooms)
    .bind(listing.status.as_str())
    .bind(listing.created_at)
    .bind(listing.updated_at)
    .bind(&listing.time_zone)
    .execute(connection)
    .await
    .map_err(failed("insert listing"))?;
    Ok(())
}

pub async fn insert_listing_amenities(
    connection: &mut PgConnection,
    listing_id: Uuid,
    amenities: &[Amenity],
) -> Result<(), Error> {
    if amenities.is_empty() {
        return Ok(());
    }
    let ids: Vec<String> = amenities
        .iter()
        .map(|_| Uuid::new_v4().to_string())
        .collect();
    let keys: Vec<&str> = amenities.iter().map(Amenity::as_str).collect();
    let linked = sqlx::query(
        "
		INSERT INTO app.listing_amenities (id, listing_id, amenity_key)
		SELECT input.id::uuid, $2, catalog.key
		FROM unnest($1::text[], $3::text[]) AS input(id, key)
		JOIN app.amenities catalog ON catalog.key = input.key
	",
    )
    .bind(ids)
    .bind(listing_id)
    .bind(keys)
    .execute(connection)
    .await
    .map_err(failed("link amenities"))?
    .rows_affected();
    let wanted = amenities.len() as u64;
    if linked != wanted {
        return Err(Error::Other(
            format!(
                "amenity catalog is missing {} of {wanted} requested amenities",
                wanted as i64 - linked as i64
            )
            .into(),
        ));
    }
    Ok(())
}

pub async fn insert_listing_photos(
    connection: &mut PgConnection,
    listing_id: Uuid,
    photos: &[ListingPhoto],
) -> Result<(), Error> {
    if photos.is_empty() {
        return Ok(());
    }
    let ids: Vec<String> = photos.iter().map(|photo| photo.id.to_string()).collect();
    let object_keys: Vec<&str> = photos
        .iter()
        .map(|photo| photo.object_key.as_str())
        .collect();
    let alt_texts: Vec<&str> = photos.iter().map(|photo| photo.alt_text.as_str()).collect();
    let positions: Vec<i32> = photos.iter().map(|photo| photo.position as i32).collect();
    let screenings: Vec<String> = photos
        .iter()
        .map(|photo| {
            if photo.screening.is_empty() {
                PhotoScreening::PASSED.to_string()
            } else {
                photo.screening.to_string()
            }
        })
        .collect();
    let fingerprints: Vec<i64> = photos
        .iter()
        .map(|photo| photo.fingerprint.0.cast_signed())
        .collect();
    sqlx::query(
        "
		INSERT INTO app.listing_photos (id, listing_id, object_key, alt_text, position, screening, fingerprint)
		SELECT input.id::uuid, $2, input.object_key, NULLIF(input.alt_text, ''), input.position, input.screening, NULLIF(input.fingerprint, 0)
		FROM unnest($1::text[], $3::text[], $4::text[], $5::int[], $6::text[], $7::bigint[]) AS input(id, object_key, alt_text, position, screening, fingerprint)
	",
    )
    .bind(ids)
    .bind(listing_id)
    .bind(object_keys)
    .bind(alt_texts)
    .bind(positions)
    .bind(screenings)
    .bind(fingerprints)
    .execute(connection)
    .await
    .map_err(failed("insert listing photos"))?;
    Ok(())
}

pub async fn insert_listing_rules(
    connection: &mut PgConnection,
    listing_id: Uuid,
    rules: &[HouseRule],
) -> Result<(), Error> {
    if rules.is_empty() {
        return Ok(());
    }
    let ids: Vec<String> = rules.iter().map(|_| Uuid::new_v4().to_string()).collect();
    let titles: Vec<&str> = rules.iter().map(|rule| rule.title.as_str()).collect();
    let descriptions: Vec<&str> = rules.iter().map(|rule| rule.description.as_str()).collect();
    let positions: Vec<i32> = (0..rules.len()).map(|index| index as i32).collect();
    sqlx::query(
        "
		INSERT INTO app.listing_rules (id, listing_id, title, description, position)
		SELECT input.id::uuid, $2, input.title, NULLIF(input.description, ''), input.position
		FROM unnest($1::text[], $3::text[], $4::text[], $5::int[]) AS input(id, title, description, position)
	",
    )
    .bind(ids)
    .bind(listing_id)
    .bind(titles)
    .bind(descriptions)
    .bind(positions)
    .execute(connection)
    .await
    .map_err(failed("insert listing rules"))?;
    Ok(())
}

fn public_listing(row: &PgRow) -> Result<PublicListing, sqlx::Error> {
    let nightly: Option<i32> = row.try_get(19)?;
    let currency: String = row.try_get(20)?;
    let rating_average: Option<f64> = row.try_get(21)?;
    let rating_count: i32 = row.try_get(22)?;
    let boost_tier = i64::from(row.try_get::<i32, _>(28)?);
    Ok(PublicListing {
        id: row.try_get(0)?,
        slug: row.try_get(1)?,
        title: row.try_get(2)?,
        summary: row.try_get(3)?,
        description: row.try_get(4)?,
        host_name: row.try_get(5)?,
        host_avatar_url: row.try_get(6)?,
        location: PublicLocation {
            city: row.try_get(7)?,
            region: row.try_get(8)?,
            country_code: row.try_get(9)?,
            latitude: row.try_get(10)?,
            longitude: row.try_get(11)?,
        },
        listing_type: row.try_get::<String, _>(12)?.into(),
        property_type: row.try_get::<String, _>(13)?.into(),
        max_guests: row.try_get::<i32, _>(14)?.into(),
        bedrooms: row.try_get::<i32, _>(15)?.into(),
        beds: row.try_get::<i32, _>(16)?.into(),
        bathrooms: row.try_get(17)?,
        minimum_nights: row.try_get::<i32, _>(18)?.into(),
        price: nightly
            .filter(|cents| *cents > 0)
            .map(|cents| ListingPrice {
                nightly_cents: cents.into(),
                currency,
            }),
        rating: rating_average
            .filter(|_| rating_count > 0)
            .map(|average| ListingRating {
                average,
                count: rating_count.into(),
            }),
        created_at: row.try_get(23)?,
        published_at: row.try_get(24)?,
        check_in_time: row.try_get(25)?,
        check_out_time: row.try_get(26)?,
        rules_set: row.try_get(27)?,
        boost_tier,
        sponsored: boost_tier > 0,
        top_percent: 0,
        amenities: Vec::new(),
        photos: Vec::new(),
        rules: Vec::new(),
        airbnb: None,
    })
}

fn public_listings(rows: &[PgRow]) -> Result<Vec<PublicListing>, Error> {
    rows.iter()
        .map(|row| public_listing(row).map_err(failed("scan published listing")))
        .collect()
}

pub async fn attach_children(
    connection: &mut PgConnection,
    listings: &mut [PublicListing],
) -> Result<(), Error> {
    if listings.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = listings.iter().map(|listing| listing.id).collect();
    let position: HashMap<Uuid, usize> = ids
        .iter()
        .enumerate()
        .map(|(index, id)| (*id, index))
        .collect();
    let at = |row: &PgRow| -> Result<usize, sqlx::Error> {
        let listing_id: Uuid = row.try_get(0)?;
        Ok(position.get(&listing_id).copied().unwrap_or_default())
    };

    let photos = sqlx::query(
        "
		SELECT listing_id, id, object_key, coalesce(alt_text, ''), position
		FROM app.listing_photos WHERE listing_id = ANY($1) AND screening = 'passed' ORDER BY listing_id, position",
    )
    .bind(&ids)
    .fetch_all(&mut *connection)
    .await
    .map_err(failed("query listing photos"))?;
    for row in &photos {
        let photo = ListingPhoto {
            id: row.try_get(1)?,
            object_key: row.try_get(2)?,
            alt_text: row.try_get(3)?,
            position: row.try_get::<i32, _>(4)?.into(),
            ..ListingPhoto::default()
        };
        listings[at(row)?].photos.push(photo);
    }

    let amenities = sqlx::query(
        "
		SELECT listing_id, amenity_key
		FROM app.listing_amenities WHERE listing_id = ANY($1) ORDER BY listing_id, amenity_key",
    )
    .bind(&ids)
    .fetch_all(&mut *connection)
    .await
    .map_err(failed("query listing amenities"))?;
    for row in &amenities {
        let key: String = row.try_get(1)?;
        listings[at(row)?].amenities.push(key.into());
    }

    let rules = sqlx::query(
        "
		SELECT listing_id, title, coalesce(description, '')
		FROM app.listing_rules WHERE listing_id = ANY($1) ORDER BY listing_id, position",
    )
    .bind(&ids)
    .fetch_all(&mut *connection)
    .await
    .map_err(failed("query listing rules"))?;
    for row in &rules {
        let rule = HouseRule {
            title: row.try_get(1)?,
            description: row.try_get(2)?,
        };
        listings[at(row)?].rules.push(rule);
    }

    let airbnb = sqlx::query(
        "
		SELECT listing_id, url, nightly_cents, cleaning_cents, guest_fee_bps
		FROM app.listing_airbnb_prices WHERE listing_id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(&mut *connection)
    .await
    .map_err(failed("query listing airbnb prices"))?;
    for row in &airbnb {
        listings[at(row)?].airbnb = Some(AirbnbPrice {
            url: row.try_get(1)?,
            nightly_cents: row.try_get::<i32, _>(2)?.into(),
            cleaning_cents: row.try_get::<i32, _>(3)?.into(),
            guest_fee_bps: row.try_get::<i32, _>(4)?.into(),
        });
    }
    Ok(())
}

pub(super) fn top_percent(rated: i64, at_least: i64) -> i64 {
    if rated < RANKING_MIN_RATED_LISTINGS || at_least < 1 {
        return 0;
    }
    let percent = (at_least * 100 + rated - 1) / rated;
    if percent > RANKING_MAX_TOP_PERCENT {
        0
    } else {
        percent
    }
}

async fn attach_ranking(
    connection: &mut PgConnection,
    listing: &mut PublicListing,
    id: Uuid,
) -> Result<(), Error> {
    let (rated, at_least): (i64, i64) = sqlx::query_as(
        "
		SELECT count(*), count(*) FILTER (WHERE other.rating_avg >= target.rating_avg)
		FROM app.listings target
		JOIN app.listings other
		  ON other.status = 'published' AND other.rating_count >= $2
		 AND NOT app.listing_taken_down(other.id)
		WHERE target.id = $1 AND target.rating_count >= $2",
    )
    .bind(id)
    .bind(RANKING_MIN_REVIEWS)
    .fetch_one(connection)
    .await
    .map_err(failed("rank published listing"))?;
    listing.top_percent = top_percent(rated, at_least);
    Ok(())
}

pub async fn require_owned_listing(
    connection: &mut PgConnection,
    user_id: Uuid,
    listing_id: Uuid,
) -> Result<Setup, Error> {
    let found: Option<(Uuid, String, i32, i32, String)> = sqlx::query_as(
        "SELECT host_id, status, COALESCE(nightly_price_cents, 0), minimum_nights, COALESCE(to_jsonb(listings) ->> 'booking_url', '') FROM app.listings WHERE id = $1",
    )
    .bind(listing_id)
    .fetch_optional(connection)
    .await
    .map_err(failed("find listing"))?;
    let (host_id, status, nightly_price_cents, minimum_nights, booking_url) =
        found.ok_or(Error::ListingNotFound)?;
    if host_id != user_id {
        return Err(Error::NotListingOwner);
    }
    Ok(Setup {
        status: status.into(),
        nightly_price_cents: nightly_price_cents.into(),
        minimum_nights: minimum_nights.into(),
        booking_url_fills_dates: direct_checkout::fills_dates(&booking_url),
        booking_url,
        ..Setup::default()
    })
}

pub async fn lock_owned_listing(
    connection: &mut PgConnection,
    user_id: Uuid,
    listing_id: Uuid,
) -> Result<ListingStatus, Error> {
    require_owned_listing(&mut *connection, user_id, listing_id).await?;
    let status: String =
        sqlx::query_scalar("SELECT status FROM app.listings WHERE id = $1 FOR UPDATE")
            .bind(listing_id)
            .fetch_one(connection)
            .await
            .map_err(failed("lock listing"))?;
    Ok(status.into())
}

async fn require_ready_to_publish(
    connection: &mut PgConnection,
    listing_id: Uuid,
) -> Result<(), Error> {
    let (priced, pictured, unchecked, in_review): (bool, bool, bool, bool) = sqlx::query_as(
        "
		SELECT l.nightly_price_cents IS NOT NULL,
		       (SELECT count(*) FROM app.listing_photos p WHERE p.listing_id = l.id) >= $2,
		       EXISTS (SELECT 1 FROM app.listing_photos p WHERE p.listing_id = l.id AND p.screening NOT IN ('passed', 'review')),
		       EXISTS (SELECT 1 FROM app.listing_photos p WHERE p.listing_id = l.id AND p.screening = 'review')
		FROM app.listings l WHERE l.id = $1 FOR UPDATE",
    )
    .bind(listing_id)
    .bind(MIN_PUBLISH_PHOTOS)
    .fetch_one(connection)
    .await
    .map_err(failed("check price and photos"))?;
    if unchecked {
        return Err(Error::PhotosRefused);
    }
    if in_review {
        return Err(Error::PhotosInReview);
    }
    if !priced {
        return Err(Error::PriceRequired);
    }
    if !pictured {
        return Err(Error::PhotoRequired);
    }
    Ok(())
}

async fn describe_setup(
    connection: &mut PgConnection,
    listing_id: Uuid,
    setup: &mut Setup,
) -> Result<(), Error> {
    let row = sqlx::query(
        "
		SELECT title, city, property_type, max_guests, bedrooms, beds, bathrooms::float8,
		       to_char(check_in_time, 'HH24:MI'), to_char(check_out_time, 'HH24:MI'), house_rules_set, description
		FROM app.listings WHERE id = $1",
    )
    .bind(listing_id)
    .fetch_one(&mut *connection)
    .await
    .map_err(failed("describe listing"))?;
    setup.title = row.try_get(0)?;
    setup.city = row.try_get(1)?;
    setup.property_type = row.try_get::<String, _>(2)?.into();
    setup.max_guests = row.try_get::<i32, _>(3)?.into();
    setup.bedrooms = row.try_get::<i32, _>(4)?.into();
    setup.beds = row.try_get::<i32, _>(5)?.into();
    setup.bathrooms = row.try_get(6)?;
    setup.check_in_time = row.try_get(7)?;
    setup.check_out_time = row.try_get(8)?;
    setup.rules_set = row.try_get(9)?;
    setup.description = row.try_get(10)?;
    let rules: Vec<(String, String)> = sqlx::query_as(
        "
		SELECT title, coalesce(description, '') FROM app.listing_rules WHERE listing_id = $1 ORDER BY position",
    )
    .bind(listing_id)
    .fetch_all(connection)
    .await
    .map_err(failed("query listing rules"))?;
    setup.rules = rules
        .into_iter()
        .map(|(title, description)| HouseRule { title, description })
        .collect();
    Ok(())
}

async fn refuse_listed_lookalike(
    connection: &mut PgConnection,
    listing_id: Uuid,
    fingerprint: PhotoFingerprint,
) -> Result<(), Error> {
    if fingerprint == PhotoFingerprint::NONE {
        return Ok(());
    }
    let listed: Vec<i64> = sqlx::query_scalar(
        "SELECT fingerprint FROM app.listing_photos WHERE listing_id = $1 AND fingerprint IS NOT NULL",
    )
    .bind(listing_id)
    .fetch_all(connection)
    .await
    .map_err(failed("query listing photo fingerprints"))?;
    if listed
        .into_iter()
        .any(|other| fingerprint.same_image_as(PhotoFingerprint(other.cast_unsigned())))
    {
        return Err(Error::DuplicatePhoto);
    }
    Ok(())
}

async fn return_to_draft(
    connection: &mut PgConnection,
    listing_id: Uuid,
    status: &ListingStatus,
) -> Result<(), Error> {
    let suspended: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM app.listing_suspensions WHERE listing_id = $1)",
    )
    .bind(listing_id)
    .fetch_one(&mut *connection)
    .await
    .map_err(failed("check listing suspension"))?;
    if suspended || *status == ListingStatus::PAUSED {
        return Err(Error::DeletePaused);
    }
    if *status == ListingStatus::DRAFT {
        return Ok(());
    }
    let updated =
        sqlx::query("UPDATE app.listings SET status = 'draft', updated_at = now() WHERE id = $1")
            .bind(listing_id)
            .execute(connection)
            .await;
    match updated {
        Err(error) if db::error_code(&error).as_deref() == Some(RESTRICT_VIOLATION) => {
            Err(Error::RemoveUpcoming)
        }
        Err(error) => Err(Error::context("unpublish listing", error)),
        Ok(_) => Ok(()),
    }
}

fn violating_table(error: &sqlx::Error) -> Option<&str> {
    error
        .as_database_error()?
        .try_downcast_ref::<PgDatabaseError>()?
        .table()
}

#[async_trait]
impl ListingStore for PostgresListingStore {
    async fn create(&self, user_id: Uuid, listing: &Listing) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, user_id).await?;
        ensure_host_account(&mut tx, listing.host_id).await?;
        insert_listing_row(&mut tx, listing).await?;
        insert_listing_amenities(&mut tx, listing.id, &listing.amenities).await?;
        insert_listing_photos(&mut tx, listing.id, &listing.photos).await?;
        insert_listing_rules(
            &mut tx,
            listing.id,
            listing.rules.as_deref().unwrap_or_default(),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    fn remover(&self) -> Option<&dyn ListingDeleteStore> {
        Some(self)
    }

    fn archiver(&self) -> Option<&dyn ListingArchiveStore> {
        Some(self)
    }

    fn syncer(&self) -> Option<&dyn ListingSyncStore> {
        Some(self)
    }
}

#[async_trait]
impl HostListingReader for PostgresListingStore {
    async fn list_for_host(&self, host_id: Uuid) -> Result<Vec<HostListing>, Error> {
        let listed = async {
            let mut tx = db::user_tx(&self.pool, host_id).await?;
            let rows: Vec<(Uuid, String, String, String, bool)> = sqlx::query_as(
                "
			SELECT id, title, city, status,
			       EXISTS (SELECT 1 FROM app.listing_photos p WHERE p.listing_id = listings.id)
			FROM app.listings
			WHERE host_id = $1 AND archived_at IS NULL
			ORDER BY created_at DESC, id
			LIMIT $2",
            )
            .bind(host_id)
            .bind(MAX_HOST_LISTINGS)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok::<_, sqlx::Error>(rows)
        };
        let rows = listed.await.map_err(failed("list host listings"))?;
        Ok(rows
            .into_iter()
            .map(|(id, title, city, status, has_photos)| HostListing {
                id,
                title,
                city,
                status: status.into(),
                has_photos,
            })
            .collect())
    }
}

#[async_trait]
impl ListingPublishStore for PostgresListingStore {
    async fn publish(&self, user_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, user_id).await?;
        let found: Option<(Uuid, bool)> = sqlx::query_as(
            "SELECT host_id, archived_at IS NOT NULL FROM app.listings WHERE id = $1",
        )
        .bind(listing_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("find listing"))?;
        let (host_id, archived) = found.ok_or(Error::ListingNotFound)?;
        if host_id != user_id {
            return Err(Error::NotListingOwner);
        }
        if archived {
            return Err(Error::ListingNotFound);
        }
        require_ready_to_publish(&mut tx, listing_id).await?;
        let updated = sqlx::query(
            "UPDATE app.listings SET status = 'published', published_at = coalesce(published_at, now()), updated_at = now() WHERE id = $1",
        )
        .bind(listing_id)
        .execute(&mut *tx)
        .await;
        match updated {
            Err(error) if db::error_code(&error).as_deref() == Some(UNIQUE_VIOLATION) => {
                return Err(Error::DuplicateListing);
            }
            Err(error) => return Err(Error::context("publish listing", error)),
            Ok(_) => {}
        }
        tx.commit().await?;
        Ok(())
    }
}

#[async_trait]
impl PublishedListingReader for PostgresListingStore {
    async fn list_published(&self) -> Result<Vec<PublicListing>, Error> {
        let mut tx = db::public_tx(&self.pool).await?;
        let rows = sqlx::query(concat!(
            "
			SELECT ",
            public_listing_columns!(),
            "
			FROM app.listings l
			WHERE l.status = 'published' AND NOT app.listing_taken_down(l.id)
			ORDER BY l.created_at, l.id
			LIMIT 200"
        ))
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("query published listings"))?;
        let mut listings = public_listings(&rows)?;
        attach_children(&mut tx, &mut listings).await?;
        order_by_boost(&mut listings);
        tx.commit().await?;
        Ok(listings)
    }

    async fn get_published(&self, id: Uuid) -> Result<PublicListing, Error> {
        let mut tx = db::public_tx(&self.pool).await?;
        let rows = sqlx::query(concat!(
            "
			SELECT ",
            public_listing_columns!(),
            "
			FROM app.listings l
			WHERE l.id = $1 AND l.status = 'published' AND NOT app.listing_taken_down(l.id)"
        ))
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("query published listing"))?;
        let mut found = public_listings(&rows)?;
        if let Some(listing) = found.first_mut() {
            attach_ranking(&mut tx, listing, id).await?;
        }
        attach_children(&mut tx, &mut found).await?;
        tx.commit().await?;
        found.into_iter().next().ok_or(Error::ListingNotFound)
    }
}

#[async_trait]
impl FeaturedReader for PostgresListingStore {
    async fn list_featured(&self, min_tier: i64, limit: i64) -> Result<Vec<PublicListing>, Error> {
        let mut tx = db::public_tx(&self.pool).await?;
        let rows = sqlx::query(concat!(
            "
			SELECT ",
            public_listing_columns!(),
            "
			FROM app.listings l
			WHERE l.status = 'published' AND NOT app.listing_taken_down(l.id)
			  AND app.listing_boost_tier(l.id) >= $1
			ORDER BY app.listing_boost_tier(l.id) DESC, md5(l.id::text || current_date::text), l.id
			LIMIT $2"
        ))
        .bind(min_tier)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("query featured listings"))?;
        let mut listings = public_listings(&rows)?;
        attach_children(&mut tx, &mut listings).await?;
        tx.commit().await?;
        Ok(listings)
    }
}

#[async_trait]
impl MediaStore for PostgresListingStore {
    async fn setup(&self, user_id: Uuid, listing_id: Uuid) -> Result<Setup, Error> {
        let mut tx = db::user_tx(&self.pool, user_id).await?;
        let mut setup = require_owned_listing(&mut tx, user_id, listing_id).await?;
        let rows = sqlx::query(
            "
			SELECT id, object_key, coalesce(alt_text, ''), position, screening, coalesce(refusal, ''), coalesce(fingerprint, 0)
			FROM app.listing_photos WHERE listing_id = $1 ORDER BY position",
        )
        .bind(listing_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("query listing photos"))?;
        for row in &rows {
            let refusal: String = row.try_get(5)?;
            let screening: PhotoScreening = row.try_get::<String, _>(4)?.into();
            setup.photos.push(ListingPhoto {
                id: row.try_get(0)?,
                object_key: row.try_get(1)?,
                alt_text: row.try_get(2)?,
                position: row.try_get::<i32, _>(3)?.into(),
                in_review: screening == PhotoScreening::REVIEW,
                screening,
                refusal: (!refusal.is_empty()).then(|| PhotoRefusal::from(refusal)),
                fingerprint: PhotoFingerprint(row.try_get::<i64, _>(6)?.cast_unsigned()),
                ..ListingPhoto::default()
            });
        }
        describe_setup(&mut tx, listing_id, &mut setup).await?;
        tx.commit().await?;
        Ok(setup)
    }

    async fn add_photo(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        photo: &ListingPhoto,
    ) -> Result<(), Error> {
        self.add_photo_within(user_id, listing_id, photo, MAX_PHOTOS)
            .await
    }

    async fn remove_photo(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        photo_id: Uuid,
    ) -> Result<String, Error> {
        let mut tx = db::user_tx(&self.pool, user_id).await?;
        let status = lock_owned_listing(&mut tx, user_id, listing_id).await?;
        let key: Option<String> = sqlx::query_scalar(
            "DELETE FROM app.listing_photos WHERE id = $1 AND listing_id = $2 RETURNING object_key",
        )
        .bind(photo_id)
        .bind(listing_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("delete listing photo"))?;
        let key = key.ok_or(Error::PhotoNotFound)?;
        if status == ListingStatus::PUBLISHED {
            let remaining: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.listing_photos WHERE listing_id = $1 AND screening = 'passed'",
            )
            .bind(listing_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(failed("count listing photos"))?;
            if remaining < MIN_PUBLISH_PHOTOS {
                return Err(Error::LastPhoto);
            }
        }
        tx.commit().await?;
        Ok(key)
    }

    async fn reorder_photos(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        photo_ids: &[Uuid],
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, user_id).await?;
        lock_owned_listing(&mut tx, user_id, listing_id).await?;
        let ids: Vec<String> = photo_ids.iter().map(Uuid::to_string).collect();
        let (listed, matched): (i64, i64) = sqlx::query_as(
            "
			SELECT count(*), count(*) FILTER (WHERE id::text = ANY($2::text[]))
			FROM app.listing_photos WHERE listing_id = $1",
        )
        .bind(listing_id)
        .bind(&ids)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed("check listing photo order"))?;
        if listed != ids.len() as i64 || matched != ids.len() as i64 {
            return Err(Error::PhotoOrderMismatch);
        }
        sqlx::query("UPDATE app.listing_photos SET position = position + $2 WHERE listing_id = $1")
            .bind(listing_id)
            .bind(POSITION_SHIFT_DURING_REORDER)
            .execute(&mut *tx)
            .await
            .map_err(failed("make room to reorder listing photos"))?;
        sqlx::query(
            "
			UPDATE app.listing_photos AS photo SET position = ordered.position - 1
			FROM unnest($2::text[]) WITH ORDINALITY AS ordered(id, position)
			WHERE photo.listing_id = $1 AND photo.id::text = ordered.id",
        )
        .bind(listing_id)
        .bind(&ids)
        .execute(&mut *tx)
        .await
        .map_err(failed("reorder listing photos"))?;
        tx.commit().await?;
        Ok(())
    }

    async fn record_screening(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        verdict: &ScreeningVerdict,
    ) -> Result<bool, Error> {
        let (screening, object_key, refusal) = match &verdict.refusal {
            Some(refusal) => (
                PhotoScreening::REFUSED,
                &verdict.upload_key,
                refusal.as_str(),
            ),
            None if verdict.needs_review => (PhotoScreening::REVIEW, &verdict.screened_key, ""),
            None => (PhotoScreening::PASSED, &verdict.screened_key, ""),
        };
        let mut tx = db::user_tx(&self.pool, user_id).await?;
        let recorded = sqlx::query(
            "
			UPDATE app.listing_photos SET screening = $4, object_key = $5, refusal = NULLIF($6, '')
			WHERE id = $1 AND listing_id = $2 AND object_key = $3 AND screening = 'pending'",
        )
        .bind(verdict.photo_id)
        .bind(listing_id)
        .bind(&verdict.upload_key)
        .bind(screening.as_str())
        .bind(object_key)
        .bind(refusal)
        .execute(&mut *tx)
        .await
        .map_err(failed("record photo screening"))?
        .rows_affected()
            == 1;
        tx.commit().await?;
        Ok(recorded)
    }

    async fn set_price(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        nightly_cents: i64,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, user_id).await?;
        lock_owned_listing(&mut tx, user_id, listing_id).await?;
        sqlx::query(
            "UPDATE app.listings SET nightly_price_cents = $2, updated_at = now() WHERE id = $1",
        )
        .bind(listing_id)
        .bind(nightly_cents)
        .execute(&mut *tx)
        .await
        .map_err(failed("set nightly price"))?;
        tx.commit().await?;
        Ok(())
    }

    async fn set_minimum_nights(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        nights: i64,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, user_id).await?;
        lock_owned_listing(&mut tx, user_id, listing_id).await?;
        sqlx::query(
            "UPDATE app.listings SET minimum_nights = $2, updated_at = now() WHERE id = $1",
        )
        .bind(listing_id)
        .bind(nights)
        .execute(&mut *tx)
        .await
        .map_err(failed("set minimum nights"))?;
        tx.commit().await?;
        Ok(())
    }

    async fn set_booking_url(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        booking_url: &str,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, user_id).await?;
        lock_owned_listing(&mut tx, user_id, listing_id).await?;
        sqlx::query("UPDATE app.listings SET booking_url = NULLIF($2, ''), updated_at = now() WHERE id = $1")
            .bind(listing_id)
            .bind(booking_url)
            .execute(&mut *tx)
            .await
            .map_err(failed("set booking link"))?;
        tx.commit().await?;
        Ok(())
    }

    async fn set_words(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        title: &str,
        description: &str,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, user_id).await?;
        lock_owned_listing(&mut tx, user_id, listing_id).await?;
        sqlx::query(
            "UPDATE app.listings SET title = $2, description = $3, updated_at = now() WHERE id = $1",
        )
        .bind(listing_id)
        .bind(title)
        .bind(description)
        .execute(&mut *tx)
        .await
        .map_err(failed("update listing words"))?;
        tx.commit().await?;
        Ok(())
    }

    async fn set_rules(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        rules: &[HouseRule],
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, user_id).await?;
        lock_owned_listing(&mut tx, user_id, listing_id).await?;
        sqlx::query("DELETE FROM app.listing_rules WHERE listing_id = $1")
            .bind(listing_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("clear listing rules"))?;
        sqlx::query(
            "UPDATE app.listings SET house_rules_set = true, updated_at = now() WHERE id = $1",
        )
        .bind(listing_id)
        .execute(&mut *tx)
        .await
        .map_err(failed("mark listing rules"))?;
        insert_listing_rules(&mut tx, listing_id, rules).await?;
        tx.commit().await?;
        Ok(())
    }
}

#[async_trait]
impl ListingDeleteStore for PostgresListingStore {
    async fn delete_untouched(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Vec<String>, Error> {
        let mut tx = db::user_tx(&self.pool, user_id).await?;
        let status = lock_owned_listing(&mut tx, user_id, listing_id).await?;
        return_to_draft(&mut tx, listing_id, &status).await?;
        let keys: Vec<String> =
            sqlx::query_scalar("SELECT object_key FROM app.listing_photos WHERE listing_id = $1")
                .bind(listing_id)
                .fetch_all(&mut *tx)
                .await
                .map_err(failed("query listing photos"))?;
        let released: bool = sqlx::query_scalar("SELECT app.release_draft_listing_documents($1)")
            .bind(listing_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(failed("release listing documents"))?;
        if !released {
            return Err(Error::DeleteProofHeld);
        }
        let deleted = sqlx::query("DELETE FROM app.listings WHERE id = $1")
            .bind(listing_id)
            .execute(&mut *tx)
            .await;
        if let Err(error) = deleted {
            if db::error_code(&error).as_deref() != Some(FOREIGN_KEY_VIOLATION) {
                return Err(Error::context("delete listing", error));
            }
            return Err(if violating_table(&error) == Some(CONVERSATIONS_TABLE) {
                Error::DeleteHasMessages
            } else {
                Error::DeleteHasBookings
            });
        }
        tx.commit().await?;
        Ok(keys)
    }
}

#[async_trait]
impl ListingArchiveStore for PostgresListingStore {
    async fn archive(&self, user_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, user_id).await?;
        let status = lock_owned_listing(&mut tx, user_id, listing_id).await?;
        return_to_draft(&mut tx, listing_id, &status).await?;
        sqlx::query(
            "UPDATE app.listings SET archived_at = coalesce(archived_at, now()), updated_at = now() WHERE id = $1",
        )
        .bind(listing_id)
        .execute(&mut *tx)
        .await
        .map_err(failed("archive listing"))?;
        tx.commit().await?;
        Ok(())
    }
}

#[async_trait]
impl ListingPurgeStore for PostgresListingStore {
    async fn purge_archived(&self, grace_days: i64, batch: i64) -> Result<i64, Error> {
        let whole = |value: i64| {
            i32::try_from(value).map_err(|error| Error::context("purge archived listings", error))
        };
        let purged: i32 = sqlx::query_scalar("SELECT app.purge_archived_listings($1, $2)")
            .bind(whole(grace_days)?)
            .bind(whole(batch)?)
            .fetch_one(&self.pool)
            .await
            .map_err(failed("purge archived listings"))?;
        Ok(purged.into())
    }
}

#[async_trait]
impl CardBackfillStore for PostgresListingStore {
    async fn published_photos(&self) -> Result<Vec<PhotoToResize>, Error> {
        let mut tx = db::public_tx(&self.pool).await?;
        let rows: Vec<(Uuid, Uuid, Uuid, String)> = sqlx::query_as(
            "
			SELECT l.host_id, l.id, p.id, p.object_key
			FROM app.listing_photos p
			JOIN app.listings l ON l.id = p.listing_id
			WHERE l.status = 'published' AND p.screening = 'passed'
			ORDER BY l.id, p.position",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("query published photos"))?;
        tx.commit().await?;
        Ok(rows
            .into_iter()
            .map(
                |(host_id, listing_id, photo_id, object_key)| PhotoToResize {
                    host_id,
                    listing_id,
                    photo_id,
                    object_key,
                },
            )
            .collect())
    }

    async fn replace_photo_key(&self, photo: &PhotoToResize, new_key: &str) -> Result<bool, Error> {
        let mut tx = db::user_tx(&self.pool, photo.host_id).await?;
        let replaced = sqlx::query(
            "
			UPDATE app.listing_photos SET object_key = $4
			WHERE id = $1 AND listing_id = $2 AND object_key = $3 AND screening = 'passed'",
        )
        .bind(photo.photo_id)
        .bind(photo.listing_id)
        .bind(&photo.object_key)
        .bind(new_key)
        .execute(&mut *tx)
        .await
        .map_err(failed("replace listing photo key"))?
        .rows_affected()
            == 1;
        tx.commit().await?;
        Ok(replaced)
    }
}

#[async_trait]
impl PublishedListingSearcher for PostgresListingStore {
    async fn search_published(&self, filter: &SearchFilter) -> Result<SearchResult, Error> {
        let mut result = SearchResult::default();
        let area: SearchBox = filter.area.unwrap_or_default();
        let center: SearchPoint = filter.center.unwrap_or_default();
        let mut tx = db::public_tx(&self.pool).await?;
        let hits: Vec<(Uuid, bool, bool)> = sqlx::query_as(
            "
			SELECT l.id,
			       l.max_guests >= $9,
			       $10::date IS NULL OR (
			           l.minimum_nights <= ($11::date - $10::date)
			           AND NOT EXISTS (
			               SELECT 1 FROM app.listing_booked_dates(l.id, $10::date, 500) held
			               WHERE held.starts_on < $11::date AND held.ends_on > $10::date))
			FROM app.listings l
			WHERE l.status = 'published' AND NOT app.listing_taken_down(l.id)
			  AND (($1 <> '' AND lower(coalesce(l.region, '')) = lower($1))
			       OR ($2 AND round(l.latitude::numeric, 2) BETWEEN $4 AND $6
			              AND round(l.longitude::numeric, 2) BETWEEN $3 AND $5))
			ORDER BY CASE WHEN $12 THEN power(round(l.latitude::numeric, 2)::float8 - $7, 2)
			                          + power((round(l.longitude::numeric, 2)::float8 - $8) * cos(radians($7)), 2) END NULLS LAST,
			         l.created_at, l.id
			LIMIT $13",
        )
        .bind(&filter.region)
        .bind(filter.area.is_some())
        .bind(area.west)
        .bind(area.south)
        .bind(area.east)
        .bind(area.north)
        .bind(center.latitude)
        .bind(center.longitude)
        .bind(filter.guests.max(1))
        .bind(filter.check_in)
        .bind(filter.check_out)
        .bind(filter.center.is_some())
        .bind(MAX_SEARCH_RESULTS)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("query listing search"))?;
        let mut matching = Vec::new();
        for (id, fit_guests, free) in hits {
            result.counts.in_area += 1;
            if fit_guests {
                result.counts.fit_guests += 1;
                if free {
                    result.counts.matching += 1;
                    matching.push(id);
                }
            }
        }
        if !matching.is_empty() {
            let rows = sqlx::query(concat!(
                "
			SELECT ",
                public_listing_columns!(),
                "
			FROM app.listings l
			WHERE l.id = ANY($1) AND l.status = 'published' AND NOT app.listing_taken_down(l.id)"
            ))
            .bind(&matching)
            .fetch_all(&mut *tx)
            .await
            .map_err(failed("query searched listings"))?;
            let mut by_id: HashMap<Uuid, PublicListing> = public_listings(&rows)?
                .into_iter()
                .map(|listing| (listing.id, listing))
                .collect();
            result.listings = matching.iter().filter_map(|id| by_id.remove(id)).collect();
            attach_children(&mut tx, &mut result.listings).await?;
            promote_sponsored(&mut result.listings, SEARCH_SPONSORED_LEAD);
        }
        tx.commit().await?;
        Ok(result)
    }
}
