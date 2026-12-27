use std::fmt::Write;

use chrono::NaiveDate;

use super::service::{MailService, email_path};
use super::{
    BookingDetails, DAY_FORMAT, Digest, Kind, MISSING_GUEST_NAME, PendingEmail, STATUS_CONFIRMED,
    STATUS_REQUESTED,
};

const LONG_DAY_FORMAT: &str = "%a, %b %-d";
const EMAIL_LOGO_PATH: &str = "/email/stamp.png";
const EMAIL_LEATHER_PATH: &str = "/email/leather.jpg";
const MAPS_SEARCH_URL: &str = "https://www.google.com/maps/search/?api=1&query=";
const PICKS_SUBJECT: &str = "Personalized picks for your next trip";
const PICKS_HEADLINE: &str = "Trip ideas just for you";
const PICKS_PER_ROW: usize = 2;
const BROWSE_PATH: &str = "/map";
const UNSAFE_URL: &str = "#ZgotmplZ";

#[derive(Default)]
pub(super) struct Letter {
    pub(super) subject: String,
    headline: String,
    intro: String,
    home_url: String,
    logo_url: String,
    leather_url: String,
    trip: Option<Trip>,
    primary: Link,
    secondary: Link,
    facts: Vec<Fact>,
    steps_title: &'static str,
    steps: Vec<Step>,
    cards: Vec<Card>,
    postal_address: Vec<&'static str>,
    unsubscribe_url: String,
}

struct Card {
    photo_url: String,
    title: String,
    place: String,
    price: String,
    url: String,
}

struct Trip {
    photo_url: String,
    title: String,
    subtitle: String,
    check_in: Moment,
    check_out: Moment,
}

struct Moment {
    day: String,
    time: String,
}

#[derive(Default)]
struct Link {
    label: String,
    url: String,
}

struct Fact {
    label: &'static str,
    value: String,
    link: Link,
}

struct Step {
    title: &'static str,
    body: &'static str,
}

fn escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\0' => escaped.push('\u{FFFD}'),
            '"' => escaped.push_str("&#34;"),
            '&' => escaped.push_str("&amp;"),
            '\'' => escaped.push_str("&#39;"),
            '+' => escaped.push_str("&#43;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn address_attribute(value: &str) -> String {
    let safe_scheme = value.split_once(':').is_none_or(|(scheme, _)| {
        scheme.contains('/')
            || ["http", "https", "mailto"]
                .iter()
                .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
    });
    if !safe_scheme {
        return UNSAFE_URL.to_owned();
    }
    let bytes = value.as_bytes();
    let mut normalized = String::with_capacity(value.len());
    for (index, &byte) in bytes.iter().enumerate() {
        let escaped_already = byte == b'%'
            && bytes
                .get(index + 1..index + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit));
        if byte.is_ascii_alphanumeric() || b"!#$&*+,/:;=?@[]-._~".contains(&byte) || escaped_already
        {
            normalized.push(char::from(byte));
        } else {
            let _ = write!(normalized, "%{byte:02x}");
        }
    }
    escape(&normalized)
}

fn query_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            escaped.push(char::from(byte));
        } else if byte == b' ' {
            escaped.push('+');
        } else {
            let _ = write!(escaped, "%{byte:02X}");
        }
    }
    escaped
}

pub(super) fn render_letter(content: &Letter) -> String {
    let mut page = String::new();
    write_head(&mut page, content);
    if let Some(trip) = &content.trip {
        write_trip(&mut page, trip);
    }
    page.push_str("\n\n");
    if !content.cards.is_empty() {
        write_picks(&mut page, content);
        write_footer(&mut page, content);
        return page;
    }
    write_buttons(&mut page, content);
    for fact in &content.facts {
        write_fact(&mut page, fact);
    }
    page.push_str("\n\n");
    if !content.steps.is_empty() {
        write_steps(&mut page, content);
    }
    write_footer(&mut page, content);
    page
}

