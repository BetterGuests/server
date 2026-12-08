# AI agent access (ChatGPT, Claude, any MCP client)

The API serves an MCP endpoint at `https://<API_PUBLIC_URL>/mcp`. Agents can search
stays and get quotes without signing in. Booking and viewing bookings need the guest to
connect their BetterGuests account through OAuth.

## Turn it on

`/mcp` and `/oauth/*` stay off unless `API_PUBLIC_URL` and `APP_WEB_URL` are both set. With
both set, the server does not start without an `AGENT_CONFIRM_SECRET` of at least 32 characters.

| Variable | Meaning |
| --- | --- |
| `API_PUBLIC_URL` | Public https address of this API, e.g. `https://api.betterguests.com` |
| `APP_WEB_URL` | Public https address of the website; the consent page is `/oauth/consent` |
| `AGENT_CONFIRM_SECRET` | Long random string that signs quote confirmations. Set the same value on every instance. |

Run the migrations (`00113_agent_oauth.sql` and `00114_agent_oauth_connections.sql`) and deploy the web app with the
`/oauth/consent` page.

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
  on search, listing, quote, and booking endpoints. `agent_oauth::allowed_for_agent` is the
  allowlist; everything else (messages, cancellations, account changes) returns 403.
- `book_stay` needs a `confirmation_token` that only `get_quote` issues. It is signed for
  that guest, listing, dates and exact price, and expires after 15 minutes.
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

- Cleanup job for expired codes and tokens, and unused registered apps.
- Separate "search only" and "book" permissions.
- Tighter daily cap and "requested via ChatGPT" label on agent bookings.
