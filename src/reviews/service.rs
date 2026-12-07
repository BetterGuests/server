use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

use super::{
    Booking, BookingReviews, CachedSummary, CreateReviewInput, Creator, Error, GuestReviews,
    ListingReviews, MAX_BATCH_LISTINGS, MAX_COMMENT_RUNES, MAX_LISTED_REVIEWS, MAX_PENDING_REVIEWS,
    MAX_RATING, MAX_SUMMARY_RUNES, MIN_RATING, MIN_SUMMARIZED_REVIEWS, MISSING_GUEST_NAME,
    MISSING_HOST_NAME, NewReview, Nudger, PendingReview, REVIEW_WINDOW, Reader, Review,
    ReviewSummary, Role, STATUS_COMPLETED, Store, Summarizer, SummaryReader, SummaryRequest,
    SummaryState, SummaryStore, SummarySubject,
};
use crate::auth::BoxError;
use crate::contact_info;
use crate::stays::Clock;

const SUMMARY_DEADLINE: Duration = Duration::from_secs(45);
pub(super) const SUMMARY_RETRY_DELAY: Duration = Duration::from_secs(10 * 60);
const UNUSABLE_SUMMARY: &str = "summary is empty or too long";
const DEADLINE_EXCEEDED: &str = "context deadline exceeded";

type Generation = Shared<BoxFuture<'static, Option<CachedSummary>>>;

#[derive(Default)]
struct Cache {
    generating: Mutex<HashMap<String, Generation>>,
    failures: Mutex<HashMap<String, DateTime<Utc>>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Copy)]
enum Source {
    Listing(Uuid),
    Guest { host_id: Uuid, guest_id: Uuid },
}

impl Source {
    fn actor_id(self) -> Uuid {
        match self {
            Self::Listing(_) => Uuid::nil(),
            Self::Guest { host_id, .. } => host_id,
        }
    }

    fn subject(self) -> SummarySubject {
        match self {
            Self::Listing(_) => SummarySubject::Listing,
            Self::Guest { .. } => SummarySubject::Guest,
        }
    }

    fn subject_id(self) -> Uuid {
        match self {
            Self::Listing(listing_id) => listing_id,
            Self::Guest { guest_id, .. } => guest_id,
        }
    }

    async fn load(self, store: &dyn Store) -> Result<Vec<Review>, Error> {
        Ok(match self {
            Self::Listing(listing_id) => {
                store
                    .for_listing(listing_id, MAX_LISTED_REVIEWS)
                    .await?
                    .reviews
            }
            Self::Guest { host_id, guest_id } => {
                store
                    .about_guest(host_id, guest_id, MAX_LISTED_REVIEWS)
                    .await?
                    .reviews
            }
        })
    }
}

#[derive(Clone)]
struct Generator {
    store: Arc<dyn Store>,
    summaries: Arc<dyn SummaryStore>,
    summarizer: Arc<dyn Summarizer>,
    cache: Arc<Cache>,
    now: Clock,
}

impl Generator {
    fn resting(&self, key: &str) -> bool {
        let mut failures = locked(&self.cache.failures);
        let Some(until) = failures.get(key) else {
            return false;
        };
        if (self.now)() < *until {
            return true;
        }
        failures.remove(key);
        false
    }

    async fn run(self, key: &str, source: Source, state: SummaryState) -> Option<CachedSummary> {
        if self.resting(key) {
            return None;
        }
        match self.generate(source, state).await {
            Ok(summary) => Some(summary),
            Err(error) => {
                locked(&self.cache.failures)
                    .insert(key.to_owned(), (self.now)() + SUMMARY_RETRY_DELAY);
                tracing::error!(
                    subject = source.subject().as_str(),
                    subject_id = %source.subject_id(),
                    %error,
                    "Summarize reviews"
                );
                None
            }
        }
    }

