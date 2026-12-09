use super::super::download::{detect_content_type, https_target};
use super::super::markup::{clip, plain_text};
use super::*;
use crate::contact_info;
use crate::public_web;

fn complete_property(id: &str, title: &str) -> Property {
    Property {
        id: id.to_owned(),
        title: title.to_owned(),
        description: "A quiet cabin with a wide porch and a fire pit.".to_owned(),
        address: Address {
            line1: "1 Pine Road".to_owned(),
            city: "Bend".to_owned(),
            country_code: "us".to_owned(),
            latitude: 44.05,
            longitude: -121.31,
            ..Address::default()
        },
        property_type: PropertyType::CABIN,
        max_guests: 4,
        bedrooms: 2,
        beds: 3,
        bathrooms: 1.5,
        nightly_cents: 18500,
        currency: "usd".to_owned(),
        photo_urls: [
            "https://photos.test/a",
            "https://photos.test/broken",
            "https://photos.test/c",
        ]
        .map(String::from)
        .to_vec(),
        ..Property::default()
    }
}

fn service_with(
    properties: Vec<Property>,
    owned: Vec<HostListing>,
    writer: &Arc<WriterStub>,
) -> (ImportService, Work) {
    import_service(
        ProviderName::LODGIFY,
        Arc::new(SourceStub(properties)),
        owned,
        writer.clone(),
    )
}

fn chosen(ids: &[&str]) -> Selection {
    Selection {
        property_ids: ids.iter().map(|id| id.to_string()).collect(),
        answers: HashMap::new(),
    }
}

async fn import(service: &ImportService, selection: &Selection) -> Result<Vec<Outcome>, Error> {
    service
        .import(
            Uuid::new_v4(),
            &ProviderName::LODGIFY,
            &secret("key"),
            selection,
        )
        .await
}

async fn preview(service: &ImportService) -> Vec<Candidate> {
    service
        .preview(Uuid::new_v4(), &ProviderName::LODGIFY, &secret("key"))
        .await
        .unwrap()
}

#[tokio::test]
async fn import_creates_a_draft_with_price_and_keeps_going_past_a_broken_photo() {
    let writer = Arc::new(WriterStub::default());
    let (service, work) = service_with(vec![complete_property("1", "Pine cabin")], vec![], &writer);

    let outcomes = import(&service, &chosen(&["1"])).await.unwrap();
    run(&work).await;

    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].state, State::Imported);
    assert!(outcomes[0].price_set);
    assert_eq!(outcomes[0].photos_queued, 3);
    let created = writer.created();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].address.country_code, "US");
    assert_eq!(created[0].minimum_age_to_book, 18);
    assert_eq!(
        writer.photos.lock().unwrap().join(","),
        "https://photos.test/a,https://photos.test/c"
    );
}

#[tokio::test]
async fn import_skips_places_the_host_already_has_even_with_different_spacing_and_case() {
    let writer = Arc::new(WriterStub::default());
    let owned = vec![HostListing {
        title: "pine cabin".to_owned(),
        city: "bend".to_owned(),
        ..HostListing::default()
    }];
    let (service, _) = service_with(vec![complete_property("1", "Pine  Cabin")], owned, &writer);

    let outcomes = import(&service, &chosen(&["1"])).await.unwrap();

    assert_eq!(outcomes[0].state, State::AlreadyAdded);
    assert!(writer.created().is_empty());
}

#[tokio::test]
async fn two_identical_places_in_one_import_become_one_draft() {
    let writer = Arc::new(WriterStub::default());
    let (service, _) = service_with(
        vec![
            complete_property("1", "Pine cabin"),
            complete_property("2", "Pine cabin"),
        ],
        vec![],
        &writer,
    );

    let outcomes = import(&service, &chosen(&["1", "2"])).await.unwrap();

    assert_eq!(writer.created().len(), 1);
    assert_eq!(outcomes[1].state, State::AlreadyAdded);
}

