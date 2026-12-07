# Plan: the agent connector in Rust

## Recommended scope

Move the MCP tools to Rust. Leave OAuth sign-in, token checks and bookings in Go.

| Piece | Today | After |
| --- | --- | --- |
| `/mcp` tools and quote confirmation | Go, `internal/agentapi` | Rust service |
| OAuth, connected apps, cleanup | Go, `internal/agentoauth` | Go |
| Token allowlist and booking cap | Go | Go |

Moving OAuth too would mean rewriting sign-in code that already works and giving a second
service write access to the database.

## Shape

- A Rust service using `axum`, answering MCP directly. The official SDK was left out
  because a sign-in request must be an HTTP 401 with a `WWW-Authenticate` header, which the
  Go server sends today.
- It has no database. It calls the Go API over Railway's private network, forwarding the
  guest's token and client address.
- The public address stays `https://api.better-guests.com/mcp`. Go forwards `/mcp` to the
  Rust service, so connected apps and the OAuth resource name do not change.
- Go can no longer tell a tool call apart in-process. The Rust service sends a shared
  secret, `AGENT_SERVICE_SECRET`, and Go accepts an agent booking only with it.
- `AGENT_CONFIRM_SECRET` moves to the Rust service with the same value.

## Steps

1. Rust service with the six tools, their titles and hints, and the confirmation token.
   Port the Go tests first, including the five refused-booking cases.
2. Go: forward `/mcp` when `AGENT_SERVICE_URL` is set, otherwise serve it as now.
3. Go: check `AGENT_SERVICE_SECRET` on agent bookings.
4. Deploy the Rust service, set the variables, then test search, quote and a booking on a
   test listing from Claude and ChatGPT.
5. Delete `internal/agentapi` once the Rust service has served real traffic.

Unsetting `AGENT_SERVICE_URL` before step 5 returns traffic to Go.

## What it costs

One more service to deploy and watch, a second language in the backend, and a network hop
on every tool call.

## To decide

- Is the scope above right, or should OAuth move too?
- Where does the code live: a folder in the server repository, or its own repository?
