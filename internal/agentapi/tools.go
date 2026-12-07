package agentapi

type schema = map[string]any

func obj(required []string, props schema) schema {
	if required == nil {
		required = []string{}
	}
	return schema{"type": "object", "properties": props, "required": required}
}

func str(desc string) schema { return schema{"type": "string", "description": desc} }

var (
	dates = schema{
		"check_in":  str("Check-in date, YYYY-MM-DD"),
		"check_out": str("Check-out date, YYYY-MM-DD"),
	}
)

func readOnly(title string) schema {
	return schema{"title": title, "readOnlyHint": true}
}

func writes(title string) schema {
	return schema{"title": title, "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false}
}

func with(base schema, extra schema) schema {
	out := schema{}
	for k, v := range base {
		out[k] = v
	}
	for k, v := range extra {
		out[k] = v
	}
	return out
}

var tools = []schema{
	{
		"name":        "search_stays",
		"description": "Search BetterGuests stays by destination, optionally filtered by dates and party size.",
		"inputSchema": obj([]string{"query"}, with(dates, schema{
			"query":  str("Destination, e.g. 'Lisbon' or 'Austin, TX'"),
			"guests": schema{"type": "integer", "minimum": 1},
		})),
		"annotations": readOnly("Search stays"),
	},
	{
		"name":        "get_listing",
		"description": "Get full details for one stay.",
		"inputSchema": obj([]string{"listing_id"}, schema{"listing_id": str("Listing UUID from search_stays")}),
		"annotations": readOnly("Stay details"),
	},
	{
		"name":        "get_quote",
		"description": "Get the exact price for a stay. Show total_cents to the guest before booking. Signed-in guests also get a confirmation_token needed by book_stay.",
		"inputSchema": obj([]string{"listing_id", "check_in", "check_out"}, with(dates, schema{"listing_id": str("Listing UUID")})),
		"annotations": readOnly("Price a stay"),
	},
	{
		"name":        "book_stay",
		"description": "Request a booking as the signed-in guest. Only call after the guest has seen the quote and explicitly agreed. The price is locked: it fails if the total changed since the quote.",
		"inputSchema": obj([]string{"listing_id", "check_in", "check_out", "expected_total_cents", "confirmation_token", "guest_confirmed"}, with(dates, schema{
			"listing_id":           str("Listing UUID"),
			"expected_total_cents": schema{"type": "integer", "description": "total_cents from get_quote"},
			"confirmation_token":   str("confirmation_token from get_quote, unchanged"),
			"guest_confirmed":      schema{"type": "boolean", "description": "True only if the guest explicitly approved this exact booking and price"},
		})),
		"annotations": writes("Request a booking"),
	},
	{
		"name":        "get_booking",
		"description": "Check the status of a booking (pending host approval, confirmed, declined, cancelled).",
		"inputSchema": obj([]string{"booking_id"}, schema{"booking_id": str("Booking UUID")}),
		"annotations": readOnly("Booking status"),
	},
	{
		"name":        "list_my_bookings",
		"description": "List the signed-in guest's bookings.",
		"inputSchema": obj(nil, schema{}),
		"annotations": readOnly("My bookings"),
	},
}

var (
	publicOrSignedIn = []schema{{"type": "noauth"}, {"type": "oauth2", "scopes": []string{"stays"}}}
	signedInOnly     = []schema{{"type": "oauth2", "scopes": []string{"stays"}}}
)

func init() {
	for _, tool := range tools {
		tool["title"] = tool["annotations"].(schema)["title"]
		if needsSignIn(tool["name"].(string)) {
			tool["securitySchemes"] = signedInOnly
		} else {
			tool["securitySchemes"] = publicOrSignedIn
		}
	}
}
