param(
    [Parameter(Mandatory = $true)]
    [string]$ServerPath,
    [Parameter(Mandatory = $true)]
    [string]$ReportDirectory,
    [string]$Label = "server",
    [int]$RunCount = 3,
    [int]$SampleWindowMilliseconds = 10000,
    [int]$SampleIntervalMilliseconds = 100,
    [int]$StartupTimeoutSeconds = 60,
    [int]$ExpectedDictionarySize = 1066734
)

$ErrorActionPreference = "Stop"
if ($RunCount -lt 1) { throw "RunCount must be at least 1" }
if ($SampleWindowMilliseconds -lt 1 -or $SampleIntervalMilliseconds -lt 1) {
    throw "Sampling window and interval must be positive"
}
if ($SampleIntervalMilliseconds -gt $SampleWindowMilliseconds) {
    throw "Sample interval cannot exceed the sampling window"
}

$repositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot "../..")).Path
$resolvedServerPath = (Resolve-Path $ServerPath).Path
$serverDirectory = Split-Path -Parent $resolvedServerPath
$packPath = Join-Path $serverDirectory "yivacyime.yvp"
if (-not (Test-Path -LiteralPath $packPath -PathType Leaf)) {
    throw "The default dictionary pack must be beside the server: $packPath"
}
$resolvedReportDirectory = [System.IO.Path]::GetFullPath($ReportDirectory)
if (Test-Path -LiteralPath $resolvedReportDirectory) {
    throw "Report directory already exists: $resolvedReportDirectory"
}
New-Item -ItemType Directory -Path $resolvedReportDirectory | Out-Null

. (Join-Path $PSScriptRoot "server-memory-common.ps1")

function Connect-EnginePipe {
    param([string]$PipeLeaf)
    return [System.IO.Pipes.NamedPipeClientStream]::new(
        ".",
        $PipeLeaf,
        [System.IO.Pipes.PipeDirection]::InOut,
        [System.IO.Pipes.PipeOptions]::None
    )
}

function Invoke-EngineHandshake {
    param([string]$PipeLeaf, [string]$ClientId, [hashtable]$Request)
    $pipe = Connect-EnginePipe -PipeLeaf $PipeLeaf
    try {
        $pipe.Connect(5000)
        Send-EngineFrame -Stream $pipe -Message @{ kind = "hello"; payload = @{ client_id = $ClientId } }
        $hello = Receive-EngineFrame -Stream $pipe
        if ($hello.kind -ne "hello") { throw "Expected hello response, received $($hello.kind)" }
        Send-EngineFrame -Stream $pipe -Message $Request
        return Receive-EngineFrame -Stream $pipe
    }
    finally {
        $pipe.Dispose()
    }
}

function Wait-EngineReady {
    param(
        [System.Diagnostics.Process]$Process,
        [string]$PipeLeaf,
        [string]$ClientId,
        [int]$TimeoutSeconds
    )
    $deadline = [DateTimeOffset]::UtcNow.AddSeconds($TimeoutSeconds)
    while ([DateTimeOffset]::UtcNow -lt $deadline) {
        $Process.Refresh()
        if ($Process.HasExited) { throw "Server exited before ready with code $($Process.ExitCode)" }
        $pipe = Connect-EnginePipe -PipeLeaf $PipeLeaf
        try {
            $pipe.Connect(250)
        }
        catch {
            $pipe.Dispose()
            Start-Sleep -Milliseconds 100
            continue
        }
        try {
            Send-EngineFrame -Stream $pipe -Message @{ kind = "hello"; payload = @{ client_id = $ClientId } }
            $hello = Receive-EngineFrame -Stream $pipe
            if ($hello.kind -ne "hello") { throw "Expected hello response, received $($hello.kind)" }
            Send-EngineFrame -Stream $pipe -Message @{ kind = "status" }
            $response = Receive-EngineFrame -Stream $pipe
            if ($response.kind -ne "status") { throw "Expected status response, received $($response.kind)" }
            return $response.payload.status
        }
        finally {
            $pipe.Dispose()
        }
    }
    throw "Server did not become ready within $TimeoutSeconds seconds"
}

function Get-ConfigInfo {
    param([string]$DataDirectory, [string]$RunDirectory)
    $configPath = Join-Path $DataDirectory "config.json"
    if (-not (Test-Path -LiteralPath $configPath -PathType Leaf)) {
        throw "Server did not create its runtime config at $configPath"
    }
    $config = Get-Content -LiteralPath $configPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($config.default_dictionary_enabled -ne $true) {
        throw "Default dictionary is not enabled in the isolated runtime config"
    }
    if (@($config.dictionary_ids).Count -ne 0) { throw "The isolated runtime config selected user dictionaries" }
    if ($null -ne $config.octagram_model_id) { throw "The isolated runtime config selected an Octagram model" }
    if ($config.learning_enabled -ne $true) { throw "Default learning is not enabled in the isolated runtime config" }
    $octagramDirectory = Join-Path $DataDirectory "octagram"
    $grammarFiles = @()
    if (Test-Path -LiteralPath $octagramDirectory -PathType Container) {
        $grammarFiles = @(Get-ChildItem -LiteralPath $octagramDirectory -Recurse -File -Filter "*.gram")
    }
    if ($grammarFiles.Count -ne 0) { throw "An Octagram model file exists in the isolated data directory" }
    Copy-Item -LiteralPath $configPath -Destination (Join-Path $RunDirectory "config.json")
    return [pscustomobject]@{
        Config = $config
        ConfigPath = $configPath
        ConfigSha256 = Get-FileSha256 -Path $configPath
        OctagramFilesInDataDirectory = $grammarFiles.Count
    }
}

