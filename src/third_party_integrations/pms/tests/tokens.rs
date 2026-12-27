use std::io::Write;

use chrono::{DateTime, TimeDelta, Utc};
use url::Url;

use super::*;

#[derive(Default)]
struct RotatingAuthorizer {
    refused: Mutex<Vec<String>>,
    refreshed_with: Mutex<Vec<String>>,
}

impl RotatingAuthorizer {
    fn refuse(&self, refresh_token: &str) {
        self.refused.lock().unwrap().push(refresh_token.to_owned());
    }

    fn refreshed_with(&self) -> Vec<String> {
        self.refreshed_with.lock().unwrap().clone()
    }
}

#[async_trait]
impl Authorizer for RotatingAuthorizer {
    fn authorize_url(&self, state: &str) -> String {
        Url::parse_with_params("https://pms.test/authorize", [("state", state)])
            .unwrap()
            .to_string()
    }

    async fn exchange(&self, code: &str, _: Instant) -> Result<Grant, Error> {
        Ok(Grant {
            access_token: format!("access-{code}"),
            refresh_token: format!("refresh-{code}"),
            expires_in: 43200,
        })
    }

    async fn refresh(&self, refresh_token: &str, _: Instant) -> Result<Grant, Error> {
        tokio::task::yield_now().await;
        self.refreshed_with
            .lock()
            .unwrap()
            .push(refresh_token.to_owned());
        if self
            .refused
            .lock()
            .unwrap()
            .iter()
            .any(|refused| refused == refresh_token)
        {
            return Err(Error::CredentialsRefused);
        }
        Ok(Grant {
            access_token: format!("access-from-{refresh_token}"),
            refresh_token: format!("{refresh_token}+"),
            expires_in: 43200,
        })
    }
}

#[derive(Default)]
struct VaultStub {
    rows: Mutex<HashMap<(Uuid, ProviderName), KeptTokens>>,
    broken: bool,
    outraced: bool,
    failing_saves: Mutex<usize>,
    save_attempts: Mutex<usize>,
}

impl VaultStub {
    fn row(&self, host: Uuid) -> Option<KeptTokens> {
        self.rows
            .lock()
            .unwrap()
            .get(&(host, ProviderName::HOSPITABLE))
            .cloned()
    }

    fn put(&self, host: Uuid, kept: KeptTokens) {
        self.rows
            .lock()
            .unwrap()
            .insert((host, ProviderName::HOSPITABLE), kept);
    }
}

#[async_trait]
impl SignInVault for VaultStub {
    async fn keep(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        tokens: &SealedTokens,
    ) -> Result<(), Error> {
        if self.broken {
            return Err(Error::Other("database is down".into()));
        }
        let mut rows = self.rows.lock().unwrap();
        let generation = rows
            .get(&(host_id, provider.clone()))
            .map_or(1, |kept| kept.generation + 1);
        rows.insert(
            (host_id, provider.clone()),
            KeptTokens {
                tokens: tokens.clone(),
                generation,
            },
        );
        Ok(())
    }

    async fn kept(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
    ) -> Result<Option<KeptTokens>, Error> {
        Ok(self
            .rows
            .lock()
            .unwrap()
            .get(&(host_id, provider.clone()))
            .cloned())
    }

