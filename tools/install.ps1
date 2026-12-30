# Builds Hermes Wings with all its pages on this Windows computer and installs the app.
# Run it from a clone of this repository; it asks no questions. See -Help.
#
#   powershell -ExecutionPolicy Bypass -File tools\install.ps1
#
# Everything is downloaded and built in <clone>\target\install. Outside it only the
# destination folder and one Start menu entry change. It does what tools/install.sh does on a Mac.
param([string]$Dest, [switch]$DryRun, [switch]$StageOnly, [switch]$KeepBuild, [switch]$Open, [switch]$NoOpen, [switch]$Help)

Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
# Started by a program that itself came from PowerShell 7, version 5.1 looks for its own commands in
# the modules of version 7 and does not find Get-FileHash. Programs started here inherit this order.
if ($PSVersionTable.PSVersion.Major -lt 6) { $env:PSModulePath = "$PSHOME\Modules;$env:PSModulePath" }

$Usage = @'
Usage: powershell -ExecutionPolicy Bypass -File tools\install.ps1 [OPTIONS]

Builds Hermes Wings and its page bundle, then installs them as "Hermes Wings".
Checks everything it needs first and changes nothing if something is missing.
Run it again to update, or to continue after an interruption.

Options:
  -Dest <folder>  Install into "<folder>\Hermes Wings"
                  (default folder: %LOCALAPPDATA%\Programs)
  -DryRun         Check this computer and print the plan; change nothing
  -KeepBuild      Keep target\install, so that the next update is faster
  -Open           Open the app at the end
  -NoOpen         Do not open the app (default)
  -Help           Show this help

Exit codes: 0 installed (or -DryRun found nothing missing), 1 failed, 2 wrong usage.
'@

function Say([string]$Text) { Write-Output "install: $Text" }
function Warn([string]$Text) { [Console]::Error.WriteLine($Text) }
# Ends the script through the `catch` at the bottom, which prints the text.
function Die([string]$Text) { throw [InvalidOperationException]$Text }

if ($Help) { Write-Output $Usage; exit 0 }
if ($args.Count -gt 0) { Warn "install: unknown option: $($args[0])"; Warn $Usage; exit 2 }
if ($PSBoundParameters.ContainsKey('Dest') -and [string]::IsNullOrWhiteSpace($Dest)) {
    Warn 'install: -Dest needs a folder'; exit 2
}

$NeededGB = 6  # an install used 3.5 GB at its peak
$AppName = 'Hermes Wings'
$Exe = 'hermes-wings.exe'
$Tools = $PSScriptRoot
$Root = Split-Path -Parent $Tools
$Build = Join-Path $Root 'target\install'
$HermesRepo = if ($env:WINGS_HERMES_REPO) { $env:WINGS_HERMES_REPO } else { 'https://github.com/NousResearch/hermes-agent.git' }

# --- Checks: collect everything that is missing, then stop once ---------------------------

$script:Missing = 0
function Add-Missing([string]$What, [string[]]$Commands = @()) {
    if ($script:Missing -eq 0) { Warn 'install: this computer is not ready yet. Missing:' }
    $script:Missing++
    Warn "`n$($script:Missing). $What"
    foreach ($command in $Commands) { Warn "     $command" }
}

function Find-Program([string]$Name, [string[]]$Folders = @()) {
    $found = Get-Command $Name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($found) { return $found.Source }
    foreach ($folder in $Folders) {
        $path = Join-Path $folder $Name
        if (Test-Path -LiteralPath $path -PathType Leaf) { return $path }
    }
    return ''
}

function Test-Git {
    # A terminal that was open during the installation of git does not know it yet.
    $script:Git = Find-Program 'git.exe' @("$env:ProgramFiles\Git\cmd", "$env:LOCALAPPDATA\Programs\Git\cmd")
    if (-not $script:Git) { Add-Missing 'Git:' @('winget install --id Git.Git -e --source winget') }
}

