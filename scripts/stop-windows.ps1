# Explicit authenticated stop; never force-terminate an unrelated process.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'windows-common.ps1')
$paths = Get-LuunaWindowsPaths
Import-Module (Join-Path $PSHOME 'Modules\Microsoft.PowerShell.Security\Microsoft.PowerShell.Security.psd1') -ErrorAction Stop
$file = Join-Path $paths.Credentials 'connection.json'
$connection = Get-Content -LiteralPath $file -Raw | ConvertFrom-Json
if ($connection.runtime_url -ne 'http://127.0.0.1:4242') { throw 'Unexpected runtime endpoint in local connection metadata.' }
$secret = ConvertTo-SecureString $connection.encrypted_token
$pointer = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($secret)
try {
    $headers = @{ Authorization = 'Bearer ' + [Runtime.InteropServices.Marshal]::PtrToStringBSTR($pointer) }
    $reply = Invoke-RestMethod -Method Post -Uri ($connection.runtime_url + '/api/v1/shutdown') -Headers $headers -MaximumRedirection 0 -TimeoutSec 15
    if ($reply.status -ne 'shutting_down') { throw 'The runtime did not accept shutdown.' }
    $process = Get-Process -Id $connection.runtime_pid -ErrorAction SilentlyContinue
    if ($process) {
        if ($process.Path -ne $connection.runtime_path) { throw 'Runtime process identity changed; no process was terminated.' }
        # An orderly stop lets implementing writers finish first (luuna-6adb), for up to
        # LUUNA_WRITER_DRAIN_SECONDS (600 by default). Allow 15 seconds, extended while health
        # lists writers it waits for, up to that bound plus 30 seconds.
        $drain = 600
        if ($env:LUUNA_WRITER_DRAIN_SECONDS -match '^\d{1,9}$') { $drain = [int]$env:LUUNA_WRITER_DRAIN_SECONDS }
        $deadline = [DateTime]::UtcNow.AddSeconds(15)
        $longest = [DateTime]::UtcNow.AddSeconds([Math]::Max(15, $drain + 30))
        $told = $false
        while (!$process.WaitForExit(1000)) {
            $waiting = 0
            try {
                $health = Invoke-RestMethod -Method Get -Uri ($connection.runtime_url + '/api/v1/health') -MaximumRedirection 0 -TimeoutSec 2
                if ($health.waiting_for_writers) { $waiting = @($health.waiting_for_writers).Count }
            } catch { $waiting = 0 }
            $now = [DateTime]::UtcNow
            if ($waiting -gt 0) {
                if (!$told) { Write-Output ('Letting {0} implementing workflow(s) finish their attempt before the runtime stops.' -f $waiting); $told = $true }
                $extended = $now.AddSeconds(15)
                if ($extended -gt $longest) { $extended = $longest }
                if ($extended -gt $deadline) { $deadline = $extended }
            }
            if ($now -ge $deadline) { throw 'Runtime has not exited in time; no force termination was attempted.' }
        }
    }
    Write-Output 'Luuna runtime stopped cleanly. Work and evidence are preserved; the client may stay open.'
} finally {
    $headers = $null
    [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($pointer)
    $secret.Dispose()
}
