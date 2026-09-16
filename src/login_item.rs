//! "Open at login", via `SMAppService`.
//!
//! Only works for a real app bundle: macOS registers the *bundle*, so a
//! bare `cargo run` binary can't be a login item.

use objc2_service_management::SMAppService;

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let service = unsafe { SMAppService::mainAppService() };
    let result = unsafe {
        if enabled {
            service.registerAndReturnError()
        } else {
            service.unregisterAndReturnError()
        }
    };
    result.map_err(|error| error.localizedDescription().to_string())
}
