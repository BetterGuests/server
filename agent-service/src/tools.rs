use serde::Deserialize;
use serde_json::{Value, json};

pub fn definitions() -> Value {
    serde_json::from_str(include_str!("tools.json")).expect("tools.json is valid JSON")
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Arguments {
    pub query: Option<String>,
    pub listing_id: Option<String>,
    pub booking_id: Option<String>,
    pub check_in: Option<String>,
    pub check_out: Option<String>,
    pub guests: Option<i64>,
    pub expected_total_cents: Option<i64>,
    pub guest_confirmed: Option<bool>,
    pub confirmation_token: Option<String>,
}

pub struct ApiRequest {
    pub post: bool,
    pub path: String,
    pub query: Vec<(&'static str, String)>,
    pub body: Option<Value>,
}

pub fn needs_sign_in(tool: &str) -> bool {
    matches!(tool, "book_stay" | "get_booking" | "list_my_bookings")
}

fn text(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or("")
}

fn is_id(value: &str) -> bool {
    value.len() == 36 && value.chars().all(|c| c == '-' || c.is_ascii_hexdigit())
}

fn get(path: String, query: Vec<(&'static str, String)>) -> ApiRequest {
    ApiRequest {
        post: false,
        path,
        query,
        body: None,
    }
}

pub fn route(tool: &str, arguments: &Arguments) -> Result<ApiRequest, &'static str> {
    let listing = text(&arguments.listing_id);
    let check_in = text(&arguments.check_in);
    let check_out = text(&arguments.check_out);
    let has_dates = !check_in.is_empty() && !check_out.is_empty();
    match tool {
        "search_stays" => {
            let mut query = vec![("q", text(&arguments.query).to_owned())];
            for (name, value) in [("check_in", check_in), ("check_out", check_out)] {
                if !value.is_empty() {
                    query.push((name, value.to_owned()));
                }
            }
            if let Some(guests) = arguments.guests.filter(|guests| *guests > 0) {
                query.push(("guests", guests.to_string()));
            }
            Ok(get("/api/v1/listings/search".into(), query))
        }
        "get_listing" if is_id(listing) => {
            Ok(get(format!("/api/v1/listings/{listing}"), Vec::new()))
        }
        "get_listing" => Err("listing_id is required"),
        "get_quote" if is_id(listing) && has_dates => Ok(get(
            format!("/api/v1/listings/{listing}/quote"),
            vec![
                ("starts_on", check_in.to_owned()),
                ("ends_on", check_out.to_owned()),
            ],
        )),
        "get_quote" => Err("listing_id, check_in and check_out are required"),
        "book_stay" => match arguments.expected_total_cents {
            Some(total) if is_id(listing) && has_dates => Ok(ApiRequest {
                post: true,
                path: "/api/v1/bookings".into(),
                query: Vec::new(),
                body: Some(json!({
                    "listing_id": listing,
                    "starts_on": check_in,
                    "ends_on": check_out,
                    "expected_total_cents": total,
                })),
            }),
            _ => Err(
                "listing_id, check_in, check_out and expected_total_cents (from get_quote total_cents) are required",
            ),
        },
        "get_booking" => {
            let booking = text(&arguments.booking_id);
            if is_id(booking) {
                Ok(get(format!("/api/v1/bookings/{booking}"), Vec::new()))
            } else {
                Err("booking_id is required")
            }
        }
        "list_my_bookings" => Ok(get("/api/v1/bookings".into(), Vec::new())),
        _ => Err("unknown tool"),
    }
}