fn write_head(page: &mut String, content: &Letter) {
    let subject = escape(&content.subject);
    let intro = escape(&content.intro);
    let home = address_attribute(&content.home_url);
    let logo = address_attribute(&content.logo_url);
    let headline = escape(&content.headline);
    let align = if content.cards.is_empty() {
        "left"
    } else {
        "center"
    };
    let _ = write!(
        page,
        r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light">
<title>{subject}</title>
</head>
<body style="margin:0;padding:0;background:#ffffff;color:#1f1b16;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,Helvetica,Arial,sans-serif;-webkit-text-size-adjust:100%;">
<div style="display:none;max-height:0;overflow:hidden;opacity:0;">{intro}</div>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="background:#ffffff;">
<tr><td align="center" style="padding:32px 20px;">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="max-width:560px;text-align:left;">

<tr><td align="{align}" style="padding-bottom:28px;">
<a href="{home}" style="text-decoration:none;color:#ea580c;font-size:22px;font-weight:700;letter-spacing:-0.04em;">
<img src="{logo}" width="30" height="30" alt="" style="vertical-align:middle;border:0;margin-right:8px;"><span style="vertical-align:middle;">better-guests</span></a>
</td></tr>

<tr><td align="{align}">
<h1 style="margin:0;font-size:30px;line-height:1.2;font-weight:700;letter-spacing:-0.02em;">{headline}</h1>
"##
    );
    if !content.intro.is_empty() {
        let _ = write!(
            page,
            r##"<p style="margin:12px 0 0;font-size:16px;line-height:1.5;color:#5e574d;">{intro}</p>"##
        );
    }
    page.push_str("\n</td></tr>\n\n");
}

fn write_trip(page: &mut String, trip: &Trip) {
    let title = escape(&trip.title);
    page.push('\n');
    if !trip.photo_url.is_empty() {
        let photo = address_attribute(&trip.photo_url);
        let _ = write!(
            page,
            r##"<tr><td style="padding-top:24px;"><div role="img" aria-label="Photo of {title}" style="height:320px;border-radius:16px;background-color:#f2ede4;background-image:url('{photo}');background-size:cover;background-position:center;"></div></td></tr>"##
        );
    }
    let _ = write!(
        page,
        r##"
<tr><td style="padding:20px 0;border-bottom:1px solid #e8e4dd;">
<div style="font-size:19px;line-height:1.35;font-weight:600;">{title}</div>
"##
    );
    if !trip.subtitle.is_empty() {
        let _ = write!(
            page,
            r##"<div style="margin-top:4px;font-size:14px;line-height:1.5;color:#5e574d;">{}</div>"##,
            escape(&trip.subtitle)
        );
    }
    let check_in_day = escape(&trip.check_in.day);
    let check_in_time = escape(&trip.check_in.time);
    let check_out_day = escape(&trip.check_out.day);
    let check_out_time = escape(&trip.check_out.time);
    let _ = write!(
        page,
        r##"
</td></tr>
<tr><td style="padding:20px 0;border-bottom:1px solid #e8e4dd;">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0"><tr>
<td width="50%" valign="top" style="padding-right:12px;border-right:1px solid #e8e4dd;">
<div style="font-size:13px;color:#736b5f;">Check-in</div>
<div style="margin-top:4px;font-size:18px;font-weight:600;">{check_in_day}</div>
<div style="margin-top:2px;font-size:14px;color:#5e574d;">After {check_in_time}</div>
</td>
<td width="50%" valign="top" align="right" style="padding-left:12px;">
<div style="font-size:13px;color:#736b5f;">Checkout</div>
<div style="margin-top:4px;font-size:18px;font-weight:600;">{check_out_day}</div>
<div style="margin-top:2px;font-size:14px;color:#5e574d;">By {check_out_time}</div>
</td>
</tr></table>
</td></tr>
"##
    );
}