    async fn generate(
        &self,
        source: Source,
        state: SummaryState,
    ) -> Result<CachedSummary, BoxError> {
        let deadline = Instant::now() + SUMMARY_DEADLINE;
        let found = timeout_at(deadline, source.load(self.store.as_ref()))
            .await
            .map_err(|_| DEADLINE_EXCEEDED)?
            .map_err(|error| format!("load reviews to summarize: {error}"))?;
        let mut request = SummaryRequest {
            subject: source.subject(),
            reviews: found,
            ..SummaryRequest::default()
        };
        if let Some(cached) = &state.cached {
            request.current = cached.summary.clone();
            request.current_since = Some(cached.checked_at);
        }
        let answer = timeout_at(deadline, self.summarizer.summarize(request))
            .await
            .map_err(|_| DEADLINE_EXCEEDED)??;
        let now = (self.now)();
        let (summary, updated_at) = match state.cached {
            Some(cached) if answer.still_accurate => (cached.summary, cached.updated_at),
            cached => {
                let text = answer
                    .summary
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if text.is_empty() || text.chars().count() > MAX_SUMMARY_RUNES {
                    return Err(UNUSABLE_SUMMARY.into());
                }
                let unchanged = cached
                    .filter(|cached| cached.summary == text)
                    .map(|cached| cached.updated_at);
                (text, unchanged.unwrap_or(now))
            }
        };
        let checked = CachedSummary {
            fingerprint: state.fingerprint,
            review_count: state.review_count,
            summary,
            updated_at,
            checked_at: now,
        };
        let save = self.summaries.save_summary(
            source.actor_id(),
            source.subject(),
            source.subject_id(),
            &checked,
        );
        let saved = match timeout_at(deadline, save).await {
            Ok(saved) => saved.map_err(|error| error.to_string()),
            Err(_) => Err(DEADLINE_EXCEEDED.to_owned()),
        };
        if let Err(error) = saved {
            tracing::error!(
                subject = source.subject().as_str(),
                subject_id = %source.subject_id(),
                %error,
                "Save review summary"
            );
        }
        Ok(checked)
    }
}

pub struct ReviewService {
    store: Arc<dyn Store>,
    nudger: Option<Arc<dyn Nudger>>,
    summaries: Option<(Arc<dyn SummaryStore>, Arc<dyn Summarizer>)>,
    cache: Arc<Cache>,
    now: Clock,
}

