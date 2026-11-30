# Progressive verification: legal checklist

> **Not reviewed by a lawyer. Not legal advice.** Engineering research from
> statutes, regulator guidance, card-network rules and court opinions, read
> November 2026. Items marked **Lawyer** need counsel before launch. Full
> notes: `research_notes/Face match alternatives for guest ID/` in the
> project workspace.

| Area | Rule | How the design handles it | Status |
| --- | --- | --- | --- |
| Biometrics (IL BIPA, TX CUBI, WA, CO, MD) | Consent, retention and limits for face scans | Progressive verification uses no face data at all | Compliant as designed |
| License data (625 ILCS 5/6-117.1; Cal. Civ. 1798.90.1; Tex. Transp. 521.126; NE, OR, FL, HI, NJ) | Keep license data only as strictly necessary; no databases of scanned data | Nothing from the barcode is stored; no license-number hashes (Texas and Nebraska bar compiling them) | Compliant as designed |
| License scanning in **New Hampshire and Rhode Island** | NH restricts scanning itself; RI allows barcode reading only for age checks | The ID check asks the issuing state first and never reads NH or RI barcodes (photo review only) | Fixed in server #36 + web #10 |
| Phone hashes | A keyed hash linked to an account is still personal information (CCPA; FTC: hashes "aren't anonymous") | Disclosed in the privacy policy; deleted with the account unless banned; key kept outside the database | Needs privacy-policy text |
| Guest agreement (clickwrap) | Clear notice, affirmative act, conspicuous terms (*Berkson v. Gogo*, *Sgouros v. TransUnion*, 7th Cir.) | Full text on the page, unticked checkbox, version and time recorded | Compliant as designed; **Lawyer**: wording |
| Damage charges (Visa lodging rules, Mastercard Rule 3.12) | Itemized notice within 10 business days, paying by card optional, guest's own estimate, guest approves the amount; no silent off-session charge | The agreement promises exactly that; no charge flow is built | **Open**: build the claim flow before charging anyone |
| Automated refusal (ban match) | CCPA automated-decision rules (from 1 Jan 2027, above the size thresholds); Colorado SB26-189; Connecticut | Refusal says only "contact support"; a person can review | **Lawyer**: whether thresholds apply; build a documented appeal path |
| FCRA | Consumer reports used to deny service need adverse-action notices | Only first-party data (own bans, own hashes); nothing bought or shared | Compliant as designed |
| Fair housing / public accommodation (FHA; Illinois Human Rights Act; DOJ v. Airbnb treats listings as dwellings) | No disparate treatment or unjustified disparate impact | Neutral triggers only; test guards the inputs | **Lawyer**: the 14-night and last-minute triggers; write a memo per trigger |
| SMS codes (TCPA, CTIA) | Consent for texts; no marketing | One-time codes the guest asks for; disclosure next to the number field | Compliant as designed |
| Advertising (FTC Act section 5; Roomster) | No unsupported "verified" claims | "ID reviewed" and "Phone verified"; never "background checked" or "identity guaranteed" | Compliant after web #8 |
| Connecticut privacy law (from 1 Jul 2026) | Government ID numbers are sensitive data, no size threshold | The ID check already asks for separate consent | Needs privacy-policy text |
| 3-D Secure on some bookings | Network and consumer rules | Allowed; applied only to triggered bookings | Compliant as designed |
| Local short-term-rental rules (guest registers, platform duties) | Some towns require registers of adult guests | Not handled | **Open**: check each market before launch |
| Illinois hotel tax (from 1 Jul 2026) | A platform with $100k+ Illinois room receipts in 12 months registers as a marketplace facilitator | Not handled here | **Lawyer/accountant** |

## Before turning progressive mode on

- [ ] Real Privacy Policy and Terms (the current pages are placeholders), listing phone and card hashes, the ID check, retention, and the appeal contact.
- [ ] Lawyer review of the guest agreement and the trigger list.
- [ ] Damage-claim flow that follows the card-network rules, before any damage is charged.
- [x] NH and RI handling in the ID check (server #36, web #10).
- [ ] An admin way to clear a false link (for example a spouse sharing a banned person's card); today only lifting the ban clears it.
- [ ] Documented appeal path for refused bookings.
