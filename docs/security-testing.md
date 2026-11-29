# Security testing guide

How to re-run the ENG-779 security checks after a change. Everything here runs
against **your own machine**. Never point these tools at production, and only
point them at a shared staging environment with the owner's written OK.

## 1. Automated scans (read the code only)

```sh
go install golang.org/x/vuln/cmd/govulncheck@latest
go install github.com/securego/gosec/v2/cmd/gosec@latest

govulncheck ./...                 # known vulnerable dependencies your code calls
go vet ./...
gosec -exclude-generated -tests=false ./...
```

Known `gosec` false positives in this codebase (reviewed November 2026):

| Rule | Where | Why it's fine |
|---|---|---|
| G101 hard-coded credentials | `cmd/dev`, `internal/deployment/deployment_test.go`, SQL fragments | Local test passwords and the literal word `secret` in tests |
| G117 secret in JSON | Stripe `client_secret`, Persona `session_token` | Returned on purpose to the signed-in user's own browser |
| G204 subprocess with variable | `internal/proofscan` | Fixed tool names on temp files |
| G407 hard-coded nonce | `internal/pms/signin.go` | `cipher.NewGCMWithRandomNonce` takes a nil nonce by design |
| G704 SSRF taint | calendar and photo fetchers | Every outbound fetch uses `internal/publicweb`, which refuses private addresses at dial time |
| G705 XSS taint | `internal/calendars/http.go` | Writes `text/calendar` built from dates only |
| G115 / G109 integer conversion | photo positions, fingerprints, pool size | Small bounded values |

Also search the history for committed secrets before a release, for example
for `sk_live_`, `whsec_`, `rk_live_`, AWS keys and `postgres://…@…railway`
URLs with passwords.

## 2. A local test database

Use a database on your machine, never a tunnel to a shared one. With PostgreSQL
running on `127.0.0.1` (Docker via `go run ./cmd/dev test`, or a native install):

```sh
psql -U postgres -c "CREATE DATABASE betterguests_test"
psql -U postgres -d betterguests_test -f db/test/001_local_roles.sql
MIGRATE_TARGET=127.0.0.1:<port>/betterguests_test go run ./cmd/migrate up
go test -p 1 ./...
```

`MIGRATE_TARGET` must name the database (host:port/name), or migrations refuse
to run from a laptop. Background jobs stay off outside a Railway deployment
unless `BACKGROUND_JOBS_ENABLED=true`.

Run `go test` on a **fresh** database. Some integration tests read capped lists
(for example, the first 200 notifications), and leftovers from earlier runs can
make them fail.

## 3. Signed-out attacks

With the API running locally (`go run ./cmd/dev run`), every route under
`/api/v1/` except the public ones must answer `401` without a token. Also check:

- Forged or unsigned webhooks (`/webhooks/stripe`, `/webhooks/persona`,
  `/webhooks/stripe-identity`) → `401`.
- Malformed IDs, SQL-like strings, CR/LF and `../` in path parameters → `400` or
  `404`, with no internal error text.
- An untrusted `Origin` → no `Access-Control-Allow-Origin`. The websocket
  refuses untrusted origins with `403`.
- Rate limits answer `429` once exceeded.

## 4. Signed-in, cross-account attacks

These matter most: can one user reach another user's data?

**Setup.** Create five accounts (guest A, guest B, host A, host B, admin), give
each host a published listing, give each guest a paid booking at their own host,
and add a private conversation and an arrival guide (door code, wifi) for each
pair. Make the admin with `INSERT INTO app.admin_accounts` as the migrator.

**Signing in without Clerk.** The cleanest way is a Clerk **development**
instance with real test users. If that isn't available, a throwaway local build
can swap the token verifier in `wiring.go` (`auth.NewClerkTokenVerifier`) for
one that maps test tokens to fixed Clerk user IDs. Everything else (handlers,
ownership checks, row-level security) stays real. Never commit that swap. Have
it refuse to start unless `DATABASE_URL` points at the local test database.

**Then, for each pair, as the wrong user:**

| Area | Try | Expect |
|---|---|---|
| Other guests' data | read, cancel, check in to, review or report guest B's booking; read or post in guest B's conversation | `404` |
| Lists | `GET /bookings`, `/conversations`, `/hosting/bookings` | only your own items |
| Other hosts' listings | read setup; change price, rules, arrival guide, chores, auto-messages, calendar sync; delete; approve or decline bookings | `403`/`404`, while the real host succeeds |
| Admin | every `/api/v1/admin/…` route as a host | `404`/`403`, while the admin succeeds |
| Money | checkout for another booking; extra `amount_cents` in the body; approve your own chore | refused |
| Bans | ban guest B, then call the API as guest B | `403 account_banned` |
| Test shortcuts | with `TEST_TIME_SKIP=true`, as an account not in `TEST_SKIP_ACCOUNTS` | `404` (see `docs/test-shortcuts.md`) |

Always pair each "deny" with a positive control, so a `400` from a bad request
body isn't mistaken for an ownership check. If the owner's identical request
succeeds and the attacker's fails with `403`/`404`, the check is real.

## 5. Uploads

Unit tests cover the content check (`internal/cashback/sniff_test.go`). With a
**test** storage bucket, also confirm that:

- an upload whose size differs from the declared `size_bytes` is refused by
  storage (the link signs `Content-Length`);
- a text or HTML file labelled `image/jpeg` is rejected and deleted on submit.

## 6. What needs staging

Some behaviour only exists on Railway and should be checked there with the
owner's OK: whether the edge overwrites `X-Real-IP` (rate limits), HSTS and
other headers added by the platform, real Clerk token verification
(forged/expired/`alg=none` tokens), and Stripe test payments end to end.
