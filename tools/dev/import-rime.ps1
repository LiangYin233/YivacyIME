<#
.SYNOPSIS
    Checks Rime dictionary sources or compiles them into one dictionary image.

.DESCRIPTION
    A thin wrapper over the yivacy-cli `dict` commands. It changes into the
    repository root before invoking cargo, so --offline and --locked always
    resolve against the workspace manifest.

    check validates one file or a directory without writing anything. With
    -Strict, any diagnostic at all, warnings included, fails the check.

    build merges every top-level *.dict.yaml in the source directory and writes
    dictionary.bin plus manifest.json into the output directory. Any error
    diagnostic fails the build and leaves the previous output in place.

.PARAMETER Action
    check or build.

.PARAMETER Source
    A single dictionary file, or a directory scanned for *.dict.yaml files.
    Directory input does not recurse. The path is resolved before the shell
    changes to the repository root, so a relative path is relative to your
    current directory.

.PARAMETER Out
    Destination directory for build; it receives dictionary.bin and
    manifest.json. Ignored by check.

.PARAMETER Strict
    Passes --strict to dict check, treating warnings as errors.

.EXAMPLE
    .\tools\dev\import-rime.ps1 check build\my-dictionary.dict.yaml -Strict

.EXAMPLE
    .\tools\dev\import-rime.ps1 build build\sources -Out build\dictionary
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory, Position = 0)]
    [ValidateSet('check', 'build')]
    [string]$Action,

    [Parameter(Mandatory, Position = 1)]
    [string]$Source,

    [string]$Out,
    [switch]$Strict
)

$resolvedSource = (Resolve-Path -LiteralPath $Source).Path

if ($Action -eq 'check') {
    $cargoArgs = @(
        'run', '--offline', '--locked', '--package', 'yivacy-cli', '--',
        'dict', 'check', $resolvedSource
    )
    if ($Strict) {
        $cargoArgs += '--strict'
    }
} else {
    if ([string]::IsNullOrWhiteSpace($Out)) {
        throw 'Out is required when Action is build.'
    }
    $resolvedOut = [IO.Path]::GetFullPath($Out)
    $cargoArgs = @(
        'run', '--offline', '--locked', '--package', 'yivacy-cli', '--',
        'dict', 'build', '--source', $resolvedSource, '--out', $resolvedOut
    )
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
