<#
.SYNOPSIS
    Checks a Rime dictionary or compiles it into a Yivacy YVP pack.

.DESCRIPTION
    A thin wrapper over the yivacy-cli dict commands. It changes into the
    repository root before invoking cargo, so --offline and --locked always
    resolve against the workspace manifest.

    check requires -Strict for Rime input, whether a file or a directory.
    Without it the underlying call is a three-argument "dict check <file>",
    which the CLI routes to the JSONL reader, and a YAML file fails with
    "dictionary input is malformed (4005)". With -Strict, any diagnostic at all,
    warnings included, fails the check.

    import refuses to write a pack when the report contains any diagnostic,
    warnings included. -AllowInvalid writes the rows that parsed; entries whose
    rows failed are left out of the pack.

    Both actions write a sidecar beside the pack with the extension replaced,
    so build\luna.yvp gets build\luna.manifest.json.

.PARAMETER Action
    check or import.

.PARAMETER InputPath
    A single dictionary file, or a directory scanned for .yaml and .yml files.
    Directory input does not recurse. The path is resolved before the shell
    changes to the repository root, so a relative path is relative to your
    current directory.

.PARAMETER OutputPack
    Destination pack path for import, resolved the same way as InputPath.
    Ignored by check.

.PARAMETER Strict
    Passes --strict to dict check. Required for Rime input.

.PARAMETER AllowInvalid
    Passes --allow-invalid to dict import-rime, writing the rows that parsed.

.EXAMPLE
    .\tools\dev\import-rime.ps1 check build\my-dictionary.dict.yaml -Strict

.EXAMPLE
    .\tools\dev\import-rime.ps1 import build\my-dictionary.dict.yaml -OutputPack build\my-dictionary.yvp
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory, Position = 0)]
    [ValidateSet('check', 'import')]
    [string]$Action,

    [Parameter(Mandatory, Position = 1)]
    [string]$InputPath,

    [string]$OutputPack,
    [switch]$Strict,
    [switch]$AllowInvalid
)

$resolvedInput = (Resolve-Path -LiteralPath $InputPath).Path
$cargoVerb = if ($Action -eq 'check') { 'check' } else { 'import-rime' }
$cargoArgs = @(
    'run', '--offline', '--locked', '--package', 'yivacy-cli', '--',
    'dict', $cargoVerb, $resolvedInput
)

if ($Action -eq 'check') {
    if ($Strict) {
        $cargoArgs += '--strict'
    }
} else {
    if ([string]::IsNullOrWhiteSpace($OutputPack)) {
        throw 'OutputPack is required when Action is import.'
    }
    $resolvedOutput = [IO.Path]::GetFullPath($OutputPack)
    $cargoArgs += @('--out', $resolvedOutput)
    if ($AllowInvalid) {
        $cargoArgs += '--allow-invalid'
    }
}

$repositoryRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
Push-Location -LiteralPath $repositoryRoot
try {
    & cargo @cargoArgs
    $cargoExitCode = $LASTEXITCODE
} finally {
    Pop-Location
}

exit $cargoExitCode
