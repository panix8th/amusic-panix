<#
.SYNOPSIS
    Runs every Tempo Phase 0 measurement on this Windows PC and collects the
    results in spike\results\.

.DESCRIPTION
    Builds the spikes in release mode, then runs them in this order. In the
    prebuilt package (a bin\ folder next to tools\) nothing is built and
    Rust is not needed.

      preflight  Windows version, WebView2 runtime, Apple Music app, Rust, developer token
      build      cargo build --release (plus the mimalloc variant of the UI spike)
      probe      engine: key systems (Widevine / PlayReady), codecs, setSinkId, idle memory
      signin     engine: Apple sign-in (a window opens: sign in there)
      api        Apple Music API from Rust (catalog, library, stations, badges)
      play       engine: hidden playback memory, MemoryUsageTargetLevel=Low (audio plays)
      memexp     engine: browser arguments one at a time (about 15 minutes)
      webaudio   engine: EQ + analyser through Web Audio (you listen and answer)
      sink       engine: output device choice (setSinkId)
      smtc       engine: Windows media session and media keys (you look at the flyout)
      companion  Companion Mode: reads and controls the official Apple Music app
      ui         native UI: Slint renderers x allocators (windows scroll by themselves)
      soak       engine: 65 minutes of hidden playback (only with -Soak)
      report     combines every result into results\phase0-report.md

    Every step writes results\<name>.json and .md. Things that identify you
    (raw API responses with your library, device names, the Apple Music UI
    tree) go to results\private\, which git ignores. Read SETUP.md first.

    Plan about 45 minutes plus 65 for -Soak. Keep headphones or speakers on.

.EXAMPLE
    .\run-phase0.ps1
.EXAMPLE
    .\run-phase0.ps1 -Only api,ui -NoBuild
.EXAMPLE
    .\run-phase0.ps1 -Soak -ApiWriteTests
#>
[CmdletBinding()]
param(
    # Run only these steps.
    [string[]] $Only,
    # Skip these steps.
    [string[]] $Skip,
    # Include the 65-minute soak test.
    [switch] $Soak,
    # Let the API step write: love + restore a rating, re-add a library song,
    # create the playlist "Tempo Phase 0 test (safe to delete)".
    [switch] $ApiWriteTests,
    # Use the binaries from the last build.
    [switch] $NoBuild,
    # Ask nothing; questions are recorded as "not tested".
    [switch] $NonInteractive
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3

# "powershell -File run-phase0.ps1 -Only probe,api" passes "probe,api" as one
# string (only -Command builds arrays), so split on commas here.
function Split-StepList([string[]] $List) {
    if (-not $List) { return $List }
    return @($List | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ })
}
$Only = Split-StepList $Only
$Skip = Split-StepList $Skip

$SpikeDir = Split-Path -Parent $PSScriptRoot
$Results = Join-Path $SpikeDir 'results'
# The prebuilt package ships its binaries in bin\ (UI mimalloc variant renamed).
$Bin = Join-Path $SpikeDir 'bin'
$Prebuilt = Test-Path -LiteralPath (Join-Path $Bin 'spike-engine.exe')
if ($Prebuilt) {
    $Release = $Bin
    $UiMimalloc = Join-Path $Bin 'spike-ui-mimalloc.exe'
} else {
    $Release = Join-Path $SpikeDir (Join-Path 'target' 'release')
    $UiMimalloc = Join-Path $SpikeDir (Join-Path 'target' (Join-Path 'mimalloc' (Join-Path 'release' 'spike-ui.exe')))
}
$env:TEMPO_SPIKE_RESULTS = $Results
if ($NonInteractive) { $env:TEMPO_SPIKE_NONINTERACTIVE = '1' }
New-Item -ItemType Directory -Force -Path (Join-Path $Results 'private') | Out-Null
$Status = [ordered]@{}
$Started = Get-Date

function Test-Step([string] $Step) {
    if ($Only -and ($Only -notcontains $Step)) { return $false }
    if ($Skip -and ($Skip -contains $Step)) { return $false }
    return $true
}

