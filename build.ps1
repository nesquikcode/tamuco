<#
.SYNOPSIS
    Builds Tamuco artifacts (desktop, Android APKs, optional server).

.DESCRIPTION
    One entry point for local builds. Release desktop binaries use the cargo
    `release` profile; release APKs use the cargo `release` profile and are
    signed with the production keystore. Debug builds use the cargo `debug`
    profile and Gradle's debug signing key.

    Reproduces the CI pipeline:

      * desktop  -> target/{debug,release}/client-desktop.exe
      * mobile   -> cargo-ndk + Gradle -> dist/{debug,release}/tamuco-*.apk
      * server   -> target/{debug,release}/server(.exe)

    Android environment is discovered automatically:
      ANDROID_HOME / ANDROID_SDK_ROOT (or %LOCALAPPDATA%\Android\Sdk)
      ANDROID_NDK_HOME (or the newest <sdk>\ndk\<version>)
      build-tools (newest <sdk>\build-tools\<version> for apksigner)
      JDK 17+ on PATH or JAVA_HOME.

.PARAMETER Configuration
    Release (default) or Debug.

.PARAMETER Targets
    Any of desktop, mobile, server, or all. Comma-separated is accepted.
    Default: desktop,mobile.

.PARAMETER Abis
    Android ABIs to build. Default: arm64-v8a,armeabi-v7a.
    When more than one ABI is selected, a universal APK is produced too.

