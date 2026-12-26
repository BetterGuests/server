use url::{Host, Url};

const MAX_LINK_LENGTH: usize = 2000;

pub(super) fn booking_link(address: &str) -> Option<String> {
    let address = address.trim();
    let link = if address.contains("://") {
        Url::parse(address)
    } else {
        Url::parse(&format!("https://{address}"))
    }
    .ok()?;
    let on_public_site = matches!(
        link.host(),
        Some(Host::Domain(domain)) if domain.trim_end_matches('.').contains('.')
    );
    let usable = link.scheme() == "https"
        && on_public_site
        && link.username().is_empty()
        && link.password().is_none()
        && link.port().is_none()
        && link.as_str().len() <= MAX_LINK_LENGTH;
    usable.then(|| link.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_booking_page_is_kept_with_everything_after_the_address() {
        for (pasted, kept) in [
            (
                " https://acme.guestybookings.com/en/properties/12?minOccupancy=2 ",
                "https://acme.guestybookings.com/en/properties/12?minOccupancy=2",
            ),
            ("www.beachwalk.com/book", "https://www.beachwalk.com/book"),
            ("https://beachwalk.com", "https://beachwalk.com/"),
        ] {
            assert_eq!(booking_link(pasted).as_deref(), Some(kept), "{pasted}");
        }
    }

    #[test]
    fn anything_that_is_not_a_public_secure_page_is_refused() {
        let too_long = format!("https://beachwalk.com/{}", "a".repeat(MAX_LINK_LENGTH));
        for pasted in [
            "",
            "   ",
            "my booking page",
            "beachwalk",
            "http://beachwalk.com/book",
            "javascript://beachwalk.com/%0aalert(1)",
            "javascript:alert(1)",
            "https://localhost/book",
            "https://127.0.0.1/book",
            "https://[::1]/book",
            "https://beachwalk.com:8443/book",
            "https://beachwalk.com@evil.example/book",
            "https://user:secret@beachwalk.com/book",
            too_long.as_str(),
        ] {
            assert_eq!(booking_link(pasted), None, "{pasted}");
        }
    }
}
