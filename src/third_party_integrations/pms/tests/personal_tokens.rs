use axum::body::Body;
use axum::extract::{Path, State as Shared};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};

use super::*;
use crate::testing;
use crate::web::MaybeUser;

const TOKEN: &str = "eyJhbGciOiJSUzI1NiJ9.host-personal-access-token.c2lnbmF0dXJl";
const KEY: &str = "a-server-only-key-that-is-at-least-32-characters";

#[derive(Default)]
struct MemoryVault(Mutex<HashMap<(Uuid, ProviderName), String>>);

impl MemoryVault {
    fn stored(&self) -> Vec<String> {
        self.0.lock().unwrap().values().cloned().collect()
    }
}

#[async_trait]
impl TokenVault for MemoryVault {
    async fn keep_token(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        sealed: &str,
    ) -> Result<(), Error> {
        self.0
            .lock()
            .unwrap()
            .insert((host_id, provider.clone()), sealed.to_owned());
        Ok(())
    }

    async fn kept_token(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
    ) -> Result<Option<String>, Error> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(&(host_id, provider.clone()))
            .cloned())
    }

    async fn forget_token(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error> {
        self.0.lock().unwrap().remove(&(host_id, provider.clone()));
        Ok(())
    }
}

fn tokens(vault: &Arc<MemoryVault>) -> Arc<PersonalTokens> {
    Arc::new(PersonalTokens::new(KEY, vault.clone()).unwrap())
}

fn readable_forms(token: &str) -> Vec<String> {
    let mut forms = vec![
        token.to_owned(),
        STANDARD.encode(token),
        URL_SAFE_NO_PAD.encode(token),
        hex::encode(token),
    ];
    forms.extend(
        token
            .as_bytes()
            .windows(12)
            .map(|window| String::from_utf8_lossy(window).into_owned()),
    );
    forms
}

fn reveals_token(text: &str) -> bool {
    readable_forms(TOKEN)
        .iter()
        .any(|form| text.contains(form.as_str()))
}

#[tokio::test]
async fn a_pasted_token_is_kept_only_in_sealed_form() {
    let vault = Arc::new(MemoryVault::default());
    let personal = tokens(&vault);
    let host = Uuid::new_v4();
    personal
        .keep(host, &ProviderName::HOSPITABLE, &format!("  {TOKEN}\n"))
        .await
        .unwrap();
    let stored = vault.stored();
    assert_eq!(stored.len(), 1);
    assert!(!reveals_token(&stored[0]));
    let decoded = URL_SAFE_NO_PAD.decode(&stored[0]).unwrap();
    assert!(!reveals_token(&String::from_utf8_lossy(&decoded)));
    assert_eq!(format!("{personal:?}"), "PersonalTokens([redacted])");
    assert_eq!(
        personal
            .access_token(host, &ProviderName::HOSPITABLE, soon())
            .await
            .unwrap(),
        TOKEN
    );
}

#[tokio::test]
async fn the_same_token_seals_differently_every_time() {
    let vault = Arc::new(MemoryVault::default());
    let personal = tokens(&vault);
    let host = Uuid::new_v4();
    let first = personal
        .seal(host, &ProviderName::HOSPITABLE, TOKEN)
        .unwrap();
    let second = personal
        .seal(host, &ProviderName::HOSPITABLE, TOKEN)
        .unwrap();
    assert_ne!(first, second);
}

#[tokio::test]
async fn a_sealed_token_opens_only_with_our_key_for_its_own_host() {
    let vault = Arc::new(MemoryVault::default());
    let personal = tokens(&vault);
    let host = Uuid::new_v4();
    let stranger = Uuid::new_v4();
    let sealed = personal
        .seal(host, &ProviderName::HOSPITABLE, TOKEN)
        .unwrap();
    assert_eq!(
        personal.open(host, &ProviderName::HOSPITABLE, &sealed),
        Some(TOKEN.to_owned())
    );
    assert_eq!(
        personal.open(stranger, &ProviderName::HOSPITABLE, &sealed),
        None
    );
    assert_eq!(personal.open(host, &ProviderName::LODGIFY, &sealed), None);
    let other_key = PersonalTokens::new(
        "another-server-key-that-is-also-32-characters-long",
        vault.clone(),
    )
    .unwrap();
    assert_eq!(
        other_key.open(host, &ProviderName::HOSPITABLE, &sealed),
        None
    );
    vault
        .keep_token(stranger, &ProviderName::HOSPITABLE, &sealed)
        .await
        .unwrap();
    assert!(matches!(
        personal
            .access_token(stranger, &ProviderName::HOSPITABLE, soon())
            .await,
        Err(Error::SignInExpired)
    ));
}

