mod client;
mod connect;
mod database;
mod hospitable;
mod mapping;
mod migration;
mod settings;
mod signature;

use chrono::{Days, NaiveDate, Utc};
use uuid::Uuid;

use super::fake_repull::{FakeRepull, HOSPITABLE_TOKEN, KEY, Plan};
use super::*;

const HOST: Uuid = Uuid::from_u128(0x7d9f3a52_0000_4000_8000_000000000001);

fn lookup(enabled: &str, key: &str, hosts: &str, url: &str) -> impl Fn(&str) -> String {
    let values = [
        ("REPULL_ENABLED", enabled.to_owned()),
        ("REPULL_API_KEY", key.to_owned()),
        ("REPULL_HOSTS", hosts.to_owned()),
        ("REPULL_API_URL", url.to_owned()),
    ];
    move |name| {
        values
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    }
}

fn client_with_key(url: &str, key: &str) -> Client {
    let settings = Settings::from_lookup(lookup("true", key, &HOST.to_string(), url));
    Client::new(&settings.expect("Repull settings"))
}

fn client_of(fake: &FakeRepull) -> Client {
    client_with_key(&fake.url, KEY)
}

fn day(days_ahead: u64) -> NaiveDate {
    Utc::now().date_naive() + Days::new(days_ahead)
}

fn cabin() -> NewPlace {
    NewPlace {
        name: "Playground Cabin".to_owned(),
        street: "1 Test Street".to_owned(),
        city: "Austin".to_owned(),
        state: "TX".to_owned(),
        postal_code: "78701".to_owned(),
        country_code: "US".to_owned(),
        nightly_cents: 12_550,
    }
}

fn stay(place_id: i64, from: u64, to: u64) -> NewReservation {
    NewReservation {
        place_id,
        connected: false,
        check_in: day(from),
        check_out: day(to),
        guest: Guest {
            first_name: "Test".to_owned(),
            last_name: "Guest".to_owned(),
            email: "guest@example.com".to_owned(),
            phone: None,
        },
        our_code: "BG-1A2B3C4D".to_owned(),
        pays_here: false,
    }
}

fn answers(status: u16, body: serde_json::Value) -> Plan {
    Plan {
        takes_effect: false,
        answer_arrives: true,
        answer_instead: Some((status, body)),
    }
}
