---
lang: en-GB
---

<p align="center">
  <img src="assets/branding/07d-rounded/a.svg" alt="YouTube Router logo" width="128" height="128">
</p>

<h1 align="center">YouTube Router</h1>

Open YouTube in a dedicated Windows window using a browser and profile of your
choice. Save multiple setups, open them from the tray and create shortcuts
for individual profiles. In Firefox you can also route YouTube tabs into an
existing native YouTube web app.

## Get started

1. Download the Windows x64 ZIP from [Releases](https://github.com/cantwalkwontrun/youtube-router/releases/latest).
2. Extract the whole folder to a permanent location. Keep the executable, icon
   and `assets` together. The setup wizard needs Microsoft Edge WebView2 Runtime.
3. Run `YouTubeWindowRouterRust.exe`. Choose a browser and create a fresh
   profile or link an existing one. You can skip every optional add-on.
4. To change browsers, manage profiles or start the router with Windows,
   right-click the tray icon.

If you previously used the C# router, exit it and disable its startup entry
before switching. You can link the same browser profile without copying it.

## Implemented

### Router updates

In the tray, choose **Check for updates…**. If a newer stable release is available,
the **What's new** window shows both versions and the release notes. Choose
**Install update** to proceed, or **Later** to dismiss it without downloading.
Untick **Check daily** to disable automatic
checks. These contact GitHub's public releases API without sending browser or
profile settings. No download or restart happens without confirmation.

Updates use Windows curl and PowerShell. The helper checks the Windows x64 ZIP
against GitHub's SHA-256 asset digest before stopping Router. This checks file
integrity, not publisher identity. It replaces the executable, icon and runtime
assets, keeps a `.rollback-…` folder and attempts recovery on failure. Router
restarts in the tray; any active waveform scan ends. Before restarting, Router
asks verified single YouTube windows it opened to close. After installation or
rollback it reopens closed windows in their saved profiles. When available,
the video ID and accessible seek position are used to resume playback.
The temporary update folder holds profile IDs, window handles, video IDs and
elapsed seconds until cleanup. Playlists, queues and playback state are not saved.

### Features

- Native Win32 notification-area icon and a bundled, offline WebView2 setup
  wizard: Browser → Profile → Add-ons. It supports keyboard navigation,
  reduced motion and DPI-aware sizing. Setup uses locally installed YouTube Sans
  or bundled Roboto (Latin variable, @fontsource-variable/roboto 5.3.1,
  [SIL Open Font License](assets/onboarding/Roboto-OFL.txt)).
- Read-only discovery of Firefox, Zen, Chrome, Edge, Brave, Vivaldi, Opera
  and Opera GX installations. If Firefox and Zen are both installed,
  choose Zen under **Other Firefox-based browsers** beneath Firefox. Zen keeps
  its own profiles. Routing is opt-in and experimental. If Firefox is
  absent, Zen appears directly in the browser list. Only detected browsers appear.
- Explicit first-run browser/profile selection; setup remembers its progress.
  After completing setup, desktop launches open YouTube in that saved profile.
  Relaunching the same running executable activates setup or opens YouTube,
  without creating a second router instance.
- **New profile** is available on first run and in setup settings.
  It creates an isolated, router-owned profile with no copied cookies, passwords,
  browser settings, extensions or userscripts. Normal YouTube/Google account
  sign-in remains available in the browser; the router never handles credentials.
- Optional setup screens explain Tampermonkey, Master
  Suite and SponsorBlock, show their sources and start browser-owned installation
  flows in the saved profile. Each can be skipped. There are no silent installs,
  enterprise-policy changes or credential storage. Opening an installation page
  is shown as waiting, not as success. Active Gecko Tampermonkey/SponsorBlock can be detected
  from bounded local metadata; manual confirmation is labelled separately.
  Suite installation always requires user confirmation.
- SponsorBlock setup offers a balanced recommended preset, a separate more
  aggressive **Skip more segments** preset and manual import instructions. These fixed
  partial templates contain skipping/display preferences only:
  no user IDs, channel lists, statistics, private servers or profile data.
  Copying it replaces the clipboard only on explicit request. Importing remains
  a separate user action; omitted settings are not overwritten.
  The recommended preset automatically skips sponsors, self-promotion and
  interaction prompts, offers manual skipping for intros/outros/previews, and
  only marks filler/hooks on the timeline. Compact automatic-skip notices remain enabled
  so skips can be undone; full-video skipping is manual.
  Enabled segment categories also appear on the progress bar on a fresh
  SponsorBlock installation, where segment data exists. Existing custom colours
  and visibility preferences are preserved; chapter/full-video labels use
  SponsorBlock's separate presentation rather than normal coloured segments.
- Profile-specific launch requests: regular windows for Firefox, Zen, Opera and
  Opera GX, or app-style windows for Chrome, Edge, Brave and Vivaldi, opening only `https://www.youtube.com/`.
- Optional native Firefox/Zen launching, requiring an existing YouTube app
  registration and matching browser-created shortcut in the chosen profile.
  Registration and shortcut targets are checked read-only; neither is repaired
  or created automatically. Native mode must be explicitly selected.
- Native routing (Firefox and opt-in Zen WIP): stable browser-chrome/document checks,
  process/window identity checks, at-most-once conversion, verification of the
  resulting app window and restoration of staging windows minimised by this
  router. Hidden or ambiguous windows are never forcibly shown.
- Scoped Ctrl+T/Ctrl+N for a recently verified foreground native app window.
  Hooks use bounded cached state; browser/COM/filesystem work stays off the input
  callback. Ctrl+R, Ctrl+Shift+R and F5 remain browser-owned.
- Profile-specific tray extension settings for Firefox/Zen. Active standalone
  options pages open directly only with a valid same-extension UUID mapping;
  embedded/disabled/unreadable targets fall back to the extension manager.
  Chromium browsers use their own extension manager, not guessed internal URLs.
- Bounded metadata parsing, duplicate-field rejection, executable product-name
  checks, path validation and rejection of redirected/reparse-point paths.
- Separate settings, atomic replacement and a previous-record backup. Launch
  targets are rediscovered and revalidated immediately before use.
- A named profile registry and an offline **Manage profiles** view. Browser
  filtering, renaming, default selection and per-profile launch commands use
  bounded opaque identifiers, not paths or browser arguments from the web view.
  The manager is temporary UI state: Back returns to the wizard without resetting
  its saved progress. **New setup** starts a new wizard journal
  without deleting the registry's other profiles.
- Separate confirmed actions remove saved setups or move router-owned profile
  data to recovery storage. Linked profile data cannot be removed. All windows
  for an affected browser must be closed before owned data can be moved.
- Explicit current-user desktop/Start-menu profile shortcuts and an optional
  app-owned Windows startup shortcut. Foreign shortcuts are not replaced or
  removed. These controls do not pin taskbar items or rewrite a browser's identity.
- Unreadable saved settings are distinct from a missing first-run record.
  Saving, profile creation and launching are disabled until that local
  record is recovered; existing profiles are preserved.
- Launches are refused while the original router's normal or test-instance
  mutex exists. YouTube Router never stops the old application automatically.

Version metadata checks avoid selecting an unrelated executable with a browser
filename. They are **not** signature verification or protection against another
process running with the same user's permissions. Portable/non-standard browser
installations outside the recognised environment roots are not supported yet.

## Limits and verification

Zen routing is **WIP**. Regular and linked Zen profiles are launch-only.
The dedicated preset disables [window sync](https://docs.zen-browser.app/user-manual/window-sync)
in the new profile. The Router checks saved preferences, not live browser state.
Zen updates, policies or changes at runtime may affect compatibility. Native
tab conversion and shortcut handling still need live verification on Zen.
Chrome/Edge remain app-style launchers without Firefox-style conversion or
shortcut interception.

**WIP** marks Brave, Vivaldi, Opera and Opera GX. Their launch plans and
wizard flows have automated coverage, but live browser behaviour, profile
isolation and add-on installation still need validation. Opera and Opera GX
use separate Router-created data directories and request regular windows
without app mode. Personal Opera profiles and GX side profiles aren't offered.
Check the active profile before signing in or adding extensions.

Automatic interception of extension popup Options buttons, profile copying and
extension migration are not implemented. Use the explicit
tray settings commands instead. Hard-refresh interception is deliberately absent.

Native registered-app conversion, actual shortcut interception, staging-window
restoration and live extension options still require their own integration test.
Ordinary/app-style browser launch tests do not prove those behaviours. No memory
or CPU comparison has been made; Rust alone does not fix browser or userscript
playback bugs. Startup is opt-in for new installations. No system service is installed.

## Running manually

1. Run `dist/YouTubeWindowRouterRust.exe`. First run opens the setup wizard.
2. Choose an installed browser, then explicitly choose a fresh profile or an
   existing profile. **Create profile** / **Use this profile** saves the choice;
   there is no separate Save button. Existing profiles are never copied.
3. Choose **Skip all add-ons** to go straight to the summary. Otherwise, add
   Tampermonkey for Master Suite or choose **Not now** to go to SponsorBlock.
   Approve installations in your browser, then return to check or confirm them.
   Chromium-based browsers use manual confirmation. Opening a store page or
   downloading a script never counts as installing it.
4. Choose **Open YouTube**, then sign into YouTube normally if wanted. Launching
   a real browser can change focus and update the selected browser profile.
5. Later desktop launches open YouTube directly. Use tray **Setup and settings…**
   to revisit the wizard; **Change setup** starts new choices without removing
   existing profiles. Closing setup hides it and retains saved progress.
   Tray **Exit** asks verified YouTube windows opened during this Router session
   to close. It never kills the browser. Pre-existing windows, setup pages and
   windows whose ownership is unclear stay open. Manual `--stop` leaves windows open.

The wizard uses the installed Microsoft Edge WebView2 Runtime, not the Edge
browser or a remote website. Its HTML, styles and scripts are embedded locally;
the page cannot browse, download or directly access the filesystem. Its native
bridge accepts only fixed setup commands. A separate incognito UI context is
used. If WebView2 cannot start, setup reports the error; it does not
silently present the old troubleshooting panel as onboarding.

For native Firefox mode, link the profile containing the existing YouTube app.
Refresh the browser list, select **Native YouTube app**,
then save.
The checkbox is unavailable without a unique valid registration and matching
shortcut. Setup never chooses an existing app/profile automatically.
Registering a second app can affect an existing browser-created shortcut; do not
use that as an isolated test without first resolving shortcut ownership. Native
mode is not required for ordinary launch testing or optional add-on setup.

After restarting the router, confirm the saved browser/profile is retained.
Use tray **Setup and settings…** to switch or create another profile. You should
not see sign-ins or extensions from a different profile in a newly created one.
Chromium setup opens an ordinary window in the same profile rather than adding
setup tabs to the app-style YouTube window.

Tampermonkey setup uses Mozilla Add-ons, Chrome Web Store, Microsoft Edge
Add-ons or Opera Add-ons. SponsorBlock uses the Chrome Web Store for Vivaldi,
Opera and Opera GX. Master Suite setup opens the latest released GitHub `.user.js`
asset, not a development copy from `main`. The public repository does not require
GitHub sign-in. A browser download can require manual import into Tampermonkey.
If installation does not appear, return to the optional setup button after
installing Tampermonkey. The router does not manage userscript updates.

On Chromium, use **Manage extensions…** to enable Tampermonkey's **Allow User
Scripts** permission where available (or Developer Mode where required).
Reload the new YouTube page after installing the suite. Existing standalone
component userscripts should not run alongside the master suite.

Settings are stored under
`%LOCALAPPDATA%/YouTube Router/browser-selection.json`.
Blank profile data is stored below that directory's `BrowserProfiles`
folder. Firefox/Zen use a separate profile directory; Chromium additionally uses
its own user-data directory and `Default` subprofile. An ownership marker is
required for discovery. Standard browser profile registries are not rewritten,
and each creation gets a new random directory rather than reusing old data.
Closing/cancelling setup leaves the new profile on disk; nothing is deleted.

### Named profiles and recoverable removal

Open **Manage profiles** from setup to list saved YouTube setups, filter by
browser, rename a setup, open it, select its default or create its desktop and
Start-menu shortcuts. Available, unavailable, app-owned, linked and default
states are shown separately. An unavailable setup can still be removed from the
saved list without guessing a replacement browser or profile.

The registry is `profile-registry.json` in the router settings directory.
Opening the manager explicitly initialises it from a valid legacy selection when
needed. Read-only discovery does not migrate settings. An existing registry,
including an empty one, is authoritative: a removed entry is not silently restored
from an old selection file. A profile's saved identifier is local configuration,
not a browser account ID. Do not share these records as a public template.

- **Remove selected setups** removes only their saved bindings and validated
  router-owned launch shortcuts. Their browser data remains in place.
- **Delete selected owned data** is recoverable removal, not permanent erasure.
  After native confirmation, owned profile directories are moved to
  `%LOCALAPPDATA%/YouTube Router/RemovedProfiles`, preserving
  sign-ins, extensions and other local data there for recovery. They no longer
  appear as active setups. Linked profiles and running browsers are refused.
  Keep the recovery folder private; it still contains the removed profile data.

Changing the default of a completed setup keeps the wizard completed but does not
transfer extension-installation confirmations from the former profile. An
interrupted wizard retains its original progress; it is not treated as completed
by a default change. If its selected profile has changed, start setup again
explicitly rather than assuming that its earlier approvals apply elsewhere.

### Tray menu

The dark tray menu groups launchers, settings and diagnostics. Open a profile,
extension settings or audio waveform controls directly from its submenus.
Monochrome icons sit beside each label, with ticks on the right for enabled
options. High contrast keeps the standard Windows menus.

### Shortcuts, Windows startup and taskbar limits

**Create desktop and Start shortcuts** creates app-owned launch links for that
named setup. They invoke the router with a fixed `--profile` switch and validated
registry identifier. They do not embed account credentials or arbitrary URLs.
Startup is a separate per-user link to the fixed `--background` command; no
administrator rights, service or browser policy is used. The startup checkbox is
disabled if a conflicting foreign link exists or shell integration is unavailable.

Shortcut icons and the router manager's own application identity do not change a
browser window's identity. Windows and the browser still control taskbar grouping.
Taskbar pinning/unpinning remains a manual Windows action; the router does not
rewrite browser-created app registrations, native YouTube shortcuts or existing
pins. Creating a profile shortcut therefore does not promise a separately grouped
or permanently pinned YouTube browser window.

If your default is a registered Firefox or Zen YouTube app, run
`.\dist\router-audit.exe --prepare-taskbar-shortcut` from the project folder.
Pin the **YouTube Router** shortcut at the printed location in place of the
ordinary Router pin. It launches the router but uses that YouTube app’s
taskbar ID, so Windows can group its windows under the Router icon. The command
leaves the original browser shortcut and your pins alone. If you switch to a
different default, unpin this shortcut and use the ordinary launcher instead.

### Zen routing (WIP)

1. Choose Zen and **New profile with routing · WIP**. Only this choice adds
   `browser.taskbarTabs.enabled=true` and `zen.window-sync.enabled=false` to
   the new profile. The ordinary **New profile** option keeps Zen’s defaults.
2. Finish setup. On the YouTube homepage in that profile, use Zen’s
   **Add tab to taskbar** action if available. Check for any existing
   browser shortcut before confirming. The Router never registers the app for you.
3. From the tray open **Advanced troubleshooting…** → **Refresh browsers**.
   Confirm the profile, tick **Native YouTube app with Zen routing (WIP)**,
   then **Save selection**. If only launch mode appears, close the new
   profile normally so Zen saves its preferences, then refresh. If the action or
   registration is missing, keep using an ordinary window.

The worker rechecks Router ownership, the original preset, saved preferences
and native registration. It only considers ordinary windows from the same
process as the registered app. Zen skips the Firefox middle-click minimisation.

### Fresh Zen appearance

New router-owned Zen profiles receive an app-authored **Black compact** preset:
dark browser chrome, zero content separation and Compact Mode hiding the side-tab
bar while retaining the top toolbar and browser controls. The generated
`user.js` and colour-only `chrome/userChrome.css` are written only into an empty,
newly created profile. Existing or linked Zen profiles are not restyled, and no
personal theme, workspace, bookmarks, cookies, credentials or extension settings
are copied. The manager displays the recorded appearance separately from browser
availability. Browser updates can change chrome selectors; this is not a promise
to reproduce every detail of an existing Zen window or its bookmark bar.

Paths use recognised environment tokens rather than an absolute account path;
profile-directory suffixes are still local configuration and should not be
shared. No existing .NET selection is imported. A malformed existing settings
record is left intact rather than overwritten. Preserve `profile-registry.json`
and its `.previous` backup for recovery; older setups use `browser-selection.json`.
Do not rename, delete or replace these records merely to bypass a settings error.
Wizard progress is
stored in the same directory as `onboarding.json`, with a previous-record backup.
Choose **Try again** after recovering a record. Do not delete `BrowserProfiles`
to fix a settings-record error.

To reverse a local migration, use its verified backup of executables and
shortcuts. Never run both routers at once. Browser profiles are independent
of the router binaries.

After building, `scripts/New-DesktopShortcut.ps1` creates the distinct
**YouTube Router** desktop shortcut with the light/dark-safe icon.
It refuses to replace a shortcut to a different application and does not launch
the app. The shortcut points to `dist`; keep that folder in place.

## Experimental audio waveform previews

**Off by default, including after every app restart.** The native settings button
and tray **Audio waveform previews** menu control this feature. It does not
modify, seek, mute or route the playing video's audio.

1. Provide trusted existing `yt-dlp.exe` and `ffmpeg.exe`, either in `dist/tools`
   or in an absolute directory on `PATH`. An existing `node.exe` is used if found.
   The app shows the selected paths before enabling; it checks names and paths,
   not signatures. It does not download tools or install services.
2. Choose **Enable for this session…** and review the CPU/network warning.
3. Use **Show companion file…**, then import `waveform-companion.user.js` through
   Tampermonkey's **Utilities > Import from file** in the selected browser profile.
   Review and approve installation yourself. The main Suite need not be changed.
4. Choose **Copy pairing code** in the native app. Paste it only into the
   companion's Tampermonkey menu pairing prompt, then enable the companion.
   Replace the clipboard contents afterwards; clipboard history may retain it.
5. Hover over a recognised video thumbnail. Explicitly choose **Scan audio** to
   analyse an uncached video. Hover alone never starts a download. Completed
   scans show a static, full-track min/max waveform over the bottom fifth of the
   thumbnail. **Cancel** stops the active scan.

The connection binds only `127.0.0.1:47653` and requires a random, session-only
256-bit bearer token for every request. It rejects other hosts/origins, malformed
requests and arbitrary URLs. The token stays in Tampermonkey's private script
storage, not page storage. Restarting or disabling the native feature expires
it; pair again after restarting. No localhost probing occurs when unpaired.

Scans download the full lowest-quality audio track without browser cookies or
credentials. Private, age-restricted, unavailable, live or unknown-duration videos
can fail. Limits: one scan, six-hour known duration, 200 MiB compressed input,
five minutes total and bounded child-process memory. FFmpeg decodes on one thread
at below-normal process priority into 600 min/max bins, without retaining a full
PCM buffer or saving audio. A 32-result memory-only cache is lost on app exit.
The app terminates its scan process tree on cancellation, disable or exit.

A waveform indicates amplitude, not speech or useful content. Fireplace noise,
music and other continuous sounds can look as loud as dialogue. This is not
silence classification, GPU acceleration or SponsorBlock integration. It uses
CPU and bandwidth and cannot guarantee zero impact on concurrent playback.

## Building

Requires Windows, Rust 1.99 or newer with the `x86_64-pc-windows-msvc` target,
and the Microsoft C++ build tools/Windows SDK. Dependencies are pinned in `Cargo.lock`.

From PowerShell:

```powershell
.\scripts\Build.ps1
# Or provide an existing Rust toolchain's bin directory:
.\scripts\Build.ps1 -ToolchainBin 'D:\Tools\Rust\bin'
```

The build checks formatting, treats compiler warnings as errors, runs tests,
builds release executables and copies them to `dist`. `-TestOnly` skips the
release build; `-Stage` copies the verified release to `dist/candidate` instead
of replacing a running `dist` build. `-Offline` uses cached dependencies without network
access. Dependency downloads are isolated under this project's ignored
`.build/cargo`, and the script restores its process-local environment afterwards.
The CRT is statically linked and build paths are remapped. No changes are made
to an existing Rust installation or its Cargo cache.

The default workflow runs all tests. `-SkipNativeWebViewTests` explicitly excludes
the native WebView2 tests for partial verification/staging when that runtime
cannot be tested safely. A successful partial build must report those exclusions;
it is not a full test pass and does not validate native manager interaction.
Run `cargo clippy --locked --all-targets -- -D warnings` separately.

The optional browser tests use Node.js 20+, Playwright Firefox and an installed
Chrome browser. Run `npm ci`, `npx playwright install firefox` and `npm test`.
To also test onboarding in Chrome, run
`$env:YT_SUITE_TEST_BROWSER='chrome'` then `node --test scripts/onboarding-ui.test.mjs`.

If editing the artwork, run `scripts/Build-Icon.ps1 -VariantDirectory assets/branding/browser-launchers`
with ImageMagick 7 before building. The launcher uses taller artwork at
16–48 px and a wider version at 64–256 px.

## Non-disruptive diagnostics

```powershell
.\dist\router-audit.exe
.\dist\router-audit.exe --ui-check
.\dist\router-audit.exe --onboarding-check
```

The first command reports browser/profile counts and capabilities without
printing paths, profile labels, window titles, video URLs or process IDs.
The second creates and exercises only the router's **hidden** advanced settings
controls, checks their bounds and confirms the foreground window is unchanged.
It also checks that renderer activity defers re-entrant setup and exit actions.
The third renders six wizard stages through the actual installed WebView2
runtime, verifies the local IPC handshake and saves PNG previews under
`.build/onboarding-review/native`. It uses synthetic choices, a hidden window
and its own marked UI cache, without reading personal browser settings.
None of these commands saves personal settings, creates browser profiles, adds
a tray icon, launches a browser or installs input hooks.

Browser-store installation and native routing remain separate integration checks.

## Isolated live launch tests

Run one browser at a time from the project directory:

```powershell
.\dist\router-smoke.exe Firefox
.\dist\router-smoke.exe Zen
.\dist\router-smoke.exe Chrome
.\dist\router-smoke.exe Edge
.\dist\router-smoke.exe Brave
.\dist\router-smoke.exe Vivaldi
.\dist\router-smoke.exe Opera
.\dist\router-smoke.exe "Opera GX"
```

These commands open visible windows and may take focus. Each creates a random,
marked disposable profile under `.build/smoke-runs`; no existing profile is used
or copied. Gecko uses a test-only isolation flag, and disposable-profile/browser
arguments suppress onboarding. Firefox's test-only notification bypass does not
write terms acceptance or alter real-profile consent settings. Normal first-run
setup remains browser-owned.

The check verifies process ownership, profile initialisation and a YouTube or
YouTube-consent document. Ordinary Gecko launching can use a uniquely visible
document plus its browser-chrome address bar if the document URL is unavailable;
native routing cannot use that fallback. Chromium checks require a matching outer
document. App-style launches additionally require no visible omnibox, allowing
an additional Edge-owned web surface. Opera's regular windows do not need to
hide the address bar.
These are launch checks, not video-playback, sign-in or extension-install tests.

Only retained owned-process handles/windows can be closed. Profile deletion
requires confirmed process exit, an exact generated directory/marker and no
reparse-point descendants. If ownership or cleanup cannot be proved, the test
fails and leaves the profile for inspection. Reports omit paths, profile names,
window titles, video URLs and process IDs. An absent browser is reported as
`NotInstalled`, not as a passing browser test.

## Remaining live checks

Verify sign-in startup, physical Ctrl+T/N, Ctrl+Shift+R, middle-click
conversion and restoration, extension options and fresh-Zen appearance.