fn write_picks(page: &mut String, content: &Letter) {
    write_buttons(page, content);
    for (place, cards) in by_place(&content.cards) {
        write_section(page, place, &cards);
    }
    let _ = write!(
        page,
        r##"
<tr><td align="center" style="padding-top:28px;">
<a href="{}" style="display:inline-block;padding:13px 28px;border:1px solid #1f1b16;border-radius:999px;font-size:15px;font-weight:600;color:#1f1b16;text-decoration:none;">Show more</a>
</td></tr>
"##,
        address_attribute(&content.primary.url)
    );
}

fn by_place(cards: &[Card]) -> Vec<(&str, Vec<&Card>)> {
    let mut sections: Vec<(&str, Vec<&Card>)> = Vec::new();
    for card in cards {
        match sections.iter_mut().find(|(place, _)| *place == card.place) {
            Some((_, grouped)) => grouped.push(card),
            None => sections.push((&card.place, vec![card])),
        }
    }
    sections
}

fn write_section(page: &mut String, place: &str, cards: &[&Card]) {
    let heading = if place.is_empty() {
        "Picked for you".to_owned()
    } else {
        format!("Stays in {place}")
    };
    let _ = write!(
        page,
        r##"
<tr><td style="padding-top:36px;">
<h2 style="margin:0;font-size:13px;line-height:1.4;font-weight:700;letter-spacing:0.08em;text-transform:uppercase;">{}</h2>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="table-layout:fixed;">
"##,
        escape(&heading)
    );
    for row in cards.chunks(PICKS_PER_ROW) {
        page.push_str("<tr>\n");
        for column in 0..PICKS_PER_ROW {
            let padding = if column == 0 {
                "16px 6px 0 0"
            } else {
                "16px 0 0 6px"
            };
            let _ = write!(
                page,
                r##"<td width="50%" valign="top" style="padding:{padding};">"##
            );
            if let Some(card) = row.get(column) {
                write_card(page, card);
            }
            page.push_str("</td>\n");
        }
        page.push_str("</tr>\n");
    }
    page.push_str("</table>\n</td></tr>\n");
}

fn write_card(page: &mut String, card: &Card) {
    let url = address_attribute(&card.url);
    let title = escape(&card.title);
    let _ = write!(
        page,
        r##"<a href="{url}" style="display:block;color:#1f1b16;text-decoration:none;">"##
    );
    let photo = if card.photo_url.is_empty() {
        String::new()
    } else {
        format!(
            "background-image:url('{}');background-size:cover;background-position:center;",
            address_attribute(&card.photo_url)
        )
    };
    let _ = write!(
        page,
        r##"
<div role="img" aria-label="Photo of {title}" style="height:180px;border-radius:12px;background-color:#f2ede4;{photo}"></div>
<div style="margin-top:10px;font-size:14px;line-height:1.35;font-weight:600;">{title}</div>
"##
    );
    if !card.price.is_empty() {
        let _ = write!(
            page,
            r##"<div style="margin-top:4px;font-size:14px;font-weight:600;">{}</div>"##,
            escape(&card.price)
        );
    }
    page.push_str("\n</a>");
}

fn write_buttons(page: &mut String, content: &Letter) {
    let leather = address_attribute(&content.leather_url);
    let url = address_attribute(&content.primary.url);
    let label = escape(&content.primary.label);
    let _ = write!(
        page,
        r##"

<tr><td style="padding-top:24px;">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0">
<tr><td align="center" bgcolor="#ea580c" style="padding:4px;border-radius:999px;background-color:#ea580c;background-image:url('{leather}');background-size:cover;background-position:center;">
<a href="{url}" style="display:block;padding:14px 24px;border:1px dashed #fcd9bf;border-radius:999px;font-size:16px;font-weight:600;color:#ffffff;text-decoration:none;">{label}</a>
</td></tr>
</table>
"##
    );
    if !content.secondary.url.is_empty() {
        let url = address_attribute(&content.secondary.url);
        let label = escape(&content.secondary.label);
        let _ = write!(
            page,
            r##"
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="margin-top:12px;">
<tr><td align="center" style="border:1px solid #d9d1c4;border-radius:999px;">
<a href="{url}" style="display:block;padding:15px 24px;font-size:16px;font-weight:600;color:#1f1b16;text-decoration:none;">{label}</a>
</td></tr>
</table>
"##
        );
    }
    page.push_str("\n</td></tr>\n\n");
}

