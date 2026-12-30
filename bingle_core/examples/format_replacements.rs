//! Print the format dates in force, one per line, tab-separated, times as Unix seconds:
//!
//! - a replacement (issue #753):
//!   `replacement  format  live_since  stop_initiating_at  stop_accepting_at  issue`;
//! - a new format's start date (issue #751):
//!   `start  format  readable_since  start_initiating_at  start_initiating_at  issue`.
//!
//! The fourth column is the date to check before, and the fifth the date the check stops.
//! `scripts/check_format_cutoffs.sh` reads it to open an issue before a date arrives.
//!
//! Run with: `cargo run -q -p bingle_core --example format_replacements`

use bingle_core::util::deprecation::{REPLACEMENTS, STARTS};

fn main() {
    for r in REPLACEMENTS {
        println!(
            "replacement\t{}\t{}\t{}\t{}\t{}",
            r.format.name(),
            r.live_since,
            r.stop_initiating_at(),
            r.stop_accepting_at(),
            r.issue
        );
    }
    for s in STARTS {
        println!(
            "start\t{}\t{}\t{}\t{}\t{}",
            s.format.name(),
            s.readable_since,
            s.start_initiating_at(),
            s.start_initiating_at(),
            s.issue
        );
    }
}
