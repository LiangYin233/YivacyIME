# Runs the real setup scripts with process, registry, CLI, and Shell operations mocked.
# No elevation, registration, process termination, or user-data deletion is performed.
$ErrorActionPreference = "Stop"
$buildRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot "../../build"))
$fixtureRoot = Join-Path $buildRoot ("setup tests " + [guid]::NewGuid().ToString("N"))
$null = [IO.Directory]::CreateDirectory($fixtureRoot)
$originalDataRoot = [Environment]::GetEnvironmentVariable("YIVACY_DATA_DIR")
foreach ($name in @("install.ps1", "uninstall.ps1")) {
    [IO.File]::Copy((Join-Path $PSScriptRoot $name), (Join-Path $fixtureRoot $name))
}
$extensionFixture = Join-Path $fixtureRoot "assets/extensions"
$null = [IO.Directory]::CreateDirectory($extensionFixture)
[IO.File]::WriteAllBytes((Join-Path $fixtureRoot "yivacyime.yvp"), [byte[]](1, 2, 3, 4))
[IO.File]::WriteAllText((Join-Path $fixtureRoot "config.default.json"), '{"protocol_version":1,"dictionary_ids":["import-yivacyime"]}')
[IO.File]::WriteAllText((Join-Path $extensionFixture "emoji.json"), '{"seeded":true}')

function Test-Path {
    param($Path, $LiteralPath, $PathType)
    $candidate = if ($LiteralPath) { $LiteralPath } else { $Path }
    if ($candidate -like "HKCU:*") { return [bool]$global:SetupTestState.RegisteredDll }
    if ($global:SetupTestState.MissingCli -and $candidate -like "*yivacy.exe") { return $false }
    if ($global:SetupTestState.MissingDll -and $candidate -like "*yivacy_tsf.dll") { return $false }
    if ($env:YIVACY_DATA_DIR) {
        $dataRoot = [IO.Path]::GetFullPath($env:YIVACY_DATA_DIR)
        if ($candidate.StartsWith($dataRoot, [StringComparison]::OrdinalIgnoreCase)) {
            return Microsoft.PowerShell.Management\Test-Path -LiteralPath $candidate -PathType $PathType
        }
    }
    return $true
}

function Get-ItemProperty {
    param($Path, $ErrorAction)
    return @{ '(default)' = $global:SetupTestState.RegisteredDll }
}

function Get-Process { param($Name, $ErrorAction) }
function Stop-Process { param($InputObject, [switch]$Force, $ErrorAction) if ($InputObject) { throw "Unexpected process termination" } }
function Start-Sleep { param($Milliseconds) }

function Remove-Item {
    param($LiteralPath, [switch]$Recurse, [switch]$Force)
    $expected = Join-Path $env:LOCALAPPDATA "YivacyIME"
    if ($LiteralPath -ne $expected) { throw "Unexpected deletion: $LiteralPath" }
    $global:SetupTestState.DeletedData = $true
}

function Start-Process {
    param($FilePath, $Verb, $ArgumentList, $WorkingDirectory, $WindowStyle, [switch]$PassThru, [switch]$Wait)
    if ($Verb -eq "RunAs") {
        if (-not $Wait -or -not $PassThru -or $WindowStyle -ne "Hidden") { throw "Elevation must wait for the child result" }
        if ($WorkingDirectory -ne $fixtureRoot) { throw "Wrong setup directory" }
        $expectedScript = '"' + (Join-Path $fixtureRoot $global:SetupTestState.Script) + '"'
        if ($ArgumentList -notcontains $expectedScript -or $ArgumentList -notcontains "-NoPause") { throw "Wrong elevation arguments: $($ArgumentList -join ' | '); expected script $expectedScript" }
        if ($global:SetupTestState.Script -eq "install.ps1") {
            $expectedStage = if ($global:SetupTestState.Params.Unregister) { "-Unregister" } else { "-RegisterOnly" }
            if ($ArgumentList -notcontains $expectedStage) { throw "Wrong elevated setup stage" }
        } elseif ($global:SetupTestState.Params.PurgeData -and $ArgumentList -notcontains "-PurgeData") {
            throw "PurgeData was not forwarded"
        }
        $global:SetupTestState.ElevationCount++
        if ($global:SetupTestState.Cancel) { throw [ComponentModel.Win32Exception]::new(1223) }
        if ($global:SetupTestState.ChildExit -eq 0 -and -not $global:SetupTestState.WrongUser) {
            $global:SetupTestState.RegisteredDll = Join-Path $fixtureRoot "yivacy_tsf.dll"
        }
        return [pscustomobject]@{ ExitCode = $global:SetupTestState.ChildExit }
    }
    if ($FilePath -notlike "*ctfmon.exe" -or $WindowStyle -ne "Hidden") { throw "Unexpected process launch: $FilePath" }
    $global:SetupTestState.HostRestarted = $true
}