function Invoke-Step([string] $Step, [string] $Title, [scriptblock] $Body) {
    if (-not (Test-Step $Step)) { $Status[$Step] = 'skipped'; return }
    Write-Host ''
    Write-Host ("=== {0}: {1}" -f $Step, $Title) -ForegroundColor Cyan
    $watch = [Diagnostics.Stopwatch]::StartNew()
    try {
        & $Body
        $Status[$Step] = 'ok ({0:n0} s)' -f $watch.Elapsed.TotalSeconds
    } catch {
        $Status[$Step] = "FAILED: $($_.Exception.Message)"
        Write-Warning "$Step failed: $($_.Exception.Message)"
    }
}

function Invoke-Native([string] $Exe, [string[]] $Arguments) {
    if (-not (Test-Path -LiteralPath $Exe) -and -not (Get-Command $Exe -ErrorAction SilentlyContinue)) {
        throw "$Exe not found (run the build step)"
    }
    if ($null -eq $Arguments) { $Arguments = @() }
    & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw ('{0} {1} exited with code {2}' -f [IO.Path]::GetFileName($Exe), ($Arguments -join ' '), $LASTEXITCODE)
    }
}

function Get-RegValue([string] $Path, [string] $Name) {
    $item = Get-ItemProperty -Path $Path -ErrorAction SilentlyContinue
    if ($null -eq $item) { return $null }
    $prop = $item.PSObject.Properties[$Name]
    if ($null -eq $prop) { return $null }
    return $prop.Value
}

function Wait-User([string] $Message) {
    if ($NonInteractive) { return }
    Read-Host $Message | Out-Null
}

$Engine = Join-Path $Release 'spike-engine.exe'
$Companion = Join-Path $Release 'spike-companion.exe'
$Api = Join-Path $Release 'spike-api.exe'
$UiSystem = Join-Path $Release 'spike-ui.exe'
$Machine = [ordered]@{}

Invoke-Step 'preflight' 'Windows, WebView2 runtime, Apple Music app, Rust, developer token' {
    $cv = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
    $build = [int] (Get-RegValue $cv 'CurrentBuild')
    $name = if ($build -ge 22000) { 'Windows 11' } else { 'Windows 10' }
    $Machine['windows'] = '{0} {1} (build {2}.{3})' -f $name, (Get-RegValue $cv 'DisplayVersion'), $build, (Get-RegValue $cv 'UBR')
    if ($build -lt 19045) { Write-Warning 'Tempo targets Windows 10 22H2 (build 19045) and Windows 11.' }

    $wv = $null
    foreach ($root in 'HKLM:\SOFTWARE\WOW6432Node', 'HKLM:\SOFTWARE', 'HKCU:\SOFTWARE') {
        $v = Get-RegValue "$root\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}" 'pv'
        if ($v -and $v -ne '0.0.0.0') { $wv = $v; break }
    }
    if (-not $wv) { throw 'The WebView2 Evergreen runtime is not installed (see SETUP.md).' }
    $Machine['webview2_runtime'] = $wv

    try {
        $am = Get-AppxPackage -Name 'AppleInc.AppleMusicWin' -ErrorAction Stop
    } catch {
        $am = $null
        Write-Warning "Could not query app packages here ($($_.Exception.Message)); the companion step checks again."
    }
    if ($am) {
        $Machine['apple_music_app'] = [string] $am.Version
    } else {
        $Machine['apple_music_app'] = 'not found'
        Write-Warning 'The Apple Music app (Microsoft Store) was not found: the companion step will report it missing.'
    }

    $os = Get-CimInstance Win32_OperatingSystem
    $cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
    $Machine['cpu'] = $cpu.Name.Trim()
    $Machine['ram_gb'] = [math]::Round($os.TotalVisibleMemorySize / 1MB, 1)
    $gpus = Get-CimInstance Win32_VideoController | ForEach-Object {
        '{0} ({1}x{2} @ {3} Hz)' -f $_.Name, $_.CurrentHorizontalResolution, $_.CurrentVerticalResolution, $_.CurrentRefreshRate
    }
    $Machine['displays'] = ($gpus -join '; ')

    if ($Prebuilt) {
        $Machine['binaries'] = 'prebuilt package (MinGW-w64 / GNU toolchain, cross-compiled)'
    } else {
        if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { throw 'cargo not found: install Rust (see SETUP.md).' }
        $Machine['binaries'] = 'built here with cargo'
        $Machine['rustc'] = (& rustc --version)
        $hostLine = (& rustc -vV | Where-Object { $_ -like 'host:*' })
        if ($hostLine -notlike '*x86_64-pc-windows-msvc*') { Write-Warning "Rust host is '$hostLine'; expected x86_64-pc-windows-msvc." }
    }

    $tokenFile = $env:TEMPO_DEV_TOKEN_FILE
    if (-not $tokenFile) { $tokenFile = Join-Path $env:APPDATA 'TempoSpike\developer-token.jwt' }
    if (-not (Test-Path -LiteralPath $tokenFile)) {
        throw "No developer token at $tokenFile. Create it with tools\new-dev-token.ps1 (SETUP.md, step 2)."
    }
    $part = (Get-Content -Raw -LiteralPath $tokenFile).Trim().Split('.')[1].Replace('-', '+').Replace('_', '/')
    while ($part.Length % 4) { $part += '=' }
    $claims = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($part)) | ConvertFrom-Json
    $days = [math]::Floor(($claims.exp - [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()) / 86400)
    if ($days -lt 0) { throw 'The developer token has expired: create a new one with tools\new-dev-token.ps1.' }
    if ($days -lt 14) { Write-Warning "The developer token expires in $days days." }
    $Machine['developer_token_days_left'] = $days

    $Machine.GetEnumerator() | ForEach-Object { Write-Host ('  {0,-26} {1}' -f $_.Key, $_.Value) }
}

