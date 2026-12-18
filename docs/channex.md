# Channex

> **Not ready for real hosts.** Leave `CHANNEX_API_KEY` unset in production until every item in
> [Before real hosts use it](#before-real-hosts-use-it) is done. Approved bookings are not sent to
> the host's property system yet, so a connected listing can be double booked.

Channex passes prices and open dates from a host's property system to booking sites. Better Guests
is one of those booking sites, through the Channex
[Open Channel API](https://docs.channex.io/for-ota/open-channel-api). Hosts do not connect Airbnb
or Vrbo through this.

Last checked against the code: December 18, 2026. Code: server PR #72, web PR #102.

| Part | State |
| --- | --- |
| Host connects a listing, sees its status, disconnects | Built |
| Prices, minimum stays, closed dates and stay rules come in | Built |
| Approved and cancelled bookings go out | **Not built** |
| Availability check with Channex before approval | **Not built** |
| Asking Channex to resend everything | **Not built** |
| Tested against Channex's staging site | **Not done** |

## Before real hosts use it

Ask Channex (support@channex.io) first. The answers decide how the rest is built.

- [ ] Can we send a booking without card details? Their docs mark every field inside `guarantee` as
      required, but do not say whether `guarantee` itself can be left out. We never collect a card
      for the stay.
- [ ] Is `date_to` the last night changed, or the day after? Their docs do not say.
      We assume the last night. If that is wrong, every synced range is one night too long.
- [ ] What status and body do they expect when we refuse a change? We send `422` after applying the
      usable part. Do they retry?
- [ ] Is the minimum stay field `min_stay` or `min_stay_arrival`? Their docs say both. We read either.
- [ ] Can updates arrive late, twice or out of order? We apply them in the order they arrive.
- [ ] Is $300 a year, paid before certification, the full cost?
- [ ] Which US vacation rental systems could connect to us, and do they see us once we are
      certified, or must each one turn us on?
- [ ] Is there one API key for all hosts, and who enters it? We assume one key. Their form asks for
      the endpoint, key and hotel code together, and hosts must never see the key.
- [ ] If the dates were just taken, is our booking rejected or accepted as an overbooking?
- [ ] What does certification test, and how long does it take?

Then build and check:

- [ ] Send approved and cancelled bookings through a saved queue with retries.
- [ ] Check the dates with Channex at approval.
- [ ] Protect against late updates, so an older one cannot overwrite a newer one.
- [ ] Raise the general limit of 240 calls a minute per address for Channex. All connected hosts
      share it, because every update comes from Channex, and it applies before our 600 limit.
- [ ] Publish a help page for hosts from [Host instructions](#host-instructions).
- [ ] Request a full resend after a failure or a long silence, and alert the host.
- [ ] Update the privacy policy before any guest details go to Channex.
- [ ] Warn hosts that syncing replaces nightly prices they set themselves.
- [ ] Show guests the no-arrival, no-departure and maximum stay rules in the calendar. Today those
      requests are refused with "listing is already booked for part of that date range".
- [ ] Test on Channex staging, pass certification, and pilot with one host.
- [ ] Remove the "Bookings you approve here are not sent" note in the web app
      (`src/lib/components/ChannexSync.svelte`), but only once bookings really are sent.

## Turn it on

| Variable | Meaning |
| --- | --- |
| `CHANNEX_API_KEY` | Secret that Channex sends in the `api-key` header. At least 32 characters. Unset means off. |

While it is unset, no Channex route exists and the web app hides the section. Run migration
`00123_channex_links.sql` first.

To turn it off, have connected hosts disconnect first, then unset the key. Dates already closed stay
closed, and prices by date stay locked on listings that are still syncing, while the Disconnect
button is hidden.

In the Channex Open Channel settings, the endpoint is `/api/v1/channex/` on the API's public address,
with the slash at the end. The API key is the same secret.

## Host instructions

Do not publish these until bookings are sent back. Names inside the host's own system may differ.

**Connect a listing**

1. Open Settings, then PMS integrations. Under Sync with Channex, choose Connect next to the listing.
2. Copy the code. Keep it private: it lets a property system change this listing's prices and dates.
3. In your property system, open its Channex channels and add Better Guests.
4. Paste the code as the hotel code, match your unit to the listing, and turn the channel on.

Better Guests shows the code only until the first update arrives. If you need one after that, get a
new code.

**What the status means**

| Status | Meaning |
| --- | --- |
| Not connected | The listing has no code |
| Waiting for your property system | Nothing has used the code yet |
| Code accepted. Waiting for prices and dates. | The code works, but no prices or dates have arrived |
| Updated 4 minutes ago | Syncing. Shows when the last update arrived |
| Needs attention | An update had a problem, such as a price not in US dollars. Fix it in your property system |
| Disconnected. Closed dates are still closed. | Syncing has stopped and the synced dates are kept |

**Change or stop syncing**

- **New code:** the old code stops working right away. Paste the new one into your property system.
- **Disconnect:** prices and dates stop updating. Closed dates, synced prices and stay rules are kept.
- **Reconnect:** gives you a new code to paste.
- **Open synced dates:** shown after disconnecting. Opens the dates your property system had closed,
  removes its stay rules and goes back to your base price. Dates you blocked yourself, and dates from
  other calendars, stay blocked.

## Routes

Called by Channex, with the `api-key` header:

| Route | Does |
| --- | --- |
| `GET /api/v1/channex/test_connection/?hotel_code=` | Confirms the code |
| `GET /api/v1/channex/mapping_details/?hotel_code=` | Describes the listing as one room with one USD rate |
| `POST /api/v1/channex/changes/` | Applies prices, dates and rules |

Called by the signed-in host:

| Route | Does |
| --- | --- |
| `GET /api/v1/hosting/channex` | Lists the host's connections |
| `POST /api/v1/listings/{listing_id}/channex` | Connects, or replaces the code |
| `DELETE /api/v1/listings/{listing_id}/channex` | Disconnects. Synced dates stay closed |
| `DELETE /api/v1/listings/{listing_id}/channex/dates` | After disconnecting, opens the synced dates and removes synced prices |

### Replies to Channex

| Status | When |
| --- | --- |
| `200` | Accepted. `changes` also returns a `unique_id`, which is in our logs as `receipt` |
| `400` | Unreadable JSON, or not from 1 to 5,000 changes |
| `403` | Missing or wrong `api-key` |
| `404` | Unknown, replaced or disconnected code |
| `422` | Part of the update had a problem. The usable part was applied |
| `429` | More than 240 calls a minute from one address. Each Channex route also has its own limit of 600 |

Errors look like `{"success": false, "error": "..."}`, except `429`, which uses the API's usual
format. An update can be up to 4 MB.

## How updates are applied

| Channex sends | We do |
| --- | --- |
| `availability` | 0 closes the night. 1 or more opens it, unless `stop_sell` is on |
| `stop_sell` | Closes the night, whatever the availability |
| `rates` | Sets the night's price. Uses the rate for the listing's guest limit, or the highest occupancy sent. Must be USD, from $1 to $100,000 |
| `min_stay_arrival`, `min_stay`, `min_stay_through` | Sets the minimum stay from the first one present, kept between 1 and 90 nights |
| `max_stay` | Limits stays that start that day. 0 means no limit |
| `closed_to_arrival`, `closed_to_departure` | Refuses stays that start or end that day |

- Dates from yesterday to 731 days ahead are used. Changes outside that are ignored. If the last of
  those nights is closed, everything after it stays closed too, for up to five years.
- **A night with no synced price uses the listing's base price.** Hosts can still edit the base price
  and base minimum stay. Setting prices by date is refused with `409` once the first update has arrived.
- Getting a new code puts the listing back to "Waiting" until the next update. Synced dates and prices
  are kept, and prices by date can be edited until then.
- A problem stays on the host's screen until an update with a usable price arrives and has no problem.

## What is stored

| Table | Holds |
| --- | --- |
| `app.listing_channex_links` | One row per connected listing: code, last test, last update, current problem |
| `app.listing_channex_nights` | What Channex last said about each night |
| `app.listing_calendar_feeds`, `app.listing_calendar_blocks` | The closed dates |
| `app.listing_night_rates` | Synced prices and minimum stays |

Row-level security limits the two new tables to the host who owns the listing. No guest details are
stored or sent. Deleting the account removes the connection. An archived listing keeps it, and keeps
accepting updates, until the listing is purged (180 days later by default).

## Design decisions

- **The code is a secret, not the listing id.** The listing id is public, so using it would let
  anyone attach their property system to another host's listing. The code is random, belongs to one
  listing, and can be replaced. It is stored readable, like calendar links, because it has to go
  back to Channex with each booking. The web app never saves it on the device.
- **Closed dates use the existing calendar tables.** They are stored as blocks on a calendar feed
  with `source = 'channex'`, so search, availability, booking and approval already respect them.
  The 15-minute calendar download skips these feeds.
- **Sold out and stop-sell are kept apart.** Clearing one does not reopen a night the other closes.
- **When unsure, stay closed.** Once a system has sent availability, nights it never mentioned are
  closed. Disconnecting does not reopen anything.
- **A bad price does not block a closed date.** The usable part of an update is applied, and the
  host sees what was wrong.
- **Stay rules are enforced by a database trigger** on new booking requests.
- **Updates to one listing take turns** using a row lock.

## Tests

`src/third_party_integrations/channex/tests.rs` covers reading updates, code ownership and
replacement, synced dates and prices reaching bookings, and disconnecting. The database tests are
skipped unless the test database settings are present.
