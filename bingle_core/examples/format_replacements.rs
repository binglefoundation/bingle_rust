//! Print the format replacements in force (issue #753), one per line, tab-separated:
//! `format  live_since  stop_initiating_at  stop_accepting_at  issue`, times as Unix seconds.
//! `scripts/check_format_cutoffs.sh` reads it to open an issue before a cut-off arrives.
//!
//! Run with: `cargo run -q -p bingle_core --example format_replacements`

use bingle_core::util::deprecation::REPLACEMENTS;

fn main() {
    for r in REPLACEMENTS {
        println!(
            "{}\t{}\t{}\t{}\t{}",
            r.format.name(),
            r.live_since,
            r.stop_initiating_at(),
            r.stop_accepting_at(),
            r.issue
        );
    }
}
