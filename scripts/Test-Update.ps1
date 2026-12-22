param([Parameter(Mandatory)][string]$Package,[Parameter(Mandatory)][string]$Digest)
$ErrorActionPreference='Stop'
. "$PSScriptRoot\Update.ps1"
$script:requests = 0
if (!(Request-RouterRestore $Package {
    $script:requests++
    if ($script:requests -eq 1) { return 2 }
    return 0
}) -or $script:requests -ne 2) { throw 'Transient rejection not retried' }
$script:requests = 0
if ((Request-RouterRestore $Package { $script:requests++; return 2 }) -or $script:requests -ne 3) {
    throw 'Persistent rejection not bounded'
}
$base = Join-Path ([IO.Path]::GetTempPath()) ("Router test " + [guid]::NewGuid().ToString('N'))
$root = Join-Path $base 'app'
$stage = Join-Path $base 'stage'
$backup = Join-Path $base 'backup'
try {
    try {
        Expand-Router $Package ('0'*64) $stage
        throw 'Accepted invalid digest'
    } catch { if ($_.Exception.Message -ne 'Checksum mismatch') { throw } }
    $files = Expand-Router $Package $Digest $stage
    [void][IO.Directory]::CreateDirectory((Join-Path $root 'assets'))
    foreach ($file in $files) { [IO.File]::WriteAllText((Join-Path $root $file),'previous') }
    $script:attempts = 0
    try {
        Replace-Router $root $stage $backup $files {} {
            $script:attempts++
            if ($script:attempts -eq 1) {throw 'Test restart failure'}
        }
        throw 'Missing failure'
    } catch { if ($_.Exception.Message -ne 'Test restart failure') {throw} }
    if ($script:attempts -ne 2) {throw 'No restart'}
    foreach ($file in $files) {
        if ([IO.File]::ReadAllText((Join-Path $root $file)) -ne 'previous') {throw 'Rollback failed'}
    }
    $stage = Join-Path $base 'retry'
    $files = Expand-Router $Package $Digest $stage
    Replace-Router $root $stage (Join-Path $base 'retry-backup') $files {} {}
    foreach ($file in $files) {
        $dest = Join-Path $root $file
        if ((Get-FileHash -LiteralPath $dest).Hash -ne (Get-FileHash -LiteralPath (Join-Path $stage "$file.old")).Hash -and (Get-Item -LiteralPath $dest).Length -gt 8) {continue}
        throw "Install failed: $file"
    }
    "Checksum rejection, failed restart, rollback and install passed for $($files.Count) files"
} finally {
    if ((Split-Path -Leaf $base) -match '^Router test [a-f0-9]{32}$' -and (Test-Path -LiteralPath $base)) {
        Remove-Item -LiteralPath $base -Recurse -Force
    }
}