.PARAMETER VersionName
    Optional Android versionName override (default: Gradle's 0.1.0b).

.PARAMETER VersionCode
    Optional Android versionCode override (default: Gradle's 1).

.PARAMETER Keystore
    Release keystore path. Defaults to $env:ANDROID_KEYSTORE_PATH, then
    <repo>/tamuco-release.keystore. Ignored for Debug.

.PARAMETER KeystorePassword
    Store password. Defaults to $env:ANDROID_KEYSTORE_PASSWORD.

.PARAMETER KeyPassword
    Key password. Defaults to $env:ANDROID_KEY_PASSWORD, then the store
    password.

.PARAMETER KeyAlias
    Key alias. Defaults to $env:ANDROID_KEY_ALIAS, then "tamuco".

.PARAMETER OutDir
    Output root (default: <repo>/dist). A configuration subdirectory is added.

.PARAMETER Clean
    Delete the configuration output directory before building.

.PARAMETER NoChecksums
    Do not write SHA256SUMS.txt.

.PARAMETER DryRun
    Print the commands without running them or touching files.

.EXAMPLE
    .\build.ps1

    Build release desktop + both Android ABIs with the production keystore.

.EXAMPLE
    .\build.ps1 -Configuration Debug -Targets desktop

    Build only the debug desktop client.

.EXAMPLE
    .\build.ps1 -Targets mobile -Abis arm64-v8a -VersionName 0.1.0b

    Build a single-ABI release APK.

.EXAMPLE
    $env:ANDROID_KEYSTORE_PASSWORD = '...'
    $env:ANDROID_KEY_PASSWORD = '...'
    .\build.ps1 -Configuration Release

    Pass signing passwords through the environment instead of the command line.
#>
#Requires -Version 5.1
[CmdletBinding()]
param(
    [string]$Configuration = '',
    [string[]]$Targets = @('desktop', 'mobile'),
    [string[]]$Abis = @('arm64-v8a', 'armeabi-v7a'),
    [string]$VersionName = '',
    [int]$VersionCode = 0,
    [string]$Keystore = '',
    [string]$KeystorePassword = $env:ANDROID_KEYSTORE_PASSWORD,
    [string]$KeyPassword = $env:ANDROID_KEY_PASSWORD,
    [string]$KeyAlias = $env:ANDROID_KEY_ALIAS,
    [string]$OutDir = '',
    [switch]$Clean,
    [switch]$NoChecksums,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$RepoRoot = $PSScriptRoot
if (-not $RepoRoot) { $RepoRoot = (Get-Location).Path }
$IsWindowsHost = ($env:OS -eq 'Windows_NT')

# ---------------------------------------------------------------- helpers ----

function Write-Step {
    param([string]$Message)
    Write-Host ''
    Write-Host "==> $Message" -ForegroundColor Cyan
}

function Write-Info {
    param([string]$Message)
    Write-Host "    $Message"
}

function Invoke-Native {
    param(
        [Parameter(Mandatory)][string]$FilePath,
        [string[]]$Arguments = @(),
        [string]$WorkingDirectory = '',
        [string]$Label = ''
    )

    if ($Label) {
        Write-Host "    $Label"
    } else {
        Write-Host "    $FilePath $($Arguments -join ' ')"
    }

    if ($DryRun) { return }

    $exitCode = 0
    if ($WorkingDirectory) {
        Push-Location -LiteralPath $WorkingDirectory
    }
    try {
        & $FilePath @Arguments
        $exitCode = $LASTEXITCODE
    } finally {
        if ($WorkingDirectory) {
            Pop-Location
        }
    }

    if ($exitCode -ne 0) {
        throw "Command failed with exit code $exitCode`: $FilePath"
    }
}

function Assert-Command {
    param([string]$Name, [string]$Hint)
    if (-not (Get-Command $Name -ErrorAction SilentlyContinue)) {
        throw "$Name was not found on PATH. $Hint"
    }
}

# ------------------------------------------------------- configuration ----

if (-not $Configuration) {
    $Configuration = if ($env:TAMUCO_BUILD_CONFIGURATION) {
        $env:TAMUCO_BUILD_CONFIGURATION
    } else {
        'Release'
    }
}

switch ($Configuration.ToLowerInvariant()) {
    'release' { $Configuration = 'Release' }
    'debug' { $Configuration = 'Debug' }
    default { throw "Unknown configuration '$Configuration'. Use Release or Debug." }
}

$ExpandedTargets = @()
foreach ($target in $Targets) {
    foreach ($piece in ($target -split ',')) {
        $name = $piece.Trim().ToLowerInvariant()
        if (-not $name) { continue }
        switch ($name) {
            'all' { $ExpandedTargets += @('desktop', 'mobile', 'server') }
            'desktop' { $ExpandedTargets += 'desktop' }
            'mobile' { $ExpandedTargets += 'mobile' }
            'server' { $ExpandedTargets += 'server' }
            default { throw "Unknown target '$piece'. Use desktop, mobile, server, or all." }
        }
    }
}
$Targets = @($ExpandedTargets | Select-Object -Unique)
if ($Targets.Count -eq 0) { throw 'No build targets selected.' }

$AbiTargets = @{
    'arm64-v8a'   = 'aarch64-linux-android'
    'armeabi-v7a' = 'armv7-linux-androideabi'
    'x86_64'      = 'x86_64-linux-android'
    'x86'         = 'i686-linux-android'
}
$Abis = @($Abis | ForEach-Object { $_.Trim().ToLowerInvariant() } | Where-Object { $_ })
foreach ($abi in $Abis) {
    if (-not $AbiTargets.ContainsKey($abi)) {
        throw "Unsupported ABI '$abi'. Use: $($AbiTargets.Keys -join ', ')."
    }
}

$CargoProfile = if ($Configuration -eq 'Release') { 'release' } else { 'debug' }
$CargoProfileArg = if ($Configuration -eq 'Release') { @('--release') } else { @() }
$GradleTask = if ($Configuration -eq 'Release') { 'assembleRelease' } else { 'assembleDebug' }

if (-not $OutDir) { $OutDir = [System.IO.Path]::Combine($RepoRoot, 'dist') }
$OutDir = Join-Path $OutDir $Configuration.ToLowerInvariant()
$OutDir = [System.IO.Path]::GetFullPath($OutDir)

$BuiltArtifacts = @()

# ------------------------------------------------------------ android ----

function Resolve-AndroidSdk {
    $candidates = @()
    if ($env:ANDROID_HOME) { $candidates += $env:ANDROID_HOME }
    if ($env:ANDROID_SDK_ROOT) { $candidates += $env:ANDROID_SDK_ROOT }
    if ($IsWindowsHost -and $env:LOCALAPPDATA) {
        $candidates += Join-Path $env:LOCALAPPDATA 'Android\Sdk'
    }
    if ($env:HOME) { $candidates += Join-Path $env:HOME 'Android/Sdk' }

    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate)) {
            return [System.IO.Path]::GetFullPath($candidate)
        }
    }

    throw @'
Android SDK not found. Set ANDROID_HOME (or ANDROID_SDK_ROOT) to the SDK
directory, e.g. %LOCALAPPDATA%\Android\Sdk.
'@
}