Invoke-Step 'build' 'cargo build --release, plus the mimalloc variant of the UI spike' {
    if ($Prebuilt) { Write-Host 'skipped (prebuilt binaries in bin\)'; return }
    if ($NoBuild) { Write-Host 'skipped (-NoBuild)'; return }
    Push-Location $SpikeDir
    try {
        Invoke-Native 'cargo' @('build', '--release', '-p', 'spike-engine', '-p', 'spike-companion', '-p', 'spike-api', '-p', 'spike-ui')
        Invoke-Native 'cargo' @('build', '--release', '-p', 'spike-ui', '--features', 'mimalloc', '--target-dir', (Join-Path 'target' 'mimalloc'))
    } finally {
        Pop-Location
    }
    # The engine loads WebView2Loader.dll at run time; webview2-com-sys ships it.
    $loader = Get-ChildItem -Path (Join-Path $Release 'build') -Recurse -Filter 'WebView2Loader.dll' -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -match '[\\/]x64[\\/]' } | Select-Object -First 1
    if (-not $loader) { throw 'WebView2Loader.dll not found under target\release\build (webview2-com-sys output).' }
    Copy-Item -LiteralPath $loader.FullName -Destination $Release -Force
    $page = Join-Path $Release 'page'
    New-Item -ItemType Directory -Force -Path $page | Out-Null
    foreach ($file in 'engine.html', 'engine.js') {
        Copy-Item -LiteralPath (Join-Path $SpikeDir (Join-Path 'engine' (Join-Path 'page' $file))) -Destination $page -Force
    }
}

Invoke-Step 'probe' 'Engine: key systems, codecs, setSinkId, MusicKit init, idle memory' {
    Invoke-Native $Engine @('probe')
}

Invoke-Step 'signin' 'Engine: Apple sign-in (a window opens; sign in with your Apple ID there)' {
    Invoke-Native $Engine @('signin')
}

Invoke-Step 'api' 'Apple Music API from Rust' {
    $a = @()
    if ($ApiWriteTests) { $a += @('--write-tests', '--yes') }
    Invoke-Native $Api $a
}

Invoke-Step 'play' 'Engine: hidden playback memory (about 3 minutes; music plays)' {
    Invoke-Native $Engine @('play')
}

Invoke-Step 'memexp' 'Engine: browser-argument experiments (about 15 minutes; music plays)' {
    Invoke-Native $Engine @('memexp')
}

Invoke-Step 'webaudio' 'Engine: EQ + analyser through Web Audio (listen and answer)' {
    Invoke-Native $Engine @('webaudio')
}

Invoke-Step 'sink' 'Engine: output device choice (setSinkId)' {
    Invoke-Native $Engine @('sink', '--with-webaudio')
}

Invoke-Step 'smtc' 'Engine: Windows media session, flyout and media keys' {
    Invoke-Native $Engine @('smtc')
}

