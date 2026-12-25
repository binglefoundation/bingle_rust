#!/usr/bin/env bash
# scripts/check_format_cutoffs.sh
# Purpose: open an issue when a format replacement's first cut-off is close (issue #753).
#
# Each entry in bingle_core::util::deprecation::REPLACEMENTS counts its cut-offs from the date the
# app with the replacement went live in both stores. If that date was set too early, or the release
# slipped, newer nodes would stop initiating with the old format before users can update. So, from
# WARN_DAYS before an entry's stop-initiating cut-off until its stop-accepting cut-off, this script
# makes sure an open issue asks someone to confirm or move the date.
#
# Usage:
#   scripts/check_format_cutoffs.sh [--dry-run] [--warn-days N]
#
#   --dry-run       Print what is due; don't open issues.
#   --warn-days N   How many days before the cut-off to open the issue (default 21).
#
# Needs `cargo`, and `gh` signed in with permission to open issues (unless --dry-run).
# Run weekly by .github/workflows/format-cutoff-check.yml.

set -euo pipefail

DRY_RUN=0
WARN_DAYS=21
while [[ $# -gt 0 ]]; do
  case "$1" in
    --dry-run) DRY_RUN=1; shift ;;
    --warn-days) WARN_DAYS="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

now=$(date -u +%s)
warn_secs=$((WARN_DAYS * 86400))
entries=$(cargo run -q -p bingle_core --example format_replacements)

if [[ -z "$entries" ]]; then
  echo "No format replacements in force."
  exit 0
fi

utc_date() {
  # GNU date (CI) or BSD date (macOS).
  date -u -d "@$1" +%Y-%m-%d 2>/dev/null || date -u -r "$1" +%Y-%m-%d
}

due=0
while IFS=$'\t' read -r format live_since stop_initiating stop_accepting issue; do
  if (( now < stop_initiating - warn_secs || now >= stop_accepting )); then
    continue
  fi
  due=1
  title="Format cut-off due: ${format} stops being initiated on $(utc_date "$stop_initiating")"
  echo "$title"
  if (( DRY_RUN )); then
    continue
  fi
  existing=$(gh issue list --state open --search "in:title \"${title}\"" --json title --jq '.[].title')
  if grep -Fxq "$title" <<<"$existing"; then
    echo "  already open"
    continue
  fi
  body="The format replacement for \`${format}\` counts its cut-offs from $(utc_date "$live_since"), the date the app that writes the replacement went live in both the App Store and Google Play (\`bingle_core::util::deprecation::REPLACEMENTS\`, tracking issue #${issue}).

- From $(utc_date "$stop_initiating"), nodes stop initiating with \`${format}\`.
- From $(utc_date "$stop_accepting"), they stop accepting it.

Before the first date:
- [ ] Confirm the app with the replacement really was live in both stores on $(utc_date "$live_since"), and no build in App Store review still needs the old format.
- [ ] If not, move \`live_since\` in a release before the cut-off (see spec/deprecation_policy.md).

Opened by scripts/check_format_cutoffs.sh (issue #753)."
  gh issue create --title "$title" --body "$body"
done <<<"$entries"

if (( ! due )); then
  echo "No cut-off within ${WARN_DAYS} days."
fi
