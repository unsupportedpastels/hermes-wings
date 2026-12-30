<#
.SYNOPSIS
    Build, stage, and smoke-test a self-contained Windows Hermes Wings bundle.

.DESCRIPTION
    Mirrors tools/mac-build-wings.sh for Windows:
      - Checks whether the Microsoft Edge WebView2 Runtime is installed (warning only).
      - Runs `cargo build --release -p wings-app --locked` (unless -SkipBuild is set).
      - Stages hermes-wings.exe, win-uninstall-wings.ps1, optional dist-webapp\,
        fonts\ (.ttf/.otf and *-OFL.txt, omitting unused .woff2), optional
        fixtures\ (when -IncludeFixtures is set), and SHA256SUMS.txt into -OutDir.
      - Optionally registers or removes the HKCU\Software\Classes\hermes URL-scheme
        handler (honoring HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION=1). Removal
        verifies that shell\open\command targets the staged exe unless -Force is set.
      - Optionally runs `hermes-wings.exe --check-startup` under an isolated temporary
        USERPROFILE/APPDATA/LOCALAPPDATA/HOME/HERMES_HOME directory deleted in finally,
        capturing stdout, stderr, and exit code via System.Diagnostics.Process.
      - Optionally packages -OutDir into a portable .zip and writes a matching
        .sha256 sidecar (when -Zip is set or -ZipPath is provided).

    Note: bootstrap_paths::resolve_webapp_dir (<exe>\dist-webapp\index.html) and
    fonts::resolve_fonts_dir (<exe>\fonts\WingsSans-*.ttf) discover sibling
    directories next to hermes-wings.exe automatically (after explicit
    --webapp-dir / --fonts-dir flags and ..\Resources\). On MSVC builds,
    WebView2Loader is linked statically so no WebView2Loader.dll is staged.

.PARAMETER OutDir
    Destination directory for the staged Windows bundle (default: <target>\wings-win).

.PARAMETER WebAppDir
    Optional Portal dist-webapp directory copied into <OutDir>\dist-webapp\.

.PARAMETER CargoTargetDir
    Optional CARGO_TARGET_DIR override (default: $env:CARGO_TARGET_DIR or <repo>\target).

.PARAMETER Offline
    Pass --offline to cargo build.

.PARAMETER SkipBuild
    Skip `cargo build` and stage from the existing release binary (or reuse an already
    staged <OutDir>\hermes-wings.exe when the target binary is absent).

.PARAMETER RegisterUrlScheme
    Register `hermes://` under HKCU\Software\Classes\hermes pointing at the staged exe.

.PARAMETER UnregisterUrlScheme
    Remove HKCU\Software\Classes\hermes when its command targets the staged exe
    (or unconditionally when -Force is also set). May be paired with -SkipBuild alone.

.PARAMETER Smoke
    Run the staged `hermes-wings.exe --check-startup` inside an isolated temp profile.

.PARAMETER IncludeFixtures
    Also stage repo fixtures\ (excluding captures\) into <OutDir>\fixtures\. Omitted
    by default so portable bundles do not ship QA fixtures.

.PARAMETER Zip
    Create a portable .zip archive of <OutDir> plus a matching <zip>.sha256 sidecar.

.PARAMETER ZipPath
    Optional destination path for the portable .zip archive (implies -Zip).
    Defaults to HermesWings-<version>-win-x64.zip next to -OutDir.

.PARAMETER Force
    Remove HKCU\Software\Classes\hermes even when shell\open\command does not target
    the staged hermes-wings.exe.
