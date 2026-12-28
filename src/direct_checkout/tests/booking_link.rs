use axum::body::Body;
use axum::extract::{Path, State};

use super::*;
use crate::web::MaybeUser;

const HOST_PAGE: &str = "https://acme.guestybookings.com/en/properties/12";

fn linked(change: impl FnOnce(&mut World)) -> (Uuid, Stay, Arc<ScreeningStub>, BookingLinkService) {
    let mut world = World::new();
    if let Some(row) = &mut world.listing_row {
        row.booking_url = Some(HOST_PAGE.to_owned());
    }
    change(&mut world);
    let stay = world.stay();
    let (guest, now, screening) = (world.guest, world.now, world.screening.clone());
    let service = BookingLinkService::new(
        Arc::new(ListingsStub {
            row: world.listing_row,
            dates_taken: world.dates_taken,
            visits: world.visits,
        }),
        world.screening,
    )
    .with_clock(Arc::new(move || now));
    (guest, stay, screening, service)
}

#[tokio::test]
async fn a_cleared_guest_is_given_the_hosts_own_page() {
    let mut visits = Visits::default();
    let (guest, stay, screening, service) = linked(|world| visits = world.visits.clone());
    assert_eq!(
        service.open(guest, stay).await.unwrap().booking_url,
        HOST_PAGE
    );
    assert_eq!(screening.screened(), 1);
    assert_eq!(*visits.lock().unwrap(), [(guest, stay, None, None)]);
}

#[tokio::test]
async fn the_hosts_page_opens_on_the_dates_the_guest_chose() {
    let (guest, mut stay, _, service) = linked(|world| {
        if let Some(row) = &mut world.listing_row {
            row.booking_url = Some(
                "https://book.example.com/12?in=2026-06-01&out=2026-06-04&adults=1".to_owned(),
            );
        }
    });
    stay.starts_on = NaiveDate::from_ymd_opt(2027, 1, 10).unwrap();
    stay.ends_on = NaiveDate::from_ymd_opt(2027, 1, 13).unwrap();
    stay.guests.adults = 3;
    let page = service.open(guest, stay).await.unwrap();
    assert_eq!(
        page.booking_url,
        "https://book.example.com/12?in=2027-01-10&out=2027-01-13&adults=3"
    );
    assert!(page.fills_dates);
}

#[tokio::test]
async fn the_link_is_withheld_from_anyone_who_may_not_book() {
    let (guest, stay, _, service) = linked(|world| {
        world.screening = Arc::new(ScreeningStub::refusing(|| {
            bookings::Error::VerificationRequired
        }));
    });
    assert!(matches!(
        service.open(guest, stay).await,
        Err(Error::Screening(bookings::Error::VerificationRequired))
    ));

    let mut visits = Visits::default();
    let (guest, stay, _, service) = linked(|world| {
        world.dates_taken = true;
        visits = world.visits.clone();
    });
    assert!(matches!(
        service.open(guest, stay).await,
        Err(Error::DatesUnavailable)
    ));
    assert!(visits.lock().unwrap().is_empty());

    let (guest, stay, _, service) = linked(|world| world.guest = world.host);
    assert!(matches!(
        service.open(guest, stay).await,
        Err(Error::OwnListing)
    ));

    let (guest, stay, _, service) = linked(|world| world.listing_row = None);
    assert!(matches!(
        service.open(guest, stay).await,
        Err(Error::ListingNotFound)
    ));
}

#[tokio::test]
async fn paused_unlinked_and_past_stays_are_refused_before_the_guest_is_screened() {
    let (guest, stay, screening, service) = linked(|world| {
        if let Some(row) = &mut world.listing_row {
            row.open_for_booking = false;
        }
    });
    assert!(matches!(
        service.open(guest, stay).await,
        Err(Error::ListingPaused)
    ));
    assert_eq!(screening.screened(), 0);

    let (guest, stay, screening, service) = linked(|world| {
        if let Some(row) = &mut world.listing_row {
            row.awaits_calendar = true;
        }
    });
    assert!(matches!(
        service.open(guest, stay).await,
        Err(Error::CalendarNotConnected)
    ));
    assert_eq!(screening.screened(), 0);

    let (guest, stay, screening, service) = linked(|world| {
        if let Some(row) = &mut world.listing_row {
            row.booking_url = None;
        }
    });
    assert!(matches!(
        service.open(guest, stay).await,
        Err(Error::BookingLinkMissing)
    ));
    assert_eq!(screening.screened(), 0);

    let (guest, mut stay, screening, service) = linked(|_| {});
    stay.starts_on = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
    stay.ends_on = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
    assert!(matches!(
        service.open(guest, stay).await,
        Err(Error::InvalidStay(_))
    ));
    assert_eq!(screening.screened(), 0);
}

#[tokio::test]
async fn over_http_the_link_needs_a_signed_in_guest() {
    let (guest, stay, _, service) = linked(|_| {});
    let links: Arc<dyn BookingLinks> = Arc::new(service);
    let ask = async |user: Option<Uuid>| {
        let response = open_booking_link(
            State(links.clone()),
            MaybeUser(user),
            Path(stay.listing_id.to_string()),
            Body::from(r#"{"starts_on":"2027-01-10","ends_on":"2027-01-13","adults":2}"#),
        )
        .await;
        let status = response.status();
        let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice::<Value>(&body).unwrap())
    };
    assert_eq!(
        ask(Some(guest)).await,
        (
            StatusCode::OK,
            json!({ "booking_url": HOST_PAGE, "fills_dates": false })
        )
    );
    let (status, body) = ask(None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body.get("booking_url"), None);
}
