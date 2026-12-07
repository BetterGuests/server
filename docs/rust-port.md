# Moving from Go to Rust

The server was ported from Go to Rust.

## Known differences from Go

- JSON is not HTML-escaped (`<`, `>`, `&` are written raw); decoded values are the same.
- Request field names are case-sensitive.
- Object storage has no special handling for AWS or Google Cloud hosts.
- Invalid UTF-8 in a request body is rejected; Go substitutes replacement characters.
- Sentry receives error logs as messages, not exceptions, so grouping and titles may differ.
- Some list responses write each object's keys in alphabetical order; decoded values are the same.
- A request handler is never cancelled when its client disconnects; Go cancels the request context.
- A malformed `ALLOWED_ORIGINS` stops startup with a different parser message.
- `S3_ENDPOINT` given as an IP address needs `S3_URL_STYLE=path`.
- Protocol-level refusals carry no reason in the status line, and a reply sent before a large request body is read adds `Connection: close`.

## Test database

Database tests share state and assume a freshly migrated database. Repeated runs against one database eventually push rows past page limits.
