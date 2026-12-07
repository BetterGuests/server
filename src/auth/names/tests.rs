use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::accounts;

struct Inner(bool);

#[async_trait]
impl AccountProvisioner for Inner {
    async fn ensure_account(&self, _: &Identity) -> Result<Uuid, BoxError> {
        if self.0 {
            Ok(Uuid::from_u128(1))
        } else {
            Err("database down".into())
        }
    }
}

#[derive(Clone, Copy)]
enum Answer {
    Named(&'static str),
    Nameless,
    Down,
}

struct Fetcher {
    answer: Mutex<Answer>,
    calls: AtomicUsize,
}

#[async_trait]
impl NameFetcher for Fetcher {
    async fn public_profile(&self, _: &str) -> Result<PublicProfile, ClerkError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match *self.answer.lock().unwrap() {
            Answer::Named(name) => Ok(PublicProfile {
                display_name: name.into(),
                avatar_url: String::new(),
            }),
            Answer::Nameless => Err(ClerkError::NoDisplayName),
            Answer::Down => Err(ClerkError::Api("clerk down".into())),
        }
    }
}

#[derive(Default)]
struct Names(Mutex<Vec<String>>);

#[async_trait]
impl NameStore for Names {
    async fn remember(&self, _: Uuid, name: &str, _: &str) -> Result<(), accounts::Error> {
        self.0.lock().unwrap().push(name.into());
        Ok(())
    }
}

struct Setup {
    provisioner: NamingProvisioner,
    fetcher: Arc<Fetcher>,
    names: Arc<Names>,
    elapsed: Arc<Mutex<Duration>>,
}

fn setup(answer: Answer, provisions: bool) -> Setup {
    let fetcher = Arc::new(Fetcher {
        answer: Mutex::new(answer),
        calls: AtomicUsize::new(0),
    });
    let names = Arc::new(Names::default());
    let elapsed = Arc::new(Mutex::new(Duration::ZERO));
    let start = Instant::now();
    let clock = elapsed.clone();
    let provisioner = NamingProvisioner::with_clock(
        Arc::new(Inner(provisions)),
        fetcher.clone(),
        names.clone(),
        Arc::new(move || start + *clock.lock().unwrap()),
    );
    Setup {
        provisioner,
        fetcher,
        names,
        elapsed,
    }
}

impl Setup {
    async fn visit(&self, at: Duration) -> Result<Uuid, BoxError> {
        *self.elapsed.lock().unwrap() = at;
        let result = self
            .provisioner
            .ensure_account(&Identity {
                clerk_user_id: "user_1".into(),
                original_clerk_user_id: String::new(),
            })
            .await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        result
    }

    fn calls(&self) -> usize {
        self.fetcher.calls.load(Ordering::SeqCst)
    }

    fn stored(&self) -> Vec<String> {
        self.names.0.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn a_name_is_looked_up_once_then_refreshed_after_the_interval() {
    let setup = setup(Answer::Named("Maria S."), true);
    for _ in 0..3 {
        setup.visit(Duration::ZERO).await.unwrap();
    }
    assert_eq!(setup.calls(), 1);
    *setup.fetcher.answer.lock().unwrap() = Answer::Named("Maria T.");
    setup
        .visit(NAME_REFRESH_INTERVAL + Duration::from_secs(1))
        .await
        .unwrap();
    assert_eq!(setup.stored(), ["Maria S.", "Maria T."]);
}

#[tokio::test]
async fn a_nameless_account_is_asked_again_only_after_a_short_wait() {
    let setup = setup(Answer::Nameless, true);
    setup.visit(Duration::ZERO).await.unwrap();
    setup.visit(Duration::from_secs(5)).await.unwrap();
    assert_eq!(setup.calls(), 1);
    setup
        .visit(NAME_MISSING_RETRY + Duration::from_secs(1))
        .await
        .unwrap();
    assert_eq!(setup.calls(), 2);
}

#[tokio::test]
async fn a_clerk_failure_is_retried_on_the_next_request() {
    let setup = setup(Answer::Down, true);
    setup.visit(Duration::ZERO).await.unwrap();
    setup.visit(Duration::ZERO).await.unwrap();
    assert_eq!(setup.calls(), 2);
}

#[tokio::test]
async fn a_failed_provision_skips_the_lookup_and_contact_details_are_not_stored() {
    let failing = setup(Answer::Named("Maria S."), false);
    assert!(failing.visit(Duration::ZERO).await.is_err());
    assert_eq!(failing.calls(), 0);
    let phone = setup(Answer::Named("Text 865-555-1234"), true);
    phone.visit(Duration::ZERO).await.unwrap();
    assert!(phone.stored().is_empty());
}