function New-Object {
    param($TypeName, $ArgumentList, $ComObject)
    if ($TypeName -eq "Security.Principal.WindowsPrincipal") {
        $principal = [pscustomobject]@{}
        $principal | Add-Member ScriptMethod IsInRole { param($Role) return $global:SetupTestState.Elevated }
        return $principal
    }
    if ($ComObject -ne "Shell.Application") { throw "Unexpected object: $TypeName $ComObject" }
    $application = [pscustomobject]@{}
    $application | Add-Member ScriptMethod ShellExecute {
        param($Executable, $Arguments, $Directory, $Verb, $Show)
        $expected = '-NoProfile -ExecutionPolicy Bypass -File "' + (Join-Path $fixtureRoot "install.ps1") + '" -ActivateOnly -NoPause'
        if ($Arguments -ne $expected -or $Directory -ne $fixtureRoot -or $Verb -ne "open" -or $Show -ne 1) {
            throw "Wrong Explorer activation arguments"
        }
        $global:SetupTestState.ShellCount++
    }
    $global:SetupTestDesktop = [pscustomobject]@{ Document = [pscustomobject]@{ Application = $application } }
    $global:SetupTestWindows = [pscustomobject]@{}
    $global:SetupTestWindows | Add-Member ScriptMethod FindWindowSW {
        param($Location, $Root, $Class, $WindowHandle, $Options)
        if ($Class -ne 8 -or $Options -ne 1) { throw "Expected the desktop dispatch interface" }
        if ($global:SetupTestState.MissingDesktop) { return $null }
        return $global:SetupTestDesktop
    }
    $shell = [pscustomobject]@{}
    $shell | Add-Member ScriptMethod Windows { return $global:SetupTestWindows }
    return $shell
}

$fakeCli = {
    param($Domain, $Operation, $Dll)
    if ($Domain -eq "tsf") {
        $global:SetupTestState.CliCalls.Add($Operation)
    } else {
        throw "Unexpected CLI command: $Domain $Operation"
    }
    $global:LASTEXITCODE = 0
    if ($global:SetupTestState.FailOperation -eq $Operation) {
        $global:LASTEXITCODE = 9
        return
    }
    if ($Operation -eq "register") { $global:SetupTestState.RegisteredDll = $Dll }
    if ($Operation -eq "unregister") { $global:SetupTestState.RegisteredDll = $null }
}
$cliFunctionPath = "Function:\" + (Join-Path $fixtureRoot "yivacy.exe")
Set-Item -Path $cliFunctionPath -Value $fakeCli

