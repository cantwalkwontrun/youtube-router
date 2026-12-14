use router_core::{
    Result, RouterError, discovery, launch,
    model::{BrowserInstallation, BrowserKind, BrowserSelection},
    native, native_app, onboarding,
    paths::KnownRoots,
    routing, store, window_access,
};
use serde_json::json;

fn main() {
    std::panic::set_hook(Box::new(|_| eprintln!("Prototype audit failed.")));
    if let Err(error) = audit() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
fn audit() -> router_core::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).take(2).collect();
    if args == ["--check-native-profile"] || args == ["--link-native-profile"] {
        return native_profile(args == ["--link-native-profile"]);
    }
    if args == ["--prepare-taskbar-shortcut"] {
        let path = router_core::shell_integration::prepare_taskbar_shortcut()?;
        println!("Ready to pin: {}", path.display());
        return Ok(());
    }
    if args == ["--ui-check"] {
        return router_core::tray::check_hidden_ui();
    }
    if args == ["--onboarding-check"] {
        return router_core::onboarding_check::run().map_err(|error| {
            eprintln!("{error}");
            router_core::RouterError::WindowsFailure
        });
    }
    if !args.is_empty() {
        return Err(router_core::RouterError::InvalidSelection);
    }
    let roots = KnownRoots::system()?;
    let catalog = discovery::discover(&roots);
    let saved = store::load(&roots);
    let valid = match &saved {
        Ok(Some(selection)) => launch::validate_selection(selection, &catalog, &roots).is_ok(),
        _ => false,
    };
    println!("{}", serde_json::to_string_pretty(&json!({
        "schemaVersion": 1, "prototypeVersion": env!("CARGO_PKG_VERSION"), "readOnly": true,
        "automaticRouting": false, "inputHooks": false, "nativeFirefoxMode": false,
        "availableCapabilities": {
            "validatedNativeLaunch": ["Firefox", "Zen"],
            "nativeRoutingAndShortcuts": ["Firefox"],
            "experimentalRoutingAndShortcuts": ["Zen"],
            "profileExtensionSettings": ["Firefox", "Zen"],
            "chromiumExtensionManager": true,
        },
        "zenRoutingProfilesWithSavedPreferences": catalog.iter()
            .filter(|b| b.kind == BrowserKind::Zen)
            .flat_map(|b| &b.profiles)
            .filter(|profile| router_core::runtime::routing_profile(BrowserKind::Zen, profile, &roots)).count(),
        "legacyRouterRunning": router_core::native::legacy_router_running(),
        "savedSelectionPresent": matches!(saved, Ok(Some(_))), "savedSelectionValid": valid,
        "selectionReadError": saved.err().map(|error| error.message()),
        "browsers": catalog.iter().map(|browser| json!({ "kind": browser.kind, "profileCount": browser.profiles.len(),
            "launchSupported": true, "wip": browser.kind.experimental(), "routerProfilesOnly": browser.kind.opera() })).collect::<Vec<_>>(),
    })).map_err(|_| router_core::RouterError::MetadataInvalid)?);
    Ok(())
}

fn native_profile(link: bool) -> Result<()> {
    let _exclusive = link.then(native::PrototypeMutex::acquire).transpose()?;
    let roots = KnownRoots::system()?;
    let catalog = discovery::discover(&roots);
    let selection = native_candidate(&catalog, &roots)?;
    let (browser, _) = launch::validate_selection(&selection, &catalog, &roots)?;
    let app_id = selection
        .web_app_id
        .as_deref()
        .ok_or(RouterError::NativeRegistrationInvalid)?;
    let mut matching = 0;
    let mut verified = 0;
    let mut matching_addresses = 0;
    let automation = window_access::Automation::new()?;
    for window in window_access::windows(&browser.executable) {
        if window_access::class(window.handle) != "MozillaWindowClass"
            || !window_access::app_id(window.handle)
                .is_some_and(|id| id.eq_ignore_ascii_case(app_id))
            || !window_access::matches(window, &browser.executable)
        {
            continue;
        }
        matching += 1;
        if let Ok(evidence) = automation.inspect(window.handle, true)
            && let Some(page) = evidence
                .page
                .filter(|page| routing::page_key(page).is_some())
            && window_access::matches(window, &browser.executable)
            && window_access::app_id(window.handle)
                .is_some_and(|id| id.eq_ignore_ascii_case(app_id))
        {
            verified += 1;
            if evidence
                .address
                .as_deref()
                .is_some_and(|address| routing::same_page(address, &page))
            {
                matching_addresses += 1;
            }
        }
    }
    if link {
        onboarding::link_native_profile(&selection, &roots)?;
    }
    let default_matches = store::load(&roots)?.as_ref() == Some(&selection);
    let completed = default_matches && !onboarding::needs_setup(&roots);
    if link && !completed {
        return Err(RouterError::StorageUnavailable);
    }
    println!(
        "{}",
        json!({
            "schemaVersion": 1, "readOnly": !link, "automaticRouting": false, "inputHooks": false,
            "nativeFirefoxRegistrationValid": true, "nativeAumidWindows": matching,
            "verifiedYouTubeWindows": verified, "matchingAddressWindows": matching_addresses,
            "defaultMatches": default_matches,
            "completedSetup": completed, "legacyRouterRunning": native::legacy_router_running()
        })
    );
    Ok(())
}

fn native_candidate(
    catalog: &[BrowserInstallation],
    roots: &KnownRoots,
) -> Result<BrowserSelection> {
    let mut found = None;
    for browser in catalog
        .iter()
        .filter(|browser| browser.kind == BrowserKind::Firefox)
    {
        for profile in &browser.profiles {
            let registration = profile.directory.join(r"taskbartabs\taskbartabs.json");
            if !registration
                .try_exists()
                .map_err(|_| RouterError::StorageUnavailable)?
            {
                continue;
            }
            for app in native_app::discover(profile, roots)? {
                if found.is_some() {
                    return Err(RouterError::NativeRegistrationInvalid);
                }
                let mut selection = launch::selection_for(browser, profile, roots)?;
                selection.web_app_id = Some(app.id);
                found = Some(selection);
            }
        }
    }
    found.ok_or(RouterError::NativeRegistrationInvalid)
}
