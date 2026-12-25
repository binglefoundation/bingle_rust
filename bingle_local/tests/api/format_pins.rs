//! The envelope format pinned per recipient (issue #750): never lowered, and kept across save and
//! load, so a recipient's capabilities can't be wound back to downgrade what this sender sends it.

use std::path::PathBuf;

use bingle_local::api::{BingleApiLocalImpl, BingleLocalApi, LocalApiConfig};
use bingle_test::temp_file_helpers::project_tmp_dir_path;

const ALICE: &str = "P577PSTDICQ6PQFBR5YMDMJ2YVK7LT5V4GOPNVDLCEDJIL7XGRWC5BRFWA";
const BOB: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAY5HFKQ";

/// A state directory, removed afterwards.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        Self(project_tmp_dir_path(name))
    }

    fn path(&self) -> String {
        self.0
            .join("state.json")
            .to_str()
            .expect("utf-8 path")
            .to_string()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
#[cfg(not(target_os = "ios"))]
fn a_pin_rises_and_is_never_lowered() {
    let api = BingleApiLocalImpl::new(LocalApiConfig::default());
    assert_eq!(api.pinned_format(ALICE), None);
    api.pin_format(ALICE, 1);
    assert_eq!(api.pinned_format(ALICE), Some(1));
    api.pin_format(ALICE, 2);
    assert_eq!(api.pinned_format(ALICE), Some(2));
    api.pin_format(ALICE, 1);
    assert_eq!(api.pinned_format(ALICE), Some(2));
    // Each recipient has its own pin.
    assert_eq!(api.pinned_format(BOB), None);
}

#[test]
#[cfg(not(target_os = "ios"))]
fn pins_survive_save_and_load() {
    let dir = Dir::new("format-pins");
    let api = BingleApiLocalImpl::new(LocalApiConfig::default());
    api.pin_format(ALICE, 2);
    api.pin_format(BOB, 1);
    api.save(&dir.path()).expect("save");

    let mut fresh = BingleApiLocalImpl::new(LocalApiConfig::default());
    fresh.load(&dir.path()).expect("load");
    assert_eq!(fresh.pinned_format(ALICE), Some(2));
    assert_eq!(fresh.pinned_format(BOB), Some(1));
}

#[test]
#[cfg(not(target_os = "ios"))]
fn a_state_file_without_pins_loads_with_none() {
    let dir = Dir::new("format-pins-none");
    let api = BingleApiLocalImpl::new(LocalApiConfig::default());
    api.save(&dir.path()).expect("save");
    let saved = std::fs::read_to_string(dir.path()).expect("read state file");
    assert!(
        !saved.contains("format_pins"),
        "an empty pin map is left out"
    );

    let mut fresh = BingleApiLocalImpl::new(LocalApiConfig::default());
    fresh.load(&dir.path()).expect("load");
    assert_eq!(fresh.pinned_format(ALICE), None);
}
