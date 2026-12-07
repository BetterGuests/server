use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use uuid::Uuid;

use super::super::service::SUMMARY_RETRY_DELAY;
use super::super::*;
use super::service::{StoreStub, completed_stay};
use crate::auth::BoxError;
use crate::stays::Clock;

#[derive(Default)]
struct CacheStub {
    state: Mutex<SummaryState>,
    saved: Mutex<Vec<CachedSummary>>,
}

impl CacheStub {
    fn with_reviews(review_count: i64) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(SummaryState {
                fingerprint: "first".to_owned(),
                review_count,
                cached: None,
            }),
            saved: Mutex::default(),
        })
    }

    fn add_review(&self, fingerprint: &str) {
        let mut state = self.state.lock().unwrap();
        state.fingerprint = fingerprint.to_owned();
        state.review_count += 1;
    }

    fn saved(&self) -> Vec<CachedSummary> {
        self.saved.lock().unwrap().clone()
    }
}

#[async_trait]
impl SummaryStore for CacheStub {
    async fn summary_state(
        &self,
        _: Uuid,
        _: SummarySubject,
        _: Uuid,
    ) -> Result<SummaryState, Error> {
        Ok(self.state.lock().unwrap().clone())
    }

    async fn save_summary(
        &self,
        _: Uuid,
        _: SummarySubject,
        _: Uuid,
        summary: &CachedSummary,
    ) -> Result<(), Error> {
        self.saved.lock().unwrap().push(summary.clone());
        self.state.lock().unwrap().cached = Some(summary.clone());
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Script {
    pub answer: String,
    pub still_accurate: bool,
    pub fails: bool,
    pub delay: Duration,
    pub requests: Vec<SummaryRequest>,
}

#[derive(Default)]
pub(super) struct SummarizerStub(pub Mutex<Script>);

impl SummarizerStub {
    pub fn answering(answer: &str) -> Arc<Self> {
        Arc::new(Self(Mutex::new(Script {
            answer: answer.to_owned(),
            ..Script::default()
        })))
    }

    pub fn calls(&self) -> usize {
        self.0.lock().unwrap().requests.len()
    }

    pub fn script(&self) -> std::sync::MutexGuard<'_, Script> {
        self.0.lock().unwrap()
    }
}

#[async_trait]
impl Summarizer for SummarizerStub {
    async fn summarize(&self, request: SummaryRequest) -> Result<SummaryAnswer, BoxError> {
        let (delay, outcome) = {
            let mut script = self.script();
            let answer = SummaryAnswer {
                summary: script.answer.clone(),
                still_accurate: script.still_accurate && !request.current.is_empty(),
            };
            script.requests.push(request);
            let outcome = if script.fails {
                Err("model unavailable".into())
            } else {
                Ok(answer)
            };
            (script.delay, outcome)
        };
        tokio::time::sleep(delay).await;
        outcome
    }
}

const WRITTEN: &str = "The house was great, but the circuit breaker kept tripping.";

struct Setup {
    service: ReviewService,
    cache: Arc<CacheStub>,
    summarizer: Arc<SummarizerStub>,
    moment: Arc<Mutex<DateTime<Utc>>>,
}

impl Setup {
    fn new(review_count: i64) -> Self {
        Self::with_store(StoreStub::default(), review_count)
    }

    fn with_store(store: StoreStub, review_count: i64) -> Self {
        let cache = CacheStub::with_reviews(review_count);
        let summarizer = SummarizerStub::answering(
            "  The house was great,\n but the circuit breaker kept tripping. ",
        );
        let moment = Arc::new(Mutex::new(first_written()));
        let shared = moment.clone();
        let clock: Clock = Arc::new(move || *shared.lock().unwrap());
        let service = ReviewService::new(Arc::new(store))
            .with_summaries(cache.clone(), summarizer.clone())
            .with_clock(clock);
        Self {
            service,
            cache,
            summarizer,
            moment,
        }
    }

