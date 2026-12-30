//! Validation and atomic persistence of setup progress.
use super::*;

pub(super) fn progress_path(roots: &KnownRoots) -> Result<PathBuf> {
    Ok(roots.prototype_directory()?.join(RECORD_NAME))
}

pub(super) fn parse_progress(bytes: &[u8], roots: &KnownRoots) -> Result<Progress> {
    if bytes.len() > MAX_RECORD {
        return Err(RouterError::MetadataInvalid);
    }
    let value = strict_json(bytes)?;
    let legacy = value
        .as_object()
        .is_some_and(|record| !record.contains_key("sponsorblock"));
    let mut record: Progress =
        serde_json::from_slice(bytes).map_err(|_| RouterError::MetadataInvalid)?;
    if legacy {
        match record.stage {
            Stage::Ready if record.completed => record.sponsorblock = SponsorBlockState::Skipped,
            Stage::Ready => record.stage = Stage::SponsorBlock,
            // A record from before this step existed cannot already name it.
            Stage::SponsorBlock => return Err(RouterError::MetadataInvalid),
            _ => (),
        }
    }
    if record.schema_version != 1
        || matches!(record.stage, Stage::Recovery | Stage::Profiles)
        || record.creation_before.len() > 64
        || (record.completed && (record.stage != Stage::Ready || record.creation_pending))
        || (record.profile_mode == Some(ProfileMode::ZenRouting)
            && record
                .browser
                .as_ref()
                .is_none_or(|browser| browser.kind != BrowserKind::Zen))
        || (record.creation_pending
            && (!matches!(
                record.profile_mode,
                Some(ProfileMode::Fresh | ProfileMode::ZenRouting)
            ) || record.selection.is_some()))
    {
        return Err(RouterError::MetadataInvalid);
    }
    let mut seen = HashSet::new();
    for id in &record.creation_before {
        if id.len() != 32
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || !seen.insert(id)
        {
            return Err(RouterError::MetadataInvalid);
        }
    }
    if let Some(browser) = &record.browser {
        roots.decode(&browser.executable)?;
    }
    if let Some(selection) = &record.selection {
        store::parse(
            &serde_json::to_vec(selection).map_err(|_| RouterError::MetadataInvalid)?,
            roots,
        )?;
        let Some(browser) = &record.browser else {
            return Err(RouterError::MetadataInvalid);
        };
        if selection.browser_kind != browser.kind
            || selection.executable_path != browser.executable
            || record.profile_mode.is_none()
        {
            return Err(RouterError::MetadataInvalid);
        }
    }
    if matches!(
        record.stage,
        Stage::Profile | Stage::Tampermonkey | Stage::Suite | Stage::SponsorBlock | Stage::Ready
    ) && record.browser.is_none()
        || matches!(
            record.stage,
            Stage::Tampermonkey | Stage::Suite | Stage::SponsorBlock | Stage::Ready
        ) && record.selection.is_none()
        || (record.suite == SuiteState::Confirmed && !record.tampermonkey.installed())
        || (matches!(
            record.stage,
            Stage::Suite | Stage::SponsorBlock | Stage::Ready
        ) && !record.tampermonkey.installed()
            && record.tampermonkey != TampermonkeyState::Skipped)
        || (matches!(record.stage, Stage::SponsorBlock | Stage::Ready)
            && !matches!(record.suite, SuiteState::Confirmed | SuiteState::Skipped))
        || (record.stage == Stage::Ready && !record.sponsorblock.complete())
    {
        return Err(RouterError::MetadataInvalid);
    }
    Ok(record)
}

pub(super) fn load_progress(destination: &Path, roots: &KnownRoots) -> Result<Option<Progress>> {
    match fs::symlink_metadata(destination) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(RouterError::StorageUnavailable),
        _ => (),
    }
    paths::no_redirected_ancestors(destination)?;
    parse_progress(&read_bounded(destination, MAX_RECORD)?, roots).map(Some)
}

pub(super) fn write_progress(
    record: &Progress,
    destination: &Path,
    roots: &KnownRoots,
) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(record).map_err(|_| RouterError::MetadataInvalid)?;
    parse_progress(&bytes, roots)?;
    let directory = destination.parent().ok_or(RouterError::InvalidPath)?;
    paths::no_redirected_ancestors(destination)?;
    fs::create_dir_all(directory).map_err(|_| RouterError::StorageUnavailable)?;
    paths::no_redirected_ancestors(destination)?;
    let previous = load_progress(destination, roots)?;
    let backup = directory.join("onboarding.json.previous");
    paths::no_redirected_ancestors(&backup)?;
    let temporary = directory.join(format!(".onboarding-{}.tmp", native::random_identifier()?));
    let mut stream = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|_| RouterError::StorageUnavailable)?;
    let result = (|| {
        stream
            .write_all(&bytes)
            .and_then(|_| stream.sync_all())
            .map_err(|_| RouterError::StorageUnavailable)?;
        drop(stream);
        if let Some(previous) = previous {
            let bytes =
                serde_json::to_vec_pretty(&previous).map_err(|_| RouterError::MetadataInvalid)?;
            fs::write(&backup, bytes).map_err(|_| RouterError::StorageUnavailable)?;
        }
        native::atomic_replace(&temporary, destination)
    })();
    let _ = fs::remove_file(&temporary);
    result
}