impl ReviewService {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self {
            store,
            nudger: None,
            summaries: None,
            cache: Arc::default(),
            now: Arc::new(Utc::now),
        }
    }

    pub fn with_nudger(mut self, nudger: Arc<dyn Nudger>) -> Self {
        self.nudger = Some(nudger);
        self
    }

    pub fn with_summaries(
        mut self,
        store: Arc<dyn SummaryStore>,
        summarizer: Arc<dyn Summarizer>,
    ) -> Self {
        self.summaries = Some((store, summarizer));
        self
    }

    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }

    fn now(&self) -> DateTime<Utc> {
        (self.now)()
    }

    pub async fn create_review(
        &self,
        actor_id: Uuid,
        input: CreateReviewInput,
    ) -> Result<Review, Error> {
        let input = clean_input(input)?;
        let booking = match self.store.booking(actor_id, input.booking_id).await {
            Err(Error::BookingNotFound) => return Err(Error::BookingNotReviewable),
            found => found?,
        };
        let Some(completed_at) = booking
            .completed_at
            .filter(|_| booking.status == STATUS_COMPLETED)
        else {
            return Err(Error::BookingNotReviewable);
        };
        let now = self.now();
        if now >= completed_at + REVIEW_WINDOW {
            return Err(Error::ReviewWindowClosed);
        }
        let mut review = Review {
            id: Uuid::new_v4(),
            booking_id: booking.booking_id,
            listing_id: booking.listing_id,
            listing_title: booking.listing_title,
            author_role: Role::Guest,
            author_name: name_or(booking.guest_name, MISSING_GUEST_NAME),
            rating: input.rating,
            comment: input.comment,
            categories: input.categories,
            created_at: now,
            published_at: None,
        };
        if actor_id == booking.host_id {
            if review.categories.is_some() {
                return Err(Error::InvalidReview(
                    "category scores are only for stays".to_owned(),
                ));
            }
            if contact_info::found(&review.comment) {
                return Err(Error::InvalidReview(contact_info::NOTICE.to_owned()));
            }
            review.author_role = Role::Host;
            review.author_name = name_or(booking.host_name, MISSING_HOST_NAME);
        }
        let new_review = NewReview {
            review,
            guest_id: booking.guest_id,
            host_id: booking.host_id,
        };
        self.store.insert(actor_id, &new_review).await?;
        if let Err(error) = self.publish_due().await {
            tracing::error!(%error, "Publish reviews");
        }
        if let Some(nudger) = &self.nudger {
            nudger.nudge();
        }
        Ok(new_review.review)
    }

    pub async fn publish_due(&self) -> Result<i64, Error> {
        self.store.publish_due().await
    }

    pub async fn for_booking(
        &self,
        actor_id: Uuid,
        booking_id: Uuid,
    ) -> Result<BookingReviews, Error> {
        let booking = self.store.booking(actor_id, booking_id).await?;
        let found = self.store.for_booking(actor_id, booking_id).await?;
        let hosting = actor_id == booking.host_id;
        let mut result = BookingReviews {
            booking_id: booking.booking_id,
            listing_title: booking.listing_title,
            role: if hosting { Role::Host } else { Role::Guest },
            subject_name: if hosting {
                name_or(booking.guest_name, MISSING_GUEST_NAME)
            } else {
                name_or(booking.host_name, MISSING_HOST_NAME)
            },
            ..BookingReviews::default()
        };
        for review in found {
            if review.author_role == result.role {
                result.mine = Some(review);
            } else if review.published_at.is_some() {
                result.theirs = Some(review);
            }
        }
        if let Some(completed_at) = booking
            .completed_at
            .filter(|_| booking.status == STATUS_COMPLETED)
        {
            let closes = completed_at + REVIEW_WINDOW;
            result.window_closes_at = Some(closes);
            result.can_review = result.mine.is_none() && self.now() < closes;
        }
        Ok(result)
    }

    pub async fn for_listing(&self, listing_id: Uuid) -> Result<ListingReviews, Error> {
        self.store.for_listing(listing_id, MAX_LISTED_REVIEWS).await
    }

    pub async fn for_listings(&self, listing_ids: &[Uuid]) -> Result<Vec<Review>, Error> {
        if listing_ids.is_empty() {
            return Ok(Vec::new());
        }
        if listing_ids.len() > MAX_BATCH_LISTINGS {
            return Err(Error::InvalidReview(format!(
                "at most {MAX_BATCH_LISTINGS} listings at a time"
            )));
        }
        self.store
            .for_listings(listing_ids, MAX_LISTED_REVIEWS)
            .await
    }

    pub async fn about_me(&self, actor_id: Uuid) -> Result<GuestReviews, Error> {
        self.store
            .about_guest(actor_id, actor_id, MAX_LISTED_REVIEWS)
            .await
    }

    async fn hosted_booking(&self, host_id: Uuid, booking_id: Uuid) -> Result<Booking, Error> {
        let booking = self.store.booking(host_id, booking_id).await?;
        if booking.host_id != host_id {
            return Err(Error::BookingNotFound);
        }
        Ok(booking)
    }

    pub async fn about_booking_guest(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
    ) -> Result<GuestReviews, Error> {
        let booking = self.hosted_booking(host_id, booking_id).await?;
        let mut result = self
            .store
            .about_guest(host_id, booking.guest_id, MAX_LISTED_REVIEWS)
            .await?;
        result.guest_name = name_or(booking.guest_name, MISSING_GUEST_NAME);
        Ok(result)
    }

    pub async fn about_conversation_guest(
        &self,
        host_id: Uuid,
        conversation_id: Uuid,
    ) -> Result<GuestReviews, Error> {
        let guest = self
            .store
            .conversation_guest(host_id, conversation_id)
            .await?;
        let mut result = self
            .store
            .about_guest(host_id, guest.guest_id, MAX_LISTED_REVIEWS)
            .await?;
        result.guest_name = name_or(guest.guest_name, MISSING_GUEST_NAME);
        Ok(result)
    }

    pub async fn pending(&self, actor_id: Uuid) -> Result<Vec<PendingReview>, Error> {
        self.store
            .pending(actor_id, self.now() - REVIEW_WINDOW, MAX_PENDING_REVIEWS)
            .await
    }

    pub async fn listing_summary(&self, listing_id: Uuid) -> Result<ReviewSummary, Error> {
        self.summary(Source::Listing(listing_id)).await
    }

    pub async fn booking_guest_summary(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
    ) -> Result<ReviewSummary, Error> {
        let booking = self.hosted_booking(host_id, booking_id).await?;
        self.summary(Source::Guest {
            host_id,
            guest_id: booking.guest_id,
        })
        .await
    }

    async fn summary(&self, source: Source) -> Result<ReviewSummary, Error> {
        let Some((summaries, summarizer)) = &self.summaries else {
            return Ok(ReviewSummary::default());
        };
        let state = summaries
            .summary_state(source.actor_id(), source.subject(), source.subject_id())
            .await?;
        if state.review_count < MIN_SUMMARIZED_REVIEWS {
            return Ok(ReviewSummary {
                review_count: state.review_count,
                ..ReviewSummary::default()
            });
        }
        if let Some(cached) = &state.cached
            && cached.fingerprint == state.fingerprint
        {
            return Ok(shown_summary(cached.clone()));
        }
        let key = format!(
            "{}:{}:{}",
            source.subject().as_str(),
            source.subject_id(),
            state.fingerprint
        );
        let generator = Generator {
            store: self.store.clone(),
            summaries: summaries.clone(),
            summarizer: summarizer.clone(),
            cache: self.cache.clone(),
            now: self.now.clone(),
        };
        let fresh = self.generation(key, generator, source, state.clone()).await;
        Ok(match fresh.or(state.cached) {
            Some(summary) => shown_summary(summary),
            None => ReviewSummary {
                review_count: state.review_count,
                ..ReviewSummary::default()
            },
        })
    }

    fn generation(
        &self,
        key: String,
        generator: Generator,
        source: Source,
        state: SummaryState,
    ) -> Generation {
        let mut generating = locked(&self.cache.generating);
        if let Some(running) = generating.get(&key) {
            return running.clone();
        }
        let cache = self.cache.clone();
        let owned_key = key.clone();
        let task = tokio::spawn(async move {
            let outcome = generator.run(&owned_key, source, state).await;
            locked(&cache.generating).remove(&owned_key);
            outcome
        });
        let running = async move { task.await.ok().flatten() }.boxed().shared();
        generating.insert(key, running.clone());
        running
    }
}

