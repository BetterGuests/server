# License barcodes: which states, and what we do

> **Not reviewed by a lawyer. Not legal advice.** Research from statute text
> and law-firm summaries, November 2026. Code: `internal/identity/barcode_law.go`.

The person says which state issued their license or state ID **before any
photo is taken**. That answer decides three things:

| Rule | States | What happens | Why |
| --- | --- | --- | --- |
| Passport only | New Hampshire, Rhode Island | License photos are refused before anything is stored; the person uses a passport | NH RSA 263:12, X bars scanning, recording, retaining or storing license information in any electronic form; RI Gen. Laws 31-10-26(k)-(l) allows reading only to check age and bars storing anything read |
| No barcode | Texas, Virginia, Oregon, Nebraska | Only the front is collected; the barcode is never decoded or stored, even as an image; a team member reviews the front | TX Transp. Code 521.126 (using electronically read data is an offense, even unstored); VA Code 59.1-443.3 (scanning only for listed purposes, waivers void); ORS 807.750 ($5,000+ per violation since SB 1005 (2025), private suits); Neb. Rev. Stat. 60-4,111.01 (preserving machine-readable data is a felony) |
| Guest's choice | Any state | “Don't read my barcode” works like the no-barcode rule | Florida 322.143 gives a right to manual entry instead of a scan; offered to everyone |
| Barcode read in memory | All other states | Read in memory to help the reviewer; nothing from it is stored | California 1798.90.1, Illinois 625 ILCS 5/6-117.1, New Jersey 56:11-54 and Florida 322.143 allow identity and fraud checks without retention |

If a barcode turns out to be from a no-barcode state anyway (the answer was
wrong), what was read is dropped unused.

## For a lawyer to confirm

- Whether New Hampshire's ban reaches licenses issued by other states when
  the holder is in New Hampshire (we apply it to NH-issued licenses).
- Whether reading a barcode from an uploaded photo counts as a "swipe" or
  "scan" under California, Florida, New Jersey and Virginia.
- Whether a booking paid by card fits the "non-cash payment" identity
  exceptions.
