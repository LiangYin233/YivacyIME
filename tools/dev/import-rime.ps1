[CmdletBinding()]
param(
    [Parameter(Mandatory, Position = 0)]
    [ValidateSet('check', 'import')]
    [string]$Action,

    [Parameter(Mandatory, Position = 1)]
    [string]$InputPath,

    [Parameter(Mandatory)]
    [string]$ProfileId,

    [string]$OutputPack,
    [switch]$Strict,
    [switch]$AllowInvalid
)

$resolvedInput = (Resolve-Path -LiteralPath $InputPath).Path
$cargoVerb = if ($Action -eq 'check') { 'check' } else { 'import-rime' }
$cargoArgs = @(
    'run', '--offline', '--locked', '--package', 'yivacy-cli', '--',
    'dict', $cargoVerb, $resolvedInput, '--profile', $ProfileId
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
