# Embedded in the Router. No release-provided URL, filename or script is executed.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
function Expand-Router($zipPath, $digest, $stage) {
    if ((Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash -ne $digest) { throw 'Checksum mismatch' }
    $files = @('youtube.ico','assets/Roboto-OFL.txt','assets/sponsorblock-settings.json',
        'assets/sponsorblock-recommended-settings.json','assets/waveform-companion.user.js','assets/youtube-master-suite.svg')
    foreach ($browser in 'firefox','zen','chrome','edge','brave') {
        $files += "assets/youTube-$browser.ico","assets/youTube-$browser.svg"
    }
    $files += 'YouTubeWindowRouterRust.exe'
    $zip = [IO.Compression.ZipFile]::OpenRead($zipPath)
    try {
        [void][IO.Directory]::CreateDirectory((Join-Path $stage 'assets'))
        foreach ($file in $files) {
            $entry = $zip.GetEntry("YouTube-Router/$file")
            if (!$entry -or $entry.Length -lt 1 -or $entry.Length -gt 32MB) { throw 'Incomplete package' }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry,(Join-Path $stage $file))
        }
    } finally { $zip.Dispose() }
    return $files
}

function Replace-Router($root,$stage,$backup,$files,[scriptblock]$stop,[scriptblock]$start) {
    [void][IO.Directory]::CreateDirectory((Join-Path $backup 'assets'))
    foreach ($file in @('assets') + $files) {
        $item = Get-Item -LiteralPath (Join-Path $root $file) -Force
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Redirected install' }
        if ($file -ne 'assets') { [IO.File]::Copy($item.FullName,(Join-Path $backup $file)) }
    }
    & $stop
    $changed = @()
    try {
        foreach ($file in $files) {
            [IO.File]::Replace((Join-Path $stage $file),(Join-Path $root $file),(Join-Path $stage "$file.old"))
            $changed += $file
        }
        & $start
    } catch {
        foreach ($file in $changed) {
            [IO.File]::Copy((Join-Path $backup $file),(Join-Path $root $file),$true)
        }
        & $start
        throw
    }
}

function Request-RouterRestore($manifest, [scriptblock]$send) {
    for ($attempt = 0; $attempt -lt 3; $attempt++) {
        if (!(Test-Path -LiteralPath $manifest -PathType Leaf)) { return $false }
        if ((& $send) -eq 0) { return $true }
        if ($attempt -lt 2) { Start-Sleep -Milliseconds 500 }
    }
    return $false
}

function Invoke-RouterUpdate {
    $root = (Get-Location).ProviderPath
    $exe = Join-Path $root 'YouTubeWindowRouterRust.exe'
    $script:owner = Get-Process -Id ([int]$env:YTR_PID)
    if ($owner.Path -ne $exe -or $env:YTR_TAG -cnotmatch '^v\d+\.\d+\.\d+$' -or $env:YTR_DIGEST -notmatch '^[0-9a-f]{64}$') { throw 'Invalid update request' }
    $id = $env:YTR_SESSION
    if ($id -cnotmatch '^[a-f0-9]{32}$') { throw 'Invalid update session' }
    $env:YTR_SESSION = $null
    $stage = Join-Path $root ".update-$id"
    $backup = Join-Path $root ".rollback-$id"
    [void][IO.Directory]::CreateDirectory($stage)
    try {
        $zip = Join-Path $stage 'package.zip'
        $tag = $env:YTR_TAG
        $url = "https://github.com/cantwalkwontrun/youtube-router/releases/download/$tag/YouTube-Router-$tag-win-x64.zip"
        & (Join-Path ([Environment]::SystemDirectory) 'curl.exe') -q -fsSL --proto '=https' --proto-redir '=https' --max-time 90 --max-filesize 33554432 -o $zip $url
        if ($LASTEXITCODE -ne 0) { throw 'Download failed' }
        $files = Expand-Router $zip $env:YTR_DIGEST $stage
        $wasHealthy = (Start-Process -FilePath $exe -ArgumentList '--health' -WindowStyle Hidden -Wait -PassThru).ExitCode -eq 0
        $stop = {
            if ($owner.HasExited) { throw 'Router exited' }
            $env:YTR_SESSION = $id
            try {
                $request = Start-Process -FilePath $exe -ArgumentList '--stop-for-update' -WindowStyle Hidden -Wait -PassThru
            } finally { $env:YTR_SESSION = $null }
            if ($request.ExitCode -ne 0 -or !$owner.WaitForExit(60000)) { throw 'Cannot stop Router' }
        }
        $start = {
            $router = Start-Process -FilePath $exe -ArgumentList '--background' -WindowStyle Hidden -PassThru
            if ($router.WaitForExit(4000)) { throw 'Router failed to restart' }
            if ($wasHealthy) {
                for ($i = 0; $i -lt 8; $i++) {
                    if ((Start-Process -FilePath $exe -ArgumentList '--health' -WindowStyle Hidden -Wait -PassThru).ExitCode -eq 0) { break }
                    if ($router.WaitForExit(1000)) { throw 'Router exited' }
                }
                if ($i -eq 8 -and !$router.HasExited) {
                    Start-Process -FilePath $exe -ArgumentList '--stop' -WindowStyle Hidden -Wait
                    if (!$router.WaitForExit(20000)) { throw 'Router still running' }
                }
                if ($i -eq 8) { throw 'Router failed its health check' }
            }
            # After a successful start (including rollback), deliver the one-use
            # session before cleanup. Restore errors must not roll back a live app.
            try {
                $manifest = Join-Path $stage 'resume.json'
                if (!(Test-Path -LiteralPath $manifest)) { return }
                $env:YTR_SESSION = $id
                $accepted = Request-RouterRestore $manifest {
                    (Start-Process -FilePath $exe -ArgumentList '--restore-update' -WindowStyle Hidden -Wait -PassThru).ExitCode
                }
                if (!$accepted) { throw 'Restore not acknowledged' }
            } catch {
                $script:restoreWarning = $true
            } finally { $env:YTR_SESSION = $null }
        }
        Replace-Router $root $stage $backup $files $stop $start
    } finally {
        if ((Split-Path -Parent $stage) -eq $root -and (Split-Path -Leaf $stage) -eq ".update-$id") {
            Remove-Item -LiteralPath $stage -Force -Recurse
        }
        if ($script:restoreWarning) {
            try {
                Add-Type -AssemblyName System.Windows.Forms
                [void][Windows.Forms.MessageBox]::Show('Router restarted but could not confirm window restoration. Open any missing windows from the tray.','YouTube Router')
            } catch { Write-Warning 'Could not confirm window restoration' }
        }
    }
}
if ($MyInvocation.InvocationName -eq '.') { return }
try { Invoke-RouterUpdate } catch {
    if ($owner -and $owner.HasExited) {
        Add-Type -AssemblyName System.Windows.Forms
        [void][Windows.Forms.MessageBox]::Show('Update failed. Check the Router folder for the .rollback backup before retrying.','YouTube Router')
    }
    exit 1
}
exit 0
