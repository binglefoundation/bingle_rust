// The test helpers' temporary paths are unique, even for calls made together on parallel
// threads: same-microsecond calls used to collide on macOS, so one test's cleanup deleted
// another's file.

use bingle_test::temp_file_helpers::project_tmp_file_path;
use std::collections::HashSet;
use std::path::PathBuf;

#[test]
pub fn consecutive_tmp_paths_are_distinct() {
    let paths: HashSet<PathBuf> = (0..10_000)
        .map(|_| project_tmp_file_path("tmp-paths-test", ".json"))
        .collect();
    assert_eq!(paths.len(), 10_000);
}

#[test]
pub fn tmp_paths_made_on_parallel_threads_are_distinct() {
    let handles: Vec<_> = (0..8)
        .map(|_| {
            std::thread::spawn(|| {
                (0..1_000)
                    .map(|_| project_tmp_file_path("tmp-paths-test", ".json"))
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let paths: HashSet<PathBuf> = handles
        .into_iter()
        .flat_map(|h| h.join().expect("thread"))
        .collect();
    assert_eq!(paths.len(), 8_000);
}