fn write_fact(page: &mut String, fact: &Fact) {
    let _ = write!(
        page,
        r##"
<tr><td style="padding:20px 0;border-bottom:1px solid #e8e4dd;">
<div style="font-size:13px;color:#736b5f;">{}</div>
<div style="margin-top:4px;font-size:16px;line-height:1.5;">{}</div>
"##,
        escape(fact.label),
        escape(&fact.value)
    );
    if !fact.link.url.is_empty() {
        let _ = write!(
            page,
            r##"<div style="margin-top:8px;font-size:15px;"><a href="{}" style="color:#1f1b16;font-weight:600;text-decoration:underline;">{}</a></div>"##,
            address_attribute(&fact.link.url),
            escape(&fact.link.label)
        );
    }
    page.push_str("\n</td></tr>\n");
}

fn write_steps(page: &mut String, content: &Letter) {
    let _ = write!(
        page,
        r##"
<tr><td style="padding-top:24px;">
<div style="font-size:19px;font-weight:600;">{}</div>
"##,
        escape(content.steps_title)
    );
    for step in &content.steps {
        let _ = write!(
            page,
            r##"<div style="margin-top:16px;">
<div style="font-size:15px;font-weight:600;">{}</div>
<div style="margin-top:2px;font-size:15px;line-height:1.5;color:#5e574d;">{}</div>
</div>"##,
            escape(step.title),
            escape(step.body)
        );
    }
    page.push_str("\n</td></tr>\n");
}

fn write_footer(page: &mut String, content: &Letter) {
    let _ = write!(
        page,
        r##"

<tr><td style="padding-top:32px;">
<div style="border-top:1px solid #e8e4dd;padding-top:20px;font-size:12px;line-height:1.6;color:#736b5f;">
Sent by <a href="{}" style="color:#736b5f;">Better Guests</a>
"##,
        address_attribute(&content.home_url)
    );
    if !content.unsubscribe_url.is_empty() {
        let _ = write!(
            page,
            r##"<br><a href="{}" style="color:#736b5f;">Stop these emails</a>"##,
            address_attribute(&content.unsubscribe_url)
        );
    }
    page.push('\n');
    if !content.postal_address.is_empty() {
        page.push_str(r##"<div style="margin-top:12px;">"##);
        for line in &content.postal_address {
            page.push_str(&escape(line));
            page.push_str("<br>");
        }
        page.push_str("</div>");
    }
    page.push_str("\n</div>\n</td></tr>\n\n</table>\n</td></tr>\n</table>\n</body>\n</html>\n");
}

fn button_label(item: &PendingEmail) -> &'static str {
    if item.for_team {
        return "Open admin";
    }
    match item.kind.as_str() {
        "booking_requested" => "Review request",
        "new_message" => "Reply",
        "review_invite" => "Write a review",
        "id_expiring" | "identity_in_review" | "native_id_result" => "Check your ID",
        "native_id_review" => "Review ID checks",
        "listing_paused" | "listing_unpaused" => "Open hosting",
        "arrival_ready" => "See check-in details",
        "arrival_guide_needed" => "Add check-in details",
        "check_out_reminder" => "See checkout steps",
        "review_published" => "Read the review",
        "payout_sent" | "payout_setup_needed" | "payout_on_hold" => "Open your payments",
        "site_booking_question" => "Answer",
        _ => "View booking",
    }
}

fn join_filled(separator: &str, parts: &[&str]) -> String {
    parts
        .iter()
        .copied()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(separator)
}

