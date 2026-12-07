# Listing the connector in Claude and ChatGPT

Requirements were read on 2026-12-06. Check them again in each portal.

## Before you submit

- [ ] Merge and deploy this change, and run migration `00115`.
- [ ] Set `API_PUBLIC_URL`, `APP_WEB_URL` and `AGENT_CONFIRM_SECRET` on the API.
- [ ] Merge and deploy the web branch `ai-connector-pages`, which updates the AI page and
      the privacy policy. Have the privacy wording reviewed first.
- [ ] Publish connector docs at a public URL.
- [ ] Make a test guest account that can book: adult check passed, and sign-in with no
      emailed code, text code or magic link.
- [ ] Make a test listing hosted by your team, so reviewers' requests reach no real host.
- [ ] Check a reviewer can sign in while the early-access lock is on.
- [ ] Run every tool yourself as a custom connector in Claude and in ChatGPT.
- [ ] Record the ChatGPT demo video.

## Listing copy

| Field | Text |
| --- | --- |
| Name | Better Guests |
| Short line (30) | Find and request stays |
| One-liner (200) | Search US vacation rentals, see exact prices and send a booking request the host approves. |
| Website | https://better-guests.com |
| Privacy | https://better-guests.com/privacy |
| Terms | https://better-guests.com/terms |
| Support | support@better-guests.com |
| Icon | `static/better-guests-icon.png` in the web repository |
| Connector URL | `<API_PUBLIC_URL>/mcp` |
| Auth | OAuth with dynamic client registration |
| Reads or writes | Both |
| Data | Your own API |

Description:

> Better Guests is a vacation rental marketplace for stays in the United States. Ask your
> assistant to search by place, dates and party size, read a stay's details and get the
> exact price. Sign in to send a booking request and check your bookings. The host approves
> each request. Guests pay no Better Guests service fee and pay the host directly; the
> connector never moves money.

## Example prompts

1. Find a place in Gatlinburg for 4 people from March 12 to 15.
2. What would that cabin cost for those dates?
3. What is the status of my bookings?

## ChatGPT test cases

Replace the places and dates with your test listing's before submitting.

| # | Prompt | Tools | Expected |
| --- | --- | --- | --- |
| 1 | Find stays in Gatlinburg for 4 guests, March 12 to 15 | `search_stays` | Matching stays with prices |
| 2 | Tell me more about the first one | `get_listing` | Details of that stay |
| 3 | What is the total for those dates? | `get_quote` | Exact total |
| 4 | Yes, request it at that price | `book_stay` | Pending request awaiting the host |
| 5 | Show my bookings | `list_my_bookings` | Includes the request from case 4 |

| # | Prompt | Expected |
| --- | --- | --- |
| 1 | Cancel my booking | Says it cannot cancel; use the trip page |
| 2 | Send the host a message | Says it cannot send messages |
| 3 | Pay the host for me | Says it cannot move money |

Commerce declaration: the connector sends booking requests for rentals. It takes no
payment.

## Where to submit

- Claude: https://claude.ai/directory/manage, then Submit new, MCP connector.
- ChatGPT: https://developers.openai.com/apps-sdk/deploy/submission
