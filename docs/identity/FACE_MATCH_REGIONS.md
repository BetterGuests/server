# Selfie comparison: where it's offered

> **Not reviewed by a lawyer. Not legal advice.** Code:
> `internal/identity/face.go` (`ParseFaceStates`), `face_guards.go`.

> **Today: off in every state, Arizona included** (decision of 30 Nov 2026).
> `selfieCheckAllowed = false` in `cmd/identity/main.go` makes the service
> ignore `IDENTITY_FACE_MATCH=true`, log a warning and run the ID-only check;
> a test keeps it false. The approved list below is empty in practice. The
> rest of this page is what would apply if the selfie were ever turned on.
>
> **Why off:** a selfie would add biometric-law exposure (BIPA-style suits,
> per-state notice, retention and consent rules) for little gain: the ID check
> plus a team member's review already verifies the person, and payment and
> booking checks cover the rest. Turning it on takes a code change, a lawyer's
> written sign-off for each state, and an updated disclosure.

The optional selfie comparison measures faces, which makes it biometric data
under several state laws. It would be offered only when **all** of these hold:

1. `selfieCheckAllowed` is changed to `true` in code (after a lawyer's sign-off)
   and the identity service runs with `IDENTITY_FACE_MATCH=true`.
2. The person chooses "ID and selfie". ID only always works for booking and
   hosting (Colorado bars refusing service to people who decline).
3. The account has a confirmed birth date at least 18 years ago.
4. The state the person **lives in** and the state they **are in right now**
   are both offered: every US state except Maryland, Oregon and the states in
   `IDENTITY_FACE_MATCH_BLOCKED_STATES` (unset means CO, IL, TX and WA).
   BIPA and Washington's My Health My Data Act reach data captured in the
   state, whatever the person's home state, so both answers matter
   (*Svoboda v. Amazon*, 7th Cir.: BIPA turned on use "while in Illinois").
   The answers are checked, never stored.
5. For a license or state ID, the barcode names an offered US state. A barcode
   that wasn't read (Texas, Virginia, Oregon, Nebraska, or the guest skipped
   it) names no state, so no face is measured. A passport names no state;
   the two answers decide.

If 5 fails, nothing is measured and the selfie is deleted at once.

## Blocked states

Maryland and Oregon can never be offered: the code removes them whatever the
configuration says. Colorado, Illinois, Texas and Washington are blocked by
default and stay blocked until counsel clears each one; then the state is
removed from `IDENTITY_FACE_MATCH_BLOCKED_STATES` (`none` clears all four).

| State | Law | Why |
| --- | --- | --- |
| Colorado | Colorado Privacy Act biometric amendment (HB24-1130) | Applies at any volume; written policy and retention schedule; no refusing service for declining |
| Illinois | Biometric Information Privacy Act, 740 ILCS 14 | Private suits, $1,000-$5,000 per person, no good-faith defense |
| Maryland | Online Data Privacy Act (Com. Law 14-4701 et seq.) | Sensitive data only when "strictly necessary", even with consent |
| Oregon | Portland City Code 34.10 | Bans private face recognition in places of public accommodation, lodging included; $1,000 per day |
| Texas | Capture or Use of Biometric Identifier Act, Bus. & Com. Code 503.001 | Up to $25,000 per violation |
| Washington | My Health My Data Act, RCW 19.373; RCW 19.375 | Face imagery can be biometric data; private suits |

## Retention

Face measurements are never stored. The score, comparison status and
several-faces flag are erased right after the decision (migration 00098; the
cleanup worker is woken at every decision, cancel and withdrawal). The selfie
photo is deleted with the ID photos. A legal hold keeps them longer.

A person can withdraw a check that is waiting for review (migration 00108). The
check ends, photos and score are deleted at once, and they start again with ID
only. After a decision nothing is left to delete.

## Before removing a state from the blocked list

A lawyer confirms the state, the release and the public biometric policy
(website #9, `/biometric-policy`). See `FACE_MATCH_DPA.md` and
`BIPA_ASSESSMENT.md`.