fn place(booking: &BookingDetails) -> String {
    let location = join_filled(", ", &[&booking.city, &booking.region]);
    let person = if !booking.is_host && !booking.host_name.is_empty() {
        format!("Hosted by {}", booking.host_name)
    } else if booking.is_host && !booking.guest_name.is_empty() {
        format!("Guest: {}", booking.guest_name)
    } else {
        String::new()
    };
    join_filled(" · ", &[&location, &person])
}

fn long_day(date: NaiveDate) -> String {
    date.format(LONG_DAY_FORMAT).to_string()
}

pub(super) fn clock_label(time_of_day: &str) -> String {
    parsed_clock(time_of_day).map_or_else(
        || time_of_day.to_owned(),
        |(hour, minute)| {
            let half = if hour < 12 { "AM" } else { "PM" };
            let on_the_dial = match hour % 12 {
                0 => 12,
                other => other,
            };
            format!("{on_the_dial}:{minute:02} {half}")
        },
    )
}

fn parsed_clock(value: &str) -> Option<(u32, u32)> {
    let (hour, minute) = value.split_once(':')?;
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if !(1..=2).contains(&hour.len()) || minute.len() != 2 || !digits(hour) || !digits(minute) {
        return None;
    }
    let hour: u32 = hour.parse().ok()?;
    let minute: u32 = minute.parse().ok()?;
    (hour < 24 && minute < 60).then_some((hour, minute))
}

fn dollars(cents: i32) -> String {
    format!("${}.{:02}", cents / 100, cents % 100)
}

fn welcome(content: &mut Letter, booking: &BookingDetails) {
    if booking.is_host {
        let guest = if booking.guest_name.is_empty() {
            MISSING_GUEST_NAME
        } else {
            &booking.guest_name
        };
        content.headline = format!(
            "New booking confirmed! {guest} arrives {}.",
            booking.starts_on.format(DAY_FORMAT)
        );
        content.intro =
            format!("Send a message to welcome {guest} or to confirm check-in details.");
        content.steps_title = "Get ready for the arrival";
        content.steps = vec![
            Step {
                title: "Share check-in details",
                body: "Make sure your guest knows how to find the place and get in.",
            },
            Step {
                title: "Tidy up",
                body: "Clean the shared spaces and set out fresh linens and towels.",
            },
        ];
        return;
    }
    content.headline = "Your reservation is confirmed".to_owned();
    if !booking.city.is_empty() {
        content.intro = format!("You're going to {}.", booking.city);
    }
    add_address(content, booking);
    content.steps_title = "Know what to expect";
    content.steps = vec![
        Step {
            title: "Check-in details",
            body: "Entry instructions show on your trip page 48 hours before check-in.",
        },
        Step {
            title: "House rules",
            body: "Read the house rules on your trip page before you arrive.",
        },
    ];
}

fn add_address(content: &mut Letter, booking: &BookingDetails) {
    if booking.address_line1.is_empty() {
        return;
    }
    let region = join_filled(" ", &[&booking.region, &booking.postal_code]);
    let address = join_filled(
        ", ",
        &[
            &booking.address_line1,
            &booking.address_line2,
            &booking.city,
            &region,
        ],
    );
    let url = format!("{MAPS_SEARCH_URL}{}", query_escape(&address));
    content.facts.push(Fact {
        label: "Address",
        value: address,
        link: Link {
            label: "Get directions".to_owned(),
            url,
        },
    });
}

