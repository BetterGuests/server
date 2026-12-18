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

## Working on this together

- **All Channex server work goes in PR #72.** Push to its branch, `konner/channex-host-connection`, rather
  than opening a second PR. Pull before you push, and do not force-push.
- **Nothing is merged yet.** #72 stays a draft while Jason and David review the design.
- **Server first.** The host screen is web PR #102 and depends on the routes below. If a route changes
  here, change it there too.

### Decisions still open

These are built one way today and can change.

| Decision | Today | Alternative |
| --- | --- | --- |
| Goal | Better Guests is a booking site on Channex | Hosts run Airbnb and Vrbo from Better Guests. A different, larger build |
| Where closed dates live | In the existing calendar tables, as a feed with `source = 'channex'` | Separate tables, which search, booking and approval would each have to read |
| Night with no usable price | Uses the listing's base price | Close the night until a price arrives |
| Nights never mentioned | Closed once availability has been received | Open |
| After disconnecting | Dates stay closed until the host opens them | Open right away |
| Host's own nightly prices | Replaced by synced prices | Keep a copy and restore it |
| API key | One for all hosts | One per connection, depending on Channex's answer |

## How it fits together

```mermaid
flowchart LR
    PMS[Host's property system] -->|prices, dates, rules| CX[Channex]
    CX -->|"POST /channex/changes/"| API[Better Guests API]
    WEB[Host settings screen] -->|connect, disconnect| API
    API --> N[(Channex links and nights)]
    API --> B[(Calendar blocks and night prices)]
    B --> G[Search, booking, approval]
    API -.->|approved bookings: not built| CX
```

```mermaid
stateDiagram-v2
    [*] --> Waiting: Connect
    Waiting --> Syncing: first update
    Syncing --> Waiting: New code
    Waiting --> Disconnected: Disconnect
    Syncing --> Disconnected: Disconnect
    Disconnected --> Waiting: Reconnect
    Disconnected --> [*]: Open synced dates
```

## What it costs, and why

| | Open Channel (what this is) | Better Guests as the property system (not being built) |
| --- | --- | --- |
| Our role | One more site hosts can list on | The tool hosts use to run Airbnb, Vrbo and other sites |
| Published cost | $300 a year, paid before certification | From $130 a month, plus $0.50 a month for each connected vacation rental unit |

**Why would using our own platform cost $130 a month?** Using Better Guests costs nothing extra. The fee
would pay for Channex's connections to Airbnb, Vrbo and other sites, which we do not have. To change a
price on Airbnb from here, we would either pay Channex to carry it, or build and maintain a connection to
each site ourselves. Airbnb requires software partners to pass a data security review first.

- It is one fee for all of Better Guests, not per host. 10 connected units would be $135 a month, and
  100 would be $180, before VAT and optional extras.
- No Channex fee is needed to list here, set prices here, approve bookings, or share blocked dates with
  Airbnb and Vrbo through calendar links (iCal). Those links carry dates only, not prices, and can lag.
- We are not paying either fee today. The $300 is due before certification, so it is spent before we know
  whether we pass.

