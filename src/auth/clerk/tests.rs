use super::*;

struct Fake(Option<User>);

#[async_trait]
impl UserApi for Fake {
    async fn get(&self, _: &str) -> Result<User, BoxError> {
        self.0.clone().ok_or_else(|| "clerk down".into())
    }

    async fn delete(&self, _: &str) -> Result<(), BoxError> {
        Ok(())
    }
}

fn users(user: Option<User>) -> ClerkUsers {
    ClerkUsers {
        api: Box::new(Fake(user)),
    }
}

fn user(value: serde_json::Value) -> User {
    serde_json::from_value(value).unwrap()
}

#[test]
fn a_public_name_is_the_first_name_and_last_initial() {
    let long = "a".repeat(90);
    let clipped = format!("{} J.", "a".repeat(40));
    let cases = [
        ("Maria", "Santos", "Maria S."),
        ("Maria", "santos", "Maria S."),
        ("Maria", "", "Maria"),
        ("", "Santos", "Santos"),
        ("", "", ""),
        ("  Maria ", " Santos  ", "Maria S."),
        ("Zo\u{eb}", "\u{c6}gir", "Zo\u{eb} \u{c6}."),
        ("Maria\u{202e}", "\u{2066}Santos", "Maria S."),
        ("Ma\u{200b}ria", "Santos", "Maria S."),
        ("Maria\u{7}", "Santos", "Maria S."),
        ("Zoe\u{308}", "Santos", "Zo\u{eb} S."),
        (
            "\u{645}\u{6cc}\u{200c}\u{631}\u{627}",
            "",
            "\u{645}\u{6cc}\u{200c}\u{631}\u{627}",
        ),
        ("\u{200b}", "\u{202e}", ""),
        (long.as_str(), "Jones", clipped.as_str()),
    ];
    for (first, last, want) in cases {
        assert_eq!(public_name(first, last), want, "{first:?} {last:?}");
    }
}

#[tokio::test]
async fn only_an_uploaded_https_photo_is_shown() {
    for (has_image, url, want) in [
        (true, "https://img.clerk.com/a", "https://img.clerk.com/a"),
        (false, "https://img.clerk.com/a", ""),
        (true, "http://img.clerk.com/a", ""),
    ] {
        let found = users(Some(user(serde_json::json!({
            "first_name": "Maria", "has_image": has_image, "image_url": url
        }))))
        .public_profile("user_1")
        .await
        .unwrap();
        assert_eq!(found.avatar_url, want);
    }
}

#[tokio::test]
async fn a_nameless_profile_and_a_clerk_failure_are_told_apart() {
    let nameless = users(Some(User::default())).public_profile("u").await;
    assert!(matches!(nameless, Err(ClerkError::NoDisplayName)));
    let down = users(None).public_profile("u").await;
    assert!(matches!(down, Err(ClerkError::Api(_))));
}

#[tokio::test]
async fn only_a_verified_primary_email_counts() {
    let account = |status: &str, primary: &str| {
        users(Some(user(serde_json::json!({
            "primary_email_address_id": primary,
            "email_addresses": [{"id": "one", "email_address": "a@b.com", "verification": {"status": status}}]
        }))))
    };
    assert_eq!(
        account("verified", "one")
            .verified_email("u")
            .await
            .unwrap(),
        "a@b.com"
    );
    assert!(
        account("unverified", "one")
            .verified_email("u")
            .await
            .is_err()
    );
    assert!(
        account("verified", "two")
            .verified_email("u")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn contact_details_hold_only_verified_ways_to_reach_the_guest_from_one_lookup() {
    let found = users(Some(user(serde_json::json!({
        "first_name": " Maria ",
        "last_name": "Santos",
        "primary_email_address_id": "mail",
        "email_addresses": [{"id": "mail", "email_address": "maria@example.test", "verification": {"status": "verified"}}],
        "primary_phone_number_id": "phone",
        "phone_numbers": [
            {"id": "other", "phone_number": "+15550000000", "verification": {"status": "unverified"}},
            {"id": "phone", "phone_number": "+15551234567", "verification": {"status": "verified"}}
        ]
    }))))
    .contact_details("u")
    .await
    .unwrap();
    assert_eq!(
        found,
        ContactDetails {
            first_name: "Maria".to_owned(),
            last_name: "Santos".to_owned(),
            email: "maria@example.test".to_owned(),
            phone: "+15551234567".to_owned(),
        }
    );
    assert_eq!(format!("{found:?}"), "ContactDetails([redacted])");

    let unverified = users(Some(user(serde_json::json!({
        "first_name": "Maria",
        "primary_email_address_id": "mail",
        "email_addresses": [{"id": "mail", "email_address": "maria@example.test", "verification": {"status": "unverified"}}]
    }))))
    .contact_details("u")
    .await
    .unwrap();
    assert_eq!(
        unverified,
        ContactDetails {
            first_name: "Maria".to_owned(),
            ..ContactDetails::default()
        }
    );
    assert!(matches!(
        users(None).contact_details("u").await,
        Err(ClerkError::Api(_))
    ));
}
