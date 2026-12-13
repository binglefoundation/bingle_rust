use bingle_core::engine::BingleAccessUnsafeForTests;
use std::fs;
use std::sync::Arc;

use crate::util::test_util::project_tmp_dir_path;
use bingle_core::api::bingle_api::{
    BingleApi, BingleApiInternal, OnListeningHandler, StartOptions,
};
use bingle_core::api::bingle_api_impl::BingleApiImpl;

#[test]
#[cfg(not(target_os = "ios"))]
pub fn on_listening_handler_creates_and_deletes_sentinel() {
    let dir = project_tmp_dir_path("listening-sentinel");
    let sentinel_path = dir.join("listening.sentinel");
    let sentinel_str = sentinel_path.to_string_lossy().to_string();

    // Set up API and install an OnListeningHandler that mirrors CLI behavior
    let api = BingleApiImpl::new(&StartOptions::new("".into()));
    let path_clone = sentinel_str.clone();
    let handler: Arc<OnListeningHandler> =
        Arc::new(move |r: &bingle_core::api::bingle_api::ListeningReport| {
            let listening = r.listening;
            if listening {
                // Create or truncate the sentinel file
                if let Ok(mut f) = fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&path_clone)
                {
                    use std::io::Write;
                    let _ = writeln!(f, "listening");
                }
            } else {
                let _ = fs::remove_file(&path_clone);
            }
        });
    api.access_unsafe_for_tests(|a: &mut BingleApiImpl| a.set_on_listening(Some(handler)));

    // Notify true -> file should exist
    api.access_unsafe_for_tests(|a: &mut BingleApiImpl| {
        a.notify_listening(true, bingle_core::engine::NatType::Unknown)
    });
    assert!(
        sentinel_path.exists(),
        "sentinel file should be created on listening=true"
    );

    // Notify false -> file should be removed
    api.access_unsafe_for_tests(|a: &mut BingleApiImpl| {
        a.notify_listening(false, bingle_core::engine::NatType::Unknown)
    });
    assert!(
        !sentinel_path.exists(),
        "sentinel file should be removed on listening=false"
    );
}
