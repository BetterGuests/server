# Copied data in the database

The schema is mostly in third normal form (3NF), with deliberate exceptions:
some columns repeat a value that could be looked up from another table. Each
exception is here for a reason, and each needs a rule that keeps the copy
correct. This page lists every one, what it copies, and what keeps it right.

**When you add a copied column, add it here and give it a guard** (see
[Rules for new copies](#rules-for-new-copies)).

There are four kinds:

1. **Ownership copies:** `guest_id`, `host_id` or `account_id` repeated on a
   child row so row-level security (RLS) can check ownership without a join.
2. **Snapshots:** a name, title or price recorded as it was at that moment.
   These are meant to drift from the source.
3. **Caches:** totals or previews stored so pages don't recompute them.
4. **Derived values:** computed from other columns in the same row or from
   the account.

## 1. Ownership copies

The source of every booking-level copy is `bookings` (`guest_id`,
`listing_id`) and `listings.host_id`. Those sources don't move:
`bookings.listing_id` and `bookings.guest_id` can't be updated by the API
role, and `listings.host_id` can only be set to the current user, so a host
can't give a listing away.

A copy is safe when **both** of these hold:

- **Insert:** the insert policy checks the copy against the source (an
  `EXISTS` on `bookings`/`listings`, or `app.is_booking_party`).
- **Update:** either the API role can't update the key or copied columns, or
  the update policy's `WITH CHECK` repeats the insert check.

| Table | Copied columns | Source | Insert checked | Update checked |
|---|---|---|---|---|
| `booking_bundle_refunds` | `guest_id` | booking | yes | yes (#15) |
| `booking_cancellations` | `guest_id`, `host_id`, `listing_id` | booking, listing | yes | key columns not updatable |
| `booking_settlements` | `guest_id`, `host_id` | booking, listing | yes | yes (#15) |
| `booking_stays` | `guest_id` | booking | yes | key columns not updatable |
| `booking_task_submissions` | `guest_id` | booking | yes (#14) | yes (#14) |
| `conversations` | `guest_id`, `host_id` | listing (+ booking for hosts) | yes | key columns not updatable |
| `guest_reviews` | `guest_id`, `host_id`, `listing_id` | booking, listing | yes | no update policy |
| `identity_fingerprints` | `account_id` | verification | yes | no update policy |
| `identity_names` | `account_id` | verification | yes | yes (#15) |
| `listing_arrival_guides` | `host_id` | listing | yes | yes (#15) |
| `listing_auto_messages` | `host_id` | listing (null for host-wide messages) | yes | yes |
| `listing_calendar_blocks` | `host_id`, `listing_id` | feed, listing | yes, plus composite FK `(feed_id, listing_id)` | no update policy |
| `listing_calendar_feeds` | `host_id` | listing | yes | key columns not updatable |
| `listing_calendar_links` | `host_id` | listing | yes | key columns not updatable |
| `listing_reviews` | `guest_id`, `listing_id` | booking | yes | no update policy |
| `listing_suspensions` | `host_id` | listing | yes | key columns not updatable |
| `payments` | `guest_id`, `host_id` | booking, listing | yes (#14) | yes (#14) |
| `property_proof_attachments` | `host_id` | proof | yes | no update policy |
| `property_proof_inquiries` | `host_id` | listing | yes | no update policy |
| `property_proofs` | `host_id` | listing | yes | key columns not updatable |
| `stay_reports` | `guest_id`, `host_id` | booking, listing | yes | key columns not updatable |
| `wishlist_stays` | `account_id` | wishlist | yes, composite FK `(account_id, wishlist_id)` | no update policy |

"#14" and "#15" are the pull requests that added the check. Before them,
those rows could be written or moved onto a booking, listing or verification
the user didn't own. The API never did this, but RLS is the backstop for API
bugs. `TestMoneyBackWorkflowAgainstPostgres` (cashback) and
`TestUpdatesCannotRepointCopiedColumns` (db) attack these cases directly.

Rows written only by the migrator role (settlement, erasure and recheck jobs)
aren't in this table: those jobs read the source in the same statement.

## 2. Snapshots (meant to drift)

| Column | Records | Why it isn't looked up |
|---|---|---|
| `user_reports.listing_title`, `reporter_name`, `subject_name` | names at report time | A report must show what the reporter saw, even after a rename or account deletion. |
| `stay_reports.listing_title` | title at report time | Same. |
| `listing_reviews.author_name`, `guest_reviews.author_name` | reviewer's display name | Reviews stay readable after the author renames or deletes their account. |
| `account_bans.account_name` | name when banned | Ban records stay readable after deletion. |
| `feedback.sender_name` | name when sent | Same. |
| `bookings.nightly_price_cents` | price when booked | A later price change mustn't change an existing booking. Set by the `bookings_lock_price` trigger. |
| `bookings.chore_plan` | chores when booked | A host editing chores mustn't change an existing trip. Set and kept by the `bookings_copy_chore_plan` and `bookings_keep_chore_plan` triggers. |

Don't "fix" these to follow their source.

## 3. Caches

| Column | Computed from | Kept fresh by |
|---|---|---|
| `listings.rating_avg`, `rating_count` | published `listing_reviews` | `app.publish_due_reviews()` recomputes both whenever reviews publish |
| `conversations.last_message_at`, `last_message_preview` | latest message | `internal/messages/store.go` on send and hide, `app.post_stay_message()` for trip notes |
| `review_summaries` (table) | reviews, keyed by `fingerprint` | regenerated when the fingerprint of the reviews changes |

If a cache is wrong, recompute it from the source. Never treat the cache as
the source.

## 4. Derived values

| Column | Derived from | How |
|---|---|---|
| `listings.address_key`, `unit_key` | address columns | `GENERATED ALWAYS` columns, so they can't drift |
| `listings.time_zone` | latitude, longitude | `internal/timezones` sets it when a listing moves |
| `listings.host_name`, `host_avatar_url` | `account_names` | `listings_name_after_host` and `account_names_rename_listings` triggers, while `host_name_follows_account` is true |

## Rules for new copies

1. Prefer a join. Copy a column only for RLS, a snapshot, or a measured
   performance need.
2. **Ownership copy:** the insert policy must check it against the source,
   and the update policy's `WITH CHECK` must repeat that check (or the API
   role must not be able to update it). Use `app.is_booking_party` for
   booking copies.
3. **Snapshot:** say so in the migration comment, so nobody "fixes" it later.
4. **Cache or derived value:** name the one place that writes it, and add it
   to the tables above.
5. Index the copied column if it's a foreign key;
   `TestEveryForeignKeyHasAnIndex` enforces this.