function Test-BuildTools {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    $compiler = ''
    if (Test-Path -LiteralPath $vswhere -PathType Leaf) {
        $compiler = & $vswhere -products * -latest -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    }
    $kits = Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows Kits\Installed Roots' -ErrorAction SilentlyContinue
    $sdk = $kits -and $kits.PSObject.Properties['KitsRoot10'] -and
        (Get-Item (Join-Path $kits.KitsRoot10 'bin\*\x64\fxc.exe') -ErrorAction SilentlyContinue)
    if (-not $compiler -or -not $sdk) {
        Add-Missing "Microsoft's C++ build tools with the Windows SDK (several GB; Windows asks for permission):" @(
            'winget install --id Microsoft.VisualStudio.2022.BuildTools -e --source winget --override "--passive --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"')
    }
}

function Test-Rust {
    $rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { "$env:USERPROFILE\.rustup" }
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { "$env:USERPROFILE\.cargo" }
    $script:RustBin = "$rustupHome\toolchains\$Rust-x86_64-pc-windows-msvc\bin"
    if ((Test-Path -LiteralPath "$RustBin\cargo.exe") -and (Test-Path -LiteralPath "$RustBin\rustc.exe")) { return }
    # A Rust that rustup does not manage. The rustup stand-ins would not work with a private CARGO_HOME.
    $rustc = Find-Program 'rustc.exe'
    $rustup = Find-Program 'rustup.exe' @("$cargoHome\bin")
    if ($rustc -and -not $rustup) {
        $script:RustBin = Split-Path -Parent $rustc
        $version = & $rustc -vV
        if (($version -contains "release: $Rust") -and ($version -contains 'host: x86_64-pc-windows-msvc') -and
            (Test-Path -LiteralPath "$RustBin\cargo.exe")) { return }
    }
    if ($rustup) {
        Add-Missing "Rust $Rust (exactly this version; your default Rust stays as it is):" @(
            "& `"$rustup`" toolchain install $Rust-x86_64-pc-windows-msvc --profile minimal")
    } else {
        Add-Missing "Rust $Rust (installs into your user folder, no administrator needed):" @(
            'curl.exe -sSfLo "$env:TEMP\rustup-init.exe" https://win.rustup.rs/x86_64'
            "& `"`$env:TEMP\rustup-init.exe`" -y --no-modify-path --profile minimal --default-toolchain $Rust-x86_64-pc-windows-msvc")
    }
}

function Test-WebView2 {
    $id = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
    foreach ($key in 'HKLM:\SOFTWARE\WOW6432Node', 'HKLM:\SOFTWARE', 'HKCU:\Software') {
        $entry = Get-ItemProperty "$key\Microsoft\EdgeUpdate\Clients\$id" -ErrorAction SilentlyContinue
        if ($entry -and $entry.PSObject.Properties['pv'] -and $entry.pv -and $entry.pv -ne '0.0.0.0') { return }
    }
    Add-Missing 'Microsoft Edge WebView2 Runtime (shows Settings and the other pages):' @(
        'winget install --id Microsoft.EdgeWebView2Runtime -e --source winget')
}

function Test-ReparsePoint([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return $false }
    try {
        $item = Get-Item -LiteralPath $Path -Force -ErrorAction Stop
        return [bool]($item.Attributes -band [IO.FileAttributes]::ReparsePoint)
    } catch { return $true }
}

function Get-FolderBytes([string]$Folder) {
    $sum = 0L
    $parent = Split-Path -Parent $Folder
    if ((Test-ReparsePoint $parent) -or (Test-ReparsePoint $Folder)) { return 0L }
    if (-not (Test-Path -LiteralPath $Folder -PathType Container)) { return 0L }
    $stack = New-Object System.Collections.Generic.Stack[string]
    $stack.Push($Folder)
    while ($stack.Count -gt 0) {
        $dir = $stack.Pop()
        try {
            $info = New-Object System.IO.DirectoryInfo $dir
            foreach ($file in $info.EnumerateFiles()) {
                if (-not ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                    $sum += $file.Length
                }
            }
            foreach ($sub in $info.EnumerateDirectories()) {
                if (-not ($sub.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                    $stack.Push($sub.FullName)
                }
            }
        } catch {}
    }
    return $sum
}

function Format-GB([long]$Bytes) {
    $tenths = [math]::Floor(($Bytes * 10.0) / 1GB)
    if ($tenths % 10 -eq 0) { return ([long]($tenths / 10)).ToString([Globalization.CultureInfo]::InvariantCulture) }
    return ($tenths / 10.0).ToString('0.0', [Globalization.CultureInfo]::InvariantCulture)
}

function Test-Disk {
    $free = if ($env:WINGS_TEST_FREE_GB) { [long]$env:WINGS_TEST_FREE_GB * 1GB } else {
        (New-Object System.IO.DriveInfo ([IO.Path]::GetPathRoot($Root))).AvailableFreeSpace
    }
    $needed = [long]$NeededGB * 1GB
    if ($free -ge $needed) { return }
    # What an earlier run already built on the same volume does not have to fit again.
    $reusable = if ($env:WINGS_TEST_FREE_GB -and $env:WINGS_TEST_REUSABLE_GB) { [long]$env:WINGS_TEST_REUSABLE_GB * 1GB } else {
        $sameRoot = [IO.Path]::GetPathRoot($Build).Equals([IO.Path]::GetPathRoot($Root), [StringComparison]::OrdinalIgnoreCase)
        if ($sameRoot) { Get-FolderBytes $Build } else { 0L }
    }
    $freeKb = [long][math]::Floor($free / 1KB)
    $reuseKb = [long][math]::Floor($reusable / 1KB)
    $needKb = [long][math]::Floor($needed / 1KB)
    if ($free + $reusable -lt $needed) {
        [Console]::Error.WriteLine("install: DISK_SPACE free_kb=$freeKb reusable_kb=$reuseKb needed_kb=$needKb path=$Root")
        $freeDisp = Format-GB $free
        if ($reusable -gt 0) {
            $reuseDisp = Format-GB $reusable
            Add-Missing "$NeededGB GB of free disk space for the build ($freeDisp GB free, $reuseDisp GB reusable at $Root)."
        } else {
            Add-Missing "$NeededGB GB of free disk space for the build ($freeDisp GB free at $Root)."
        }
    } elseif ($StageOnly -and $reusable -gt 0 -and $free -lt 1GB) {
        [Console]::Error.WriteLine('install: DISK_SPACE_CLEAR')
    }
}

function Test-Inside([string]$Path, [string]$Folder) {
    return "$Path\".StartsWith($Folder.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)
}

function Test-Place {
    foreach ($data in "$env:USERPROFILE\.hermes", "$env:LOCALAPPDATA\hermes", $env:HERMES_HOME) {
        if ($data -and [IO.Path]::IsPathRooted($data) -and (Test-Inside $Root ([IO.Path]::GetFullPath($data)))) {
            Add-Missing "A clone outside $data`: the build keeps away from your Hermes data. Clone this repository into another folder."
            return
        }
    }
}

function Select-Dest {
    if (-not $script:Dest) {
        if (-not $env:LOCALAPPDATA) { Die 'LOCALAPPDATA is not set.' }
        $script:Dest = "$env:LOCALAPPDATA\Programs"
    }
    if (-not [IO.Path]::IsPathRooted($script:Dest)) { $script:Dest = Join-Path (Get-Location).ProviderPath $script:Dest }
    $script:Dest = [IO.Path]::GetFullPath($script:Dest)
    if ($script:Dest.Length -gt 3) { $script:Dest = $script:Dest.TrimEnd('\') }
    if (Test-Inside $script:Dest $Build) { Die "-Dest must not be inside the build folder $Build." }
    $script:App = Join-Path $script:Dest $AppName
    if ((Test-Path -LiteralPath $App) -and -not (Test-Path -LiteralPath "$App\$Exe" -PathType Leaf)) {
        Die "$App exists, but holds no $Exe. It was not touched. Choose another folder with -Dest."
    }
}

# The process ids of the app that is installed at the destination.
function Get-Running {
    $path = "$App\$Exe"
    return @(Get-Process -Name ([IO.Path]::GetFileNameWithoutExtension($Exe)) -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -eq $path } | ForEach-Object { $_.Id })
}
function Stop-IfRunning([string]$Then) {
    $ids = @(Get-Running)
    if ($ids.Count) { Die "Hermes Wings is running (process $($ids -join ' ')). Quit it, then run this again. $Then" }
}

# --- Helpers for the part that writes ------------------------------------------------------

# `rd` removes links without following them, and read-only files and long paths as well.
function Remove-Tree([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    if (Test-Path -LiteralPath $Path -PathType Leaf) { Remove-Item -LiteralPath $Path -Force; return }
    $env:WINGS_REMOVE = "\\?\$Path"
    for ($try = 0; $try -lt 10; $try++) {
        cmd /d /v:on /c 'rd /s /q "!WINGS_REMOVE!" 2>nul'
        if (-not (Test-Path -LiteralPath $Path)) { return }
        Start-Sleep -Milliseconds 300  # a virus scanner can hold a new file for a moment
    }
    Die "cannot delete $Path. Is a file in it still open?"
}
function Move-Folder([string]$From, [string]$To) {
    for ($try = 0; ; $try++) {
        try { [IO.Directory]::Move($From, $To); return } catch { if ($try -ge 9) { throw } }
        Start-Sleep -Milliseconds 300
    }
}

function Step([int]$Number, [string]$Text) { Write-Output ''; Say "[$Number/5] $Text" }

# Runs a program with its output in a log; shows the end of the log if it fails.
function Invoke-Logged([string]$Name, [string]$Program, [string[]]$Arguments, [string]$Folder = $Root) {
    $log = "$Build\$Name.log"
    Say "output: $log" | Out-Host
    $writer = New-Object IO.StreamWriter($log, $false)
    $writer.AutoFlush = $true
    Push-Location -LiteralPath $Folder
    $encoding = [Console]::OutputEncoding
    # Windows PowerShell 5.1 turns every error line of a program into an error of its own.
    $ErrorActionPreference = 'Continue'
    try {
        [Console]::OutputEncoding = [Text.Encoding]::UTF8
        & $Program @Arguments 2>&1 | ForEach-Object {
            $writer.WriteLine($(if ($_ -is [Management.Automation.ErrorRecord]) { $_.Exception.Message } else { "$_" }))
        }
    } finally { [Console]::OutputEncoding = $encoding; $writer.Dispose(); Pop-Location }
    if ($LASTEXITCODE -ne 0) {
        $code = $LASTEXITCODE
        Get-Content -LiteralPath $log -Tail 40 | ForEach-Object { Warn $_ }
        Die "this step failed with exit code $code. Full output: $log"
    }
}

# Programs started here get private folders, so nothing lands in the user's own.
function Set-PrivateFolders {
    $folders = "$Build\home"
    $values = @{
        USERPROFILE = $folders; HOME = $folders; APPDATA = "$folders\roaming"; LOCALAPPDATA = "$folders\local"
        HERMES_HOME = "$folders\hermes"; TEMP = "$Build\tmp"; TMP = "$Build\tmp"; CARGO_HOME = "$Build\cargo"
        XDG_CONFIG_HOME = "$folders\config"; XDG_CACHE_HOME = "$folders\cache"
        XDG_DATA_HOME = "$folders\data"; XDG_STATE_HOME = "$folders\state"
        pnpm_config_store_dir = "$Build\pnpm-store"; pnpm_config_cache_dir = "$folders\cache\pnpm"
        pnpm_config_state_dir = "$folders\state\pnpm"; pnpm_config_ignore_scripts = 'true'; CI = 'true'
        GIT_TERMINAL_PROMPT = '0'; GCM_INTERACTIVE = 'never'
        HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION = '1'
    }
    foreach ($name in $values.Keys) {
        [Environment]::SetEnvironmentVariable($name, $values[$name], 'Process')
        if ($values[$name] -like "$Build\*") { [void][IO.Directory]::CreateDirectory($values[$name]) }
    }
    foreach ($name in 'GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE', 'GIT_OBJECT_DIRECTORY', 'GIT_NO_LAZY_FETCH',
        'NODE_OPTIONS', 'NODE_PATH', 'NODE_ENV', 'RUSTFLAGS', 'CARGO_TARGET_DIR', 'CARGO_BUILD_TARGET') {
        Remove-Item "Env:$name" -ErrorAction SilentlyContinue
    }
}

function Test-App([string]$Folder) {
    foreach ($file in (Join-Path 'dist-webapp' 'index.html'), 'fonts', $Exe) {
        if (-not (Test-Path -LiteralPath (Join-Path $Folder $file))) { Warn "install: $file is missing in $Folder"; return $false }
    }
    $exePath = Join-Path $Folder $Exe
    $timeoutMs = 120000
    $timeoutRaw = [Environment]::GetEnvironmentVariable('WINGS_TEST_STARTUP_TIMEOUT_MS', 'Process')
    $parsedTimeout = 0
    if ($timeoutRaw -and [int]::TryParse($timeoutRaw, [Globalization.NumberStyles]::Integer, [Globalization.CultureInfo]::InvariantCulture, [ref]$parsedTimeout) -and $parsedTimeout -gt 0) {
        $timeoutMs = $parsedTimeout
    }
    $utf8 = New-Object System.Text.UTF8Encoding($false)
    $psi = New-Object System.Diagnostics.ProcessStartInfo -Property @{
        FileName               = $exePath
        Arguments              = '--check-startup'
        WorkingDirectory       = $Build
        UseShellExecute        = $false
        CreateNoWindow         = $true
        RedirectStandardOutput = $true
        RedirectStandardError  = $true
        StandardOutputEncoding = $utf8
        StandardErrorEncoding  = $utf8
    }
    $process = New-Object System.Diagnostics.Process
    $process.StartInfo = $psi
    $started = $false
    try {
        $started = $process.Start()
        if (-not $started) { Warn "install: $exePath does not start"; return $false }
        $stdoutTask = $process.StandardOutput.ReadToEndAsync()
        $stderrTask = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit($timeoutMs)) {
            try { $process.Kill() } catch {}
            try { [void]$process.WaitForExit(5000) } catch {}
            try { [void]$stdoutTask.Wait(1000) } catch {}
            try { [void]$stderrTask.Wait(1000) } catch {}
            Warn 'install: the startup check took too long'
            return $false
        }
        $process.WaitForExit()
        $stdout = if ($stdoutTask.Wait(10000)) { $stdoutTask.GetAwaiter().GetResult() } else { '' }
        $stderr = if ($stderrTask.Wait(10000)) { $stderrTask.GetAwaiter().GetResult() } else { '' }
        $lineBreaks = "`r`n".ToCharArray()
        if (-not [string]::IsNullOrEmpty($stdout)) { [Console]::Out.WriteLine($stdout.TrimEnd($lineBreaks)) }
        if (-not [string]::IsNullOrEmpty($stderr)) { [Console]::Error.WriteLine($stderr.TrimEnd($lineBreaks)) }
        return $process.ExitCode -eq 0
    } catch {
        $reason = if ($null -ne $_.Exception.InnerException) { $_.Exception.InnerException.Message } else { $_.Exception.Message }
        if ($started) { Warn "install: $exePath startup check failed: $reason" } else { Warn "install: $exePath does not start: $reason" }
        return $false
    } finally {
        if ($started) {
            try { $process.StandardOutput.Dispose() } catch {}
            try { $process.StandardError.Dispose() } catch {}
        }
        $process.Dispose()
    }
}

# Puts the old app back, or removes a new one that had no predecessor.
function Restore-App {
    if (Test-Path -LiteralPath $Backup) {
        Remove-Tree $App
        Move-Folder $Backup $App
        Warn "install: the previous app is back at $App."
    } elseif (-not $script:HadApp) { Remove-Tree $App }
}

# Fetches the pinned address and checks its SHA-256.
function Get-Pinned($Entry, [string]$File) {
    if ($Entry.url -notlike 'https://*' -or $Entry.sha256 -notmatch '^[0-9a-f]{64}$') {
        Die 'the lock file of hermes-agent has no usable entry for Windows.'
    }
    if (-not (Test-Path -LiteralPath $File)) {
        $curl = Find-Program 'curl.exe' @("$env:SystemRoot\System32")
        & $curl --fail --silent --show-error --location --proto '=https' --retry 3 --connect-timeout 30 --output "$File.part" $Entry.url
        if ($LASTEXITCODE -ne 0) { Die "cannot download $($Entry.url)" }
        Move-Item -LiteralPath "$File.part" -Destination $File
    }
    $have = (Get-FileHash -LiteralPath $File -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($have -ne $Entry.sha256) {
        Remove-Item -LiteralPath $File
        Die "wrong checksum for $($Entry.url): expected $($Entry.sha256), got $have. The file was deleted and not used."
    }
}
# Windows' own tar; the one that comes with Git takes "C:" for the name of another computer.
function Expand-Tar([string]$File, [string]$Folder, [string[]]$More = @()) {
    [void][IO.Directory]::CreateDirectory($Folder)
    & "$env:SystemRoot\System32\tar.exe" -xf $File -C $Folder @More
    if ($LASTEXITCODE -ne 0) { Die "cannot unpack $File" }
}

# The patches of this version of Wings on top of the pinned pages, with the line ends they were made with.
function Get-Patches {
    $names = @(Get-ChildItem -LiteralPath "$Tools\webapp-patches" -Filter *.patch -ErrorAction SilentlyContinue | ForEach-Object { $_.Name })
    [Array]::Sort($names, [StringComparer]::Ordinal)
    foreach ($name in $names) {
        $bytes = [IO.File]::ReadAllText("$Tools\webapp-patches\$name").Replace("`r`n", "`n")
        [void][IO.Directory]::CreateDirectory("$Build\patches")
        [IO.File]::WriteAllText("$Build\patches\$name", $bytes)
        "$Build\patches\$name"
    }
}

# What tools/build-webapp.sh does, without needing bash.
function Build-Pages([string]$Pages, [string[]]$Patches) {
    Step 1 "downloading hermes-agent at $($Pin.Substring(0, 10)) (one commit, no sign-in)"
    $repo = "$Build\hermes-agent.git"
    # No sign-in, no question, none of the user's hooks, and files with the line ends of the commit.
    $quiet = @('-c', 'credential.helper=', '-c', "core.hooksPath=$Build\no-hooks", '-c', 'core.autocrlf=false', '-c', 'core.eol=lf', '-c', 'core.longpaths=true')
    $in = $quiet + @('-C', $repo)
    # What an earlier run left counts only if it belongs to this commit: an update can come in between.
    $done = "$Build\download.done"
    if (-not (Test-Path -LiteralPath $done) -or [IO.File]::ReadAllText($done) -ne $Pin) {
        foreach ($name in 'download.done', 'hermes-agent.git', 'node.zip', 'pnpm-exe.tgz', 'pnpm.tgz') { Remove-Tree "$Build\$name" }
        & $Git init --quiet --bare --template= $repo
        Invoke-Logged 'download' $Git ($in + @('fetch', '--depth', '1', '--no-tags', $HermesRepo, $Pin))
        [IO.File]::WriteAllText($done, $Pin)
    }
    $web = "$Build\web"
    Remove-Tree $web
    # A repository of its own: Tailwind reads the ignore rules of the repository around the pages,
    # and with those of this clone it picks up hundreds of stray class names from the dependencies.
    & $Git init --quiet --template= $web
    & $Git @in archive --output "$Build\source.tar" $Pin apps/desktop apps/shared package.json pnpm-lock.yaml `
        pnpm-workspace.yaml .npmrc pm/lock.json scripts/build
    if ($LASTEXITCODE -ne 0) { Die 'cannot read the sources of the pages.' }
    $work = "$web\w"
    Expand-Tar "$Build\source.tar" $work

    $packages = (Get-Content -LiteralPath "$work\pm\lock.json" -Raw | ConvertFrom-Json).packages
    Step 2 "downloading Node.js $($packages.node.version) and pnpm $($packages.pnpm.version) into the build folder"
    $node = "$Build\tools\node"
    $pnpm = "$Build\tools\pnpm"
    Remove-Tree "$Build\tools"
    Get-Pinned $packages.node.artifacts.'win32-x64' "$Build\node.zip"
    Get-Pinned $packages.pnpm.artifacts.'win32-x64'[0] "$Build\pnpm-exe.tgz"
    Get-Pinned $packages.pnpm.artifacts.'win32-x64'[1] "$Build\pnpm.tgz"
    Expand-Tar "$Build\node.zip" $node @('--strip-components', '1')
    Expand-Tar "$Build\pnpm-exe.tgz" $pnpm @('--strip-components', '1')
    Expand-Tar "$Build\pnpm.tgz" $pnpm @('--strip-components', '1', 'package/dist')

    Step 3 'building the pages (several minutes)'
    foreach ($patch in $Patches) {
        # From the top of the repository: in a folder below it `git apply` skips everything without an error.
        Invoke-Logged 'patch' $Git ($quiet + @('apply', '--whitespace=nowarn', '--directory=w', $patch)) $web
    }
    $path = $env:PATH
    $env:PATH = "$node;$pnpm;$path"
    try { Invoke-Logged 'pages' "$node\node.exe" @('apps/desktop/scripts/build-webapp.mjs') $work } finally { $env:PATH = $path }
    if (-not (Test-Path -LiteralPath "$work\apps\desktop\dist-webapp\index.html")) { Die 'the page build made no index.html.' }
    Get-ChildItem -LiteralPath $Build -Filter pages-* | ForEach-Object { Remove-Tree $_.FullName }
    Move-Folder "$work\apps\desktop\dist-webapp" $Pages
    # Only the finished pages are needed from here on.
    foreach ($name in 'download.done', 'web', 'hermes-agent.git', 'tools', 'pnpm-store', 'patches', 'source.tar', 'node.zip', 'pnpm-exe.tgz', 'pnpm.tgz') {
        Remove-Tree "$Build\$name"
    }
}

function Set-StartMenuEntry {
    $link = (New-Object -ComObject WScript.Shell).CreateShortcut("$MenuFolder\$AppName.lnk")
    $link.TargetPath = "$App\$Exe"
    $link.WorkingDirectory = $App
    $link.Description = $AppName
    $link.Save()
}

# --- The run -------------------------------------------------------------------------------

$Backup = $Staged = $App = ''
$HadApp = $true
$installing = $false
$lock = $null
$code = 1
try {
    if ([Environment]::OSVersion.Platform -ne 'Win32NT') { Die 'this installer is for Windows. For macOS and Linux see "Install" in README.md.' }
    if ([Environment]::OSVersion.Version.Build -lt 17763) { Die 'Hermes Wings needs Windows 11, or Windows 10 version 1809 or newer.' }
    $arch = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment').PROCESSOR_ARCHITECTURE
    if ($arch -ne 'AMD64') { Die "this installer is for x64 processors (this one is $arch)." }

    # Every version comes from the file that already owns it.
    $Pin = (Get-Content -LiteralPath "$Root\crates\wings-tokens\design-manifest.json" -Raw | ConvertFrom-Json).source.commit_full
    if ($Pin -notmatch '^[0-9a-f]{40}$') { Die "the pinned hermes-agent commit is not a full commit id: $Pin" }
    $workflow = Get-Content -LiteralPath "$Root\.github\workflows\ci.yml" -Raw
    if ($workflow -notmatch '(?m)^ *RUST_TOOLCHAIN: *"?([0-9.]+)"? *\r?$') { Die 'cannot read the Rust version from .github\workflows\ci.yml.' }
    $Rust = $Matches[1]

    Test-Git
    Test-BuildTools
    Test-Rust
    Test-WebView2
    Test-Disk
    Test-Place
    if ($StageOnly -and (-not $Dest -or (Test-Path -LiteralPath $Dest))) { Die '-StageOnly needs a fresh -Dest.' }
    Select-Dest
    if ($script:Missing) { Warn ''; Die 'nothing was changed. Get what is listed above, then run this again.' }
    $Backup = "$Dest\.$AppName.previous"
    $Staged = "$Dest\.$AppName.new"

    Say "Windows build $([Environment]::OSVersion.Version.Build), x64, Rust $Rust`: everything needed is there."
    Say "build folder: $Build"
    Say "installs to:  $App"
    Stop-IfRunning 'Nothing was changed.'
    if ($DryRun) {
        Say "plan: download hermes-agent $Pin and the Node.js and pnpm it pins, build the pages, build the app, install it."
        Say 'dry run: nothing was changed.'
        exit 0
    }

    # --- From here on files are written ----------------------------------------------------

    [void][IO.Directory]::CreateDirectory($Build)
    # Windows gives the lock back when this process ends, however it ends.
    try { $lock = [IO.File]::Open("$Build\lock", 'OpenOrCreate', 'ReadWrite', 'None') } catch {
        Die 'another install is already running in this folder. Wait for it.'
    }
    # Asked before the folders change. The variable exists for the tests of this script.
    $MenuFolder = if ($env:WINGS_START_MENU_DIR) { $env:WINGS_START_MENU_DIR } else { [Environment]::GetFolderPath('Programs') }
    Set-PrivateFolders

    # A run that was killed during the swap left the old app aside.
    if (Test-Path -LiteralPath $Backup) {
        Say "finishing an interrupted install in $Dest"
        if ((Test-Path -LiteralPath $App) -and (Test-App $App)) { Remove-Tree $Backup } else { Restore-App }
    }

    $patches = @(Get-Patches)
    $pages = "$Build\pages-$Pin"
    if ($patches.Count) {
        $sums = ($patches | ForEach-Object { (Get-FileHash -LiteralPath $_ -Algorithm SHA256).Hash }) -join ''
        $sha = [Security.Cryptography.SHA256]::Create()
        $pages += '-' + [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::ASCII.GetBytes($sums))).Replace('-', '').Substring(0, 16)
    }
    if (Test-Path -LiteralPath "$pages\index.html") {
        Step 1 "pages: already built for hermes-agent $($Pin.Substring(0, 10))"
    } else { Build-Pages $pages $patches }

    Step 4 'building the app (several minutes)'
    $env:PATH = "$RustBin;$env:PATH"
    $shell = (Get-Process -Id $PID).Path
    Invoke-Logged 'app' $shell @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "$Tools\win-build-wings.ps1",
        '-CargoTargetDir', "$Build\app", '-OutDir', "$Build\app-out", '-WebAppDir', $pages)

    Step 5 "installing to $App"
    [void][IO.Directory]::CreateDirectory($Dest)
    Remove-Tree $Staged
    Copy-Item -LiteralPath "$Build\app-out" -Destination $Staged -Recurse
    if (-not (Test-App $Staged)) { Die 'the new app did not pass its startup check. Nothing was replaced.' }
    if ($StageOnly) {
        Move-Folder $Staged $App
        Say "Staged: $App"
        $code = 0
        exit 0
    }
    Stop-IfRunning 'The finished build is kept, so that will be quick.'
    $script:HadApp = Test-Path -LiteralPath $App
    $installing = $true
    if ($HadApp) {
        try { Move-Folder $App $Backup } catch { Die "cannot move the old app aside. It is unchanged. $($_.Exception.Message)" }
    }
    Move-Folder $Staged $App
    if (-not (Test-App $App)) { Die 'the installed app did not pass its startup check.' }
    Set-StartMenuEntry
    $installing = $false
    $code = 0
    try { Remove-Tree $Backup } catch { Say "note: could not delete $Backup; you can delete it yourself." }
    if (-not $KeepBuild) {
        $lock.Dispose()
        try { Remove-Tree $Build } catch { Say "note: could not delete $Build; you can delete it yourself." }
        $target = Split-Path -Parent $Build
        if ((Test-Path -LiteralPath $target) -and -not (Get-ChildItem -LiteralPath $target -Force)) { Remove-Item -LiteralPath $target }
    }
    Write-Output ''
    Say "DONE: $App"
    if ($Open) { explorer.exe "$App\$Exe" } else { Say "open it from the Start menu: $AppName" }
} catch {
    Warn "install: ERROR: $($_.Exception.Message)"
} finally {
    if ($installing) { Restore-App }
    if ($lock) {
        if ($code -ne 0) { Remove-Tree $Staged }
        $lock.Dispose()
    }
    if ($code -ne 0 -and -not $DryRun) { Warn "install: FAILED (exit code $code). Run the same command again to continue." }
}
exit $code