#[tokio::test]
async fn a_place_with_gaps_is_named_for_the_host_and_not_invented() {
    let mut property = complete_property("1", "Pine cabin");
    property.beds = 0;
    (property.address.latitude, property.address.longitude) = (0.0, 0.0);
    let writer = Arc::new(WriterStub::default());
    let (service, _) = service_with(vec![property], vec![], &writer);

    let outcomes = import(&service, &chosen(&["1"])).await.unwrap();

    assert_eq!(outcomes[0].state, State::NeedsDetails);
    assert_eq!(outcomes[0].message, "Missing a map location, the bed count");
    assert!(writer.created().is_empty());
}

#[tokio::test]
async fn a_price_in_another_currency_is_left_for_the_host() {
    let mut property = complete_property("1", "Pine cabin");
    property.currency = "EUR".to_owned();
    let writer = Arc::new(WriterStub::default());
    let (service, _) = service_with(vec![property], vec![], &writer);

    let outcomes = import(&service, &chosen(&["1"])).await.unwrap();

    assert!(!outcomes[0].price_set);
    assert!(writer.prices.lock().unwrap().is_empty());
}

#[tokio::test]
async fn preview_turns_markup_into_plain_text_without_eating_less_than_signs() {
    let mut property = complete_property("1", "Pine cabin");
    property.description =
        "<p>Sleeps &lt; 5 guests.</p><p>Walk 3 < 4 minutes to the river.</p>".to_owned();
    let (service, _) = service_with(vec![property], vec![], &Arc::default());

    let candidates = preview(&service).await;

    assert_eq!(
        candidates[0].draft.description,
        "Sleeps < 5 guests.\nWalk 3 < 4 minutes to the river."
    );
}

#[test]
fn entities_are_read_the_way_the_previous_server_read_them() {
    for (given, want) in [
        ("&amp;", "&"),
        ("&ampx", "&x"),
        ("&notit;", "\u{ac}it;"),
        (
            "&lt &#9 &#9; &#x41;&#128;&#0;&bogus;&",
            "< &#9 \t A\u{20ac}\u{fffd}&bogus;&",
        ),
        ("a&#12", "a"),
        ("&#1", "&#1"),
        ("a&nbsp;b &frac12 &ngE;", "a\u{a0}b \u{bd} \u{2267}\u{338}"),
        ("&#x;", "\u{fffd}"),
        ("&#xZZ;", "&#xZZ;"),
        ("&#99999999999;", "\u{fffd}"),
    ] {
        assert_eq!(plain_text(given), want.trim(), "{given}");
    }
}

#[test]
fn long_text_is_cut_on_a_whole_character() {
    assert_eq!(clip(&"é".repeat(100), 121), "é".repeat(60));
}

#[tokio::test]
async fn connecting_needs_every_field_the_system_asks_for() {
    let (service, _) = import_service(
        ProviderName::GUESTY,
        Arc::new(SourceStub(vec![])),
        vec![],
        Arc::default(),
    );

    let missing = service
        .preview(Uuid::new_v4(), &ProviderName::GUESTY, &secret("key"))
        .await;
    assert!(matches!(missing, Err(Error::CredentialsRequired)));
    let unknown = service
        .preview(Uuid::new_v4(), &"other".into(), &secret("key"))
        .await;
    assert!(matches!(unknown, Err(Error::UnknownProvider)));
    let long = service
        .preview(
            Uuid::new_v4(),
            &ProviderName::GUESTY,
            &account("id", &"k".repeat(4097)),
        )
        .await;
    assert!(matches!(long, Err(Error::CredentialsRefused)));
}