    async fn replace(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        generation: i64,
        tokens: &SealedTokens,
    ) -> Result<bool, Error> {
        *self.save_attempts.lock().unwrap() += 1;
        {
            let mut failing = self.failing_saves.lock().unwrap();
            if *failing > 0 {
                *failing -= 1;
                return Err(Error::Other("database is busy".into()));
            }
        }
        let mut rows = self.rows.lock().unwrap();
        match rows.get_mut(&(host_id, provider.clone())) {
            Some(kept) if kept.generation == generation && !self.outraced => {
                *kept = KeptTokens {
                    tokens: tokens.clone(),
                    generation: generation + 1,
                };
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn forget(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        generation: i64,
    ) -> Result<(), Error> {
        let mut rows = self.rows.lock().unwrap();
        if rows
            .get(&(host_id, provider.clone()))
            .is_some_and(|kept| kept.generation == generation)
        {
            rows.remove(&(host_id, provider.clone()));
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Logs {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }

    fn collect(&self) -> tracing::subscriber::DefaultGuard {
        let writer = self.clone();
        tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish(),
        )
    }
}

struct Setup {
    service: SignInService,
    authorizer: Arc<RotatingAuthorizer>,
    vault: Arc<VaultStub>,
    host: Uuid,
}

impl Setup {
    fn new(vault: VaultStub) -> Self {
        let authorizer = Arc::new(RotatingAuthorizer::default());
        let vault = Arc::new(vault);
        let service = SignInService::new(&[App {
            provider: ProviderName::HOSPITABLE,
            client_secret: "app-secret".to_owned(),
            authorizer: authorizer.clone(),
            source: None,
            quoter: None,
        }])
        .with_vault(vault.clone());
        Self {
            service,
            authorizer,
            vault,
            host: Uuid::new_v4(),
        }
    }

    async fn signed_in() -> Self {
        let setup = Self::new(VaultStub::default());
        setup.sign_in().await.unwrap();
        setup
    }

    async fn sign_in(&self) -> Result<String, Error> {
        let address = self
            .service
            .start(self.host, &ProviderName::HOSPITABLE)
            .unwrap();
        let state = Url::parse(&address)
            .unwrap()
            .query_pairs()
            .find(|(name, _)| name == "state")
            .unwrap()
            .1
            .into_owned();
        self.service
            .finish(self.host, &ProviderName::HOSPITABLE, "abc", &state)
            .await
    }

    fn later(&mut self, wait: TimeDelta) -> DateTime<Utc> {
        let moment = Utc::now() + wait;
        self.service.set_clock(move || moment);
        moment
    }

    async fn access_token(&self) -> Result<String, Error> {
        self.service
            .access_token(self.host, &ProviderName::HOSPITABLE, soon())
            .await
    }
}

#[tokio::test]
async fn finishing_a_sign_in_keeps_both_tokens_sealed_with_their_expiry() {
    let before = Utc::now();
    let setup = Setup::signed_in().await;

    let kept = setup.vault.row(setup.host).unwrap();

    assert!(!kept.tokens.sealed.contains("access-abc"));
    assert!(!kept.tokens.sealed.contains("refresh-abc"));
    let expires = kept.tokens.access_expires_at.unwrap();
    assert!(expires >= before + TimeDelta::hours(12));
    assert!(expires <= Utc::now() + TimeDelta::hours(12));
}

#[tokio::test]
async fn a_fresh_token_is_returned_without_asking_the_property_system() {
    let setup = Setup::signed_in().await;

    assert_eq!(setup.access_token().await.unwrap(), "access-abc");
    assert!(setup.authorizer.refreshed_with().is_empty());
}

#[tokio::test]
async fn an_expiring_token_is_refreshed_and_the_new_pair_is_kept() {
    let mut setup = Setup::signed_in().await;
    let now = setup.later(TimeDelta::hours(12) - TimeDelta::minutes(1));

    let token = setup.access_token().await.unwrap();

    assert_eq!(token, "access-from-refresh-abc");
    assert_eq!(setup.authorizer.refreshed_with(), ["refresh-abc"]);
    let kept = setup.vault.row(setup.host).unwrap();
    assert_eq!(kept.generation, 2);
    assert_eq!(
        kept.tokens.access_expires_at,
        Some(now + TimeDelta::hours(12))
    );
    assert_eq!(setup.access_token().await.unwrap(), token);
    assert_eq!(setup.authorizer.refreshed_with().len(), 1);
}

#[tokio::test]
async fn a_refused_refresh_token_falls_back_to_the_previous_one_once() {
    let mut setup = Setup::signed_in().await;
    setup.later(TimeDelta::hours(13));
    setup.access_token().await.unwrap();
    setup.authorizer.refuse("refresh-abc+");
    setup.later(TimeDelta::hours(26));

    let token = setup.access_token().await.unwrap();

    assert_eq!(token, "access-from-refresh-abc");
    assert_eq!(
        setup.authorizer.refreshed_with(),
        ["refresh-abc", "refresh-abc+", "refresh-abc"]
    );
    assert_eq!(setup.vault.row(setup.host).unwrap().generation, 3);
}

#[tokio::test]
async fn the_sign_in_runs_out_when_both_refresh_tokens_are_refused() {
    let mut setup = Setup::signed_in().await;
    setup.later(TimeDelta::hours(13));
    setup.access_token().await.unwrap();
    setup.authorizer.refuse("refresh-abc+");
    setup.authorizer.refuse("refresh-abc");
    setup.later(TimeDelta::hours(26));

    let refused = setup.access_token().await;

    assert!(matches!(refused, Err(Error::SignInExpired)));
    assert_eq!(setup.authorizer.refreshed_with().len(), 3);
    assert_eq!(setup.vault.row(setup.host), None);
    assert!(matches!(
        setup.access_token().await,
        Err(Error::SignInExpired)
    ));
    assert_eq!(setup.authorizer.refreshed_with().len(), 3);
}

#[tokio::test]
async fn two_renewals_at_once_ask_the_property_system_only_once() {
    let mut setup = Setup::signed_in().await;
    setup.later(TimeDelta::hours(13));

    let (first, second) = tokio::join!(setup.access_token(), setup.access_token());

    assert_eq!(first.unwrap(), "access-from-refresh-abc");
    assert_eq!(second.unwrap(), "access-from-refresh-abc");
    assert_eq!(setup.authorizer.refreshed_with(), ["refresh-abc"]);
    assert_eq!(setup.vault.row(setup.host).unwrap().generation, 2);

    let refused = "access-from-refresh-abc";
    let (first, second) = tokio::join!(
        setup
            .service
            .renew(setup.host, &ProviderName::HOSPITABLE, refused, soon()),
        setup
            .service
            .renew(setup.host, &ProviderName::HOSPITABLE, refused, soon())
    );

    assert_eq!(first.unwrap(), second.unwrap());
    assert_eq!(
        setup.authorizer.refreshed_with(),
        ["refresh-abc", "refresh-abc+"]
    );
    assert_eq!(setup.vault.row(setup.host).unwrap().generation, 3);
}

#[tokio::test]
async fn saving_a_renewed_sign_in_is_tried_again_after_a_failure() {
    let mut setup = Setup::signed_in().await;
    *setup.vault.failing_saves.lock().unwrap() = 2;
    setup.later(TimeDelta::hours(13));

    let token = setup.access_token().await.unwrap();

    assert_eq!(token, "access-from-refresh-abc");
    assert_eq!(*setup.vault.save_attempts.lock().unwrap(), 3);
    assert_eq!(setup.vault.row(setup.host).unwrap().generation, 2);
}

#[tokio::test]
async fn a_renewed_sign_in_that_cannot_be_saved_is_logged_as_an_error_without_its_tokens() {
    let mut setup = Setup::signed_in().await;
    *setup.vault.failing_saves.lock().unwrap() = 3;
    setup.later(TimeDelta::hours(13));
    let logs = Logs::default();
    let collecting = logs.collect();

    let token = setup.access_token().await.unwrap();

    drop(collecting);
    assert_eq!(token, "access-from-refresh-abc");
    assert_eq!(*setup.vault.save_attempts.lock().unwrap(), 3);
    assert_eq!(setup.vault.row(setup.host).unwrap().generation, 1);
    let written = logs.text();
    assert!(written.contains("ERROR"), "{written}");
    assert!(
        written.contains("keep refreshed property system sign in"),
        "{written}"
    );
    assert!(!written.contains("access-"), "{written}");
    assert!(!written.contains("refresh-abc"), "{written}");
}

#[tokio::test]
async fn only_hospitable_sign_ins_are_kept() {
    let vault = Arc::new(VaultStub::default());
    let service = SignInService::new(&[App {
        provider: ProviderName::LODGIFY,
        client_secret: "app-secret".to_owned(),
        authorizer: Arc::new(RotatingAuthorizer::default()),
        source: None,
        quoter: None,
    }])
    .with_vault(vault.clone());
    let host = Uuid::new_v4();
    let address = service.start(host, &ProviderName::LODGIFY).unwrap();
    let state = Url::parse(&address)
        .unwrap()
        .query_pairs()
        .find(|(name, _)| name == "state")
        .unwrap()
        .1
        .into_owned();

    let pass = service
        .finish(host, &ProviderName::LODGIFY, "abc", &state)
        .await
        .unwrap();

    assert_eq!(
        PassOpener::token(&service, host, &ProviderName::LODGIFY, &pass).unwrap(),
        "access-abc"
    );
    assert!(vault.rows.lock().unwrap().is_empty());
    assert!(matches!(
        service
            .access_token(host, &ProviderName::LODGIFY, soon())
            .await,
        Err(Error::SignInExpired)
    ));
}

#[tokio::test]
async fn a_host_without_a_kept_sign_in_must_connect_again() {
    let setup = Setup::new(VaultStub::default());

    assert!(matches!(
        setup.access_token().await,
        Err(Error::SignInExpired)
    ));
    let unwired = SignInService::new(&[App {
        provider: ProviderName::HOSPITABLE,
        client_secret: "app-secret".to_owned(),
        authorizer: Arc::new(RotatingAuthorizer::default()),
        source: None,
        quoter: None,
    }]);
    assert!(matches!(
        unwired
            .access_token(Uuid::new_v4(), &ProviderName::HOSPITABLE, soon())
            .await,
        Err(Error::SignInExpired)
    ));
}

#[tokio::test]
async fn a_sign_in_copied_to_another_host_does_not_open() {
    let setup = Setup::signed_in().await;
    let stranger = Uuid::new_v4();
    setup
        .vault
        .put(stranger, setup.vault.row(setup.host).unwrap());

    let refused = setup
        .service
        .access_token(stranger, &ProviderName::HOSPITABLE, soon())
        .await;

    assert!(matches!(refused, Err(Error::SignInExpired)));
}

#[tokio::test]
async fn a_lost_race_still_returns_a_working_token_and_keeps_the_winner() {
    let mut setup = Setup::new(VaultStub {
        outraced: true,
        ..VaultStub::default()
    });
    setup.sign_in().await.unwrap();
    let before = setup.vault.row(setup.host).unwrap();
    setup.later(TimeDelta::hours(13));

    let token = setup.access_token().await.unwrap();

    assert_eq!(token, "access-from-refresh-abc");
    assert_eq!(setup.vault.row(setup.host).unwrap(), before);
}

#[tokio::test]
async fn a_token_the_property_system_refused_is_renewed_once_and_kept() {
    let setup = Setup::signed_in().await;

    let renewed = setup
        .service
        .renew(setup.host, &ProviderName::HOSPITABLE, "access-abc", soon())
        .await
        .unwrap();

    assert_eq!(renewed, "access-from-refresh-abc");
    assert_eq!(setup.authorizer.refreshed_with(), ["refresh-abc"]);
    assert_eq!(setup.vault.row(setup.host).unwrap().generation, 2);
    assert_eq!(setup.access_token().await.unwrap(), renewed);
    let again = setup
        .service
        .renew(setup.host, &ProviderName::HOSPITABLE, "access-abc", soon())
        .await
        .unwrap();
    assert_eq!(again, renewed);
    assert_eq!(setup.authorizer.refreshed_with().len(), 1);
}

#[tokio::test]
async fn renewing_without_a_kept_sign_in_asks_the_host_to_connect_again() {
    let setup = Setup::new(VaultStub::default());

    let refused = setup
        .service
        .renew(setup.host, &ProviderName::HOSPITABLE, "anything", soon())
        .await;

    assert!(matches!(refused, Err(Error::SignInExpired)));
}

#[tokio::test]
async fn a_sign_in_that_cannot_be_kept_still_lets_the_host_import() {
    let setup = Setup::new(VaultStub {
        broken: true,
        ..VaultStub::default()
    });

    let pass = setup.sign_in().await.unwrap();

    assert_eq!(
        PassOpener::token(&setup.service, setup.host, &ProviderName::HOSPITABLE, &pass).unwrap(),
        "access-abc"
    );
    assert!(setup.vault.row(setup.host).is_none());
}

#[tokio::test]
async fn reading_the_kept_token_never_renews_it() {
    let mut setup = Setup::signed_in().await;
    let kept = async |setup: &Setup| {
        setup
            .service
            .kept_access_token(setup.host, &ProviderName::HOSPITABLE, soon())
            .await
            .unwrap()
    };
    assert_eq!(kept(&setup).await.as_deref(), Some("access-abc"));

    setup.later(TimeDelta::hours(13));

    assert_eq!(kept(&setup).await, None);
    assert!(setup.authorizer.refreshed_with().is_empty());
    assert_eq!(setup.vault.row(setup.host).unwrap().generation, 1);
}
