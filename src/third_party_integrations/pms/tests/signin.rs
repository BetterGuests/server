use chrono::{TimeDelta, Utc};
use url::Url;

use super::super::hospitable::street_lines;
use super::super::signin::safe_web_address;
use super::*;

struct AuthorizerStub;

#[async_trait]
impl Authorizer for AuthorizerStub {
    fn authorize_url(&self, state: &str) -> String {
        Url::parse_with_params("https://pms.test/authorize", [("state", state)])
            .unwrap()
            .to_string()
    }

    async fn exchange(&self, code: &str, _: Instant) -> Result<Grant, Error> {
        Ok(Grant {
            access_token: format!("token-for-{code}"),
            ..Grant::default()
        })
    }
}

fn sign_ins() -> SignInService {
    SignInService::new(&[App {
        provider: ProviderName::HOSPITABLE,
        client_secret: "app-secret".to_owned(),
        authorizer: Arc::new(AuthorizerStub),
        source: None,
        quoter: None,
    }])
}

fn state_from(service: &SignInService, host: Uuid) -> String {
    let address = service.start(host, &ProviderName::HOSPITABLE).unwrap();
    Url::parse(&address)
        .unwrap()
        .query_pairs()
        .find(|(name, _)| name == "state")
        .unwrap()
        .1
        .into_owned()
}

async fn finish(service: &SignInService, host: Uuid, state: &str) -> Result<String, Error> {
    service
        .finish(host, &ProviderName::HOSPITABLE, "abc", state)
        .await
}

fn token(service: &SignInService, host: Uuid, pass: &str) -> Result<String, Error> {
    PassOpener::token(service, host, &ProviderName::HOSPITABLE, pass)
}

#[tokio::test]
async fn a_sign_in_gives_a_pass_that_hides_the_token_and_only_works_for_that_host() {
    let service = sign_ins();
    let host = Uuid::new_v4();

    let pass = finish(&service, host, &state_from(&service, host))
        .await
        .unwrap();

    assert!(!pass.contains("token-for-abc"));
    assert_eq!(token(&service, host, &pass).unwrap(), "token-for-abc");
    assert!(matches!(
        token(&service, Uuid::new_v4(), &pass),
        Err(Error::SignInExpired)
    ));
}

#[test]
fn a_pass_sealed_by_the_previous_server_still_opens() {
    let pass = "BhkM1gYWbBmkfVw33tWJJrv2Tq2mkq5anWyD43VYgZs0z2I-vj0tOxXSZYpcE9BdtoJuyH6FLtNnK_-RfN01H8jr-dmrHCe8g0lYYhdUgvYlKSh_T57OVGx2dSQuNwiSBflKMuQbZM-xMD6mLRWZlnHx4AN6qgtLYpaLcEdIa_5KItL0ZIgi5SZ4UYGDwe7k_NJk3V4ADd1UvqLUbkqAU8sc2BkaxQ1X8f7fr_ldwdBsUoo";
    let host = Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();

    assert_eq!(token(&sign_ins(), host, pass).unwrap(), "vector-token");
}

#[tokio::test]
async fn another_hosts_state_is_refused_so_nobody_can_be_signed_in_to_someone_elses_account() {
    let service = sign_ins();
    let (attacker, victim) = (Uuid::new_v4(), Uuid::new_v4());

    let refused = finish(&service, victim, &state_from(&service, attacker)).await;

    assert!(matches!(refused, Err(Error::SignInExpired)));
}

#[test]
fn a_state_cannot_be_used_as_a_pass() {
    let service = sign_ins();
    let host = Uuid::new_v4();

    let refused = token(&service, host, &state_from(&service, host));

    assert!(matches!(refused, Err(Error::SignInExpired)));
}

#[tokio::test]
async fn passes_and_states_run_out() {
    let mut service = sign_ins();
    let host = Uuid::new_v4();
    let state = state_from(&service, host);
    let pass = finish(&service, host, &state).await.unwrap();
    service.set_clock(|| Utc::now() + TimeDelta::hours(2));

    assert!(matches!(
        token(&service, host, &pass),
        Err(Error::SignInExpired)
    ));
    assert!(matches!(
        finish(&service, host, &state).await,
        Err(Error::SignInExpired)
    ));
}

#[derive(Default)]
struct RecordingSource(Mutex<String>);

#[async_trait]
impl Source for RecordingSource {
    async fn properties(
        &self,
        credentials: &Credentials,
        _: Instant,
    ) -> Result<Vec<Property>, Error> {
        *self.0.lock().unwrap() = credentials.secret.clone();
        Ok(vec![])
    }
}