    fn at(&self, moment: DateTime<Utc>) {
        *self.moment.lock().unwrap() = moment;
    }

    async fn listing_summary(&self) -> ReviewSummary {
        self.service.listing_summary(Uuid::nil()).await.unwrap()
    }
}

fn first_written() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 1, 9, 0, 0).unwrap()
}

#[tokio::test]
async fn listing_summary_is_hidden_below_the_minimum() {
    for count in [0, 1, MIN_SUMMARIZED_REVIEWS - 1] {
        let setup = Setup::new(count);
        let summary = setup.listing_summary().await;
        assert_eq!(summary.summary, "");
        assert_eq!(summary.review_count, count);
        assert_eq!(setup.summarizer.calls(), 0);
        assert!(setup.cache.saved().is_empty());
    }
}

#[tokio::test]
async fn listing_summary_is_generated_once_and_served_from_the_cache() {
    let setup = Setup::new(MIN_SUMMARIZED_REVIEWS);
    for _ in 0..3 {
        let summary = setup.listing_summary().await;
        assert_eq!(summary.summary, WRITTEN);
        assert!(summary.updated_at.is_some());
    }
    assert_eq!(setup.summarizer.calls(), 1);
    let saved = setup.cache.saved();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].fingerprint, "first");
    assert_eq!(
        setup.summarizer.script().requests[0].subject,
        SummarySubject::Listing
    );
}

#[tokio::test]
async fn a_new_review_that_changes_the_picture_updates_the_summary() {
    let setup = Setup::new(MIN_SUMMARIZED_REVIEWS);
    setup.listing_summary().await;
    setup.cache.add_review("second");
    let next_day = first_written() + TimeDelta::days(1);
    setup.at(next_day);
    let rewritten = "Clean and quiet, but the hot water ran out.";
    setup.summarizer.script().answer = rewritten.to_owned();

    let summary = setup.listing_summary().await;

    assert_eq!(setup.summarizer.calls(), 2);
    assert_eq!(summary.summary, rewritten);
    assert_eq!(summary.review_count, MIN_SUMMARIZED_REVIEWS + 1);
    assert_eq!(summary.updated_at, Some(next_day));
    assert_eq!(setup.cache.saved()[1].fingerprint, "second");
    let asked = setup.summarizer.script().requests[1].clone();
    assert_eq!(asked.current, WRITTEN);
    assert_eq!(asked.current_since, Some(first_written()));
}

#[tokio::test]
async fn a_new_review_that_fits_the_summary_keeps_it_as_it_is() {
    let setup = Setup::new(MIN_SUMMARIZED_REVIEWS);
    let first = setup.listing_summary().await;
    setup.cache.add_review("second");
    let next_day = first_written() + TimeDelta::days(1);
    setup.at(next_day);
    {
        let mut script = setup.summarizer.script();
        script.answer = "A rewrite the model was told to skip.".to_owned();
        script.still_accurate = true;
    }

    let kept = setup.listing_summary().await;

    assert_eq!(setup.summarizer.calls(), 2);
    assert_eq!(kept.summary, first.summary);
    assert_eq!(kept.updated_at, Some(first_written()));
    let saved = setup.cache.saved()[1].clone();
    assert_eq!(saved.fingerprint, "second");
    assert_eq!(saved.checked_at, next_day);
    assert_eq!(saved.review_count, MIN_SUMMARIZED_REVIEWS + 1);
    setup.listing_summary().await;
    assert_eq!(setup.summarizer.calls(), 2);
}

#[tokio::test]
async fn the_first_summary_is_written_without_a_previous_one() {
    let setup = Setup::new(MIN_SUMMARIZED_REVIEWS);
    setup.listing_summary().await;
    let asked = setup.summarizer.script().requests[0].clone();
    assert_eq!(asked.current, "");
    assert_eq!(asked.current_since, None);
}