function Resolve-AndroidNdk {
    param([string]$Sdk)

    if ($env:ANDROID_NDK_HOME -and (Test-Path -LiteralPath $env:ANDROID_NDK_HOME)) {
        return [System.IO.Path]::GetFullPath($env:ANDROID_NDK_HOME)
    }

    $ndkRoot = [System.IO.Path]::Combine($Sdk, 'ndk')
    if (Test-Path -LiteralPath $ndkRoot) {
        $newest = Get-ChildItem -LiteralPath $ndkRoot -Directory |
            Sort-Object Name -Descending |
            Select-Object -First 1
        if ($newest) { return $newest.FullName }
    }

    throw @'
Android NDK not found. Install it with:
    sdkmanager "ndk;27.1.12297006"
or set ANDROID_NDK_HOME.
'@
}

function Resolve-BuildTools {
    param([string]$Sdk)

    $root = [System.IO.Path]::Combine($Sdk, 'build-tools')
    if (-not (Test-Path -LiteralPath $root)) {
        throw "Android build-tools not found under $root. Install build-tools;34.0.0."
    }

    $apksignerName = if ($IsWindowsHost) { 'apksigner.bat' } else { 'apksigner' }
    $dirs = Get-ChildItem -LiteralPath $root -Directory | Sort-Object Name -Descending
    foreach ($dir in $dirs) {
        $tool = Join-Path $dir.FullName $apksignerName
        if (Test-Path -LiteralPath $tool) { return $tool }
    }

    throw "apksigner not found under $root. Install build-tools (e.g. 34.0.0)."
}

function Resolve-ReleaseSigning {
    if (-not $script:Keystore) {
        $script:Keystore = if ($env:ANDROID_KEYSTORE_PATH) {
            $env:ANDROID_KEYSTORE_PATH
        } else {
            [System.IO.Path]::Combine($RepoRoot, 'tamuco-release.keystore')
        }
    }
    $script:Keystore = [System.IO.Path]::GetFullPath($script:Keystore)

    if (-not (Test-Path -LiteralPath $script:Keystore)) {
        throw @"
Release keystore not found: $($script:Keystore)

Provide it with -Keystore or ANDROID_KEYSTORE_PATH. The keystore must not be
committed (*.keystore is gitignored). See android/README.md for generation.
"@
    }

    if (-not $KeystorePassword) {
        throw @'
Missing keystore store password. Set ANDROID_KEYSTORE_PASSWORD or pass
-KeystorePassword. It is not stored in the repository.
'@
    }
    if (-not $script:KeyPassword) { $script:KeyPassword = $KeystorePassword }
    if (-not $script:KeyAlias) { $script:KeyAlias = 'tamuco' }
}

# ------------------------------------------------------------- app icons ----
#
# The release artwork lives in assets/tamuco.png. Launcher resources are
# rendered from it for every density; the generated files are committed so the
# CI job, which calls Gradle directly, packages the same icon.

$IconSource = [System.IO.Path]::Combine($RepoRoot, 'assets', 'tamuco.png')
$MipmapDensities = @(
    @{ Dir = 'mipmap-mdpi'; Legacy = 48; Adaptive = 108 },
    @{ Dir = 'mipmap-hdpi'; Legacy = 72; Adaptive = 162 },
    @{ Dir = 'mipmap-xhdpi'; Legacy = 96; Adaptive = 216 },
    @{ Dir = 'mipmap-xxhdpi'; Legacy = 144; Adaptive = 324 },
    @{ Dir = 'mipmap-xxxhdpi'; Legacy = 192; Adaptive = 432 }
)

