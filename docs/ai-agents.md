# AI agent access (ChatGPT, Claude, any MCP client)

The API serves an MCP endpoint at `https://<API_PUBLIC_URL>/mcp`. Agents can search
stays and get quotes without signing in. Booking and viewing bookings need the guest to
connect their BetterGuests account through OAuth.

## Turn it on

Set on the server (both are required, otherwise `/mcp` and `/oauth/*` stay off):

| Variable | Meaning |
| --- | --- |
| `API_PUBLIC_URL` | Public https address of this API, e.g. `https://api.betterguests.com` |
| `APP_WEB_URL` | Public https address of the website; the consent page is `/oauth/consent` |
| `AGENT_CONFIRM_SECRET` | Long random string that signs quote confirmations. Set the same value on every instance. |

Run the migrations (`00113_agent_oauth.sql`, `00114_agent_oauth_connections.sql` and
`00115_agent_oauth_cleanup.sql`) and deploy the web app with the
`/oauth/consent` page.

For ChatGPT's domain check, set `OPENAI_APPS_CHALLENGE` to the token OpenAI gives you.
See [directory-submission.md](directory-submission.md) to list the connector.

## The Rust agent service

`agent-service/` serves the same six tools. The Go API forwards `/mcp` to it when
`AGENT_SERVICE_URL` is set, and serves `/mcp` itself when it is not. Sign-in, token checks
and bookings stay in Go.

Deploy it as its own Railway service with root directory `agent-service`, private
networking only and no public domain.

| Variable | Set on |
| --- | --- |
| `AGENT_SERVICE_URL` | Go API, e.g. `http://agent-service.railway.internal:8080` |
| `AGENT_SERVICE_SECRET` | Both, same value, at least 32 characters |
| `API_INTERNAL_URL` | Agent service, the Go API's private address |
| `API_PUBLIC_URL` | Agent service, same value as on the API |
| `AGENT_CONFIRM_SECRET` | Both, same value |
| `PORT` | Agent service, `8080` |

## Connect ChatGPT

1. ChatGPT: Settings, Apps (Connectors), enable Developer mode, then Create.
2. Name `BetterGuests`, MCP server URL `https://<API_PUBLIC_URL>/mcp`.
3. Authentication: OAuth. Leave client ID and secret empty; ChatGPT registers itself
   (`/oauth/register`).
4. Sign in on the BetterGuests consent page and press Allow.

## Connect Claude

1. Claude: Settings, Connectors, Add custom connector.
2. URL `https://<API_PUBLIC_URL>/mcp`. Leave OAuth client ID and secret empty.
3. Connect, sign in on the BetterGuests consent page and press Allow.

## How it stays safe

- Agents get their own token (`bgat_...`, 1 hour, refreshable for 30 days). It only works
  on search, listing, quote, and booking endpoints. `agentoauth.AllowedForAgent` is the
  allowlist; everything else (messages, cancellations, account changes) returns 403.
- `book_stay` needs a `confirmation_token` that only `get_quote` issues. It is signed for
  that guest, listing, dates and exact price, and expires after 15 minutes.
- An agent token cannot post to the booking API itself; it has to use `book_stay`.
- Each guest gets 5 agent booking attempts a day, counted per server instance.
- Every hour, old sign-ins are removed: codes a day after expiry, tokens 60 days after
  expiry, and registered apps with neither after 30 days.
- The booking is a request. Hosts still approve it, and the existing adult check, rate
  limits and price lock apply because tools call the normal API.
- The server cannot prove a person typed "yes". The consent page and the instructions the
  server sends to agents are the guard against an agent booking unprompted.

## Connections

Guests see and disconnect apps in Settings, Connected apps (`GET` and
`DELETE /api/v1/oauth/connections`). Disconnecting revokes every token at once. A refresh
token used twice ends the whole connection. Refreshing issues a new 30-day refresh token,
so an app in regular use stays connected. Deleting an account removes its connections.

## Not built yet

- Separate "search only" and "book" permissions.
- "Requested via ChatGPT" label on agent bookings.
