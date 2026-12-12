param()

$ErrorActionPreference = 'Stop'
$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$target = Join-Path $projectRoot 'dist\YouTubeWindowRouterRust.exe'
$sourceIcon = Join-Path $projectRoot 'dist\youtube.ico'
$desktop = [Environment]::GetFolderPath('DesktopDirectory')
$shortcutPath = Join-Path $desktop 'YouTube Router.lnk'
$description = 'YouTube Router — Manage profiles and launchers from the tray.'
foreach ($required in @($target, $sourceIcon)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw 'Build the Rust distribution before creating its shortcut.'
    }
    $resolved = (Resolve-Path -LiteralPath $required).ProviderPath
    if (-not $resolved.StartsWith($projectRoot + '\', [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Shortcut target is outside the Rust project.'
    }
    $ancestor = Get-Item -LiteralPath $required
    while ($ancestor) {
        if ($ancestor.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw 'Redirected shortcut targets are not supported.'
        }
        $ancestor = if ($ancestor -is [IO.FileInfo]) { $ancestor.Directory } else { $ancestor.Parent }
    }
}

$shell = New-Object -ComObject WScript.Shell
try {
    if ((Test-Path -LiteralPath $shortcutPath) -and
        ((Get-Item -LiteralPath $shortcutPath).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'The existing shortcut is redirected. It has not been changed.'
    }
    $shortcut = $shell.CreateShortcut($shortcutPath)
    if ((Test-Path -LiteralPath $shortcutPath) -and
        (-not [string]::Equals($shortcut.TargetPath, $target, [StringComparison]::OrdinalIgnoreCase) -or
         $shortcut.Arguments -ne '')) {
        throw 'An unrelated shortcut already uses this name. It has not been changed.'
    }
    # Windows caches icons by location. Never reuse a path for changed artwork.
    $iconHash = (Get-FileHash -LiteralPath $sourceIcon -Algorithm SHA256).Hash.ToLowerInvariant()
    $icon = Join-Path (Split-Path -Parent $sourceIcon) ('youtube-master-suite-' + $iconHash + '.ico')
    if (Test-Path -LiteralPath $icon) {
        $existingIcon = Get-Item -LiteralPath $icon
        if (($existingIcon.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            (Get-FileHash -LiteralPath $icon -Algorithm SHA256).Hash.ToLowerInvariant() -ne $iconHash) {
            throw 'The versioned icon is redirected or does not match its content hash.'
        }
    } else {
        Copy-Item -LiteralPath $sourceIcon -Destination $icon
        if ((Get-FileHash -LiteralPath $icon -Algorithm SHA256).Hash.ToLowerInvariant() -ne $iconHash) {
            throw 'Icon copy verification failed.'
        }
    }
    # Preserve the existing desktop item when upgrading a verified launcher.
    foreach ($legacyName in 'YouTube Master Suite.lnk', 'YouTube Master Suite (Rust).lnk') {
        if (Test-Path -LiteralPath $shortcutPath) { break }
        $legacyPath = Join-Path $desktop $legacyName
        if (-not (Test-Path -LiteralPath $legacyPath -PathType Leaf) -or
            ((Get-Item -LiteralPath $legacyPath).Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            continue
        }
        $legacy = $shell.CreateShortcut($legacyPath)
        try {
            $owned = $legacy.TargetPath -eq $target -and $legacy.Arguments -eq ''
        } finally {
            [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($legacy)
        }
        if ($owned) {
            Rename-Item -LiteralPath $legacyPath -NewName (Split-Path -Leaf $shortcutPath)
            [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($shortcut)
            $shortcut = $shell.CreateShortcut($shortcutPath)
        }
    }
    $shortcut.TargetPath = $target
    $shortcut.WorkingDirectory = Split-Path -Parent $target
    $shortcut.Arguments = ''
    $shortcut.IconLocation = $icon + ',0'
    $shortcut.Description = $description
    $shortcut.WindowStyle = 1
    $shortcut.Save()
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($shortcut)

    $saved = $shell.CreateShortcut($shortcutPath)
    try {
        if ($saved.TargetPath -ne $target -or $saved.Arguments -ne '' -or
            $saved.IconLocation -ne ($icon + ',0') -or $saved.Description -ne $description -or
            $saved.WorkingDirectory -ne (Split-Path -Parent $target)) {
            throw 'Shortcut read-back verification failed.'
        }
    } finally {
        [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($saved)
    }
    if (-not ('SuiteShortcutNotification' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class SuiteShortcutNotification {
    [DllImport("shell32.dll", CharSet=CharSet.Unicode)]
    public static extern void SHChangeNotify(int events, uint flags,
        [MarshalAs(UnmanagedType.LPWStr)] string item, IntPtr unused);
}
'@
    }
    # SHCNE_UPDATEITEM, SHCNF_PATHW | SHCNF_FLUSH: update this shortcut only.
    [SuiteShortcutNotification]::SHChangeNotify(0x2000, 0x1005, $shortcutPath, [IntPtr]::Zero)
    Write-Output 'Verified YouTube Router on the desktop. No application was launched.'
} finally {
    [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($shell)
}
