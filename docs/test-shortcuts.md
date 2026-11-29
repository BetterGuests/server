# Test shortcuts and who can use them

The server has two shortcuts for testing a stay end to end without waiting for
real dates or a real ID check:

| Shortcut | Route | What it does |
|---|---|---|
| Time skip | `GET`/`POST /api/v1/test/bookings/{booking_id}/time-skip` | Moves one of your own bookings to a later stage (for example, checked out), so reviews, cash-back and payouts can be tried today. |
| ID skip | `GET`/`POST /api/v1/test/verification/skip` | Records a passed ID check for your account without Persona or Stripe. |

The website shows **Skip ahead** and **Skip ID check** buttons when the server
offers them (`TimeSkip.svelte`, `TestIdSkip.svelte`).

## Turning them on

Two settings control the shortcuts:

| Setting | Values | Effect |
|---|---|---|
| `TEST_TIME_SKIP` | `true` / anything else | Turns both shortcuts on. Only works with a Stripe **test** key (`sk_test_…`, `rk_test_…`). With a live key the server refuses to start. |
| `TEST_SKIP_ACCOUNTS` | empty, `all`, or a list | **Who** may use them while `TEST_TIME_SKIP=true`. |

`TEST_SKIP_ACCOUNTS` accepts:

- **Empty or unset (default):** nobody. Both routes answer 404 to everyone, as if the shortcuts were off.
- **`all`:** every signed-in account. This is how the shortcuts worked before this setting existed, and it now has to be chosen on purpose.
- **A list:** Clerk user IDs (`user_2abc…`) and/or Better Guests account IDs (UUIDs), separated by commas or spaces, for example:

  ```
  TEST_SKIP_ACCOUNTS="user_2abcDEF, user_2xyzGHI"
  ```

Anyone not allowed gets `404 not found`, so the website hides its test buttons
for them. An unreadable entry (for example, an email address) stops the server
from starting with a message naming the entry, instead of silently letting
everyone in or locking testers out.

At startup the server logs who can use the shortcuts, for example
`test shortcuts are limited by TEST_SKIP_ACCOUNTS who="2 listed account(s)"`.

## Why this exists

The ID skip lets an account become "verified" in one request. ID verification
is what allows booking and publishing listings, and it's the basis of the "every
guest verified" promise. With only `TEST_TIME_SKIP` controlling it, one setting
left on in an environment real guests use would let anyone skip their ID check.
The ENG-779 security assessment confirmed this on a local copy: a new,
unverified account became verified with a single call.

`TEST_SKIP_ACCOUNTS` makes the safe choice the default. Turning the flag on no
longer opens the shortcuts to the public unless someone also writes `all`.

## Finding your Clerk user ID

In the Clerk dashboard, open **Users** and copy the ID that starts with `user_`.
On a signed-in website session, it's also the `sub` claim of the session token.

## Before launch

- Unset `TEST_TIME_SKIP` (and `TEST_SKIP_ACCOUNTS`) on any environment real
  guests or hosts use.
- ID passes created by the skip stay in the database after the flag is turned
  off (see `RAILWAY.md`). Their inquiry IDs start with
  `test_skip_` (`verification.TestInquiryPrefix`), so they can be found and revoked before
  launch if test accounts carry over.

## Tests

`internal/testskip/testers_test.go` covers parsing (empty, `all`, Clerk IDs,
UUIDs, unreadable entries) and the `OnlyTesters` gate (listed tester allowed,
anyone else 404, signed out 401).
