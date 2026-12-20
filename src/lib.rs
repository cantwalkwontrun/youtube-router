pub mod activation;
pub mod appearance;
pub mod audio_bridge;
pub mod audio_setup;
mod diagnostics;
pub mod discovery;
pub mod extensions;
pub mod launch;
pub mod model;
pub mod native;
pub mod native_app;
pub mod onboarding;
pub mod onboarding_check;
pub mod onboarding_host;
pub mod owned_profiles;
mod owned_windows;
pub mod paths;
pub mod process_tree;
pub mod profile_management;
pub mod profile_registry;
pub mod routing;
pub mod runtime;
pub mod setup;
pub mod shell_integration;
pub mod smoke;
pub mod sponsorblock;
pub mod startup;
pub mod store;
pub mod tray;
mod tray_menu;
mod updates;
pub mod waveform;
pub mod window_access;

#[cfg(test)]
mod test_support;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouterError {
    InvalidPath,
    InvalidSelection,
    UnsupportedBrowser,
    NativeModeNotPorted,
    BrowserUnavailable,
    ProfileUnavailable,
    StorageUnavailable,
    MigrationBlocked,
    MetadataInvalid,
    ExistingRouterRunning,
    PrototypeAlreadyRunning,
    WindowsFailure,
    NativeRegistrationInvalid,
    RoutingUnavailable,
    ProfileInUse,
    ProfileShared,
    ProfileNotOwned,
    ShellConflict,
    ProfileRemovedShortcutCleanupFailed,
    ProfileRemovalRecoveryNeeded,
}

impl RouterError {
    pub fn message(self) -> &'static str {
        match self {
            Self::InvalidPath => "The selected path is unsupported or redirected.",
            Self::InvalidSelection => "The browser selection is invalid or unsupported.",
            Self::UnsupportedBrowser => "This browser is discovery-only in the prototype.",
            Self::NativeModeNotPorted => {
                "Native Firefox app mode has not been ported. Select an ordinary profile explicitly instead."
            }
            Self::BrowserUnavailable => "The browser is no longer a recognised installation.",
            Self::ProfileUnavailable => {
                "The selected profile is no longer available in that browser."
            }
            Self::StorageUnavailable => "YouTube Router settings could not be read or saved.",
            Self::MigrationBlocked => {
                "Could not rename the old settings folder. Close Router browser profiles and check for an existing YouTube Router folder in %LOCALAPPDATA%. No folders were merged."
            }
            Self::MetadataInvalid => {
                "Browser metadata is invalid, ambiguous or exceeds its size limit."
            }
            Self::ExistingRouterRunning => {
                "The existing router is running. Exit it before testing window launches from this prototype. It has not been stopped."
            }
            Self::PrototypeAlreadyRunning => {
                "The Rust prototype is already running. Use its tray icon."
            }
            Self::WindowsFailure => "A required Windows operation failed.",
            Self::NativeRegistrationInvalid => {
                "The native YouTube app registration or shortcut is missing, ambiguous or no longer matches this browser/profile. Open YouTube in Firefox or a dedicated Zen routing profile, use Add tab to taskbar, then refresh settings. No registration was changed."
            }
            Self::RoutingUnavailable => {
                "Native routing could not be started or validated. No browser shortcut has been intercepted and the selection was not changed."
            }
            Self::ProfileInUse => {
                "Close all windows for this browser before removing its profile data. No browser has been closed."
            }
            Self::ProfileShared => {
                "Another saved setup uses this profile. Remove the other setup first, or keep the browser data."
            }
            Self::ProfileNotOwned => {
                "Only router-created profiles can be removed. Linked browser profiles are never deleted."
            }
            Self::ShellConflict => {
                "A shortcut is not owned by this router. It has not been changed."
            }
            Self::ProfileRemovedShortcutCleanupFailed => {
                "The saved setup was removed. Profile data was kept or moved to RemovedProfiles as requested, but some launch shortcuts could not be removed. Browser-created shortcuts and taskbar pins were left unchanged."
            }
            Self::ProfileRemovalRecoveryNeeded => {
                "Removal did not complete and some profile data remains in RemovedProfiles. Nothing was permanently erased. Do not create or replace profiles at the old location; recover the retained data before retrying."
            }
        }
    }
}

impl std::fmt::Display for RouterError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for RouterError {}
pub type Result<T> = std::result::Result<T, RouterError>;