$cases = @(
    @{ Name = "normal install seeds resources, then activates"; Elevated = $false; Cli = "activate"; Elevations = 1; Restart = $true },
    @{ Name = "resource seed failure prevents activation"; Elevated = $true; FailSeed = $true; Cli = "unregister,register"; Exit = 4; Elevations = 0 },
    @{ Name = "registration child failure propagates"; Elevated = $false; ChildExit = 9; Exit = 9; Elevations = 1 },
    @{ Name = "install UAC cancellation fails"; Elevated = $false; Cancel = $true; Exit = 1223; Elevations = 1 },
    @{ Name = "other-user registration cannot activate"; Elevated = $false; WrongUser = $true; Exit = 4; Elevations = 1 },
    @{ Name = "registration helper does not activate"; Params = @{ RegisterOnly = $true }; Cli = "unregister,register" },
    @{ Name = "administrator launch delegates activation"; Cli = "unregister,register"; Shells = 1 },
    @{ Name = "missing Explorer reports failure"; MissingDesktop = $true; Cli = "unregister,register"; Error = "*desktop is unavailable*" },
    @{ Name = "activation-only seeds resources"; Elevated = $false; Registered = $true; Params = @{ ActivateOnly = $true }; Cli = "activate"; Restart = $true },
    @{ Name = "elevated activation is rejected"; Params = @{ ActivateOnly = $true }; Exit = 4 },
    @{ Name = "activation failure propagates"; Elevated = $false; Registered = $true; Params = @{ ActivateOnly = $true }; FailOperation = "activate"; Cli = "activate"; Exit = 9; Restart = $true },
    @{ Name = "seed-only restores data without registration"; Params = @{ SeedDataOnly = $true }; Cli = "" },
    @{ Name = "failed cleanup prevents registration"; FailOperation = "unregister"; Cli = "unregister"; Exit = 9 },
    @{ Name = "register failure prevents activation"; FailOperation = "register"; Cli = "unregister,register"; Exit = 9 },
    @{ Name = "incomplete package is rejected"; MissingDll = $true; Exit = 2 },
    @{ Name = "install unregister succeeds"; Params = @{ Unregister = $true }; Cli = "unregister" },
    @{ Name = "install unregister failure propagates"; Params = @{ Unregister = $true }; FailOperation = "unregister"; Cli = "unregister"; Exit = 9 },
    @{ Name = "install unregister requires CLI"; Params = @{ Unregister = $true }; MissingCli = $true; Exit = 2 },
    @{ Name = "conflicting stages are rejected"; Params = @{ Unregister = $true; ActivateOnly = $true }; ErrorId = "AmbiguousParameterSet*" },
    @{ Name = "normal uninstall waits for success"; Script = "uninstall.ps1"; Elevated = $false; Elevations = 1 },
    @{ Name = "uninstall child failure propagates"; Script = "uninstall.ps1"; Elevated = $false; ChildExit = 9; Exit = 9; Elevations = 1 },
    @{ Name = "uninstall UAC cancellation fails"; Script = "uninstall.ps1"; Elevated = $false; Cancel = $true; Exit = 1223; Elevations = 1 },
    @{ Name = "uninstall preserves user data"; Script = "uninstall.ps1"; Cli = "unregister"; Restart = $true },
    @{ Name = "purge follows successful unregistration"; Script = "uninstall.ps1"; Params = @{ PurgeData = $true }; Cli = "unregister"; Restart = $true; Deleted = $true },
    @{ Name = "purge is forwarded during elevation"; Script = "uninstall.ps1"; Elevated = $false; Params = @{ PurgeData = $true }; Elevations = 1 },
    @{ Name = "failed unregistration preserves data"; Script = "uninstall.ps1"; Params = @{ PurgeData = $true }; FailOperation = "unregister"; Cli = "unregister"; Exit = 9 },
    @{ Name = "missing uninstall CLI reports failure"; Script = "uninstall.ps1"; MissingCli = $true; Exit = 2 }
)

