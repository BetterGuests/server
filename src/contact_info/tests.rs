use super::*;

#[test]
fn contact_details_are_found_in_a_message() {
    let cases = [
        ("Call me at 865-555-1234", true),
        ("(865) 555 1234", true),
        ("8655551234", true),
        ("+44 20 7946 0958", true),
        ("555-1234", true),
        ("8 6 5 5 5 5 1 2 3 4", true),
        ("eight six five five five five one two three four", true),
        ("eightsixfive five five five 1234", true),
        ("865 five five five one two three four", true),
        ("865-555-o123", true),
        ("865 dash 555 dash 1234", true),
        ("８６５５５５１２３４", true),
        ("865\u{200b}555\u{200b}1234", true),
        (
            "8\u{fe0f}\u{20e3}6\u{fe0f}\u{20e3}5\u{fe0f}\u{20e3}5\u{fe0f}\u{20e3}5\u{fe0f}\u{20e3}5\u{fe0f}\u{20e3}1\u{fe0f}\u{20e3}2\u{fe0f}\u{20e3}3\u{fe0f}\u{20e3}4\u{fe0f}\u{20e3}",
            true,
        ),
        ("email me jane.doe@example.com", true),
        ("jane (at) example (dot) com", true),
        ("jane at gmail", true),
        ("book direct at www.mycabin.com", true),
        ("mycabin dot com", true),
        ("see smokyrentals.net", true),
        ("wa.me/8655551", true),
        ("Venmo me instead", true),
        ("v e n m o", true),
        ("send it to $janedoe", true),
        ("find me @smoky.cabins", true),
        ("add me on WhatsApp", true),
        ("find me on Discord", true),
        ("my ig is smoky", true),
        ("jane@outlook", true),
        ("outlook me", true),
        ("see mycabin.us", true),
        ("48982622727", true),
        ("480-826-2272", true),
        ("Call me when you arrive", false),
        ("The doorbell chime is loud", false),
        ("I'm also on Airbnb", true),
        ("cheaper over Zelle", true),
        ("Check-in is 4:00 PM and checkout is 11:00 AM", false),
        ("We're free 2026-11-30 to 2026-12-04", false),
        ("Dates 11/30/2026 - 12/04/2026 work", false),
        ("11/30 - 12/04 works", false),
        ("The door code is 4821#", false),
        ("Parking is for 2 cars, 3 beds and 2 baths", false),
        ("It is 1234 Maple Street, Knoxville 37922", false),
        ("The total is $1,250.00 for 4 nights", false),
        ("The cabin is 800-1000 square feet", false),
        ("One or two guests is fine", false),
        ("The cell signal is great. Me too", false),
        ("Instant coffee is in the cupboard", false),
        ("We have an Insta Pot and an insta-hot tap", false),
        ("message me on insta", true),
        ("Elevation 2,000 - 3,000 feet, open 24/7, 2.5 baths", false),
        (
            "Take exit 407 off I-40, then drive 12 miles on Highway 66",
            false,
        ),
        ("Meet @ 3pm", false),
        ("Your trip is at https://better-guests.com/trips", false),
    ];
    for (text, want) in cases {
        assert_eq!(found(text), want, "{text:?}");
    }
}

#[test]
fn a_half_typed_number_is_hidden() {
    let cases = [
        ("call me on 865-55", true),
        ("1234", true),
        ("jane@", true),
        ("The code is 4821", false),
        ("See you Friday", false),
    ];
    for (text, want) in cases {
        assert_eq!(leaks_while_typing(text), want, "{text:?}");
    }
}

#[test]
fn people_called_zelle_keep_their_name() {
    let cases = [
        ("Zelle R.", false),
        ("Maria S.", false),
        ("Zelle 865-555-1234", true),
        ("@smokycabins", true),
        ("mycabin.com", true),
    ];
    for (text, want) in cases {
        assert_eq!(found_in_name(text), want, "{text:?}");
    }
}

#[test]
fn a_number_split_over_messages_is_caught() {
    let cases: [(&str, &[&str], &str, bool); 6] = [
        ("three pieces", &["555", "865"], "1234", true),
        (
            "starts at the end of a sentence",
            &["555", "my number is 865"],
            "1234",
            true,
        ),
        (
            "spelled pieces",
            &["five five five", "eight six five"],
            "one two three four",
            true,
        ),
        ("short answers", &["Sounds good"], "4821", false),
        ("latest has words", &["555", "865"], "see you at 4", false),
        (
            "older pieces behind a sentence are left alone",
            &["See you soon", "8655"],
            "1234",
            false,
        ),
    ];
    for (name, earlier, latest, want) in cases {
        assert_eq!(found_across(earlier, latest), want, "{name}");
    }
}