impl MailService {
    pub(super) fn letter_for(
        &self,
        item: &PendingEmail,
        booking: Option<&BookingDetails>,
        unsubscribe_url: String,
    ) -> Letter {
        let mut content = Letter {
            subject: item.title.clone(),
            headline: item.title.clone(),
            intro: item.body.clone(),
            home_url: self.web_url.clone(),
            logo_url: format!("{}{EMAIL_LOGO_PATH}", self.web_url),
            leather_url: format!("{}{EMAIL_LEATHER_PATH}", self.web_url),
            primary: Link {
                label: button_label(item).to_owned(),
                url: format!("{}{}", self.web_url, email_path(item)),
            },
            unsubscribe_url,
            ..Letter::default()
        };
        let Some(booking) = booking else {
            return content;
        };
        content.trip = Some(self.trip_for(booking));
        if booking.status != STATUS_CONFIRMED && booking.status != STATUS_REQUESTED {
            return content;
        }
        content.secondary = self.message_link(booking);
        if item.kind == Kind::ARRIVAL_READY && !booking.is_host {
            add_address(&mut content, booking);
        }
        if item.kind == Kind::BOOKING_CONFIRMED && booking.status == STATUS_CONFIRMED {
            welcome(&mut content, booking);
        }
        content
    }

    fn cover_url(&self, listing_id: uuid::Uuid) -> String {
        format!("{}/api/v1/listings/{listing_id}/cover", self.api_url)
    }

    fn trip_for(&self, booking: &BookingDetails) -> Trip {
        let photo_url = if booking.has_photo && !self.api_url.is_empty() {
            self.cover_url(booking.listing_id)
        } else {
            String::new()
        };
        Trip {
            photo_url,
            title: booking.listing_title.clone(),
            subtitle: place(booking),
            check_in: Moment {
                day: long_day(booking.starts_on),
                time: clock_label(&booking.check_in_time),
            },
            check_out: Moment {
                day: long_day(booking.ends_on),
                time: clock_label(&booking.check_out_time),
            },
        }
    }

    fn message_link(&self, booking: &BookingDetails) -> Link {
        if booking.conversation_id.is_nil() {
            return Link::default();
        }
        let (name, prefix) = if booking.is_host {
            (&booking.guest_name, "/hosting/messages/")
        } else {
            (&booking.host_name, "/messages/")
        };
        let name = if name.is_empty() { "them" } else { name };
        Link {
            label: format!("Message {name}"),
            url: format!("{}{prefix}{}", self.web_url, booking.conversation_id),
        }
    }

    pub(super) fn picks_letter(&self, digest: &Digest, unsubscribe_url: String) -> Letter {
        let cards = digest
            .picks
            .iter()
            .map(|pick| Card {
                title: pick.title.clone(),
                place: join_filled(", ", &[&pick.city, &pick.region]),
                url: format!("{}/stays/{}", self.web_url, pick.listing_id),
                price: if pick.currency.eq_ignore_ascii_case("usd") {
                    format!("{} a night", dollars(pick.nightly_cents))
                } else {
                    String::new()
                },
                photo_url: if pick.has_photo {
                    self.cover_url(pick.listing_id)
                } else {
                    String::new()
                },
            })
            .collect();
        Letter {
            subject: PICKS_SUBJECT.to_owned(),
            headline: PICKS_HEADLINE.to_owned(),
            intro: "Stays picked from places you searched for or looked at lately.".to_owned(),
            home_url: self.web_url.clone(),
            logo_url: format!("{}{EMAIL_LOGO_PATH}", self.web_url),
            leather_url: format!("{}{EMAIL_LEATHER_PATH}", self.web_url),
            primary: Link {
                label: "Start exploring".to_owned(),
                url: format!("{}{BROWSE_PATH}", self.web_url),
            },
            postal_address: vec![
                "Better Guests, LLC",
                "9039 Cross Park Dr. 30086",
                "Knoxville, TN 37923",
            ],
            unsubscribe_url,
            cards,
            ..Letter::default()
        }
    }
}

pub(super) fn picks_text(content: &Letter) -> String {
    let mut lines = vec![content.intro.clone()];
    lines.extend(content.cards.iter().map(|card| {
        format!(
            "{}\n{}",
            join_filled(" · ", &[&card.title, &card.place, &card.price]),
            card.url
        )
    }));
    lines.push(format!("Stop these emails: {}", content.unsubscribe_url));
    lines.push(content.postal_address.join("\n"));
    lines.join("\n\n")
}
