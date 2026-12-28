<#
.SYNOPSIS
    Cleanly unregister a per-user Windows Hermes Wings installation.

.DESCRIPTION
    Performs safe per-user cleanup for a portable or unpacked Hermes Wings copy:
      - Removes HKCU\Software\Classes\hermes only when its shell\open\command
        targets this installation's hermes-wings.exe (unless -Force is set),
        honoring HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION=1 so other handlers
        such as Hermes Desktop are not removed accidentally.
      - Removes the Wings HKCU\Software\Classes\AppUserModelId\<id> key created
        for Windows toast notifications.
      - Optionally removes Wings per-user data under %APPDATA%\hermes-wings and
        %LOCALAPPDATA%\hermes-wings\webview2 when -PurgeData is explicitly passed
        (off by default). Shared %USERPROFILE%\.hermes and HERMES_HOME data are
        always left untouched.

    Does not delete the portable bundle directory itself; remove that folder
    after this script finishes.

.PARAMETER InstallDir
    Directory containing hermes-wings.exe used to verify hermes:// ownership
    (default: directory containing this script). The executable need not still
    exist on disk.

.PARAMETER AppUserModelId
    HKCU AppUserModelId registry key name to remove
    (default: ai.nousresearch.hermes.wings).

.PARAMETER PurgeData
    Remove %APPDATA%\hermes-wings and %LOCALAPPDATA%\hermes-wings\webview2 (and
    %LOCALAPPDATA%\hermes-wings if empty afterward). Default is false so user
    data is never deleted silently.

.PARAMETER Force
    Remove HKCU\Software\Classes\hermes even when shell\open\command does not
    target this installation's hermes-wings.exe.