#[tokio::test]
async fn importing_with_a_sign_in_sends_the_real_token_and_refuses_a_pasted_one() {
    let signing = Arc::new(sign_ins());
    let host = Uuid::new_v4();
    let pass = finish(&signing, host, &state_from(&signing, host))
        .await
        .unwrap();
    let seen = Arc::new(RecordingSource::default());
    let (service, _) = import_service(
        ProviderName::HOSPITABLE,
        seen.clone(),
        vec![],
        Arc::default(),
    );
    let service = service.with_sign_ins(signing);

    service
        .preview(host, &ProviderName::HOSPITABLE, &secret(&pass))
        .await
        .unwrap();
    assert_eq!(*seen.0.lock().unwrap(), "token-for-abc");
    let pasted = service
        .preview(host, &ProviderName::HOSPITABLE, &secret("a-pasted-token"))
        .await;
    assert!(matches!(pasted, Err(Error::SignInExpired)));
}

#[test]
fn sign_ins_stay_off_until_both_keys_and_a_safe_web_address_are_set() {
    let lookup = |values: &HashMap<&str, &str>| {
        let values: HashMap<String, String> = values
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        move |name: &str| values.get(name).cloned().unwrap_or_default()
    };
    assert!(
        apps_from_lookup(lookup(&HashMap::new()))
            .unwrap()
            .is_empty()
    );
    let mut keys = HashMap::from([("OWNERREZ_CLIENT_ID", "c_1")]);
    assert_eq!(
        apps_from_lookup(lookup(&keys))
            .err()
            .map(|error| error.to_string()),
        Some("OWNERREZ_CLIENT_ID and OWNERREZ_CLIENT_SECRET must be set together".to_owned())
    );
    keys.insert("OWNERREZ_CLIENT_SECRET", "s");
    keys.insert("APP_WEB_URL", "http://better-guests.example");
    assert_eq!(
        apps_from_lookup(lookup(&keys)).err(),
        Some(ConfigError::UnsafeWebAddress)
    );
    keys.insert("APP_WEB_URL", "https://better-guests.example/");
    let apps = apps_from_lookup(lookup(&keys)).unwrap();
    assert_eq!(apps.len(), 1);
    assert!(
        apps[0]
            .authorizer
            .authorize_url("x")
            .contains("https%3A%2F%2Fbetter-guests.example%2Fhosting%2Fconnect%2Fownerrez")
    );
}

#[test]
fn only_https_or_localhost_is_a_safe_web_address() {
    for safe in [
        "https://a.example",
        "http://localhost:5173",
        "http://localhost",
    ] {
        assert!(safe_web_address(safe), "{safe}");
    }
    for unsafe_address in [
        "",
        "https:a.example",
        "https://",
        "http://127.0.0.1",
        "http://localhost.example",
        "http://localhost@evil.example",
        "ftp://localhost",
    ] {
        assert!(!safe_web_address(unsafe_address), "{unsafe_address}");
    }
}

#[tokio::test]
async fn hospitable_sign_in_and_properties_are_read() {
    let (address, log) = api_answering(&[
        (
            "/oauth/token",
            r#"{"token_type":"Bearer","expires_in":43200,"access_token":"t","refresh_token":"r"}"#,
        ),
        (
            "/v2/properties",
            r#"{"data":[{"id":"u1","public_name":"Canal loft","description":"A loft beside the canal with tall windows.",
            "address":{"number":"12","street":"Water Lane","city":"Leeds","country":"GB","coordinates":{"latitude":"53.8","longitude":-1.5}},
            "property_type":"loft","room_type":"ENTIRE_HOME","capacity":{"max":2,"bedrooms":1,"beds":1,"bathrooms":1.5},"picture":"https://img/cover"}]}"#,
        ),
        (
            "/v2/properties/u1/pricing",
            r#"{"data":{"currency":"USD","base_nightly_price":{"amount":12900}}}"#,
        ),
        ("/v2/properties/u1/images", r#"{"data":[]}"#),
    ])
    .await;
    let source = HospitableSource::new("id", "secret")
        .with_base_url(&address)
        .with_auth_url(&address);

    let grant = source.exchange("code", soon()).await.unwrap();
    assert_eq!(
        grant,
        Grant {
            access_token: "t".to_owned(),
            refresh_token: "r".to_owned(),
            expires_in: 43200,
        }
    );
    let properties = source
        .properties(&secret(&grant.access_token), soon())
        .await
        .unwrap();

    assert_eq!(properties.len(), 1);
    let got = &properties[0];
    assert_eq!(got.address.line1, "12 Water Lane");
    assert_eq!(got.nightly_cents, 12900);
    assert!(!got.property_type.is_empty());
    assert_eq!(got.listing_type, ListingType::ENTIRE_PLACE);
    assert_eq!(got.photo_urls[0], "https://img/cover");
    let log = log.lock().unwrap();
    assert_eq!(log[0].header("content-type"), "application/json");
    assert_eq!(
        log[0].body,
        r#"{"client_id":"id","client_secret":"secret","code":"code","grant_type":"authorization_code"}"#
    );
    assert_eq!(log[1].query, "page=1&per_page=100");
    assert_eq!(log[1].header("authorization"), "Bearer t");
    assert_eq!(log[1].header("accept"), "application/json");
    assert_eq!(
        source.authorize_url("a b"),
        format!("{address}/oauth/authorize?client_id=id&response_type=code&state=a+b")
    );
}

