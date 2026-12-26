use sqlx::postgres::PgPoolOptions;

use super::*;

const LIVE_KEY: &str = "sk_live_settings_key";

#[test]
fn repull_is_off_unless_everything_says_on() {
    let host = HOST.to_string();
    let url = "";
    assert!(Settings::from_lookup(|_| String::new()).is_none(), "unset");
    for (name, enabled, key, url) in [
        ("only the key is set", "", LIVE_KEY, url),
        ("not exactly true", "yes", LIVE_KEY, url),
        ("no key", "true", " ", url),
        ("a key no header can carry", "true", "sk live\n1", url),
        ("not encrypted", "true", LIVE_KEY, "http://api.repull.dev"),
        ("not an address", "true", LIVE_KEY, "api.repull.dev"),
        (
            "a password in the address",
            "true",
            LIVE_KEY,
            "https://a:b@api.repull.dev",
        ),
    ] {
        assert!(
            Settings::from_lookup(lookup(enabled, key, &host, url)).is_none(),
            "{name}"
        );
    }
}

#[test]
fn repull_is_on_only_for_the_listed_hosts() {
    let hosts = format!("nonsense, {HOST}\n");
    let settings = Settings::from_lookup(lookup(" true ", LIVE_KEY, &hosts, "")).unwrap();
    assert!(settings.on_for(HOST));
    assert!(!settings.on_for(Uuid::new_v4()));
    let nobody = Settings::from_lookup(lookup("true", LIVE_KEY, "", "")).unwrap();
    assert!(!nobody.on_for(HOST));
    let all = Settings::from_lookup(lookup("true", LIVE_KEY, "all", "")).unwrap();
    assert!(!all.on_for(HOST));
}

#[test]
fn the_address_defaults_to_repull_and_can_point_at_this_computer() {
    let address = |url: &str| {
        Settings::from_lookup(lookup("true", LIVE_KEY, "", url)).map(|settings| settings.base_url)
    };
    assert_eq!(address("").as_deref(), Some("https://api.repull.dev"));
    for (given, used) in [
        ("https://repull.test/", "https://repull.test"),
        ("http://127.0.0.1:4010", "http://127.0.0.1:4010"),
        ("http://localhost:4010/", "http://localhost:4010"),
        ("http://[::1]:4010", "http://[::1]:4010"),
    ] {
        assert_eq!(address(given).as_deref(), Some(used));
    }
}

#[test]
fn places_are_checked_every_four_hours_unless_a_sensible_wait_is_set() {
    let wait = |minutes: &str| {
        let others = lookup("true", LIVE_KEY, "", "");
        let settings = Settings::from_lookup(|name| match name {
            "REPULL_SYNC_MINUTES" => minutes.to_owned(),
            _ => others(name),
        });
        settings.unwrap().sync_every.num_minutes()
    };
    for (given, used) in [
        ("", 240),
        (" 30 ", 30),
        ("5", 5),
        ("1440", 1_440),
        ("4", 240),
        ("1441", 240),
        ("-60", 240),
        ("soon", 240),
    ] {
        assert_eq!(wait(given), used, "{given:?}");
    }
    let calls_a_month = 3 * 31 * 24 * 60 / wait("");
    assert!(calls_a_month < 600, "{calls_a_month} of the free 1,000");
}

#[test]
fn printing_the_settings_never_shows_the_key_or_the_webhook_secret() {
    let with_secret = |secret: &'static str| {
        let others = lookup("true", LIVE_KEY, "", "");
        Settings::from_lookup(move |name| match name {
            "REPULL_WEBHOOK_SECRET" => secret.to_owned(),
            _ => others(name),
        })
        .unwrap()
    };
    assert!(with_secret(" ").webhook_secret.is_none());
    let settings = with_secret(" never-show-this ");
    let secret = settings.webhook_secret.as_ref().unwrap();
    assert_eq!(secret.expose(), "never-show-this");
    let printed = format!("{settings:?}");
    assert!(!printed.contains(LIVE_KEY), "{printed}");
    assert!(!printed.contains("never-show-this"), "{printed}");
}

#[tokio::test]
async fn the_link_is_built_only_when_repull_is_on() {
    let pool = PgPoolOptions::new()
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .unwrap();
    assert!(Link::from_lookup(|_| String::new(), &pool).is_none());
    let host = HOST.to_string();
    let link = Link::from_lookup(lookup("true", LIVE_KEY, &host, ""), &pool).unwrap();
    assert!(link.settings.on_for(HOST));
    assert_eq!(link.client.calls_made(), 0);
}