#>
[CmdletBinding()]
param(
    [string]$InstallDir = '',
    [string]$AppUserModelId = '',
    [switch]$PurgeData,
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$ExecutableName = 'hermes-wings.exe'
$ProtocolScheme = 'hermes'
$ProtocolRegPath = "HKCU:\Software\Classes\$ProtocolScheme"
$DefaultAppUserModelId = 'ai.nousresearch.hermes.wings'

function Resolve-NormalizedPath {
    param([Parameter(Mandatory = $true)][string]$RawPath)
    if ([string]::IsNullOrWhiteSpace($RawPath)) {
        throw 'win-uninstall-wings: path argument must not be empty'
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

function Test-SkipProtocolRegistration {
    $flag = [Environment]::GetEnvironmentVariable('HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION', 'Process')
    return ($flag -eq '1')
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
        [Parameter(Mandatory = $true)][string]$ExePath,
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
        $commandKey = "$ProtocolRegPath\shell\open\command"
        $currentCmd = Get-RegistryDefaultValue -RegPath $commandKey
        if (-not (Test-ProtocolOwnedByExe -CommandLine $currentCmd -ExpectedExePath $ExePath)) {
            Write-Warning "win-uninstall-wings: leaving $ProtocolRegPath intact (command '$currentCmd' does not target '$ExePath'; pass -Force to remove anyway)"
            return
        }
    }
    Remove-Item -LiteralPath $ProtocolRegPath -Recurse -Force
    Write-Output "==> removed $ProtocolRegPath"
}

function Remove-AppUserModelIdKey {
    param([Parameter(Mandatory = $true)][string]$Aumid)
    if ($Aumid -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]*$' -or $Aumid.Contains('..')) {
        throw "win-uninstall-wings: invalid AppUserModelId: $Aumid"
    }
    $aumidRegPath = "HKCU:\Software\Classes\AppUserModelId\$Aumid"
    if (Test-Path -LiteralPath $aumidRegPath) {
        Remove-Item -LiteralPath $aumidRegPath -Recurse -Force
        Write-Output "==> removed $aumidRegPath"
    } else {
        Write-Output "==> $aumidRegPath not present (nothing to remove)"
    }
}

function Test-IsProtectedPurgePath {
    param(
        [Parameter(Mandatory = $true)][string]$NormPath,
        [Parameter(Mandatory = $true)][AllowEmptyCollection()][string[]]$ProtectedExact,
        [Parameter(Mandatory = $true)][AllowEmptyCollection()][string[]]$ProtectedSubtrees
    )
    $root = [System.IO.Path]::GetPathRoot($NormPath)
    if ([string]::Equals($NormPath, $root, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "win-uninstall-wings: refusing to remove filesystem root: $NormPath"
    }
    foreach ($exact in $ProtectedExact) {
        if ([string]::Equals($NormPath, $exact, [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "win-uninstall-wings: refusing to remove protected path: $NormPath"
        }
    }
    foreach ($sub in $ProtectedSubtrees) {
        if (Test-PathOverlap -PathA $NormPath -PathB $sub) {
            throw "win-uninstall-wings: refusing to remove path overlapping ${sub}: $NormPath"
        }
    }
}

function Remove-PurgeDirectory {
    param(
        [Parameter(Mandatory = $true)][string]$TargetPath,
        [Parameter(Mandatory = $true)][AllowEmptyCollection()][string[]]$ProtectedExact,
        [Parameter(Mandatory = $true)][AllowEmptyCollection()][string[]]$ProtectedSubtrees
    )
    $norm = Resolve-NormalizedPath -RawPath $TargetPath
    Test-IsProtectedPurgePath -NormPath $norm -ProtectedExact $ProtectedExact -ProtectedSubtrees $ProtectedSubtrees
    if (-not (Test-Path -LiteralPath $norm)) {
        Write-Output "==> $norm not present (nothing to remove)"
        return
    }
    $item = Get-Item -LiteralPath $norm -Force
    if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        Write-Warning "win-uninstall-wings: skipping reparse point (symlink or junction): $norm"
        return
    }
    Remove-Item -LiteralPath $norm -Recurse -Force
    Write-Output "==> removed $norm"
}

function Remove-EmptyDirectoryIfSafe {
    param(
        [Parameter(Mandatory = $true)][string]$TargetPath,
        [Parameter(Mandatory = $true)][AllowEmptyCollection()][string[]]$ProtectedExact,
        [Parameter(Mandatory = $true)][AllowEmptyCollection()][string[]]$ProtectedSubtrees
    )
    $norm = Resolve-NormalizedPath -RawPath $TargetPath
    if (-not (Test-Path -LiteralPath $norm -PathType Container)) {
        return
    }
    Test-IsProtectedPurgePath -NormPath $norm -ProtectedExact $ProtectedExact -ProtectedSubtrees $ProtectedSubtrees
    $item = Get-Item -LiteralPath $norm -Force
    if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
        return
    }
    $remaining = @(Get-ChildItem -LiteralPath $norm -Force)
    if ($remaining.Count -eq 0) {
        Remove-Item -LiteralPath $norm -Force
        Write-Output "==> removed empty directory $norm"
    }
}

if ([Environment]::OSVersion.Platform -ne [System.PlatformID]::Win32NT) {
    throw "win-uninstall-wings: must run on Windows (current platform: $([Environment]::OSVersion.Platform))"
}

$ScriptDir = if ($PSScriptRoot) { $PSScriptRoot } else { Split-Path -Parent $MyInvocation.MyCommand.Path }
$ResolvedInstallDir = if (-not [string]::IsNullOrWhiteSpace($InstallDir)) {
    Resolve-NormalizedPath -RawPath $InstallDir
} else {
    Resolve-NormalizedPath -RawPath $ScriptDir
}
$ExpectedExe = Resolve-NormalizedPath -RawPath (Join-Path $ResolvedInstallDir $ExecutableName)

$ResolvedAumid = if (-not [string]::IsNullOrWhiteSpace($AppUserModelId)) {
    $AppUserModelId.Trim()
} else {
    $DefaultAppUserModelId
}

Unregister-HermesUrlScheme -ExePath $ExpectedExe -Force:$Force
Remove-AppUserModelIdKey -Aumid $ResolvedAumid

if ($PurgeData) {
    $protectedExactList = New-Object 'System.Collections.Generic.List[string]'
    $protectedSubtreeList = New-Object 'System.Collections.Generic.List[string]'
    foreach ($exactEnv in @('USERPROFILE', 'HOME', 'APPDATA', 'LOCALAPPDATA')) {
        $val = [Environment]::GetEnvironmentVariable($exactEnv, 'Process')
        if (-not [string]::IsNullOrWhiteSpace($val) -and [System.IO.Path]::IsPathRooted($val)) {
            $protectedExactList.Add((Resolve-NormalizedPath -RawPath $val))
        }
    }
    foreach ($homeEnv in @('USERPROFILE', 'HOME')) {
        $val = [Environment]::GetEnvironmentVariable($homeEnv, 'Process')
        if (-not [string]::IsNullOrWhiteSpace($val) -and [System.IO.Path]::IsPathRooted($val)) {
            $protectedSubtreeList.Add((Resolve-NormalizedPath -RawPath (Join-Path $val '.hermes')))
        }
    }
    $hermesHome = [Environment]::GetEnvironmentVariable('HERMES_HOME', 'Process')
    if (-not [string]::IsNullOrWhiteSpace($hermesHome) -and [System.IO.Path]::IsPathRooted($hermesHome)) {
        $protectedSubtreeList.Add((Resolve-NormalizedPath -RawPath $hermesHome))
    }
    $protectedExact = $protectedExactList.ToArray()
    $protectedSubtrees = $protectedSubtreeList.ToArray()

    $appData = [Environment]::GetEnvironmentVariable('APPDATA', 'Process')
    if (-not [string]::IsNullOrWhiteSpace($appData) -and [System.IO.Path]::IsPathRooted($appData)) {
        $roamingWings = Join-Path (Resolve-NormalizedPath -RawPath $appData) 'hermes-wings'
        Remove-PurgeDirectory -TargetPath $roamingWings -ProtectedExact $protectedExact -ProtectedSubtrees $protectedSubtrees
    }
    $localAppData = [Environment]::GetEnvironmentVariable('LOCALAPPDATA', 'Process')
    if (-not [string]::IsNullOrWhiteSpace($localAppData) -and [System.IO.Path]::IsPathRooted($localAppData)) {
        $localWings = Join-Path (Resolve-NormalizedPath -RawPath $localAppData) 'hermes-wings'
        $webview2Dir = Join-Path $localWings 'webview2'
        Remove-PurgeDirectory -TargetPath $webview2Dir -ProtectedExact $protectedExact -ProtectedSubtrees $protectedSubtrees
        Remove-EmptyDirectoryIfSafe -TargetPath $localWings -ProtectedExact $protectedExact -ProtectedSubtrees $protectedSubtrees
    }
    Write-Output '==> left shared .hermes data untouched'
} else {
    Write-Output '==> kept user data directories (pass -PurgeData to remove Wings app data)'
}

Write-Output "DONE uninstall (remove $ResolvedInstallDir manually to delete portable files)"