#[test]
fn a_unit_number_stays_on_its_own_line() {
    assert_eq!(
        street_lines("4B", "221 Baker Street"),
        ("221 Baker Street".to_owned(), "4B".to_owned())
    );
}

#[tokio::test]
async fn ownerrez_without_listing_access_still_lists_places() {
    let (address, _) = api_answering(&[(
        "/v2/properties",
        r#"{"items":[{"id":5,"name":"Ridge house","active":true,"address":{"street1":"9 Ridge","city":"Taos","country":"US"},
        "latitude":36.4,"longitude":-105.5,"property_type":"house","max_guests":6,"bedrooms":3,"bathrooms":2},{"id":6,"name":"Closed","active":false}]}"#,
    )])
    .await;
    let source = OwnerRezSource::new("c_1", "s", "https://web/hosting/connect/ownerrez")
        .with_base_url(address);

    let properties = source.properties(&secret("t"), soon()).await.unwrap();

    assert_eq!(properties.len(), 1);
    assert_eq!(properties[0].max_guests, 6);
    assert_eq!(properties[0].description, "");
}

#[tokio::test]
async fn ownerrez_sends_its_app_keys_only_when_swapping_the_code() {
    let (address, log) = serve(|seen| match seen.path.as_str() {
        "/oauth/token" => r#"{"access_token":"at_1"}"#.into_response(),
        _ => r#"{"items":[]}"#.into_response(),
    })
    .await;
    let source = OwnerRezSource::new("c_1", "s", "https://web/back").with_base_url(address);

    let token = source
        .exchange("tc_code", soon())
        .await
        .unwrap()
        .access_token;
    source.properties(&secret(&token), soon()).await.unwrap();

    assert_eq!(token, "at_1");
    let log = log.lock().unwrap();
    assert_eq!(log[0].header("authorization"), "Basic Y18xOnM=");
    assert_eq!(log[0].header("user-agent"), "BetterGuests/1.0 (c_1)");
    assert_eq!(
        log[0].body,
        "code=tc_code&grant_type=authorization_code&redirect_uri=https%3A%2F%2Fweb%2Fback"
    );
    for request in &log[1..] {
        assert_eq!(request.header("authorization"), "Bearer at_1");
        assert_eq!(request.header("user-agent"), "BetterGuests/1.0 (c_1)");
    }
    assert_eq!(log[1].query, "limit=100");
    assert_eq!(
        log[2].query,
        "includeRooms=true&includeImages=true&includeDescriptions=text&limit=100"
    );
}

#[tokio::test]
async fn hospitable_refresh_sends_the_refresh_token_and_reads_the_new_pair() {
    let (address, log) = serve(|seen| {
        if seen.body.contains("\"refresh_token\":\"spent\"") {
            return (StatusCode::BAD_REQUEST, "{}").into_response();
        }
        r#"{"token_type":"Bearer","expires_in":43200,"access_token":"a2","refresh_token":"r2"}"#
            .into_response()
    })
    .await;
    let source = HospitableSource::new("id", "secret").with_auth_url(&address);

    let grant = source.refresh("r1", soon()).await.unwrap();
    let refused = source.refresh("spent", soon()).await;

    assert_eq!(grant.access_token, "a2");
    assert_eq!(grant.refresh_token, "r2");
    assert_eq!(grant.expires_in, 43200);
    assert!(matches!(refused, Err(Error::CredentialsRefused)));
    let log = log.lock().unwrap();
    assert_eq!(log[0].method, "POST");
    assert_eq!(log[0].path, "/oauth/token");
    assert_eq!(log[0].header("content-type"), "application/json");
    assert_eq!(
        log[0].body,
        r#"{"client_id":"id","client_secret":"secret","grant_type":"refresh_token","refresh_token":"r1"}"#
    );
}

#[test]
fn a_grant_never_shows_its_tokens_in_debug_output() {
    let grant = Grant {
        access_token: "access-secret".to_owned(),
        refresh_token: "refresh-secret".to_owned(),
        expires_in: 43200,
    };
    let sealed = SealedTokens {
        sealed: "sealed-secret".to_owned(),
        access_expires_at: None,
    };

    let shown = format!("{grant:?} {sealed:?}");

    assert!(!shown.contains("secret"), "{shown}");
}