#[tokio::test]
async fn a_failed_regeneration_keeps_the_older_summary() {
    let setup = Setup::new(MIN_SUMMARIZED_REVIEWS);
    setup.listing_summary().await;
    setup.cache.add_review("second");
    setup.summarizer.script().fails = true;
    assert_eq!(setup.listing_summary().await.summary, WRITTEN);
}

#[tokio::test]
async fn a_failed_first_summary_is_hidden_not_an_error() {
    let overlong = "word ".repeat(MAX_SUMMARY_RUNES);
    for (answer, fails) in [("", true), ("   ", false), (overlong.as_str(), false)] {
        let setup = Setup::new(MIN_SUMMARIZED_REVIEWS);
        {
            let mut script = setup.summarizer.script();
            script.answer = answer.to_owned();
            script.fails = fails;
        }
        assert_eq!(setup.listing_summary().await.summary, "");
        assert!(setup.cache.saved().is_empty());
    }
}

#[tokio::test]
async fn summaries_are_hidden_when_the_model_is_not_configured() {
    let service = ReviewService::new(Arc::new(StoreStub::default()));
    let summary = service.listing_summary(Uuid::new_v4()).await.unwrap();
    assert_eq!(summary, ReviewSummary::default());
}

#[tokio::test]
async fn guest_summary_is_only_for_the_bookings_host() {
    let store = completed_stay(Utc::now() - TimeDelta::hours(1));
    let booking = store.booking.lock().unwrap().clone();
    let setup = Setup::with_store(store, MIN_SUMMARIZED_REVIEWS);

    let refused = setup
        .service
        .booking_guest_summary(booking.guest_id, booking.booking_id)
        .await;
    assert!(matches!(refused, Err(Error::BookingNotFound)));
    let summary = setup
        .service
        .booking_guest_summary(booking.host_id, booking.booking_id)
        .await
        .unwrap();
    assert_ne!(summary.summary, "");
    assert_eq!(
        setup.summarizer.script().requests[0].subject,
        SummarySubject::Guest
    );
}

#[tokio::test]
async fn a_failed_summary_is_not_retried_until_the_delay_passes() {
    let setup = Setup::new(MIN_SUMMARIZED_REVIEWS);
    setup.summarizer.script().fails = true;
    let mut now = Utc.with_ymd_and_hms(2026, 11, 28, 12, 0, 0).unwrap();
    for (advance, calls) in [
        (Duration::ZERO, 1),
        (Duration::ZERO, 1),
        (SUMMARY_RETRY_DELAY - Duration::from_secs(1), 1),
        (Duration::from_secs(1), 2),
    ] {
        now += advance;
        setup.at(now);
        assert_eq!(setup.listing_summary().await.summary, "");
        assert_eq!(setup.summarizer.calls(), calls);
    }
}

#[tokio::test]
async fn new_reviews_retry_a_failed_summary_right_away() {
    let setup = Setup::new(MIN_SUMMARIZED_REVIEWS);
    setup.summarizer.script().fails = true;
    for fingerprint in ["first", "second"] {
        setup.cache.state.lock().unwrap().fingerprint = fingerprint.to_owned();
        setup.listing_summary().await;
    }
    assert_eq!(setup.summarizer.calls(), 2);
}

#[tokio::test]
async fn simultaneous_readers_share_one_generation_that_outlives_its_caller() {
    let setup = Setup::new(MIN_SUMMARIZED_REVIEWS);
    setup.summarizer.script().delay = Duration::from_millis(100);

    let abandoned = tokio::time::timeout(Duration::from_millis(20), setup.listing_summary()).await;
    assert!(abandoned.is_err());
    let (first, second) = tokio::join!(setup.listing_summary(), setup.listing_summary());

    assert_eq!(first.summary, WRITTEN);
    assert_eq!(second, first);
    assert_eq!(setup.summarizer.calls(), 1);
    assert_eq!(setup.cache.saved().len(), 1);
}
