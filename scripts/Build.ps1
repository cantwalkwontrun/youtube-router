param([string]$ToolchainBin, [switch]$TestOnly, [switch]$Offline, [switch]$Stage, [switch]$SkipNativeWebViewTests)
$ErrorActionPreference = 'Stop'
$projectRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
if (-not $ToolchainBin) {
    $cargoCommand = Get-Command cargo -ErrorAction SilentlyContinue
    if (-not $cargoCommand) { throw 'Specify -ToolchainBin with an existing Rust MSVC toolchain bin directory.' }
    $ToolchainBin = Split-Path -Parent $cargoCommand.Source
}
$cargoPath = Join-Path $ToolchainBin 'cargo.exe'
$compilerPath = Join-Path $ToolchainBin 'rustc.exe'
if (-not (Test-Path -LiteralPath $cargoPath) -or -not (Test-Path -LiteralPath $compilerPath)) { throw 'The selected Rust toolchain is unavailable.' }
$previousEnvironment = @{}
foreach ($name in @('CARGO_HOME', 'RUSTC', 'PATH', 'CARGO_ENCODED_RUSTFLAGS')) {
    $previousEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
}
$cargoOptions = @('--locked')
if ($Offline) { $cargoOptions += '--offline' }
Push-Location $projectRoot
try {
    $env:CARGO_HOME = Join-Path $projectRoot '.build\cargo'
    $env:RUSTC = $compilerPath
    $env:PATH = $ToolchainBin + ';' + $env:PATH
    $env:CARGO_ENCODED_RUSTFLAGS = @('-D', 'warnings', '-C', 'target-feature=+crt-static', ('--remap-path-prefix=' + $projectRoot + '=router'), ('--remap-path-prefix=' + $env:CARGO_HOME + '=registry'), ('--remap-path-prefix=' + ([IO.Path]::GetFullPath((Join-Path $ToolchainBin '..'))) + '=toolchain')) -join [char]31
    & $cargoPath fmt --all -- --check
    if ($LASTEXITCODE -ne 0) { throw 'Rust formatting checks failed.' }
    $testFilters = @()
    if ($SkipNativeWebViewTests) {
        Write-Warning 'Native WebView2 interaction tests are excluded. This is not a fully verified native UI build.'
        $testFilters = @('--', '--skip', 'onboarding_host::tests::native_webview_')
    }
    & $cargoPath test @cargoOptions @testFilters
    if ($LASTEXITCODE -ne 0) { throw 'Rust tests failed.' }
    if (-not $TestOnly) {
        & $cargoPath build --release @cargoOptions
        if ($LASTEXITCODE -ne 0) { throw 'Rust release build failed.' }
        $distribution = Join-Path $projectRoot $(if ($Stage) { 'dist\candidate' } else { 'dist' })
        New-Item -ItemType Directory -Path $distribution -Force | Out-Null
        foreach ($binary in @('YouTubeWindowRouterRust.exe', 'router-audit.exe', 'router-smoke.exe')) {
            Copy-Item -LiteralPath (Join-Path $projectRoot ('target\x86_64-pc-windows-msvc\release\' + $binary)) -Destination $distribution
        }
        $assets = Join-Path $distribution 'assets'
        New-Item -ItemType Directory -Path $assets -Force | Out-Null
        Copy-Item -LiteralPath (Join-Path $projectRoot 'youtube.ico') -Destination $distribution
        Copy-Item -LiteralPath (Join-Path $projectRoot 'assets\waveform-companion.user.js') -Destination $assets
        Copy-Item -LiteralPath (Join-Path $projectRoot 'assets\onboarding\Roboto-OFL.txt') -Destination $assets
        Copy-Item -LiteralPath (Join-Path $projectRoot 'assets\branding\youtube-master-suite.svg') -Destination $assets
        Copy-Item -LiteralPath (Join-Path $projectRoot 'assets\sponsorblock-settings.json') -Destination $assets
        Copy-Item -LiteralPath (Join-Path $projectRoot 'assets\sponsorblock-recommended-settings.json') -Destination $assets
        # Reviewed browser-indicator assets require no image tools during builds.
        # The optional developer generator never runs as part of packaging.
        foreach ($browser in @('firefox', 'zen', 'chrome', 'edge', 'brave')) {
            foreach ($extension in @('svg', 'ico')) {
                Copy-Item -LiteralPath (Join-Path $projectRoot "assets\branding\browser-launchers\youTube-$browser.$extension") -Destination $assets
            }
        }
    }
} finally {
    Pop-Location
    foreach ($name in $previousEnvironment.Keys) {
        [Environment]::SetEnvironmentVariable($name, $previousEnvironment[$name], 'Process')
    }
}
