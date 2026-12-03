# Destination search

`GET /api/v1/listings/search` is the one place that decides which listings a
search shows. Web, iOS and Android send what the guest typed and show what
comes back.

## Request

| Parameter | Meaning |
| --- | --- |
| `q` | What the guest typed: a town, state, park, region or a misspelling of one. |
| `bbox` | `west,south,east,north`. "Search this area". Replaces the area of `q`. |
| `guests` | 1 to 50. Homes with fewer beds for guests are counted, not shown. |
| `check_in`, `check_out` | `YYYY-MM-DD`, both or neither. Uses `app.listing_booked_dates`, the same holds and calendar blocks the booking calendar uses. |

## Response

```json
{
  "status": "ok",
  "destination": {"id": "great-smoky-mountains", "kind": "national_park", "bounds": {}, "area": {}, "center": {}},
  "listings": [],
  "counts": {"in_area": 4, "fit_guests": 4, "matching": 3},
  "suggestions": []
}
```

`status` is one of `ok`, `no_listings_in_area`, `too_many_guests`,
`unavailable_for_dates`, `unknown_destination` (with `suggestions`) or
`geocoder_unavailable`. Clients show a different message for each.
`bounds` frames the map; `area` is what listings must fall inside.

## How text becomes a place (`internal/destinations`)

1. **Catalog** (`catalog.json`): regions and parks a geocoder gets wrong, with
   their OpenStreetMap boundary box, aliases and a gateway margin. The Smokies
   entry adds 20 km so Gatlinburg, Pigeon Forge, Sevierville and Cosby count.
   Add a place by adding an entry; no code.
2. **States**: matched on the listing's own `region`, not a box.
3. **Towns with homes**: the listing's `city`, plus 25 km for nearby towns.
4. **Typos**: one wrong letter in names of 5 to 8 letters, two from 9; none
   for shorter names, so "zoin" is not guessed.
5. **Geocoder** (Geoapify, `GEOAPIFY_API_KEY`): anything else. Only towns,
   neighbourhoods, counties, postcodes and states count. Streets, buildings
   and businesses never do. Answers are cached for 24 hours.

`GET /api/v1/destinations/suggest?q=` serves autocomplete from steps 1 to 4
only, so typing never calls the geocoder. `GET /api/v1/destinations/resolve`
returns the place alone.

## Why

Searching "Smokey Mountains" showed no homes. The website asked a public
geocoder, whose first answer was "Smokey Mountains Street", a residential
street near Durham, NC. It flew the map there and listed the homes in view:
none. "The Smokies" went to a wood in Scotland. Four live homes are in the
Smokies.

## Limits

- Areas are boxes, not exact polygons. A box can include a little land outside
  a park's boundary; the margin is deliberate for gateway towns.
- The catalog holds 10 reviewed places. Places outside it rely on Geoapify.
- Night-by-night minimum stays (migration 00095) are not checked by date
  search yet; `minimum_nights` is.
- Up to 200 results per search, like `GET /api/v1/listings`.