#[tokio::test]
async fn a_short_key_is_refused_and_only_hospitable_tokens_are_taken() {
    let vault = Arc::new(MemoryVault::default());
    assert!(PersonalTokens::new("too-short", vault.clone()).is_err());
    let personal = tokens(&vault);
    assert!(matches!(
        personal
            .keep(Uuid::new_v4(), &ProviderName::LODGIFY, TOKEN)
            .await,
        Err(Error::UnknownProvider)
    ));
    assert!(vault.stored().is_empty());
}

struct TokenSource {
    accepted: &'static str,
    seen: Mutex<Vec<String>>,
}

#[async_trait]
impl Source for TokenSource {
    async fn properties(
        &self,
        credentials: &Credentials,
        _: Instant,
    ) -> Result<Vec<Property>, Error> {
        self.seen.lock().unwrap().push(credentials.secret.clone());
        if credentials.secret == self.accepted {
            Ok(vec![Property {
                id: "hosp-1".to_owned(),
                title: "Cedar cabin".to_owned(),
                ..Property::default()
            }])
        } else {
            Err(Error::CredentialsRefused)
        }
    }
}

fn token_import(vault: &Arc<MemoryVault>) -> (Arc<TokenSource>, ImportService) {
    let source = Arc::new(TokenSource {
        accepted: TOKEN,
        seen: Mutex::default(),
    });
    let (service, _) = import_service(
        ProviderName::HOSPITABLE,
        source.clone(),
        Vec::new(),
        Arc::new(WriterStub::default()),
    );
    (source, service.with_personal_tokens(tokens(vault)))
}

#[tokio::test]
async fn a_token_that_works_is_kept_and_one_that_is_refused_is_not() {
    let vault = Arc::new(MemoryVault::default());
    let (source, service) = token_import(&vault);
    let host = Uuid::new_v4();
    let refused = service
        .preview(host, &ProviderName::HOSPITABLE, &secret("wrong-token"))
        .await;
    assert!(matches!(
        refused.map_err(|error| error.kind().to_string()),
        Err(message) if message == Error::CredentialsRefused.to_string()
    ));
    assert!(vault.stored().is_empty());
    service
        .preview(host, &ProviderName::HOSPITABLE, &secret(TOKEN))
        .await
        .unwrap();
    assert_eq!(source.seen.lock().unwrap().last().unwrap(), TOKEN);
    assert_eq!(vault.stored().len(), 1);
    assert!(!reveals_token(&vault.stored()[0]));
}

fn wanted(id: &str) -> Selection {
    Selection {
        property_ids: vec![id.to_owned()],
        answers: HashMap::new(),
    }
}

#[tokio::test]
async fn a_saved_token_finds_and_imports_places_without_being_pasted_again() {
    let vault = Arc::new(MemoryVault::default());
    let (source, service) = token_import(&vault);
    let host = Uuid::new_v4();
    tokens(&vault)
        .keep(host, &ProviderName::HOSPITABLE, TOKEN)
        .await
        .unwrap();
    let sealed = vault.stored();
    let found = service
        .preview(host, &ProviderName::HOSPITABLE, &secret("  "))
        .await
        .unwrap();
    assert_eq!(found[0].id, "hosp-1");
    let outcomes = service
        .import(
            host,
            &ProviderName::HOSPITABLE,
            &secret(""),
            &wanted("hosp-1"),
        )
        .await
        .unwrap();
    assert_eq!(outcomes[0].id, "hosp-1");
    assert_eq!(*source.seen.lock().unwrap(), [TOKEN, TOKEN]);
    assert_eq!(vault.stored(), sealed);
}

