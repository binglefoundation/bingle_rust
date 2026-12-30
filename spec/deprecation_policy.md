# Deprecation policy

Issue #753, part of the algorithm agility epic #748. A new algorithm protects nothing while the old one is still sent and accepted, so old formats are retired quickly while the user base is small.

## The rule

When a format or algorithm is replaced, a node that has the replacement:
- **stops initiating** with the old format 30 days (N) after the replacement went live;
- **stops accepting** the old format 60 days (M) after the replacement went live.

An old client then finds that newer peers stop talking to it. Upgrading to the latest version always fixes that. Nothing expires by itself, nothing is read from the chain, and the newer side is never downgraded:
- Before the first cut-off, a newer node still initiates with the old format to a peer that can't read the replacement.
- After it, messages to such a peer wait, and the sender's user is told that the peer needs to update (#750).

## When a replacement went live

The cut-offs count from the date the app that writes the replacement was **live in both the App Store and Google Play**. This is not the engine's release date: an app can take weeks to reach the stores.

The date goes into the code (`REPLACEMENTS` in `bingle_core::util::deprecation`) in a release **after** that date, once it is known. So no build ever carries a cut-off for a format whose replacement users can't yet install. If a date turns out to be wrong, a release with a later date makes newer nodes initiate with and accept the old format again.

Relays and Sidewinder nodes read the replacement before any client writes it, so they roll first.

## Tracking the dates

- **A tracking issue per entry.** Each `REPLACEMENTS` entry names an issue that tracks its dates, opened when the entry is added. A unit test refuses an entry without one.
- **A weekly check.** `format-cutoff-check` (`scripts/check_format_cutoffs.sh`) opens an issue from 21 days before an entry's stop-initiating cut-off. The issue asks someone to confirm that the replacement really was live in both stores on that date, and that no build in App Store review still needs the old format, or else to move the date.

## App Store review

No cut-off, start date or relay roll may stop a build that is in App Store review from working. A build in review already writes the latest formats, so this matters only if an older build is being reviewed. The weekly check's issue covers it before each cut-off.

## Starting a new format

A new format that older readers can't read, such as envelope version 2, isn't sent as soon as it ships. If it were, a peer still on an older app would lose those messages. So a node starts initiating with it **30 days after the app that reads it went live in both stores**: the same time a peer gets to update once an old format is replaced.

- **The date.** As for a replacement, the date goes into the code in a release after it is known: a `Start { format, readable_since, issue }` entry in `STARTS` (`bingle_core::util::deprecation`). A format that needs a start date and has none is never initiated.
- **Tracking.** Each entry names a tracking issue. The weekly check opens an issue from 21 days before the start date, asking someone to confirm the date.
- **Kept envelopes.** Readers from #750 on keep an envelope in a version they can't read, and open it after an update. So only readers older than that lose a message sent after the start date.

Once the new format starts, it is usually the replacement of an old one. That replacement's `REPLACEMENTS` entry counts from the date the app that writes the new format went live.

## Format ids

| Id | Format | Replaced by |
|---|---|---|
| `0x0001` | Store-and-forward envelope version 1 | Envelope version 2 (#751) |
| `0x0002` | Signatures that name no scheme (read as Ed25519): the live message signature, DDB (distributed database) advert and relay signatures, the relay IPv6 endpoint record version `0x81`, the notify envelope | Typed signatures (#752) |
| `0x0003` | Sidewinder's original signed-transaction form (the 32-byte sender taken as an Ed25519 key) | The typed form, tracked in the Sidewinder repository |
| `0x0004` | Store-and-forward envelope version 2: a new format, with a start date | — |

None is replaced or started yet. Each gets its `REPLACEMENTS` or `STARTS` entry, and so its dates, once the app is live in both stores. An id is never reused.

## Applying the rule

Senders and readers apply `format_standing(format, now)` and `may_start(format, now)` (see "Choosing the envelope format" in [algorithm_ids.md](algorithm_ids.md)):
- A sender doesn't choose a format a node may no longer initiate with, or a new format before its start date (`bingle_core::crypto::format_choice`).
- A reader refuses a format a node may no longer accept. The store-and-forward reader drops an envelope in a format past its stop-accepting cut-off.

The device's clock gives `now`. A user who winds their clock back only keeps their own node using the old format a little longer; their peers still refuse it on their own clocks.

## New key material

Where a replacement needs new keys (post-quantum keys), the rekey window of the key rotation epic (#754) ends at the stop-initiating cut-off: users are prompted at start-up to rekey and back up before it.

## Releasing

See "Starting a format" and "Retiring a format" in [RELEASING.md](../RELEASING.md).
