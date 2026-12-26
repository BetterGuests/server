use uuid::Uuid;

use super::super::*;

const HOST: Uuid = Uuid::from_u128(0x7d9f3a52_0000_4000_8000_000000000001);

fn on(enabled: &str, hosts: &str, web_url: &str, stripe_key: &str) -> bool {
    let settings = GuestPayments::from_lookup(
        |name| {
            match name {
                "GUEST_PAYMENTS_ENABLED" => enabled,
                "GUEST_PAYMENTS_HOSTS" => hosts,
                "APP_WEB_URL" => web_url,
                _ => "",
            }
            .to_owned()
        },
        stripe_key,
    );
    assert_eq!(settings.on_for_anyone(), settings.on_for(HOST));
    settings.on_for(HOST)
}

#[test]
fn guest_payments_are_off_unless_everything_says_on() {
    let host = HOST.to_string();
    let web = "https://app.example.com";
    assert!(on("true", &host, web, "sk_test_a"));
    assert!(on(
        " true ",
        &format!("nonsense, {host}\n"),
        web,
        "rk_test_a"
    ));
    for (name, enabled, hosts, web_url, key) in [
        ("unset", "", host.as_str(), web, "sk_test_a"),
        ("not exactly true", "yes", &host, web, "sk_test_a"),
        ("nobody listed", "true", "", web, "sk_test_a"),
        ("everyone is not a host", "true", "all", web, "sk_test_a"),
        ("live key", "true", &host, web, "sk_live_a"),
        ("restricted live key", "true", &host, web, "rk_live_a"),
        ("no key", "true", &host, web, ""),
        ("no web address", "true", &host, " ", "sk_test_a"),
    ] {
        assert!(!on(enabled, hosts, web_url, key), "{name}");
    }
}

#[test]
fn a_feed_without_a_secret_is_left_out() {
    let secrets = signing_secrets(|name| match name {
        "STRIPE_WEBHOOK_SECRET" => " whsec_1 ".to_owned(),
        "STRIPE_ACCOUNTS_WEBHOOK_SECRET" => "whsec_3".to_owned(),
        _ => " ".to_owned(),
    });
    assert_eq!(
        secrets,
        [
            (Feed::Platform, "whsec_1".to_owned()),
            (Feed::Accounts, "whsec_3".to_owned())
        ]
    );
}