#[tokio::test]
async fn a_missing_token_is_asked_for_and_another_hosts_token_is_never_used() {
    let vault = Arc::new(MemoryVault::default());
    let (source, service) = token_import(&vault);
    tokens(&vault)
        .keep(Uuid::new_v4(), &ProviderName::HOSPITABLE, TOKEN)
        .await
        .unwrap();
    let refused = service
        .preview(Uuid::new_v4(), &ProviderName::HOSPITABLE, &secret(""))
        .await;
    assert!(matches!(refused, Err(Error::CredentialsRequired)));
    assert!(source.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_saved_token_that_stopped_working_is_reported_as_refused() {
    let vault = Arc::new(MemoryVault::default());
    let (_, service) = token_import(&vault);
    let host = Uuid::new_v4();
    tokens(&vault)
        .keep(host, &ProviderName::HOSPITABLE, "revoked-token")
        .await
        .unwrap();
    let refused = service
        .preview(host, &ProviderName::HOSPITABLE, &secret(""))
        .await;
    assert!(matches!(
        refused.map_err(|error| error.kind().to_string()),
        Err(message) if message == Error::CredentialsRefused.to_string()
    ));
}

#[tokio::test]
async fn a_token_this_server_cannot_open_is_not_called_saved() {
    let vault = Arc::new(MemoryVault::default());
    let host = Uuid::new_v4();
    PersonalTokens::new(
        "another-server-key-that-is-also-32-characters-long",
        vault.clone(),
    )
    .unwrap()
    .keep(host, &ProviderName::HOSPITABLE, TOKEN)
    .await
    .unwrap();
    let personal = tokens(&vault);
    assert!(
        !personal
            .holds(host, &ProviderName::HOSPITABLE)
            .await
            .unwrap()
    );
    personal
        .keep(host, &ProviderName::HOSPITABLE, TOKEN)
        .await
        .unwrap();
    assert!(
        personal
            .holds(host, &ProviderName::HOSPITABLE)
            .await
            .unwrap()
    );
}

async fn body_of(response: Response) -> String {
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

#[tokio::test]
async fn no_answer_from_our_api_ever_carries_the_token_back() {
    let vault = Arc::new(MemoryVault::default());
    let (_, service) = token_import(&vault);
    let api = Arc::new(PmsApi::new(Arc::new(service)).with_personal_tokens(tokens(&vault)));
    let host = MaybeUser(Some(Uuid::new_v4()));
    let request = serde_json::json!({ "provider": "hospitable", "secret": TOKEN }).to_string();
    let previewed = body_of(
        preview(
            Shared(api.clone()),
            MaybeUser(host.0),
            Body::from(request.clone()),
        )
        .await,
    )
    .await;
    assert!(previewed.contains("Cedar cabin"));
    let import_request = serde_json::json!({
        "provider": "hospitable",
        "secret": TOKEN,
        "property_ids": ["hosp-1"],
    })
    .to_string();
    let imported = body_of(
        import_properties(
            Shared(api.clone()),
            MaybeUser(host.0),
            Body::from(import_request),
        )
        .await,
    )
    .await;
    let listed = body_of(providers(Shared(api.clone()), MaybeUser(host.0)).await).await;
    assert!(listed.contains("\"token_saved\":[\"hospitable\"]"));
    let sealed = vault.stored().pop().unwrap();
    for answer in [&previewed, &imported, &listed] {
        assert!(!reveals_token(answer), "{answer}");
        assert!(!answer.contains(&sealed), "{answer}");
    }
    let forgotten = forget_token(
        Shared(api.clone()),
        MaybeUser(host.0),
        Path("hospitable".to_owned()),
    )
    .await;
    assert_eq!(forgotten.status(), StatusCode::NO_CONTENT);
    assert!(vault.stored().is_empty());
    let listed = body_of(providers(Shared(api), MaybeUser(host.0)).await).await;
    assert!(listed.contains("\"token_saved\":[]"));
}

struct SignInTokens;

struct NoSignIn;

#[async_trait]
impl HostTokens for NoSignIn {
    async fn access_token(&self, _: Uuid, _: &ProviderName, _: Instant) -> Result<String, Error> {
        Err(Error::SignInExpired)
    }

    async fn renew(&self, _: Uuid, _: &ProviderName, _: &str, _: Instant) -> Result<String, Error> {
        Err(Error::SignInExpired)
    }
}

#[async_trait]
impl HostTokens for SignInTokens {
    async fn access_token(&self, _: Uuid, _: &ProviderName, _: Instant) -> Result<String, Error> {
        Ok("from-sign-in".to_owned())
    }

    async fn renew(&self, _: Uuid, _: &ProviderName, _: &str, _: Instant) -> Result<String, Error> {
        Ok("renewed-sign-in".to_owned())
    }
}

#[tokio::test]
async fn a_saved_token_is_used_before_a_sign_in_and_is_kept_when_refused() {
    let vault = Arc::new(MemoryVault::default());
    let personal = tokens(&vault);
    let either = EitherTokens {
        personal: Some(personal.clone()),
        sign_ins: Arc::new(SignInTokens),
    };
    let host = Uuid::new_v4();
    assert_eq!(
        either
            .access_token(host, &ProviderName::HOSPITABLE, soon())
            .await
            .unwrap(),
        "from-sign-in"
    );
    personal
        .keep(host, &ProviderName::HOSPITABLE, TOKEN)
        .await
        .unwrap();
    assert_eq!(
        either
            .access_token(host, &ProviderName::HOSPITABLE, soon())
            .await
            .unwrap(),
        TOKEN
    );
    let without_sign_in = EitherTokens {
        personal: Some(personal),
        sign_ins: Arc::new(NoSignIn),
    };
    assert!(matches!(
        without_sign_in
            .renew(host, &ProviderName::HOSPITABLE, TOKEN, soon())
            .await,
        Err(Error::CredentialsRefused)
    ));
    assert_eq!(vault.stored().len(), 1);
}

#[tokio::test]
async fn a_sign_in_takes_over_when_the_saved_token_is_refused() {
    let vault = Arc::new(MemoryVault::default());
    let personal = tokens(&vault);
    let host = Uuid::new_v4();
    personal
        .keep(host, &ProviderName::HOSPITABLE, TOKEN)
        .await
        .unwrap();
    let either = EitherTokens {
        personal: Some(personal),
        sign_ins: Arc::new(SignInTokens),
    };
    assert_eq!(
        either
            .renew(host, &ProviderName::HOSPITABLE, TOKEN, soon())
            .await
            .unwrap(),
        "from-sign-in"
    );
    assert_eq!(vault.stored().len(), 1);
}

#[tokio::test]
async fn in_the_database_the_token_is_unreadable_and_other_hosts_cannot_see_its_row() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let Some(admin) = testing::superuser_pool().await else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let stranger = testing::signed_up_account(&pool).await;
    let store = Arc::new(PostgresConnectionStore::new(pool));
    let personal = PersonalTokens::new(KEY, store.clone()).unwrap();
    personal
        .keep(host, &ProviderName::HOSPITABLE, TOKEN)
        .await
        .unwrap();

    let column: String = sqlx::query_scalar(
        "SELECT sealed_token FROM app.host_pms_tokens WHERE host_id = $1 AND provider = 'hospitable'",
    )
    .bind(host)
    .fetch_one(&admin)
    .await
    .unwrap();
    assert!(!reveals_token(&column));
    let whole_row: String = sqlx::query_scalar(
        "SELECT row_to_json(t)::text FROM app.host_pms_tokens t WHERE host_id = $1",
    )
    .bind(host)
    .fetch_one(&admin)
    .await
    .unwrap();
    assert!(!reveals_token(&whole_row));

    assert_eq!(
        store
            .kept_token(stranger, &ProviderName::HOSPITABLE)
            .await
            .unwrap(),
        None
    );
    let mut tx = crate::db::user_tx(&store.pool, stranger).await.unwrap();
    let visible: i64 = sqlx::query_scalar("SELECT count(*) FROM app.host_pms_tokens")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(visible, 0);
    assert!(matches!(
        personal
            .access_token(stranger, &ProviderName::HOSPITABLE, soon())
            .await,
        Err(Error::SignInExpired)
    ));
    assert_eq!(
        personal
            .access_token(host, &ProviderName::HOSPITABLE, soon())
            .await
            .unwrap(),
        TOKEN
    );

    personal
        .forget(host, &ProviderName::HOSPITABLE)
        .await
        .unwrap();
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.host_pms_tokens WHERE host_id = $1")
            .bind(host)
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(left, 0);
}