function Save-IconPng {
    param(
        [System.Drawing.Image]$Source,
        [string]$Path,
        [int]$Size,
        [switch]$Round
    )

    $bitmap = New-Object System.Drawing.Bitmap($Size, $Size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    try {
        $graphics.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
        $graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $graphics.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
        $graphics.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
        if ($Round) {
            $clip = New-Object System.Drawing.Drawing2D.GraphicsPath
            try {
                $clip.AddEllipse(0, 0, $Size, $Size)
                $graphics.SetClip($clip)
                $graphics.DrawImage($Source, 0, 0, $Size, $Size)
            } finally {
                $clip.Dispose()
            }
        } else {
            $graphics.DrawImage($Source, 0, 0, $Size, $Size)
        }
    } finally {
        $graphics.Dispose()
    }
    try {
        $bitmap.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
    } finally {
        $bitmap.Dispose()
    }
}

function Invoke-AndroidIcons {
    param([string]$ResDir)

    if (-not (Test-Path -LiteralPath $IconSource)) {
        Write-Info 'assets/tamuco.png missing; keeping existing launcher icons.'
        return
    }

    try {
        Add-Type -AssemblyName System.Drawing -ErrorAction Stop
    } catch {
        Write-Info 'System.Drawing unavailable; keeping existing launcher icons.'
        return
    }

    Write-Step 'Rendering Android launcher icons'
    $image = [System.Drawing.Image]::FromFile($IconSource)
    try {
        foreach ($density in $MipmapDensities) {
            $dir = Join-Path $ResDir $density.Dir
            New-Item -ItemType Directory -Path $dir -Force | Out-Null
            Save-IconPng -Source $image -Path (Join-Path $dir 'ic_launcher.png') -Size $density.Legacy
            Save-IconPng -Source $image -Path (Join-Path $dir 'ic_launcher_round.png') -Size $density.Legacy -Round
            Save-IconPng -Source $image -Path (Join-Path $dir 'ic_launcher_adaptive.png') -Size $density.Adaptive
        }
    } finally {
        $image.Dispose()
    }

    $anyDpi = Join-Path $ResDir 'mipmap-anydpi-v26'
    New-Item -ItemType Directory -Path $anyDpi -Force | Out-Null
    $adaptive = @'
<?xml version="1.0" encoding="utf-8"?>
<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">
    <background android:drawable="@mipmap/ic_launcher_adaptive" />
</adaptive-icon>
'@
    Set-Content -LiteralPath (Join-Path $anyDpi 'ic_launcher.xml') -Value $adaptive -Encoding ASCII
    Set-Content -LiteralPath (Join-Path $anyDpi 'ic_launcher_round.xml') -Value $adaptive -Encoding ASCII
    Write-Info 'Launcher icons rendered from assets/tamuco.png'
}

function Get-GradleApk {
    param([string]$Configuration)

    $flavor = $Configuration.ToLowerInvariant()
    $dir = [System.IO.Path]::Combine(
        $RepoRoot, 'android', 'app', 'build', 'outputs', 'apk', $flavor
    )
    if (-not (Test-Path -LiteralPath $dir)) {
        throw "Gradle did not produce an APK directory: $dir"
    }

    if ($Configuration -eq 'Release') {
        foreach ($name in @('app-release-unsigned.apk', 'app-release.apk')) {
            $candidate = Join-Path $dir $name
            if (Test-Path -LiteralPath $candidate) { return $candidate }
        }
    } else {
        $candidate = Join-Path $dir 'app-debug.apk'
        if (Test-Path -LiteralPath $candidate) { return $candidate }
    }

    $fallback = Get-ChildItem -LiteralPath $dir -Filter '*.apk' -File |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if (-not $fallback) { throw "No APK found in $dir" }
    return $fallback.FullName
}

function Invoke-MobileBuild {
    Assert-Command 'cargo' 'Install Rust from https://rustup.rs.'
    Assert-Command 'cargo-ndk' 'Run: cargo install cargo-ndk --locked'
    Assert-Command 'java' 'Install JDK 17+ and put java on PATH (or set JAVA_HOME).'

    $sdk = Resolve-AndroidSdk
    $ndk = Resolve-AndroidNdk -Sdk $sdk
    $env:ANDROID_HOME = $sdk
    $env:ANDROID_SDK_ROOT = $sdk
    $env:ANDROID_NDK_HOME = $ndk
    $env:ANDROID_NDK_ROOT = $ndk

    Write-Info "Android SDK: $sdk"
    Write-Info "Android NDK: $ndk"

    if (Get-Command rustup -ErrorAction SilentlyContinue) {
        $installedTargets = & rustup target list --installed 2>$null
        foreach ($abi in $Abis) {
            $triple = $AbiTargets[$abi]
            if ($installedTargets -notcontains $triple) {
                throw @"
Rust target $triple is not installed (needed for $abi).
Run: rustup target add $triple
"@
            }
        }
    }

    $platform = [System.IO.Path]::Combine($sdk, 'platforms', 'android-34')
    if (-not (Test-Path -LiteralPath $platform)) {
        throw "Android platform 34 missing. Run: sdkmanager `"platforms;android-34`""
    }

    $apksigner = $null
    if ($Configuration -eq 'Release') {
        Resolve-ReleaseSigning
        $apksigner = Resolve-BuildTools -Sdk $sdk
        Write-Info "Release keystore: $Keystore (alias: $KeyAlias)"
    }

    $jniDir = [System.IO.Path]::Combine($RepoRoot, 'android', 'app', 'src', 'main', 'jniLibs')
    Write-Step "Compiling libtamuco.so ($Configuration, $($Abis -join ', '))"
    if (-not $DryRun -and (Test-Path -LiteralPath $jniDir)) {
        Remove-Item -LiteralPath $jniDir -Recurse -Force
    }
    if (-not $DryRun) {
        New-Item -ItemType Directory -Path $jniDir -Force | Out-Null
    }

    foreach ($abi in $Abis) {
        $cargoArgs = @(
            'ndk',
            '-t', $AbiTargets[$abi],
            '-P', '34',
            '-o', $jniDir,
            'build',
            '--lib'
        ) + $CargoProfileArg + @('--features', 'mobile,client')
        Invoke-Native -FilePath 'cargo' -Arguments $cargoArgs -WorkingDirectory $RepoRoot `
            -Label "cargo ndk $($AbiTargets[$abi])"
    }

    if (-not $DryRun) {
        Get-ChildItem -LiteralPath $jniDir -Recurse -Filter '*.so' -File |
            Where-Object { $_.Name -ne 'libtamuco.so' } |
            Remove-Item -Force
    }

    $gradleArgs = @()
    if ($VersionName) { $gradleArgs += "-PversionName=$VersionName" }
    if ($VersionCode -gt 0) { $gradleArgs += "-PversionCode=$VersionCode" }

    $resDir = [System.IO.Path]::Combine($RepoRoot, 'android', 'app', 'src', 'main', 'res')
    if ($DryRun) {
        Write-Info 'Would render Android launcher icons from assets/tamuco.png'
    } else {
        Invoke-AndroidIcons -ResDir $resDir
    }

    $androidDir = [System.IO.Path]::Combine($RepoRoot, 'android')
    $gradlew = if ($IsWindowsHost) {
        [System.IO.Path]::Combine($androidDir, 'gradlew.bat')
    } else {
        [System.IO.Path]::Combine($androidDir, 'gradlew')
    }

    $targets = @()
    foreach ($abi in $Abis) {
        $targets += @{ Abi = $abi; AbiArg = $abi }
    }
    if ($Abis.Count -gt 1) {
        $targets += @{ Abi = 'universal'; AbiArg = $null }
    }

    Write-Step "Packaging and signing APKs ($Configuration)"
    foreach ($target in $targets) {
        $abi = $target.Abi
        $assembleArgs = @($GradleTask)
        if ($target.AbiArg) { $assembleArgs += "-Pabis=$($target.AbiArg)" }
        $assembleArgs += $gradleArgs

        Invoke-Native -FilePath $gradlew -Arguments $assembleArgs -WorkingDirectory $androidDir `
            -Label "gradlew $($assembleArgs -join ' ')"

        if ($DryRun) { continue }

        $unsigned = Get-GradleApk -Configuration $Configuration
        $suffix = if ($Configuration -eq 'Debug') { '-debug' } else { '' }
        $dest = Join-Path $OutDir "tamuco-$abi$suffix.apk"

        if ($Configuration -eq 'Release') {
            Invoke-Native -FilePath $apksigner -Arguments @(
                'sign',
                '--ks', $Keystore,
                '--ks-pass', "pass:$KeystorePassword",
                '--ks-key-alias', $KeyAlias,
                '--key-pass', "pass:$KeyPassword",
                '--out', $dest,
                $unsigned
            ) -Label "Signing $(Split-Path -Leaf $dest)"
            Invoke-Native -FilePath $apksigner -Arguments @(
                'verify', '--print-certs', $dest
            ) -Label "Verifying $(Split-Path -Leaf $dest)"
        } else {
            Copy-Item -LiteralPath $unsigned -Destination $dest -Force
            Write-Info "Copied $(Split-Path -Leaf $dest) (Gradle debug key)"
        }

        $script:BuiltArtifacts += $dest
    }
}

# ------------------------------------------------------------ desktop ----

function Invoke-DesktopBuild {
    if (-not $IsWindowsHost) {
        throw 'The desktop client targets Windows only (gpui-pre Windows backend).'
    }

    Assert-Command 'cargo' 'Install Rust from https://rustup.rs.'

    Write-Step "Building client-desktop ($Configuration)"
    Invoke-Native -FilePath 'cargo' -Arguments (@(
        'build'
    ) + $CargoProfileArg + @(
        '--features', 'client,desktop',
        '--bin', 'client-desktop'
    )) -WorkingDirectory $RepoRoot

    if ($DryRun) { return }

    $source = [System.IO.Path]::Combine($RepoRoot, 'target', $CargoProfile, 'client-desktop.exe')
    if (-not (Test-Path -LiteralPath $source)) {
        throw "Desktop binary not found: $source"
    }
    $dest = Join-Path $OutDir 'client-desktop.exe'
    Copy-Item -LiteralPath $source -Destination $dest -Force
    $script:BuiltArtifacts += $dest
}

# ------------------------------------------------------------- server ----

function Invoke-ServerBuild {
    Assert-Command 'cargo' 'Install Rust from https://rustup.rs.'

    Write-Step "Building server ($Configuration)"
    Invoke-Native -FilePath 'cargo' -Arguments (@(
        'build'
    ) + $CargoProfileArg + @(
        '--features', 'server',
        '--bin', 'server'
    )) -WorkingDirectory $RepoRoot

    if ($DryRun) { return }

    $exe = if ($IsWindowsHost) { 'server.exe' } else { 'server' }
    $source = [System.IO.Path]::Combine($RepoRoot, 'target', $CargoProfile, $exe)
    if (-not (Test-Path -LiteralPath $source)) {
        throw "Server binary not found: $source"
    }
    $dest = Join-Path $OutDir $exe
    Copy-Item -LiteralPath $source -Destination $dest -Force
    $script:BuiltArtifacts += $dest
}

# --------------------------------------------------------------- main ----

Write-Host "Tamuco build: $Configuration" -ForegroundColor Green
Write-Info "Targets: $($Targets -join ', ')"
Write-Info "Output:  $OutDir"

if ($Clean -and -not $DryRun -and (Test-Path -LiteralPath $OutDir)) {
    Remove-Item -LiteralPath $OutDir -Recurse -Force
}
if (-not $DryRun) {
    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
}

if ($Targets -contains 'desktop') { Invoke-DesktopBuild }
if ($Targets -contains 'server') { Invoke-ServerBuild }
if ($Targets -contains 'mobile') { Invoke-MobileBuild }

if (-not $NoChecksums -and -not $DryRun -and $BuiltArtifacts.Count -gt 0) {
    Write-Step 'Writing SHA256SUMS.txt'
    $lines = foreach ($file in $BuiltArtifacts) {
        $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
        "$hash  $(Split-Path -Leaf $file)"
    }
    Set-Content -LiteralPath (Join-Path $OutDir 'SHA256SUMS.txt') -Value $lines -Encoding ASCII
}

Write-Host ''
if ($DryRun) {
    Write-Host 'Dry run complete.' -ForegroundColor Green
} else {
    Write-Host 'Build complete.' -ForegroundColor Green
    foreach ($file in $BuiltArtifacts) {
        Write-Info "$file"
    }
    if (-not $NoChecksums -and $BuiltArtifacts.Count -gt 0) {
        Write-Info (Join-Path $OutDir 'SHA256SUMS.txt')
    }
}