$hostMetadata = Get-HostMetadata
$repositoryMetadata = Get-RepositoryMetadata -RepositoryRoot $repositoryRoot
$serverSha256 = Get-FileSha256 -Path $resolvedServerPath
$packSha256 = Get-FileSha256 -Path $packPath
$runSummaries = @()

for ($runIndex = 1; $runIndex -le $RunCount; $runIndex++) {
    $runName = "run-{0:D2}" -f $runIndex
    $runDirectory = Join-Path $resolvedReportDirectory $runName
    $dataDirectory = Join-Path $runDirectory "data"
    New-Item -ItemType Directory -Path $dataDirectory -Force | Out-Null
    $pipeLeaf = "YivacyIme.ServerStaticMemory.$Label.$runIndex.$([Guid]::NewGuid().ToString('N'))"
    $pipeFullName = "\\.\pipe\$pipeLeaf"
    $clientId = "server-static-memory-$Label-$runIndex"
    $logPath = Join-Path $runDirectory "server.log"
    $stdoutPath = Join-Path $runDirectory "server.stdout.log"
    $stderrPath = Join-Path $runDirectory "server.stderr.log"
    $serverArguments = @("--pipe", $pipeFullName, "--data-dir", $dataDirectory, "--log", $logPath)
    $quotedArguments = @($serverArguments | ForEach-Object { '"' + $_.Replace('"', '\"') + '"' }) -join " "
    $process = Start-Process -FilePath $resolvedServerPath -ArgumentList $quotedArguments -WorkingDirectory $serverDirectory -PassThru -WindowStyle Hidden -RedirectStandardOutput $stdoutPath -RedirectStandardError $stderrPath

    try {
        $status = Wait-EngineReady -Process $process -PipeLeaf $pipeLeaf -ClientId $clientId -TimeoutSeconds $StartupTimeoutSeconds
        $configInfo = Get-ConfigInfo -DataDirectory $dataDirectory -RunDirectory $runDirectory
        if ($status.dictionary_size -ne $ExpectedDictionarySize) {
            throw "Status dictionary_size=$($status.dictionary_size), expected $ExpectedDictionarySize"
        }
        if ($status.session_count -ne 0) { throw "Status session_count=$($status.session_count), expected 0" }
        if ($status.config_generation -ne $configInfo.Config.generation) {
            throw "Status config generation does not match the saved runtime config"
        }

        $sampleStartUtc = [DateTimeOffset]::UtcNow
        $stopwatch = [System.Diagnostics.Stopwatch]::StartNew()
        $sampleCount = [int][Math]::Floor($SampleWindowMilliseconds / $SampleIntervalMilliseconds)
        $samples = New-Object System.Collections.Generic.List[object]
        for ($sampleIndex = 0; $sampleIndex -le $sampleCount; $sampleIndex++) {
            $targetMilliseconds = $sampleIndex * $SampleIntervalMilliseconds
            while ($stopwatch.ElapsedMilliseconds -lt $targetMilliseconds) {
                $remaining = $targetMilliseconds - $stopwatch.ElapsedMilliseconds
                Start-Sleep -Milliseconds ([Math]::Min(10, [Math]::Max(1, $remaining)))
            }
            $memory = [YivacyServerMemory.Native]::ReadProcessMemory($process.Id)
            $samples.Add([pscustomobject]@{
                timestamp_local = [DateTimeOffset]::Now.ToString("o")
                elapsed_ms = [Math]::Round($stopwatch.Elapsed.TotalMilliseconds, 3)
                working_set_size = $memory.WorkingSetSize
                private_usage = $memory.PrivateUsage
                peak_working_set_size = $memory.PeakWorkingSetSize
            })
        }
        $stopwatch.Stop()
        $samplesPath = Join-Path $runDirectory "samples.csv"
        $samples | Export-Csv -LiteralPath $samplesPath -NoTypeInformation -Encoding UTF8
        $workingSetMaximum = [uint64](($samples | Measure-Object -Property working_set_size -Maximum).Maximum)
        $privateUsageMaximum = [uint64](($samples | Measure-Object -Property private_usage -Maximum).Maximum)
        $peakWorkingSetMaximum = [uint64](($samples | Measure-Object -Property peak_working_set_size -Maximum).Maximum)
        $mappedFilePaths = @([YivacyServerMemory.Native]::ReadMappedFilePaths($process.Id))
        $mappedYvpPaths = @($mappedFilePaths | Where-Object { $_.EndsWith(".yvp", [System.StringComparison]::OrdinalIgnoreCase) })
        $mappedGramPaths = @($mappedFilePaths | Where-Object { $_.EndsWith(".gram", [System.StringComparison]::OrdinalIgnoreCase) })
        if ($mappedGramPaths.Count -ne 0) { throw "An Octagram grammar is mapped in the server process" }
        $runSummary = [ordered]@{
            label = $Label
            run = $runIndex
            sample_start_utc = $sampleStartUtc.ToString("o")
            sample_window_ms = $SampleWindowMilliseconds
            sample_interval_ms = $SampleIntervalMilliseconds
            sample_count = $samples.Count
            sample_elapsed_ms = [Math]::Round($stopwatch.Elapsed.TotalMilliseconds, 3)
            exe_path = $resolvedServerPath
            exe_sha256 = $serverSha256
            pack_path = $packPath
            pack_sha256 = $packSha256
            config_path = $configInfo.ConfigPath
            config_sha256 = $configInfo.ConfigSha256
            config = $configInfo.Config
            command_line_arguments = $serverArguments
            explicit_pack_argument_used = $false
            embedded_engine_commit = $status.engine_commit
            status = $status
            dictionary_size = $status.dictionary_size
            session_count = $status.session_count
            octagram_model_id = $configInfo.Config.octagram_model_id
            octagram_files_in_data_directory = $configInfo.OctagramFilesInDataDirectory
            mapped_file_paths = $mappedFilePaths
            mapped_yvp_paths = $mappedYvpPaths
            mapped_gram_paths = $mappedGramPaths
            process_id = $process.Id
            working_set_max_bytes = $workingSetMaximum
            private_usage_max_bytes = $privateUsageMaximum
            peak_working_set_bytes = $peakWorkingSetMaximum
            sample_csv = $samplesPath
            server_log = $logPath
            stdout_log = $stdoutPath
            stderr_log = $stderrPath
            host = $hostMetadata
            repository = $repositoryMetadata
        }
        $summaryPath = Join-Path $runDirectory "summary.json"
        $summaryJson = ConvertTo-Json -InputObject $runSummary -Depth 50
        [System.IO.File]::WriteAllText($summaryPath, $summaryJson, (New-Object System.Text.UTF8Encoding($false)))
        $runSummaries += [pscustomobject]@{
            run = $runIndex
            directory = $runDirectory
            working_set_max_bytes = $workingSetMaximum
            private_usage_max_bytes = $privateUsageMaximum
            peak_working_set_bytes = $peakWorkingSetMaximum
            sample_count = $samples.Count
            summary = $summaryPath
        }
        Write-Output ("{0} run {1}: samples={2}, max WorkingSetSize={3} bytes" -f $Label, $runIndex, $samples.Count, $workingSetMaximum)
    }
    finally {
        if (-not $process.HasExited) {
            try {
                $shutdown = Invoke-EngineHandshake -PipeLeaf $pipeLeaf -ClientId "$clientId-shutdown" -Request @{ kind = "shutdown" }
                if ($shutdown.kind -ne "shutdown") { throw "Expected shutdown response, received $($shutdown.kind)" }
                [void]$process.WaitForExit(5000)
            }
            catch {
                $process.Refresh()
            }
        }
        if (-not $process.HasExited) {
            Stop-Process -Id $process.Id -Force
            [void]$process.WaitForExit(5000)
        }
        $process.Dispose()
    }
}

$overallMaximum = [uint64](($runSummaries | Measure-Object -Property working_set_max_bytes -Maximum).Maximum)
$aggregate = [ordered]@{
    label = $Label
    run_count = $RunCount
    sample_window_ms = $SampleWindowMilliseconds
    sample_interval_ms = $SampleIntervalMilliseconds
    expected_dictionary_size = $ExpectedDictionarySize
    limit_bytes = 100000000
    all_runs_meet_limit = @($runSummaries | Where-Object { $_.working_set_max_bytes -gt 100000000 }).Count -eq 0
    overall_working_set_max_bytes = $overallMaximum
    exe_path = $resolvedServerPath
    exe_sha256 = $serverSha256
    pack_path = $packPath
    pack_sha256 = $packSha256
    host = $hostMetadata
    repository = $repositoryMetadata
    runs = $runSummaries
}
$aggregatePath = Join-Path $resolvedReportDirectory "runs.json"
[System.IO.File]::WriteAllText($aggregatePath, (ConvertTo-Json -InputObject $aggregate -Depth 50), (New-Object System.Text.UTF8Encoding($false)))
Write-Output ("{0} overall maximum WorkingSetSize: {1} bytes; reports: {2}" -f $Label, $overallMaximum, $resolvedReportDirectory)