#>
[CmdletBinding()]
param(
    [string]$OutDir = '',
    [string]$WebAppDir = '',
    [string]$CargoTargetDir = '',
    [switch]$Offline,
    [switch]$SkipBuild,
    [switch]$RegisterUrlScheme,
    [switch]$UnregisterUrlScheme,
    [switch]$Smoke,
    [switch]$IncludeFixtures,
    [switch]$Zip,
    [string]$ZipPath = '',
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
# Started by a program that itself came from PowerShell 7, version 5.1 looks for its own commands in
# the modules of version 7 and does not find Get-FileHash. Programs started here inherit this order.
if ($PSVersionTable.PSVersion.Major -lt 6) { $env:PSModulePath = "$PSHOME\Modules;$env:PSModulePath" }

$ExecutableName = 'hermes-wings.exe'
$UninstallScriptName = 'win-uninstall-wings.ps1'
$ProtocolScheme = 'hermes'
$ProtocolDisplayName = 'URL:Hermes Wings Protocol'
$ProtocolRegPath = "HKCU:\Software\Classes\$ProtocolScheme"
$WebView2ClientGuid = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'

function Resolve-NormalizedPath {
    param([Parameter(Mandatory = $true)][string]$RawPath)
    if ([string]::IsNullOrWhiteSpace($RawPath)) {
        throw 'win-build-wings: path argument must not be empty'
    }
    $combined = if ([System.IO.Path]::IsPathRooted($RawPath)) {
        $RawPath
    } else {
        [System.IO.Path]::Combine((Get-Location).ProviderPath, $RawPath)
    }
    $full = [System.IO.Path]::GetFullPath($combined)
    $root = [System.IO.Path]::GetPathRoot($full)
    if ([string]::Equals($full, $root, [System.StringComparison]::OrdinalIgnoreCase)) {
        return $full
    }
    return $full.TrimEnd('\', '/')
}

function Test-IsSameOrAncestor {
    param(
        [Parameter(Mandatory = $true)][string]$Base,
        [Parameter(Mandatory = $true)][string]$Candidate
    )
    $b = $Base.TrimEnd('\', '/')
    $c = $Candidate.TrimEnd('\', '/')
    if ([string]::Equals($b, $c, [System.StringComparison]::OrdinalIgnoreCase)) {
        return $true
    }
    $prefix = $b + [System.IO.Path]::DirectorySeparatorChar
    return $c.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)
}

function Test-PathOverlap {
    param(
        [Parameter(Mandatory = $true)][string]$PathA,
        [Parameter(Mandatory = $true)][string]$PathB
    )
    return (Test-IsSameOrAncestor -Base $PathA -Candidate $PathB) -or
        (Test-IsSameOrAncestor -Base $PathB -Candidate $PathA)
}

function Remove-PathIfExists {
    param([Parameter(Mandatory = $true)][string]$Path)
    if (Test-Path -LiteralPath $Path) {
        Remove-Item -LiteralPath $Path -Recurse -Force
    }
}

function Test-SkipProtocolRegistration {
    $flag = [Environment]::GetEnvironmentVariable('HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION', 'Process')
    return ($flag -eq '1')
}

function Check-WebView2Runtime {
    $candidates = @(
        "HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$WebView2ClientGuid",
        "HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\$WebView2ClientGuid",
        "HKCU:\Software\Microsoft\EdgeUpdate\Clients\$WebView2ClientGuid"
    )
    foreach ($regPath in $candidates) {
        try {
            if (-not (Test-Path -LiteralPath $regPath)) {
                continue
            }
            $props = Get-ItemProperty -LiteralPath $regPath -Name 'pv' -ErrorAction SilentlyContinue
            if ($null -eq $props) {
                continue
            }
            $pvProp = $props.PSObject.Properties['pv']
            if ($null -eq $pvProp) {
                continue
            }
            $version = [string]$pvProp.Value
            if (-not [string]::IsNullOrWhiteSpace($version) -and $version -ne '0.0.0.0') {
                Write-Output "==> WebView2 Runtime: $version ($regPath)"
                return
            }
        } catch {
            Write-Warning "win-build-wings: unable to read ${regPath}: $($_.Exception.Message)"
        }
    }
    Write-Warning "win-build-wings: Microsoft Edge WebView2 Runtime ($WebView2ClientGuid) not detected in registry; embedded webviews require it at runtime (continuing bundle build)."
}

function Register-HermesUrlScheme {
    param([Parameter(Mandatory = $true)][string]$ExePath)
    if (Test-SkipProtocolRegistration) {
        Write-Output "[deeplink] ${ProtocolScheme}:// registration skipped (HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION=1)"
        return
    }
    if (-not (Test-Path -LiteralPath $ExePath -PathType Leaf)) {
        throw "win-build-wings: cannot register ${ProtocolScheme}://; executable not found: $ExePath"
    }
    if ($ExePath.IndexOf('"') -ge 0 -or $ExePath -match '[\x00-\x1f]') {
        throw "win-build-wings: refusing to register executable path containing quotes or control characters: $ExePath"
    }
    $iconKey = "$ProtocolRegPath\DefaultIcon"
    $commandKey = "$ProtocolRegPath\shell\open\command"
    $commandValue = '"{0}" "%1"' -f $ExePath
    $iconValue = '"{0}",0' -f $ExePath

    New-Item -Path $ProtocolRegPath -Force | Out-Null
    Set-ItemProperty -LiteralPath $ProtocolRegPath -Name '(Default)' -Value $ProtocolDisplayName -Type String
    Set-ItemProperty -LiteralPath $ProtocolRegPath -Name 'URL Protocol' -Value '' -Type String
    New-Item -Path $iconKey -Force | Out-Null
    Set-ItemProperty -LiteralPath $iconKey -Name '(Default)' -Value $iconValue -Type String
    New-Item -Path $commandKey -Force | Out-Null
    Set-ItemProperty -LiteralPath $commandKey -Name '(Default)' -Value $commandValue -Type String
    Write-Output "==> registered ${ProtocolScheme}:// -> $commandValue ($ProtocolRegPath)"
}

function Get-RegistryDefaultValue {
    param([Parameter(Mandatory = $true)][string]$RegPath)
    if (-not (Test-Path -LiteralPath $RegPath)) {
        return ''
    }
    $props = Get-ItemProperty -LiteralPath $RegPath -ErrorAction SilentlyContinue
    if ($null -eq $props) {
        return ''
    }
    $prop = $props.PSObject.Properties['(default)']
    if ($null -eq $prop -or $null -eq $prop.Value) {
        return ''
    }
    return [string]$prop.Value
}

function Get-CommandExecutablePath {
    param([AllowNull()][string]$CommandLine)
    if ([string]::IsNullOrWhiteSpace($CommandLine)) {
        return ''
    }
    $trimmed = $CommandLine.Trim()
    if ($trimmed.StartsWith('"')) {
        $endQuote = $trimmed.IndexOf('"', 1)
        if ($endQuote -le 1) {
            return ''
        }
        return $trimmed.Substring(1, $endQuote - 1)
    }
    $spaceIdx = $trimmed.IndexOfAny([char[]]@(' ', "`t"))
    if ($spaceIdx -lt 0) {
        return $trimmed
    }
    return $trimmed.Substring(0, $spaceIdx)
}

function Test-ProtocolOwnedByExe {
    param(
        [AllowNull()][string]$CommandLine,
        [Parameter(Mandatory = $true)][string]$ExpectedExePath
    )
    $cmdExe = Get-CommandExecutablePath -CommandLine $CommandLine
    if ([string]::IsNullOrWhiteSpace($cmdExe)) {
        return $false
    }
    if (-not [System.IO.Path]::IsPathRooted($cmdExe)) {
        return $false
    }
    try {
        $normCmd = Resolve-NormalizedPath -RawPath $cmdExe
        $normExpected = Resolve-NormalizedPath -RawPath $ExpectedExePath
    } catch {
        return $false
    }
    return [string]::Equals($normCmd, $normExpected, [System.StringComparison]::OrdinalIgnoreCase)
}

function Unregister-HermesUrlScheme {
    param(
        [string]$ExePath = '',
        [switch]$Force
    )
    if (Test-SkipProtocolRegistration) {
        Write-Output "[deeplink] ${ProtocolScheme}:// unregistration skipped (HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION=1)"
        return
    }
    if (-not (Test-Path -LiteralPath $ProtocolRegPath)) {
        Write-Output "==> $ProtocolRegPath not present (nothing to remove)"
        return
    }
    if (-not $Force) {
        if ([string]::IsNullOrWhiteSpace($ExePath)) {
            throw "win-build-wings: refusing to remove $ProtocolRegPath without an executable path to verify ownership; pass -OutDir or -Force"
        }
        $commandKey = "$ProtocolRegPath\shell\open\command"
        $currentCmd = Get-RegistryDefaultValue -RegPath $commandKey
        if (-not (Test-ProtocolOwnedByExe -CommandLine $currentCmd -ExpectedExePath $ExePath)) {
            Write-Warning "win-build-wings: leaving $ProtocolRegPath intact (command '$currentCmd' does not target '$ExePath'; pass -Force to remove anyway)"
            return
        }
    }
    Remove-Item -LiteralPath $ProtocolRegPath -Recurse -Force
    Write-Output "==> removed $ProtocolRegPath"
}

function Get-WorkspaceVersion {
    param([Parameter(Mandatory = $true)][string]$CargoTomlPath)
    $section = ''
    foreach ($line in [System.IO.File]::ReadAllLines($CargoTomlPath)) {
        $trimmed = $line.Trim()
        if ($trimmed -match '^\[([^\]]+)\]$') {
            $section = $Matches[1].Trim()
            continue
        }
        if (($section -eq 'workspace.package' -or $section -eq 'package') -and
            ($trimmed -match '^version\s*=\s*"([0-9A-Za-z._+-]+)"') -and
            (-not $Matches[1].Contains('..'))) {
            return $Matches[1]
        }
    }
    return '0.0.0'
}

function Get-StagedFileEntries {
    param(
        [Parameter(Mandatory = $true)][string]$StageDir,
        [string]$ExcludePath = ''
    )
    $prefixLen = $StageDir.TrimEnd('\', '/').Length + 1
    $files = @(
        Get-ChildItem -LiteralPath $StageDir -File -Recurse |
            Where-Object {
                [string]::IsNullOrEmpty($ExcludePath) -or
                    (-not [string]::Equals($_.FullName, $ExcludePath, [System.StringComparison]::OrdinalIgnoreCase))
            }
    )
    $entries = New-Object 'System.Collections.Generic.List[object]'
    foreach ($file in $files) {
        $rel = $file.FullName.Substring($prefixLen).Replace('\', '/')
        $entries.Add([PSCustomObject]@{ Rel = $rel; FullName = $file.FullName })
    }
    return @($entries | Sort-Object -Property Rel -CaseSensitive)
}

function Write-Sha256Sums {
    param([Parameter(Mandatory = $true)][string]$StageDir)
    $sumsPath = Join-Path $StageDir 'SHA256SUMS.txt'
    $sorted = @(Get-StagedFileEntries -StageDir $StageDir -ExcludePath $sumsPath)
    $lines = New-Object 'System.Collections.Generic.List[string]'
    foreach ($entry in $sorted) {
        $hash = (Get-FileHash -LiteralPath $entry.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $lines.Add("$hash  $($entry.Rel)")
    }
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    $content = if ($lines.Count -gt 0) { ($lines -join "`n") + "`n" } else { '' }
    [System.IO.File]::WriteAllText($sumsPath, $content, $utf8NoBom)
    Write-Output "==> wrote $sumsPath ($($lines.Count) entries)"
}

function Write-PortableZip {
    param(
        [Parameter(Mandatory = $true)][string]$StageDir,
        [Parameter(Mandatory = $true)][string]$ZipPath
    )
    $zipParent = Split-Path -Parent $ZipPath
    if (-not [string]::IsNullOrWhiteSpace($zipParent)) {
        if (Test-Path -LiteralPath $zipParent -PathType Leaf) {
            throw "win-build-wings: -ZipPath parent exists and is a file: $zipParent"
        }
        [System.IO.Directory]::CreateDirectory($zipParent) | Out-Null
    }
    $entries = @(Get-StagedFileEntries -StageDir $StageDir)
    if ($entries.Count -lt 1) {
        throw "win-build-wings: refusing to create empty zip from $StageDir"
    }
    Add-Type -AssemblyName 'System.IO.Compression'
    Add-Type -AssemblyName 'System.IO.Compression.FileSystem'
    $tempZip = $ZipPath + '.tmp.' + [System.Guid]::NewGuid().ToString('N')
    try {
        $archive = [System.IO.Compression.ZipFile]::Open($tempZip, [System.IO.Compression.ZipArchiveMode]::Create)
        try {
            foreach ($entry in $entries) {
                [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                    $archive,
                    $entry.FullName,
                    $entry.Rel,
                    [System.IO.Compression.CompressionLevel]::Optimal
                )
            }
        } finally {
            $archive.Dispose()
        }
        Move-Item -LiteralPath $tempZip -Destination $ZipPath -Force
    } finally {
        if (Test-Path -LiteralPath $tempZip) {
            Remove-Item -LiteralPath $tempZip -Force -ErrorAction SilentlyContinue
        }
    }
    $zipBytes = (Get-Item -LiteralPath $ZipPath).Length
    $zipHash = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $zipLeaf = [System.IO.Path]::GetFileName($ZipPath)
    $shaPath = $ZipPath + '.sha256'
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($shaPath, "$zipHash  $zipLeaf`n", $utf8NoBom)
    Write-Output "==> wrote $ZipPath ($($entries.Count) entries, $zipBytes bytes)"
    Write-Output "==> wrote $shaPath"
}

function Invoke-IsolatedSmoke {
    param([Parameter(Mandatory = $true)][string]$ExePath)
    $smokeRoot = Join-Path ([System.IO.Path]::GetTempPath()) ('wings-smoke-' + [System.Guid]::NewGuid().ToString('N'))
    $isoProfile = Join-Path $smokeRoot 'profile'
    $isoAppData = Join-Path (Join-Path $isoProfile 'AppData') 'Roaming'
    $isoLocalAppData = Join-Path (Join-Path $isoProfile 'AppData') 'Local'
    $isoHermesHome = Join-Path $isoProfile '.hermes'

    $overrides = @{
        'USERPROFILE'                               = $isoProfile
        'HOME'                                      = $isoProfile
        'APPDATA'                                   = $isoAppData
        'LOCALAPPDATA'                              = $isoLocalAppData
        'HERMES_HOME'                               = $isoHermesHome
        'HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION' = '1'
    }
    $savedEnv = @{}
    foreach ($key in $overrides.Keys) {
        $savedEnv[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
    }

    try {
        [System.IO.Directory]::CreateDirectory($isoAppData) | Out-Null
        [System.IO.Directory]::CreateDirectory($isoLocalAppData) | Out-Null
        [System.IO.Directory]::CreateDirectory($isoHermesHome) | Out-Null
        foreach ($key in $overrides.Keys) {
            [Environment]::SetEnvironmentVariable($key, $overrides[$key], 'Process')
        }
        Write-Output "==> smoke: $ExePath --check-startup (isolated profile)"
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        $lineBreaks = "`r`n".ToCharArray()
        $psi = New-Object System.Diagnostics.ProcessStartInfo -Property @{
            FileName               = $ExePath
            Arguments              = '--check-startup'
            WorkingDirectory       = (Split-Path -Parent $ExePath)
            UseShellExecute        = $false
            CreateNoWindow         = $true
            RedirectStandardOutput = $true
            RedirectStandardError  = $true
            StandardOutputEncoding = $utf8NoBom
            StandardErrorEncoding  = $utf8NoBom
        }
        $proc = New-Object System.Diagnostics.Process
        $proc.StartInfo = $psi
        $started = $false
        try {
            try { $started = $proc.Start() } catch {
                $reason = if ($null -ne $_.Exception.InnerException) { $_.Exception.InnerException.Message } else { $_.Exception.Message }
                throw "win-build-wings: failed to start smoke process ${ExePath}: $reason"
            }
            if (-not $started) { throw "win-build-wings: failed to start smoke process: $ExePath" }
            $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
            $stderrTask = $proc.StandardError.ReadToEndAsync()
            $proc.WaitForExit()
            $stdoutText = if ($stdoutTask.Wait(10000)) { $stdoutTask.GetAwaiter().GetResult() } else { '' }
            $stderrText = if ($stderrTask.Wait(10000)) { $stderrTask.GetAwaiter().GetResult() } else { '' }
            $smokeExitCode = $proc.ExitCode
        } finally {
            if ($started) {
                try { $proc.StandardOutput.Dispose() } catch {}
                try { $proc.StandardError.Dispose() } catch {}
            }
            $proc.Dispose()
        }
        if (-not [string]::IsNullOrEmpty($stdoutText)) { Write-Output $stdoutText.TrimEnd($lineBreaks) }
        if (-not [string]::IsNullOrEmpty($stderrText)) { Write-Output $stderrText.TrimEnd($lineBreaks) }
        if ($smokeExitCode -ne 0) {
            throw "win-build-wings: smoke check failed with exit code $smokeExitCode"
        }
    } finally {
        foreach ($key in $savedEnv.Keys) {
            [Environment]::SetEnvironmentVariable($key, $savedEnv[$key], 'Process')
        }
        if (Test-Path -LiteralPath $smokeRoot) {
            try {
                Remove-Item -LiteralPath $smokeRoot -Recurse -Force
            } catch {
                Write-Warning "win-build-wings: failed to remove smoke temp dir ${smokeRoot}: $($_.Exception.Message)"
            }
        }
    }
}

if ([Environment]::OSVersion.Platform -ne [System.PlatformID]::Win32NT) {
    throw "win-build-wings: must run on Windows (current platform: $([Environment]::OSVersion.Platform))"
}

if ($RegisterUrlScheme -and $UnregisterUrlScheme) {
    throw 'win-build-wings: cannot specify both -RegisterUrlScheme and -UnregisterUrlScheme'
}

if ($PSBoundParameters.ContainsKey('ZipPath') -and [string]::IsNullOrWhiteSpace($ZipPath)) {
    throw 'win-build-wings: -ZipPath must not be empty'
}

$ShouldZip = $Zip -or (-not [string]::IsNullOrWhiteSpace($ZipPath))
$ScriptDir = if ($PSScriptRoot) { $PSScriptRoot } else { Split-Path -Parent $MyInvocation.MyCommand.Path }

if ($UnregisterUrlScheme -and $SkipBuild -and -not $Smoke -and -not $ShouldZip -and -not $IncludeFixtures -and
    -not $PSBoundParameters.ContainsKey('OutDir') -and
    -not $PSBoundParameters.ContainsKey('WebAppDir')) {
    $earlyExe = ''
    if (-not $Force) {
        $earlyRepo = Resolve-NormalizedPath -RawPath (Split-Path -Parent $ScriptDir)
        if (Test-Path -LiteralPath (Join-Path $earlyRepo 'Cargo.toml') -PathType Leaf) {
            $earlyTarget = if (-not [string]::IsNullOrWhiteSpace($CargoTargetDir)) {
                Resolve-NormalizedPath -RawPath $CargoTargetDir
            } else {
                $envTargetEarly = [Environment]::GetEnvironmentVariable('CARGO_TARGET_DIR', 'Process')
                if (-not [string]::IsNullOrWhiteSpace($envTargetEarly)) {
                    Resolve-NormalizedPath -RawPath $envTargetEarly
                } else {
                    Resolve-NormalizedPath -RawPath (Join-Path $earlyRepo 'target')
                }
            }
            $earlyExe = Resolve-NormalizedPath -RawPath (Join-Path (Join-Path $earlyTarget 'wings-win') $ExecutableName)
        }
    }
    Unregister-HermesUrlScheme -ExePath $earlyExe -Force:$Force
    exit 0
}

$RepoRoot = Resolve-NormalizedPath -RawPath (Split-Path -Parent $ScriptDir)
if (-not (Test-Path -LiteralPath (Join-Path $RepoRoot 'Cargo.toml') -PathType Leaf)) {
    throw "win-build-wings: Cargo.toml not found in $RepoRoot"
}

$ResolvedTargetDir = if (-not [string]::IsNullOrWhiteSpace($CargoTargetDir)) {
    Resolve-NormalizedPath -RawPath $CargoTargetDir
} else {
    $envTarget = [Environment]::GetEnvironmentVariable('CARGO_TARGET_DIR', 'Process')
    if (-not [string]::IsNullOrWhiteSpace($envTarget)) {
        Resolve-NormalizedPath -RawPath $envTarget
    } else {
        Resolve-NormalizedPath -RawPath (Join-Path $RepoRoot 'target')
    }
}

$ResolvedOutDir = if (-not [string]::IsNullOrWhiteSpace($OutDir)) {
    Resolve-NormalizedPath -RawPath $OutDir
} else {
    Resolve-NormalizedPath -RawPath (Join-Path $ResolvedTargetDir 'wings-win')
}

$ResolvedWebAppDir = ''
if (-not [string]::IsNullOrWhiteSpace($WebAppDir)) {
    $ResolvedWebAppDir = Resolve-NormalizedPath -RawPath $WebAppDir
    if (-not (Test-Path -LiteralPath $ResolvedWebAppDir -PathType Container)) {
        throw "win-build-wings: -WebAppDir not found: $ResolvedWebAppDir"
    }
}

$RepoFixturesDir = Resolve-NormalizedPath -RawPath (Join-Path $RepoRoot 'fixtures')
$RepoFontsDir = Resolve-NormalizedPath -RawPath (
    Join-Path (Join-Path (Join-Path (Join-Path $RepoRoot 'crates') 'wings-icons') 'assets') 'fonts'
)
$OutRoot = [System.IO.Path]::GetPathRoot($ResolvedOutDir)
if ([string]::Equals($ResolvedOutDir, $OutRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "win-build-wings: refusing to use filesystem root as -OutDir: $ResolvedOutDir"
}
if (Test-IsSameOrAncestor -Base $ResolvedOutDir -Candidate $RepoRoot) {
    throw "win-build-wings: refusing to use repo root or its ancestor as -OutDir: $ResolvedOutDir"
}
foreach ($protectedSub in @('crates', 'tools')) {
    $protectedPath = Resolve-NormalizedPath -RawPath (Join-Path $RepoRoot $protectedSub)
    if (Test-PathOverlap -PathA $ResolvedOutDir -PathB $protectedPath) {
        throw "win-build-wings: refusing -OutDir overlapping $protectedPath"
    }
}
if (Test-PathOverlap -PathA $ResolvedOutDir -PathB $RepoFixturesDir) {
    throw "win-build-wings: refusing -OutDir overlapping $RepoFixturesDir"
}
if ($ResolvedWebAppDir -and (Test-PathOverlap -PathA $ResolvedOutDir -PathB $ResolvedWebAppDir)) {
    throw "win-build-wings: refusing -OutDir overlapping -WebAppDir ($ResolvedWebAppDir)"
}
foreach ($exactEnv in @('USERPROFILE', 'HOME', 'APPDATA', 'LOCALAPPDATA')) {
    $val = [Environment]::GetEnvironmentVariable($exactEnv, 'Process')
    if (-not [string]::IsNullOrWhiteSpace($val)) {
        $normVal = Resolve-NormalizedPath -RawPath $val
        if ([string]::Equals($ResolvedOutDir, $normVal, [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "win-build-wings: refusing to use $exactEnv directly as -OutDir: $ResolvedOutDir"
        }
    }
}
foreach ($homeEnv in @('USERPROFILE', 'HOME')) {
    $val = [Environment]::GetEnvironmentVariable($homeEnv, 'Process')
    if (-not [string]::IsNullOrWhiteSpace($val)) {
        $dotHermes = Resolve-NormalizedPath -RawPath (Join-Path $val '.hermes')
        if (Test-PathOverlap -PathA $ResolvedOutDir -PathB $dotHermes) {
            throw "win-build-wings: refusing -OutDir overlapping $dotHermes"
        }
    }
}
$hermesHomeEnv = [Environment]::GetEnvironmentVariable('HERMES_HOME', 'Process')
if (-not [string]::IsNullOrWhiteSpace($hermesHomeEnv)) {
    $normHermesHome = Resolve-NormalizedPath -RawPath $hermesHomeEnv
    if (Test-PathOverlap -PathA $ResolvedOutDir -PathB $normHermesHome) {
        throw "win-build-wings: refusing -OutDir overlapping HERMES_HOME ($normHermesHome)"
    }
}

$ResolvedZipPath = ''
if ($ShouldZip) {
    if (-not [string]::IsNullOrWhiteSpace($ZipPath)) {
        $ResolvedZipPath = Resolve-NormalizedPath -RawPath $ZipPath
    } else {
        $pkgVersion = Get-WorkspaceVersion -CargoTomlPath (Join-Path $RepoRoot 'Cargo.toml')
        $defaultZipParent = Split-Path -Parent $ResolvedOutDir
        $ResolvedZipPath = Resolve-NormalizedPath -RawPath (Join-Path $defaultZipParent "HermesWings-$pkgVersion-win-x64.zip")
    }
    $ResolvedZipShaPath = $ResolvedZipPath + '.sha256'
    foreach ($zipArtifact in @($ResolvedZipPath, $ResolvedZipShaPath)) {
        $zipRoot = [System.IO.Path]::GetPathRoot($zipArtifact)
        if ([string]::Equals($zipArtifact, $zipRoot, [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "win-build-wings: refusing to use filesystem root as zip output: $zipArtifact"
        }
        if (Test-Path -LiteralPath $zipArtifact -PathType Container) {
            throw "win-build-wings: zip output path exists and is a directory: $zipArtifact"
        }
        if (Test-PathOverlap -PathA $zipArtifact -PathB $ResolvedOutDir) {
            throw "win-build-wings: refusing zip output overlapping -OutDir ($ResolvedOutDir): $zipArtifact"
        }
        foreach ($protectedSub in @('crates', 'tools', 'fixtures')) {
            $protectedPath = Resolve-NormalizedPath -RawPath (Join-Path $RepoRoot $protectedSub)
            if (Test-PathOverlap -PathA $zipArtifact -PathB $protectedPath) {
                throw "win-build-wings: refusing zip output overlapping ${protectedPath}: $zipArtifact"
            }
        }
        foreach ($homeEnv in @('USERPROFILE', 'HOME')) {
            $val = [Environment]::GetEnvironmentVariable($homeEnv, 'Process')
            if (-not [string]::IsNullOrWhiteSpace($val)) {
                $dotHermes = Resolve-NormalizedPath -RawPath (Join-Path $val '.hermes')
                if (Test-PathOverlap -PathA $zipArtifact -PathB $dotHermes) {
                    throw "win-build-wings: refusing zip output overlapping ${dotHermes}: $zipArtifact"
                }
            }
        }
        if (-not [string]::IsNullOrWhiteSpace($hermesHomeEnv)) {
            $normHermesHomeZip = Resolve-NormalizedPath -RawPath $hermesHomeEnv
            if (Test-PathOverlap -PathA $zipArtifact -PathB $normHermesHomeZip) {
                throw "win-build-wings: refusing zip output overlapping HERMES_HOME ($normHermesHomeZip): $zipArtifact"
            }
        }
    }
}

Check-WebView2Runtime

if (-not $SkipBuild) {
    if ($null -eq (Get-Command 'cargo' -ErrorAction SilentlyContinue)) {
        throw 'win-build-wings: cargo not found on PATH'
    }
    $cargoArgs = New-Object 'System.Collections.Generic.List[string]'
    $cargoArgs.Add('build')
    $cargoArgs.Add('--release')
    $cargoArgs.Add('-p')
    $cargoArgs.Add('wings-app')
    $cargoArgs.Add('--locked')
    if ($Offline) {
        $cargoArgs.Add('--offline')
    }
    $prevTargetDir = [Environment]::GetEnvironmentVariable('CARGO_TARGET_DIR', 'Process')
    Write-Output "==> cargo $($cargoArgs -join ' ') (CARGO_TARGET_DIR=$ResolvedTargetDir)"
    Push-Location -LiteralPath $RepoRoot
    try {
        [Environment]::SetEnvironmentVariable('CARGO_TARGET_DIR', $ResolvedTargetDir, 'Process')
        $global:LASTEXITCODE = 0
        $cargoArgArray = $cargoArgs.ToArray()
        $prevEap = $ErrorActionPreference
        try {
            # PS 5.1 turns redirected native stderr into NativeCommandError under Stop.
            $ErrorActionPreference = 'Continue'
            & cargo @cargoArgArray
        } finally {
            $ErrorActionPreference = $prevEap
        }
        $cargoExitCode = $LASTEXITCODE
        if ($cargoExitCode -ne 0) {
            throw "win-build-wings: cargo build failed with exit code $cargoExitCode"
        }
    } finally {
        [Environment]::SetEnvironmentVariable('CARGO_TARGET_DIR', $prevTargetDir, 'Process')
        Pop-Location
    }
}

$BuiltExe = Join-Path (Join-Path $ResolvedTargetDir 'release') $ExecutableName
$StagedExe = Join-Path $ResolvedOutDir $ExecutableName

if (Test-Path -LiteralPath $ResolvedOutDir -PathType Leaf) {
    throw "win-build-wings: -OutDir exists and is a file: $ResolvedOutDir"
}
[System.IO.Directory]::CreateDirectory($ResolvedOutDir) | Out-Null

if (Test-Path -LiteralPath $BuiltExe -PathType Leaf) {
    if (-not [string]::Equals($BuiltExe, $StagedExe, [System.StringComparison]::OrdinalIgnoreCase)) {
        Copy-Item -LiteralPath $BuiltExe -Destination $StagedExe -Force
        Write-Output "==> staged $StagedExe"
    }
} elseif ($SkipBuild -and (Test-Path -LiteralPath $StagedExe -PathType Leaf)) {
    Write-Output "==> reusing existing $StagedExe"
} else {
    throw "win-build-wings: built binary not found: $BuiltExe"
}

# Leave an unrelated executable supplied for a staging-only run untouched.
if (!$SkipBuild -or (Get-Item -LiteralPath $StagedExe).VersionInfo.ProductName -eq 'Hermes Wings') {
    & (Join-Path $ScriptDir 'win-test-manifest.ps1') -Exe $StagedExe -Update
}

$RepoUninstallScript = Join-Path $ScriptDir $UninstallScriptName
if (-not (Test-Path -LiteralPath $RepoUninstallScript -PathType Leaf)) {
    throw "win-build-wings: uninstall script not found: $RepoUninstallScript"
}
$StagedUninstallScript = Join-Path $ResolvedOutDir $UninstallScriptName
Copy-Item -LiteralPath $RepoUninstallScript -Destination $StagedUninstallScript -Force
Write-Output "==> staged $StagedUninstallScript"

$Notices = Join-Path (Split-Path -Parent $ScriptDir) 'THIRD-PARTY-NOTICES.txt'
if (Test-Path -LiteralPath $Notices -PathType Leaf) {
    Copy-Item -LiteralPath $Notices -Destination (Join-Path $ResolvedOutDir 'THIRD-PARTY-NOTICES.txt') -Force
}

$StagedWebApp = Join-Path $ResolvedOutDir 'dist-webapp'
if ($ResolvedWebAppDir) {
    Remove-PathIfExists -Path $StagedWebApp
    Copy-Item -LiteralPath $ResolvedWebAppDir -Destination $StagedWebApp -Recurse -Force
    Write-Output "==> staged dist-webapp from $ResolvedWebAppDir"
} elseif (-not $SkipBuild) {
    Remove-PathIfExists -Path $StagedWebApp
}

$StagedFonts = Join-Path $ResolvedOutDir 'fonts'
if (-not (Test-Path -LiteralPath $RepoFontsDir -PathType Container)) {
    throw "win-build-wings: bundled fonts directory not found: $RepoFontsDir"
}
$wingsSansFonts = @(
    Get-ChildItem -LiteralPath $RepoFontsDir -File -Force |
        Where-Object { $_.Name -like 'WingsSans-*.ttf' }
)
if ($wingsSansFonts.Count -lt 1) {
    throw "win-build-wings: no WingsSans-*.ttf files found in $RepoFontsDir"
}
Remove-PathIfExists -Path $StagedFonts
[System.IO.Directory]::CreateDirectory($StagedFonts) | Out-Null
# Stage outline fonts (.ttf/.otf) and *-OFL.txt / *-MIT.txt licenses; omit unused .woff2 files.
$fontItems = @(
    Get-ChildItem -LiteralPath $RepoFontsDir -File -Force |
        Where-Object {
            ($_.Extension -ieq '.ttf') -or
                ($_.Extension -ieq '.otf') -or
                ($_.Name -like '*-OFL.txt') -or
                ($_.Name -like '*-MIT.txt')
        }
)
foreach ($item in $fontItems) {
    Copy-Item -LiteralPath $item.FullName -Destination (Join-Path $StagedFonts $item.Name) -Force
}
Write-Output "==> staged fonts ($($fontItems.Count) entries, $($wingsSansFonts.Count) WingsSans-*.ttf) from $RepoFontsDir"

$StagedFixtures = Join-Path $ResolvedOutDir 'fixtures'
if ($IncludeFixtures) {
    if (-not (Test-Path -LiteralPath $RepoFixturesDir -PathType Container)) {
        throw "win-build-wings: -IncludeFixtures requested but fixtures directory not found: $RepoFixturesDir"
    }
    Remove-PathIfExists -Path $StagedFixtures
    [System.IO.Directory]::CreateDirectory($StagedFixtures) | Out-Null
    $fixtureItems = @(Get-ChildItem -LiteralPath $RepoFixturesDir -Force | Where-Object { $_.Name -ine 'captures' })
    foreach ($item in $fixtureItems) {
        Copy-Item -LiteralPath $item.FullName -Destination (Join-Path $StagedFixtures $item.Name) -Recurse -Force
    }
    Write-Output "==> staged fixtures from $RepoFixturesDir"
} else {
    Remove-PathIfExists -Path $StagedFixtures
}

Write-Sha256Sums -StageDir $ResolvedOutDir

if ($RegisterUrlScheme) {
    Register-HermesUrlScheme -ExePath $StagedExe
} elseif ($UnregisterUrlScheme) {
    Unregister-HermesUrlScheme -ExePath $StagedExe -Force:$Force
}

if ($Smoke) {
    Invoke-IsolatedSmoke -ExePath $StagedExe
}

if ($ShouldZip) {
    Write-PortableZip -StageDir $ResolvedOutDir -ZipPath $ResolvedZipPath
}

Write-Output "READY $ResolvedOutDir"
