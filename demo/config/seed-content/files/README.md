# Files the demo ships

The bytes behind the four `file.0193a5a0-0007-*.yml` entities beside this
directory (STATUS 34.2, D1). `config import` reads each through the kernel's
file config entity (Trovato `ecb1eca`, B72.2), validates it as an upload is
validated (size, allowlist, magic bytes, extension), and stores it Permanent
under the declared id, so the cron's temporary-file sweep never removes it.

| File | Field | Where it came from |
|------|-------|--------------------|
| `devsecops-day-milano-logo.png` | `field_logo` of DevSecOps Day Milano 2026 | Drawn for Ritrovo with ImageMagick primitives (a shield and three bars; no font, no photograph, no third-party art). |
| `devsecops-day-milano-venue.jpg` | `field_venue_photos` of the same conference | Drawn for Ritrovo the same way: an illustration of a hall with a screen and rows of seats, not a photograph of any real venue. |
| `devsecops-day-milano-schedule.pdf` | `field_schedule_pdf` of the same conference | Written for Ritrovo as a one-page PDF by a short script, in the PDF standard Helvetica (not embedded). The programme is invented and says so. |
| `bruno-sala-headshot.jpg` | `field_headshot` of the seeded speaker Bruno Sala | Drawn for Ritrovo: a plain silhouette. Bruno Sala is an invented speaker. |

All four were made for this repository and are distributed with it under its
licence, GPL-2.0-or-later. Nothing here is a real event's logo, venue or
programme, or a real person's likeness.

This README is not imported: `config import` reads only the `.yml` files of
the directory it is given.