try {
    foreach ($case in $cases) {
        $global:SetupTestState = @{
            Script = "install.ps1"; Params = @{}; Elevated = $true; RegisteredDll = $null
            ChildExit = 0; ElevationCount = 0; ShellCount = 0; HostRestarted = $false; DeletedData = $false
            CliCalls = [Collections.Generic.List[string]]::new()
        }
        foreach ($key in $case.Keys) { $global:SetupTestState[$key] = $case[$key] }
        if ($case.Registered) { $global:SetupTestState.RegisteredDll = Join-Path $fixtureRoot "yivacy_tsf.dll" }
        $dataRoot = Join-Path $fixtureRoot ("user-data-" + [guid]::NewGuid().ToString("N"))
        if ($case.FailSeed) { [IO.File]::WriteAllText($dataRoot, "not a directory") }
        $env:YIVACY_DATA_DIR = $dataRoot
        $parameters = $global:SetupTestState.Params
        $caught = $null
        $caughtId = $null
        $global:LASTEXITCODE = -1
        try { $null = & (Join-Path $fixtureRoot $global:SetupTestState.Script) @parameters -NoPause } catch { $caught = $_.Exception.Message; $caughtId = $_.FullyQualifiedErrorId }
        if ($case.ErrorId) {
            if ($caughtId -notlike $case.ErrorId) { throw "$($case.Name): unexpected error ID: $caughtId" }
        } elseif ($case.Error) {
            if ($caught -notlike $case.Error) { throw "$($case.Name): unexpected error: $caught" }
        } elseif ($caught -or $LASTEXITCODE -ne [int]$case.Exit) {
            throw "$($case.Name): exit=$LASTEXITCODE, error=$caught"
        }
        if (($global:SetupTestState.CliCalls -join ',') -ne [string]$case.Cli) { throw "$($case.Name): unexpected CLI calls" }
        if ($global:SetupTestState.ElevationCount -ne [int]$case.Elevations -or $global:SetupTestState.ShellCount -ne [int]$case.Shells) { throw "$($case.Name): unexpected process handoff" }
        if ($global:SetupTestState.HostRestarted -ne [bool]$case.Restart -or $global:SetupTestState.DeletedData -ne [bool]$case.Deleted) { throw "$($case.Name): unexpected restart or data deletion" }
        Write-Output "PASS: $($case.Name)"
    }

    $env:YIVACY_DATA_DIR = Join-Path $fixtureRoot "seed-contract-data"
    $seedRoot = $env:YIVACY_DATA_DIR
    $seedScript = Join-Path $fixtureRoot "install.ps1"
    $null = & $seedScript -SeedDataOnly -NoPause
    $seedPack = Join-Path $seedRoot "dictionaries/import-yivacyime/pack.yvp"
    $seedEmoji = Join-Path $seedRoot "extensions/emoji.json"
    $seedConfig = Join-Path $seedRoot "config.json"
    if (([IO.File]::ReadAllBytes($seedPack) -join ',') -ne '1,2,3,4') { throw "Initial seed did not install the packaged YVP" }
    if ((Get-Content -LiteralPath $seedConfig -Raw | ConvertFrom-Json).dictionary_ids -notcontains "import-yivacyime") { throw "Initial seed did not enable the preset dictionary" }
    [IO.File]::WriteAllText($seedPack, "local dictionary")
    [IO.File]::WriteAllText($seedEmoji, "keep emoji")
    [IO.File]::WriteAllText($seedConfig, "keep config")
    $null = & $seedScript -SeedDataOnly -NoPause
    if (([IO.File]::ReadAllBytes($seedPack) -join ',') -ne '1,2,3,4') { throw "Repeated seed did not replace the YVP" }
    if ([IO.File]::ReadAllText($seedEmoji) -cne "keep emoji") { throw "Repeated seed changed the emoji override" }
    if ([IO.File]::ReadAllText($seedConfig) -cne "keep config") { throw "Repeated seed changed the existing config" }
    Write-Output "PASS: repeated seed replaces YVP and preserves existing emoji and config"
    Write-Output ("{0} setup checks passed on PowerShell {1}" -f $cases.Count, $PSVersionTable.PSVersion)
} finally {
    Microsoft.PowerShell.Management\Remove-Item -LiteralPath $cliFunctionPath
    if ($null -eq $originalDataRoot) {
        Microsoft.PowerShell.Management\Remove-Item Env:YIVACY_DATA_DIR -ErrorAction SilentlyContinue
    } else {
        $env:YIVACY_DATA_DIR = $originalDataRoot
    }
    $resolvedFixture = [IO.Path]::GetFullPath($fixtureRoot)
    if (-not $resolvedFixture.StartsWith($buildRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Unexpected fixture cleanup path: $resolvedFixture"
    }
    Microsoft.PowerShell.Management\Remove-Item -LiteralPath $resolvedFixture -Recurse -Force
}