fn shown_summary(cached: CachedSummary) -> ReviewSummary {
    ReviewSummary {
        summary: cached.summary,
        review_count: cached.review_count,
        updated_at: Some(cached.updated_at),
    }
}

fn clean_input(mut input: CreateReviewInput) -> Result<CreateReviewInput, Error> {
    let invalid = |message: String| Err(Error::InvalidReview(message));
    input.comment = input.comment.trim().to_owned();
    if input.booking_id.is_nil() {
        return invalid("booking_id is required".to_owned());
    }
    if !valid_rating(input.rating) {
        return invalid(format!(
            "rating must be between {MIN_RATING} and {MAX_RATING}"
        ));
    }
    let length = input.comment.chars().count();
    if length == 0 || length > MAX_COMMENT_RUNES {
        return invalid(format!("comment must be 1-{MAX_COMMENT_RUNES} characters"));
    }
    if input.comment.contains('\0') {
        return invalid("comment has a character that cannot be saved".to_owned());
    }
    if let Some(scores) = input.categories {
        let all = [
            scores.cleanliness,
            scores.accuracy,
            scores.check_in,
            scores.communication,
            scores.location,
            scores.value,
        ];
        if all.into_iter().flatten().any(|score| !valid_rating(score)) {
            return invalid(format!(
                "category scores must be between {MIN_RATING} and {MAX_RATING}"
            ));
        }
    }
    Ok(input)
}

fn valid_rating(rating: i64) -> bool {
    (MIN_RATING..=MAX_RATING).contains(&rating)
}

fn name_or(name: String, fallback: &str) -> String {
    if name.is_empty() {
        fallback.to_owned()
    } else {
        name
    }
}

#[async_trait]
impl Creator for ReviewService {
    async fn create_review(
        &self,
        actor_id: Uuid,
        input: CreateReviewInput,
    ) -> Result<Review, Error> {
        ReviewService::create_review(self, actor_id, input).await
    }
}

#[async_trait]
impl Reader for ReviewService {
    async fn for_booking(&self, actor_id: Uuid, booking_id: Uuid) -> Result<BookingReviews, Error> {
        ReviewService::for_booking(self, actor_id, booking_id).await
    }

    async fn for_listing(&self, listing_id: Uuid) -> Result<ListingReviews, Error> {
        ReviewService::for_listing(self, listing_id).await
    }

    async fn for_listings(&self, listing_ids: &[Uuid]) -> Result<Vec<Review>, Error> {
        ReviewService::for_listings(self, listing_ids).await
    }

    async fn about_me(&self, actor_id: Uuid) -> Result<GuestReviews, Error> {
        ReviewService::about_me(self, actor_id).await
    }

    async fn about_booking_guest(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
    ) -> Result<GuestReviews, Error> {
        ReviewService::about_booking_guest(self, host_id, booking_id).await
    }

    async fn about_conversation_guest(
        &self,
        host_id: Uuid,
        conversation_id: Uuid,
    ) -> Result<GuestReviews, Error> {
        ReviewService::about_conversation_guest(self, host_id, conversation_id).await
    }

    async fn pending(&self, actor_id: Uuid) -> Result<Vec<PendingReview>, Error> {
        ReviewService::pending(self, actor_id).await
    }
}

#[async_trait]
impl SummaryReader for ReviewService {
    async fn listing_summary(&self, listing_id: Uuid) -> Result<ReviewSummary, Error> {
        ReviewService::listing_summary(self, listing_id).await
    }

    async fn booking_guest_summary(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
    ) -> Result<ReviewSummary, Error> {
        ReviewService::booking_guest_summary(self, host_id, booking_id).await
    }
}
