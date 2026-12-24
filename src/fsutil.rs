//! Small filesystem helpers shared across the crate.

use std::path::Path;

/// Restrict a file so that only its owner can read or write it (`0600`).
///
/// Used for files that hold secrets — the RemotePairing identity, the AirPlay
/// signing key, and the settings file that stores the notification relay token.
/// Best effort: failures are ignored, and on non-Unix targets this is a no-op.
pub fn restrict_to_owner(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}