Sources, read December 18, 2026: [Open Channel](https://docs.channex.io/for-ota/open-channel-api),
[pricing](https://channex.io/pricing), [Airbnb API terms](https://www.airbnb.com/terms/api). The pricing page
also says "no certification fee", but it describes the $130 product. We asked Channex to confirm the $300.

## Before real hosts use it

Channex was emailed 10 questions on December 18, 2026. See [Questions sent to Channex](#questions-sent-to-channex).
Their answers decide how the rest is built.

- [ ] Get Channex's answers and record them below.
- [ ] Get a Channex staging account. Their pricing page says sign-up is free at staging.channex.io with no
      card. We asked whether Open Channel needs anything more.
- [ ] Decide whether to continue, based on cost and reach.

Then build and check:

- [ ] Send approved and cancelled bookings through a saved queue with retries.
- [ ] Check the dates with Channex at approval.
- [ ] Decide what happens to a night whose price was refused. Today it stays open at its last price, or the
      base price if it never had one.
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

## Questions sent to Channex

- **Sent:** December 18, 2026, 19:42 UTC, by Konner Harris to support@channex.io
- **Subject:** Open Channel API questions from Better Guests (vacation rental booking site)
- **Status:** no reply yet

| # | Question | What the answer decides | What we do until then | Answer |
| --- | --- | --- | --- | --- |
| 1 | Bookings without card details | Whether bookings can be sent back at all the way we work today | Nothing is sent | Waiting |
| 2 | Whether `date_to` is the last night | Whether synced ranges are the right length | Treated as the last night. If wrong, each range is one night too long | Waiting |
| 3 | Replies to refused changes, retries and update order | Error replies, and protection against late updates | Reply `422`, keep the usable part, apply in arrival order | Waiting |
| 4 | Minimum stay field name | Which field sets the minimum stay | Either is read | Waiting |
| 5 | One API key or one per connection, and who enters it | How keys are stored. Hosts must never see a key shared by everyone | One key for all hosts | Waiting |
| 6 | Booking sent after the dates were taken | What we tell the host and guest when dates clash | Not handled | Waiting |
| 7 | Full cost | Whether it is worth finishing | $300 a year, from their documentation | Waiting |
| 8 | US property systems and units we could reach | Whether it is worth finishing | Unknown | Waiting |
| 9 | Who can see us once certified | How much outreach is needed after launch | Unknown | Waiting |
| 10 | What certification tests and how long it takes | The launch schedule | Unknown | Waiting |

The email also asks how to get access to the staging site.

<details>
<summary>Full email, as sent</summary>

```text
Hi Channex team,

I work on Better Guests, a US booking site for vacation rentals. Guests request a stay, the host approves it, and the guest pays the host directly. We would like to connect as a booking channel through your Open Channel API, so hosts whose property system uses Channex can keep their prices and dates current with us.

We have read the Open Channel documentation and built an early version of the test_connection, mapping_details and changes endpoints. It is not live, and we have not tested it with Channex yet. Could you help with these questions?

Technical

1. Can we send new_booking without card details? We never collect a card for the stay. The fields inside "guarantee" are marked required, but we could not tell whether "guarantee" itself can be left out.
2. In a change, is date_to the last night changed, or the day after it?
3. What status code and body should we return when we cannot accept all or part of a change? Do you retry failed updates, and can updates arrive late, twice or out of order?
4. We support one minimum stay rule. Should we expect it as min_stay or min_stay_arrival? The documentation mentions both.
5. Is there one API key for all of our hosts, or one per connection? Who enters the endpoint and key: us, Channex or the host?
6. If a host's dates were taken just before we send a booking, is our booking rejected, or accepted as an overbooking?

Commercial and certification

7. Is $300 per year, paid before certification, the full cost of Open Channel for a booking site? Are there any setup, per-property or per-booking fees?
8. Which property systems used by US vacation rental hosts could connect to us, and roughly how many units do they manage?
9. Once we are certified, can every property system on Channex see Better Guests, or does each one have to turn us on?
10. What does certification test, and how long does it usually take?

Could you also tell us how to get access to your staging site for testing?

Thank you,
Konner Harris
Better Guests
```

</details>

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
  other calendars, stay blocked. Prices by date you set after disconnecting are also removed for nights
  that had been synced.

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
| `422` | Part of the update could not be used, such as a wrong price, a backwards date range or a missing availability. The usable part was applied |
| `429` | More than 240 calls a minute from one address. Each Channex route also has its own limit of 600 |

Errors look like `{"success": false, "error": "..."}`, except `429`, which uses the API's usual
format. An update can be up to 4 MB.

## How updates are applied

| Channex sends | We do |
| --- | --- |
| `availability` | 0 closes the night. 1 or more opens it, unless `stop_sell` is on |
| `stop_sell` | Closes the night, whatever the availability |
| `rates` | Sets the night's price. Uses the rate for the listing's guest limit, or the highest occupancy sent. Must be USD, from $1 to $100,000 |
| `min_stay_arrival`, `min_stay`, `min_stay_through` | Sets the minimum stay from the first one present, kept between 1 and 90 nights. We check it on the arrival night only, so `min_stay_through` is enforced less strictly than Channex means it |
| `max_stay` | Limits stays that start that day. 0 means no limit |
| `closed_to_arrival`, `closed_to_departure` | Refuses stays that start or end that day |

- Dates from yesterday to 731 days ahead are used. Changes outside that are ignored. If the last of
  those nights is closed, everything after it stays closed too, for up to five years.
- **A night with no synced price uses the listing's base price.** Hosts can still edit the base price
  and base minimum stay. Setting prices by date is refused with `409` once the first update has arrived.
- Getting a new code puts the listing back to "Waiting" until the next update. Synced dates and prices
  are kept, and prices by date can be edited until then.
- A problem stays on the host's screen until an update with a usable price arrives and has no problem. An
  update with only dates does not clear it.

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

## Dependencies

- Migration `00123_channex_links.sql`. It needs `00122` and everything before it.
- A Channex account, their `api-key` setup, and certification before real use.
- No new Rust or JavaScript packages.
- Web PR #102 for the host screen.

Other open server PRs:

| PR | Effect on #72 |
| --- | --- |
| #62, #63, #64, #65, #66 | No merge conflicts with #72. #65 changes how rate limits identify callers, so check it alongside the 240 limit |
| #67, #68 | Already conflict with `main`, in the same files with or without #72. #67 also edits the property system settings |
| #63, #67 | Both use migration number `00121`, which `main` already has. Renumber them before merging |

## Connecting the host screen

Web PR #102 already has the screen: connect, copy the code, status, problem, new code, disconnect and open
dates. What is left:

- [ ] Agree the host routes below before either PR merges.
- [ ] Merge and deploy the server first. Until then the screen stays hidden, because the routes return `404`.
- [ ] Try the screen signed in, against a real server. So far it has run only against a stand-in.
- [ ] Check the note on the price page in a browser.
- [ ] Warn hosts before connecting that synced prices replace their own.
- [ ] Show guests the stay rules in the calendar.
- [ ] Show hosts whether each approved booking reached their property system, once that is built.

## Tests

`src/third_party_integrations/channex/tests.rs` covers reading updates, refusing unusable ones without losing
closed dates, code ownership and replacement, synced dates and prices reaching bookings, and disconnecting.
The database tests are skipped unless the test database settings are present. `cargo run --bin dev -- test`
starts the database and runs everything.

Before merging to `main`:

- [ ] All CI jobs pass. On December 18, 2026 GitHub stopped starting them because of a billing problem.
- [ ] Jason and David agree the decisions above.

Before turning it on:

- [ ] Channex staging: connect, map, full sync, single change, sold out, stop-sell, each stay rule, wrong
      currency, replaced code and disconnect.
- [ ] A date range checked night by night, to settle what `date_to` means.
- [ ] A large first sync for several hosts at once, against the rate limit.
- [ ] Approve and cancel round trips, once bookings are sent.
