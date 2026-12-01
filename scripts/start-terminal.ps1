# `lu` / `luuna`: runs the Rust terminal client (crates/luuna-tui) against the local
# development runtime. The fixed startup helper starts or reuses the runtime and hands
# the connection back through memory only (ADR 0011); the token reaches the client as
# an environment variable of this process and is never written or echoed. Works from a
# development checkout (target\debug\luuna-tui.exe from `cargo build --locked -p
# luuna-tui`; CARGO_TARGET_DIR is honoured) and from the packaged layout
# (scripts/package-windows.ps1), which places luuna-tui.exe beside the scripts folder.
# The client embeds its command table and the capability catalog; it needs no Node.
# `lu tickets|memory|prompts <verb>` for a component verb, and `lu prime`, run the native
# component commands of the same client (ADR 0066, 0076, 0078, 0086) without starting the runtime.
# -DataDirectory is accepted only by name: every positional word belongs to the
# client, so `luuna projects` never selects a data directory named "projects".
[CmdletBinding(PositionalBinding = $false)]
param([string]$DataDirectory, [Parameter(ValueFromRemainingArguments = $true)][string[]]$Arguments)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$development = Test-Path -LiteralPath (Join-Path $root 'Cargo.toml')
if ($development) {
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
    if (![System.IO.Path]::IsPathRooted($target)) { $target = Join-Path $root $target }
    $client = Join-Path $target 'debug\luuna-tui.exe'
    if (!(Test-Path -LiteralPath $client)) { throw 'The terminal client is not built. Run `cargo build --locked -p luuna-tui` at the Luuna checkout root.' }
} else {
    $client = Join-Path $root 'luuna-tui.exe'
    if (!(Test-Path -LiteralPath $client)) { throw 'The installed terminal client (luuna-tui.exe) is missing. Reinstall the complete Luuna distribution.' }
}
# The removed component names (ADR 0078) only print what replaced them.
$removedNames = @('luuna-atlas', 'luuna-beacon', 'luuna-missions', 'lbc', 'atlas', 'beacon', 'missions', 'lat', 'la', 'lms', 'lm', 'lb', 'mulch', 'seeds', 'canopy')
if ($Arguments.Count -gt 0 -and $removedNames -contains $Arguments[0]) {
    & $client @Arguments
    exit $LASTEXITCODE
}
# Component verbs (`lu tickets ready`, the agent hooks `lu tickets guard` and `lu memory hook`)
# and the local word `lu prime` (the agents' session-start hook, ADR 0086) are native in the
# client and need no runtime or credentials; the client says which they are.
if (($Arguments.Count -gt 1 -and $Arguments[0] -in @('tickets', 'ticket', 'memory', 'prompts', 'prompt')) -or ($Arguments.Count -ge 1 -and $Arguments[0] -eq 'prime')) {
    & $client --component-verb @Arguments
    if ($LASTEXITCODE -eq 0) {
        & $client @Arguments
        exit $LASTEXITCODE
    }
}
# The client's help names the command the developer types.
$env:LUUNA_CLI_NAME = 'lu'
# Help (`help`, `-h`, `<command> --help`) and catalog are local, credential-free
# operations and must not start a service. A `--help` after `--` is an argument.
$beforeSeparator = @($Arguments | ForEach-Object -Begin { $ended = $false } -Process { if ($_ -eq '--') { $ended = $true }; if (!$ended) { $_ } })
if ($Arguments.Count -gt 0 -and ($Arguments[0] -in @('help', '--help', '-h', 'catalog') -or $beforeSeparator -contains '--help' -or $beforeSeparator -contains '-h')) {
    & $client @Arguments
    exit $LASTEXITCODE
}
$connection = if ($DataDirectory) { & (Join-Path $PSScriptRoot 'ensure-windows-runtime.ps1') -DataDirectory $DataDirectory } else { & (Join-Path $PSScriptRoot 'ensure-windows-runtime.ps1') }
$saved = @{}
foreach ($name in @('LUUNA_URL', 'LUUNA_API_TOKEN')) { $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process') }
try {
    $env:LUUNA_URL = $connection.url
    $env:LUUNA_API_TOKEN = $connection.token
    & $client @Arguments
    exit $LASTEXITCODE
} finally {
    foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name], 'Process') }
    $connection = $null
}
