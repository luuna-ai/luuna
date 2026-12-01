[CmdletBinding()]
param(
    [string]$InstallDirectory
)

# Missions, Atlas and Beacon are native in the Luuna terminal client (ADR 0066):
# every component command is a launcher for `luuna <component>`. No Bun and no
# sibling component checkouts are needed.
$ErrorActionPreference = 'Stop'
if (!$InstallDirectory) { $InstallDirectory = Join-Path $env:LOCALAPPDATA 'Luuna\bin' }

New-Item -ItemType Directory -Force -Path $InstallDirectory | Out-Null
$launcher = (Join-Path $PSScriptRoot 'start-terminal.ps1').Replace('"', '""')
$launchers = @{
    'luuna.cmd' = "@echo off`r`npowershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$launcher`" %*`r`n"
    'lu.cmd' = "@echo off`r`n`"%~dp0luuna.cmd`" %*`r`n"
    # The component program names installed agent hooks and agent notes call (ADR 0078).
    'luuna-atlas.cmd' = "@echo off`r`n`"%~dp0luuna.cmd`" luuna-atlas %*`r`n"
    'luuna-beacon.cmd' = "@echo off`r`n`"%~dp0luuna.cmd`" luuna-beacon %*`r`n"
    'luuna-missions.cmd' = "@echo off`r`n`"%~dp0luuna.cmd`" luuna-missions %*`r`n"
    'lbc.cmd' = "@echo off`r`n`"%~dp0luuna.cmd`" luuna-beacon %*`r`n"
}
# Short aliases removed in ADR 0078; an earlier install's copies are taken away.
foreach ($old in @('lat.cmd', 'lms.cmd')) {
    Remove-Item -LiteralPath (Join-Path $InstallDirectory $old) -ErrorAction SilentlyContinue
}
foreach ($name in $launchers.Keys) {
    Set-Content -LiteralPath (Join-Path $InstallDirectory $name) -Value $launchers[$name] -Encoding Ascii
}

$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$pathEntries = @($userPath -split ';' | Where-Object { $_ })
if ($pathEntries -notcontains $InstallDirectory) {
    [Environment]::SetEnvironmentVariable('Path', (@($pathEntries) + $InstallDirectory) -join ';', 'User')
}
if (($env:Path -split ';') -notcontains $InstallDirectory) { $env:Path = "$InstallDirectory;$env:Path" }

Write-Output "Installed Luuna CLI launchers to $InstallDirectory"
Write-Output 'Commands: luuna, lu (and luuna-missions, luuna-atlas, luuna-beacon, lbc for agent hooks)'
Write-Output 'Open a new terminal to use the updated user PATH.'