Invoke-Step 'companion' 'Companion Mode: the official Apple Music app' {
    Wait-User 'Open the Apple Music app, start playing an album, then press Enter here'
    Invoke-Native $Companion @('all')
}

Invoke-Step 'ui' 'Native UI: Slint renderers x allocators (windows open and scroll by themselves)' {
    $variants = @(
        @{ Backend = 'winit-software'; Exe = $UiSystem; Args = @() },
        @{ Backend = 'winit-femtovg'; Exe = $UiSystem; Args = @() },
        @{ Backend = 'winit-software'; Exe = $UiMimalloc; Args = @() },
        @{ Backend = 'winit-femtovg'; Exe = $UiMimalloc; Args = @() },
        @{ Backend = 'winit-software'; Exe = $UiSystem; Args = @('--model', 'vec') }
    )
    Write-Host 'Do not touch the mouse or keyboard while the windows scroll (about 2 minutes each).'
    foreach ($v in $variants) {
        $env:SLINT_BACKEND = $v.Backend
        try {
            Invoke-Native $v.Exe $v.Args
        } finally {
            Remove-Item Env:SLINT_BACKEND -ErrorAction SilentlyContinue
        }
    }
}

if ($Soak -or ($Only -and ($Only -contains 'soak'))) {
    Invoke-Step 'soak' 'Engine: 65 minutes of hidden playback (leave the PC on; locking the screen is fine)' {
        Invoke-Native $Engine @('soak', '--minutes', '65')
    }
} else {
    $Status['soak'] = 'skipped (use -Soak)'
}

Invoke-Step 'report' 'Combine the results into results\phase0-report.md' {
    $order = @(
        'engine-probe', 'engine-signin', 'api', 'engine-play', 'engine-memexp', 'engine-webaudio', 'engine-sink',
        'engine-smtc', 'companion-sessions', 'companion-probe', 'companion-controls', 'companion-uia', 'companion-links',
        'ui-*', 'engine-soak'
    )
    $seen = @{}
    $parts = New-Object System.Collections.Generic.List[string]
    $parts.Add('# Tempo Phase 0 report')
    $parts.Add('')
    $parts.Add(('Generated {0:yyyy-MM-dd HH:mm} by tools\run-phase0.ps1.' -f (Get-Date)))
    $parts.Add('')
    if ($Machine.Count -gt 0) {
        $parts.Add('| Machine | |')
        $parts.Add('| --- | --- |')
        foreach ($entry in $Machine.GetEnumerator()) { $parts.Add(('| {0} | {1} |' -f $entry.Key, $entry.Value)) }
        $parts.Add('')
    }
    $parts.Add('| Step | Status |')
    $parts.Add('| --- | --- |')
    foreach ($entry in $Status.GetEnumerator()) { $parts.Add(('| {0} | {1} |' -f $entry.Key, ($entry.Value -replace '\|', '/'))) }
    $parts.Add('| report | ok |')
    foreach ($pattern in $order) {
        $files = Get-ChildItem -Path $Results -Filter "$pattern.md" -File -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -notlike 'engine-memexp-*' -and $_.Name -notlike 'engine-smtc-*' } | Sort-Object Name
        foreach ($file in $files) {
            if ($seen.ContainsKey($file.Name)) { continue }
            $seen[$file.Name] = $true
            $parts.Add('')
            $parts.Add('---')
            $parts.Add('')
            $parts.Add((Get-Content -Raw -LiteralPath $file.FullName).TrimEnd())
        }
    }
    $out = Join-Path $Results 'phase0-report.md'
    [IO.File]::WriteAllText($out, ($parts -join "`n") + "`n", (New-Object Text.UTF8Encoding $false))
    Write-Host "Report: $out ($($seen.Count) result files)"
}

Write-Host ''
Write-Host ('Phase 0 finished in {0:n0} minutes.' -f ((Get-Date) - $Started).TotalMinutes) -ForegroundColor Cyan
$Status.GetEnumerator() | ForEach-Object { Write-Host ('  {0,-10} {1}' -f $_.Key, $_.Value) }
Write-Host ''
Write-Host "Send back $(Join-Path $Results 'phase0-report.md') (and the .json files next to it)."
Write-Host "Do not share $(Join-Path $Results 'private'): it contains your library and device names."
Write-Host 'Delete the playlist "Tempo Phase 0 test (safe to delete)" in Apple Music if the API write tests created it.'