#[tokio::test]
async fn the_host_can_fill_only_the_gaps_the_system_left() {
    let mut property = complete_property("1", "Pine cabin");
    (property.property_type, property.beds) = (PropertyType::default(), 0);
    let writer = Arc::new(WriterStub::default());
    let (service, _) = service_with(vec![property], vec![], &writer);

    let candidates = preview(&service).await;
    assert_eq!(candidates[0].state, State::NeedsDetails);
    assert!(candidates[0].askable);

    let mut selection = chosen(&["1"]);
    selection.answers.insert(
        "1".to_owned(),
        Answer {
            property_type: PropertyType::HOUSE,
            beds: 5,
            bathrooms: 9.0,
        },
    );
    let outcomes = import(&service, &selection).await.unwrap();

    assert_eq!(outcomes[0].state, State::Imported);
    let created = writer.created();
    assert_eq!(created[0].beds, 5);
    assert_eq!(created[0].bathrooms, 1.5);
    assert_eq!(created[0].property_type, PropertyType::HOUSE);
}

#[tokio::test]
async fn import_refuses_more_than_one_batch() {
    let (service, _) = service_with(vec![], vec![], &Arc::default());
    let selection = Selection {
        property_ids: vec![String::new(); MAX_PROPERTIES_PER_BATCH + 1],
        answers: HashMap::new(),
    };

    let refused = import(&service, &selection).await;

    assert!(matches!(refused, Err(Error::TooManySelected)));
    let empty = import(&service, &Selection::default()).await;
    assert!(matches!(empty, Err(Error::NothingSelected)));
}

#[tokio::test]
async fn a_refused_draft_says_why_and_queues_no_photos() {
    type Refusal = fn() -> listings::Error;
    let refusals: [(Refusal, &str); 3] = [
        (|| listings::Error::ListingContact, contact_info::NOTICE),
        (
            || listings::Error::InvalidListing("title".to_owned()),
            "Some details are not accepted, add this one by hand",
        ),
        (
            || listings::Error::ListingNotFound,
            "We could not save this one, try again",
        ),
    ];
    for (refuse, message) in refusals {
        let writer = Arc::new(WriterStub {
            refuse: Some(refuse),
            ..WriterStub::default()
        });
        let (service, work) =
            service_with(vec![complete_property("1", "Pine cabin")], vec![], &writer);

        let outcomes = import(&service, &chosen(&["1"])).await.unwrap();

        assert_eq!(outcomes[0].state, State::Failed);
        assert_eq!(outcomes[0].message, message);
        assert!(work.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn photos_are_only_fetched_over_https_from_public_addresses() {
    let fetcher = WebPhotoFetcher::new(public_web::Client::new(PHOTO_DOWNLOAD_DEADLINE).unwrap());
    for address in [
        "http://photos.test/a.jpg",
        "file:///etc/passwd",
        "not a url",
        "https:photos.test/a",
        "https:///photos.test/a",
    ] {
        let error = fetcher.download(address).await.unwrap_err();
        assert!(error.is_refused(), "{address}: {error}");
    }
    for address in [
        "https://127.0.0.1/a",
        "https://2130706433/a",
        "https://169.254.169.254/latest",
        "//[::1]/a",
        "https://localhost/a",
    ] {
        let error = fetcher.download(address).await.unwrap_err();
        assert!(matches!(error, PhotoError::Download(_)), "{address}");
    }
    assert!(https_target("HTTPS://photos.test/a").is_some());
}

#[test]
fn photo_types_are_told_apart_by_their_first_bytes() {
    assert_eq!(detect_content_type(b"\xFF\xD8\xFF\xE0"), "image/jpeg");
    assert_eq!(detect_content_type(b"\x89PNG\r\n\x1a\n"), "image/png");
    assert_eq!(detect_content_type(b"RIFF0000WEBPVP8 "), "image/webp");
    assert_eq!(detect_content_type(b"<html>"), "application/octet-stream");
}

#[tokio::test]
async fn a_failed_photo_download_never_names_the_address() {
    let fetcher = WebPhotoFetcher::new(public_web::Client::unrestricted(reqwest::Client::new()));

    let error = fetcher
        .download("https://127.0.0.1:1/a.jpg?signature=top-secret")
        .await
        .unwrap_err();

    assert!(matches!(error, PhotoError::Download(_)));
    assert!(!error.to_string().contains("top-secret"), "{error}");
    assert!(!format!("{error:?}").contains("top-secret"), "{error:?}");
}
