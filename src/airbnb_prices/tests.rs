use super::{AirbnbPrice, Error, room_url, validated};

fn price(url: &str) -> AirbnbPrice {
    AirbnbPrice {
        url: url.to_owned(),
        nightly_cents: 25_000,
        cleaning_cents: 9_000,
        guest_fee_bps: 1_420,
    }
}

#[test]
fn room_links_become_one_clean_form() {
    let clean = Some("https://www.airbnb.com/rooms/12345".to_owned());
    for raw in [
        "https://www.airbnb.com/rooms/12345",
        "airbnb.com/rooms/12345",
        "http://m.airbnb.co.uk/rooms/12345?check_in=2026-01-01&adults=2",
        " https://www.airbnb.ca/rooms/12345/ ",
        "https://www.AIRBNB.com/rooms/plus/12345#photos",
    ] {
        assert_eq!(room_url(raw), clean, "{raw}");
    }
}

#[test]
fn other_links_are_refused() {
    for raw in [
        "",
        "https://www.airbnb.com/s/Austin/homes",
        "https://airbnb.evil.com/rooms/12345",
        "https://notairbnb.com/rooms/12345",
        "https://www.airbnb.com/rooms/abc",
        "https://www.vrbo.com/12345",
        "https://www.airbnb./rooms/12345",
    ] {
        assert_eq!(room_url(raw), None, "{raw}");
    }
}

#[test]
fn prices_must_be_real_amounts() {
    let mut free = price("airbnb.com/rooms/1");
    free.nightly_cents = 0;
    assert!(matches!(validated(&free), Err(Error::InvalidAmount)));

    let mut negative = price("airbnb.com/rooms/1");
    negative.cleaning_cents = -1;
    assert!(matches!(validated(&negative), Err(Error::InvalidAmount)));

    let mut greedy = price("airbnb.com/rooms/1");
    greedy.guest_fee_bps = 3_001;
    assert!(matches!(validated(&greedy), Err(Error::InvalidGuestFee)));

    let saved = validated(&price("airbnb.com/rooms/1")).expect("valid price");
    assert_eq!(saved.url, "https://www.airbnb.com/rooms/1");
    assert_eq!(saved.nightly_cents, 25_000);
}
