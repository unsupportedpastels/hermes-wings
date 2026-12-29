<#
.SYNOPSIS
Check the application manifest embedded in a Windows executable.
.PARAMETER Exe
Path to the staged Wings executable.
.PARAMETER Mt
Path to mt.exe. By default, use the Windows SDK or search PATH.
.PARAMETER Update
Add missing long-path and UTF-8 settings before checking the manifest.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Exe,
    [string]$Mt,
    [switch]$Update
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ([Environment]::OSVersion.Platform -ne [System.PlatformID]::Win32NT) {
    throw 'Checking the Windows manifest requires Windows.'
}
$path = (Get-Item -LiteralPath $Exe).FullName
if (!$Mt) {
    $kits = "${env:ProgramFiles(x86)}\Windows Kits\10\bin"
    $Mt = Get-ChildItem -Path "$kits\*\x64\mt.exe" -ErrorAction SilentlyContinue |
        Where-Object { $_.Directory.Parent.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
        Sort-Object { [version]$_.Directory.Parent.Name } -Descending |
        Select-Object -First 1 -ExpandProperty FullName
    if (!$Mt) { $Mt = (Get-Command mt.exe).Source }
}
$tmp = [IO.Path]::GetTempFileName()
try {
    & $Mt -nologo "-inputresource:$path;#1" "-out:$tmp"
    if ($LASTEXITCODE -ne 0) { throw "mt.exe failed with exit code $LASTEXITCODE" }
    [xml]$manifest = [IO.File]::ReadAllText($tmp)
    $ns = New-Object System.Xml.XmlNamespaceManager($manifest.NameTable)
    $ns.AddNamespace('a', 'urn:schemas-microsoft-com:asm.v1')
    $ns.AddNamespace('v', 'urn:schemas-microsoft-com:asm.v3')
    foreach ($year in '2016', '2019') {
        $ns.AddNamespace("ws$year", "http://schemas.microsoft.com/SMI/$year/WindowsSettings")
    }
    $expected = [ordered]@{
        'ws2016:dpiAwareness' = 'PerMonitorV2'
        'ws2016:longPathAware' = 'true'
        'ws2019:activeCodePage' = 'UTF-8'
    }
    $root = '/a:assembly/v:application/v:windowsSettings'
    if ($Update) {
        # GPUI already links resource #1. Add settings to it before checksums or signing;
        # linking another manifest would fail with CVT1100 (duplicate resource).
        $settings = $manifest.SelectSingleNode($root, $ns)
        if (!$settings) { throw "Missing windowsSettings in $path" }
        $changed = $false
        foreach ($key in 'ws2016:longPathAware', 'ws2019:activeCodePage') {
            if (!$settings.SelectSingleNode($key, $ns)) {
                $prefix, $name = $key.Split(':')
                $node = $manifest.CreateElement($name, $ns.LookupNamespace($prefix))
                $node.InnerText = $expected[$key]
                [void]$settings.AppendChild($node)
                $changed = $true
            }
        }
        if ($changed) {
            $manifest.Save($tmp)
            & $Mt -nologo -manifest $tmp "-outputresource:$path;#1"
            if ($LASTEXITCODE -ne 0) { throw "mt.exe failed to update $path" }
            & $Mt -nologo "-inputresource:$path;#1" "-out:$tmp"
            if ($LASTEXITCODE -ne 0) { throw "mt.exe failed to read back $path" }
            [xml]$manifest = [IO.File]::ReadAllText($tmp)
        }
    }
    foreach ($key in $expected.Keys) {
        $nodes = $manifest.SelectNodes("$root/$key", $ns)
        if ($nodes.Count -ne 1 -or $nodes[0].InnerText -cne $expected[$key]) {
            throw "Expected exactly one $key = $($expected[$key]) in $path"
        }
        Write-Host "$key = $($expected[$key])"
    }
} finally {
    Remove-Item -LiteralPath $tmp -Force
}
