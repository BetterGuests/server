# Removing a listing

A host can always ask to delete a listing. What happens depends on its history.

| Listing | What deleting does |
|---|---|
| No bookings and no guest messages | Deleted for good, with its photos and ownership documents. |
| Past bookings or guest messages, none current or upcoming | Archived: `archived_at` is set and the listing goes back to draft. It leaves the host's list, search and the public feed. Everything stays in the database. |
| A requested, pending or confirmed booking | Refused: "a listing with current or upcoming bookings cannot be removed". |
| Paused or suspended | Refused. |

An archived listing cannot be published again.

## Clearing the property details later

Booking, payment, refund, payout, dispute and review rows have to outlive the
listing, so the listing row stays as a stub. The photos, address and arrival
details do not need to.

`app.purge_archived_listings(grace_days, batch_size)` runs every six hours as the
"removed listing cleanup" job. A listing is cleared when all of these hold:

- it was archived at least `LISTING_PURGE_DAYS` ago (default 180, minimum 30);
- every booking ended at least that long ago and none is requested, pending or confirmed;
- every dispute is won, lost or warning_closed and had no event in that time;
- no failed refund is unresolved;
- every settlement is settled and no refund is pending or failed.

Clearing a listing:

- queues its photo files, their card copies and any chore example photos in
  `app.released_documents`, which the document retention job deletes from storage;
- deletes its photo rows, arrival guide (door code and wifi), automatic messages and calendar links, feeds and blocks;
- blanks the description, summary, street address, postal code, place and host picture, and rounds the coordinates to one decimal;
- sets `purged_at`, so the listing is never processed twice.

It keeps the title, city, host name, price, bookings, reviews and ownership proof rows.
Ownership document files follow their own 90 day schedule in `internal/proofs`.

## Tests

`internal/listings/delete_integration_test.go` covers archiving, upcoming stays,
publishing again, and clearing (past the wait, too recent, an open dispute, running twice).
