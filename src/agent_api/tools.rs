use std::sync::LazyLock;

use serde_json::{Map, Value, json};

pub(super) fn needs_sign_in(tool: &str) -> bool {
    matches!(tool, "book_stay" | "get_booking" | "list_my_bookings")
}

fn text(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn object(required: Value, properties: Value) -> Value {
    json!({ "type": "object", "properties": properties, "required": required })
}

fn with_dates(extra: Value) -> Value {
    let mut properties = Map::new();
    properties.insert("check_in".into(), text("Check-in date, YYYY-MM-DD"));
    properties.insert("check_out".into(), text("Check-out date, YYYY-MM-DD"));
    if let Value::Object(extra) = extra {
        properties.extend(extra);
    }
    Value::Object(properties)
}

fn tool(name: &str, description: &str, input_schema: Value, annotations: &Value) -> Value {
    let oauth = json!({ "type": "oauth2", "scopes": ["stays"] });
    let security_schemes = if needs_sign_in(name) {
        json!([oauth])
    } else {
        json!([{ "type": "noauth" }, oauth])
    };
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema,
        "annotations": annotations,
        "securitySchemes": security_schemes,
    })
}

pub(super) static TOOLS: LazyLock<Value> = LazyLock::new(|| {
    let read_only = json!({ "readOnlyHint": true });
    let writes =
        json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false });
    json!([
        tool(
            "search_stays",
            "Search BetterGuests stays by destination, optionally filtered by dates and party size.",
            object(
                json!(["query"]),
                with_dates(json!({
                    "query": text("Destination, e.g. 'Lisbon' or 'Austin, TX'"),
                    "guests": { "type": "integer", "minimum": 1 },
                })),
            ),
            &read_only,
        ),
        tool(
            "get_listing",
            "Get full details for one stay.",
            object(
                json!(["listing_id"]),
                json!({ "listing_id": text("Listing UUID from search_stays") }),
            ),
            &read_only,
        ),
        tool(
            "get_quote",
            "Get the exact price for a stay. Show total_cents to the guest before booking. Signed-in guests also get a confirmation_token needed by book_stay.",
            object(
                json!(["listing_id", "check_in", "check_out"]),
                with_dates(json!({ "listing_id": text("Listing UUID") })),
            ),
            &read_only,
        ),
        tool(
            "book_stay",
            "Request a booking as the signed-in guest. Only call after the guest has seen the quote and explicitly agreed. The price is locked: it fails if the total changed since the quote.",
            object(
                json!([
                    "listing_id",
                    "check_in",
                    "check_out",
                    "expected_total_cents",
                    "confirmation_token",
                    "guest_confirmed"
                ]),
                with_dates(json!({
                    "listing_id": text("Listing UUID"),
                    "expected_total_cents": { "type": "integer", "description": "total_cents from get_quote" },
                    "confirmation_token": text("confirmation_token from get_quote, unchanged"),
                    "guest_confirmed": { "type": "boolean", "description": "True only if the guest explicitly approved this exact booking and price" },
                })),
            ),
            &writes,
        ),
        tool(
            "get_booking",
            "Check the status of a booking (pending host approval, confirmed, declined, cancelled).",
            object(
                json!(["booking_id"]),
                json!({ "booking_id": text("Booking UUID") }),
            ),
            &read_only,
        ),
        tool(
            "list_my_bookings",
            "List the signed-in guest's bookings.",
            object(Value::Null, json!({})),
            &read_only,
        ),
    ])
});
