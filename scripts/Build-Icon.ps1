param(
    [string]$OutputIcon = (Join-Path $PSScriptRoot '..\youtube.ico'),
    [switch]$BrowserVariantsOnly,
    [string]$VariantDirectory,
    [string]$PreviewDirectory
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$sourceSvg = Join-Path $repoRoot 'assets\branding\07d-rounded\a.svg'
$imageMagick = Get-Command magick.exe -ErrorAction Stop

# Render every frame from the vector source, not from a previously reduced frame.
# Requires ImageMagick 7 with SVG support. The SVG remains the editable source.
function Write-VectorIcon {
    param([string]$Source, [string]$Destination, [string]$SmallSource)
    $iconArguments = @()
    foreach ($size in @(256, 128, 64, 48, 32, 24, 16)) {
        $frameSource = if ($SmallSource -and $size -le 48) { $SmallSource } else { $Source }
        $iconArguments += @('(', '-background', 'none', '-density', '192', $frameSource,
            '-resize', ('{0}x{0}' -f $size), ')')
    }
    & $imageMagick.Source @iconArguments $Destination
    if ($LASTEXITCODE -ne 0) { throw "Icon generation failed with exit code $LASTEXITCODE." }
    $frames = & $imageMagick.Source identify -format '%wx%h\n' $Destination
    if ($LASTEXITCODE -ne 0) { throw "Generated icon verification failed with exit code $LASTEXITCODE." }
    $expectedFrames = '256x256', '128x128', '64x64', '48x48', '32x32', '24x24', '16x16'
    if (@(Compare-Object $expectedFrames $frames).Count -ne 0 -or $frames.Count -ne 7) {
        throw "Unexpected icon frames: $($frames -join ', ')."
    }
}

function Read-Vector {
    param([string]$Source)
    $settings = [Xml.XmlReaderSettings]::new()
    $settings.DtdProcessing = [Xml.DtdProcessing]::Prohibit
    $settings.XmlResolver = $null
    $reader = [Xml.XmlReader]::Create($Source, $settings)
    try {
        $document = [Xml.XmlDocument]::new()
        $document.XmlResolver = $null
        $document.Load($reader)
        if ($document.DocumentElement.LocalName -ne 'svg' -or
            $document.DocumentElement.GetAttribute('lang', 'http://www.w3.org/XML/1998/namespace') -ne 'en-GB') {
            throw 'The vector source must be an SVG with explicit en-GB language metadata.'
        }
        return $document
    } finally { $reader.Dispose() }
}

if (-not $BrowserVariantsOnly) {
    # Use the taller mark at taskbar sizes and the wide mark for large desktop views.
    $traySource = Join-Path $repoRoot 'assets\branding\router-tray.svg'
    Write-VectorIcon -Source $sourceSvg -Destination $OutputIcon -SmallSource $traySource
    $trayDestination = Join-Path (Split-Path -Parent ([IO.Path]::GetFullPath($OutputIcon))) 'router-tray.ico'
    Write-VectorIcon -Source $traySource -Destination $trayDestination
    Write-Output "Generated $OutputIcon with 16, 24, 32, 48, 64, 128 and 256 px frames."
}

if ($BrowserVariantsOnly -and -not $VariantDirectory) {
    throw 'Specify -VariantDirectory for browser-only generation; the manager icon will not be changed.'
}
if ($VariantDirectory) {
    $VariantDirectory = [IO.Path]::GetFullPath($VariantDirectory)
    New-Item -ItemType Directory -Path $VariantDirectory -Force | Out-Null
    $rendered = @()
    foreach ($browser in @('Firefox', 'Zen', 'Chrome', 'Edge', 'Brave')) {
        $slug = $browser.ToLowerInvariant()
        $document = Read-Vector -Source $sourceSvg
        $svg = $document.DocumentElement
        $baseGroup = $document.CreateElement('g', 'http://www.w3.org/2000/svg')
        $baseGroup.SetAttribute('id', 'router-mark')
        $baseGroup.SetAttribute('transform', 'translate(0 -23) scale(0.94)')
        foreach ($child in @($svg.ChildNodes)) {
            if ($child.NodeType -eq [Xml.XmlNodeType]::Element -and $child.LocalName -notin @('title', 'desc')) {
                [void]$baseGroup.AppendChild($child)
            }
        }
        [void]$svg.AppendChild($baseGroup)
        $badge = Read-Vector -Source (Join-Path $repoRoot "assets\branding\browser-badges\$slug.svg")
        $badgeGroup = $document.CreateElement('g', 'http://www.w3.org/2000/svg')
        $badgeGroup.SetAttribute('id', 'browser-indicator')
        $badgeGroup.SetAttribute('transform', 'translate(174 173) scale(12)')
        foreach ($child in @($badge.DocumentElement.ChildNodes)) {
            if ($child.NodeType -eq [Xml.XmlNodeType]::Element -and $child.LocalName -notin @('title', 'desc')) {
                [void]$badgeGroup.AppendChild($document.ImportNode($child, $true))
            }
        }
        [void]$svg.AppendChild($badgeGroup)
        $svg.SelectSingleNode("*[local-name()='title']").InnerText = "YouTube Window Router — $browser profile"
        $svg.SelectSingleNode("*[local-name()='desc']").InnerText = "Rounded play window with a coloured $browser profile badge. The badge is not an official browser logo."
        $variantSvg = Join-Path $VariantDirectory "youTube-$slug.svg"
        $document.Save($variantSvg)
        [void](Read-Vector -Source $variantSvg) # Verify saved language metadata.
        Write-VectorIcon -Source $variantSvg -Destination (Join-Path $VariantDirectory "youTube-$slug.ico")
        $rendered += [pscustomobject]@{ Browser = $browser; Svg = $variantSvg; Slug = $slug }
    }
    Write-Output "Generated five browser-indicator SVG/ICO variants in $VariantDirectory."

    if ($PreviewDirectory) {
        $PreviewDirectory = [IO.Path]::GetFullPath($PreviewDirectory)
        New-Item -ItemType Directory -Path $PreviewDirectory -Force | Out-Null
        $rows = @()
        foreach ($entry in $rendered) {
            foreach ($appearance in @('Dark', 'Light')) {
                $background = if ($appearance -eq 'Dark') { '#1B1B1B' } else { '#F5F5F5' }
                $foreground = if ($appearance -eq 'Dark') { '#FFFFFF' } else { '#202020' }
                $tiles = @()
                foreach ($size in @(64, 48, 32, 24, 16)) {
                    $tile = Join-Path $PreviewDirectory "$($entry.Slug)-$appearance-$size.png"
                    & $imageMagick.Source -background none -density 192 $entry.Svg -resize "${size}x${size}" `
                        -density 72 -background $background -gravity center -extent 96x96 -fill $foreground `
                        -font 'Segoe-UI' -pointsize 11 -gravity south -annotate +0+2 "${size}px" `
                        -set Language en-GB $tile
                    if ($LASTEXITCODE -ne 0) { throw 'Browser icon preview generation failed.' }
                    $tiles += $tile
                }
                $label = Join-Path $PreviewDirectory "$($entry.Slug)-$appearance-label.png"
                & $imageMagick.Source -background $background -fill $foreground -font 'Segoe-UI' `
                    -pointsize 16 -size 170x96 -gravity center "label:$($entry.Browser) / $appearance" `
                    -set Language en-GB $label
                if ($LASTEXITCODE -ne 0) { throw 'Browser icon label generation failed.' }
                $row = Join-Path $PreviewDirectory "$($entry.Slug)-$appearance-row.png"
                & $imageMagick.Source $label @tiles +append -set Language en-GB $row
                if ($LASTEXITCODE -ne 0) { throw 'Browser icon contact row generation failed.' }
                $rows += $row
            }
        }
        $sheet = Join-Path $PreviewDirectory 'browser-indicators-contact-sheet.png'
        & $imageMagick.Source @rows -append -set Language en-GB $sheet
        if ($LASTEXITCODE -ne 0) { throw 'Browser icon contact sheet generation failed.' }
        $language = & $imageMagick.Source identify -format '%[Language]' $sheet
        if ($LASTEXITCODE -ne 0 -or $language -ne 'en-GB') { throw 'Contact sheet language metadata verification failed.' }
        Write-Output "Contact sheet: $sheet"
    }
}
