//! The app's icon in the Dock.

/// Shows how many sessions need the user, or nothing for 0.
#[cfg(target_os = "macos")]
pub fn show_waiting(sessions: usize) {
    use objc2_app_kit::NSApplication;
    use objc2_foundation::{MainThreadMarker, NSString};

    // The window's code runs on the main thread.
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let label = (sessions > 0).then(|| NSString::from_str(&sessions.to_string()));
    let tile = NSApplication::sharedApplication(main).dockTile();
    tile.setBadgeLabel(label.as_deref());
}

#[cfg(not(target_os = "macos"))]
pub fn show_waiting(_sessions: usize) {}
