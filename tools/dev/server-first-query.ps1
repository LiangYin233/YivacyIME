param(
    [Parameter(Mandatory = $true)]
    [string]$ServerPath,
    [Parameter(Mandatory = $true)]
    [string]$ReportDirectory,
    [string]$Label = "server",
    [string]$Query = "nihao",
    [int]$ActiveSampleIntervalMilliseconds = 20,
    [int]$StartupTimeoutSeconds = 60,
    [int]$ExpectedDictionarySize = 1066734
)

$ErrorActionPreference = "Stop"
if ([string]::IsNullOrWhiteSpace($Query)) { throw "Query must not be empty" }
if ($ActiveSampleIntervalMilliseconds -lt 1) { throw "Active sample interval must be positive" }

$repositoryRoot = (Resolve-Path (Join-Path $PSScriptRoot "../..")).Path
. (Join-Path $PSScriptRoot "server-memory-common.ps1")
$measurement = Initialize-ServerMeasurement -ServerPath $ServerPath -ReportDirectory $ReportDirectory
$resolvedServerPath = $measurement.ServerPath
$serverDirectory = $measurement.ServerDirectory
$packPath = $measurement.PackPath
$resolvedReportDirectory = $measurement.ReportDirectory
$runDirectory = Join-Path $resolvedReportDirectory "run-01"
$dataDirectory = Join-Path $runDirectory "data"
New-Item -ItemType Directory -Path $dataDirectory -Force | Out-Null

$hostMetadata = Get-HostMetadata
$repositoryMetadata = Get-RepositoryMetadata -RepositoryRoot $repositoryRoot
$serverSha256 = Get-FileSha256 -Path $resolvedServerPath
$packSha256 = Get-FileSha256 -Path $packPath
$pipeLeaf = "YivacyIme.FirstQuery.$Label.$([Guid]::NewGuid().ToString('N'))"
$pipeFullName = "\\.\pipe\$pipeLeaf"
$clientId = "server-first-query-$Label"
$logPath = Join-Path $runDirectory "server.log"
$stdoutPath = Join-Path $runDirectory "server.stdout.log"
$stderrPath = Join-Path $runDirectory "server.stderr.log"
$serverArguments = @("--pipe", $pipeFullName, "--data-dir", $dataDirectory, "--log", $logPath)
$quotedArguments = @($serverArguments | ForEach-Object { '"' + $_.Replace('"', '\"') + '"' }) -join " "
$process = Start-Process -FilePath $resolvedServerPath -ArgumentList $quotedArguments -WorkingDirectory $serverDirectory -PassThru -WindowStyle Hidden -RedirectStandardOutput $stdoutPath -RedirectStandardError $stderrPath
$pipe = $null
$sampler = $null
$attached = $false
$reportWritten = $false

try {
    $connection = Wait-EngineReady -Process $process -PipeLeaf $pipeLeaf -ClientId $clientId -TimeoutSeconds $StartupTimeoutSeconds
    $pipe = $connection.Pipe
    $readyStatus = $connection.Status
    if ($readyStatus.dictionary_size -ne $ExpectedDictionarySize) {
        throw "Status dictionary_size=$($readyStatus.dictionary_size), expected $ExpectedDictionarySize"
    }
    if ($readyStatus.session_count -ne 0) { throw "Ready status session_count must be 0" }

    $configInfo = Get-ConfigInfo -DataDirectory $dataDirectory -RunDirectory $runDirectory
    $config = $configInfo.Config
    $configPath = $configInfo.ConfigPath
    $configHash = $configInfo.ConfigSha256

    $readyAt = [DateTimeOffset]::Now
    $readyMemory = [YivacyServerMemory.Native]::ReadProcessMemory($process.Id)
    Send-EngineFrame -Stream $pipe -Message @{ kind = "attach"; payload = @{} }
    $attachFrame = Receive-EngineFrame -Stream $pipe
    if ($attachFrame.kind -ne "update") { throw "Expected attach update, received $($attachFrame.kind)" }
    $attached = $true
    Send-EngineFrame -Stream $pipe -Message @{ kind = "status" }
    $attachedStatusFrame = Receive-EngineFrame -Stream $pipe
    if ($attachedStatusFrame.kind -ne "status") { throw "Expected status after attach" }
    $attachedStatus = $attachedStatusFrame.payload.status
    if ($attachedStatus.session_count -ne 1) { throw "Attached status session_count must be 1" }

    $beforeQueryAt = [DateTimeOffset]::Now
    $beforeQueryMemory = [YivacyServerMemory.Native]::ReadProcessMemory($process.Id)
    $sampler = [YivacyServerMemory.ActiveMemorySampler]::new($process.Id, $ActiveSampleIntervalMilliseconds)
    $queryStopwatch = [System.Diagnostics.Stopwatch]::StartNew()
    $lastEditView = $null
    foreach ($character in $Query.ToCharArray()) {
        $key = @{
            type = "key"
            virtual_key = 0
            scan_code = 0
            extended = $false
            repeat = $false
            caps_lock = $false
            unicode = [string]$character
            modifiers = 0
        }
        Send-EngineFrame -Stream $pipe -Message @{ kind = "edit"; payload = @{ action = $key } }
        $editFrame = Receive-EngineFrame -Stream $pipe
        if ($editFrame.kind -eq "error") {
            throw "Preedit edit failed with engine error code $($editFrame.payload.code)"
        }
        if ($editFrame.kind -ne "update") {
            throw "Preedit edit returned unexpected response $($editFrame.kind)"
        }
        $lastEditView = $editFrame.payload.view
    }
    $editElapsedMs = $queryStopwatch.Elapsed.TotalMilliseconds
    $typedPreedit = -join @($lastEditView.preedit_utf16 | ForEach-Object { [char][int]$_ })
    if ($typedPreedit -ne $Query) { throw "Engine preedit '$typedPreedit' does not match query '$Query'" }

    $refreshStopwatch = [System.Diagnostics.Stopwatch]::StartNew()
    Send-EngineFrame -Stream $pipe -Message @{ kind = "refresh_candidates"; payload = @{ refresh_id = 1 } }
    $candidatePages = New-Object System.Collections.Generic.List[object]
    $refreshUpdate = $null
    while ($null -eq $refreshUpdate) {
        $frame = Receive-EngineFrame -Stream $pipe
        if ($frame.kind -eq "candidate_preview") {
            [void]$candidatePages.Add($frame.payload.view.candidates)
        }
        elseif ($frame.kind -eq "candidate_page") {
            [void]$candidatePages.Add($frame.payload.candidates)
        }
        elseif ($frame.kind -eq "update") {
            $refreshUpdate = $frame
        }
        elseif ($frame.kind -eq "error") {
            throw "Refresh failed with engine error code $($frame.payload.code)"
        }
        else {
            throw "Unexpected response during refresh: $($frame.kind)"
        }
    }
    $refreshStopwatch.Stop()
    $queryStopwatch.Stop()
    $activeSamples = $sampler.StopAndRead()
    if (-not [string]::IsNullOrEmpty($sampler.Error)) {
        throw "Active memory sampling failed: $($sampler.Error)"
    }
    $sampler = $null
    if ($activeSamples.Count -eq 0) { throw "Active memory sampling returned no samples" }
    $afterRefreshAt = [DateTimeOffset]::Now
    $afterRefreshMemory = [YivacyServerMemory.Native]::ReadProcessMemory($process.Id)

    $allCandidates = New-Object System.Collections.Generic.List[object]
    foreach ($page in $candidatePages) {
        foreach ($candidate in $page) { [void]$allCandidates.Add($candidate) }
    }
    foreach ($candidate in $refreshUpdate.payload.view.candidates) {
        [void]$allCandidates.Add($candidate)
    }
    $candidatePreview = @($allCandidates | Select-Object -First 10)
    $refreshView = $refreshUpdate.payload.view

    Send-EngineFrame -Stream $pipe -Message @{ kind = "status" }
    $activeStatusFrame = Receive-EngineFrame -Stream $pipe
    if ($activeStatusFrame.kind -ne "status") { throw "Expected status after refresh" }
    $activeStatus = $activeStatusFrame.payload.status
    if ($activeStatus.session_count -ne 1) { throw "Active status session_count must be 1" }

    Send-EngineFrame -Stream $pipe -Message @{ kind = "detach" }
    $detachFrame = Receive-EngineFrame -Stream $pipe
    if ($detachFrame.kind -ne "ack") { throw "Expected detach ack, received $($detachFrame.kind)" }
    $attached = $false
    Send-EngineFrame -Stream $pipe -Message @{ kind = "status" }
    $detachedStatusFrame = Receive-EngineFrame -Stream $pipe
    if ($detachedStatusFrame.kind -ne "status") { throw "Expected status after detach" }
    $detachedStatus = $detachedStatusFrame.payload.status
    if ($detachedStatus.session_count -ne 0) { throw "Detached status session_count must be 0" }

    $samplesPath = Join-Path $runDirectory "active-memory.csv"
    $activeSamples | Export-Csv -LiteralPath $samplesPath -NoTypeInformation -Encoding UTF8
    $duringWorkingSetMaximum = [uint64](($activeSamples | Measure-Object -Property WorkingSetSize -Maximum).Maximum)
    $duringPrivateUsageMaximum = [uint64](($activeSamples | Measure-Object -Property PrivateUsage -Maximum).Maximum)
    $summary = [ordered]@{
        label = $Label
        query = $Query
        ready_local = $readyAt.ToString("o")
        active_sample_interval_ms = $ActiveSampleIntervalMilliseconds
        active_sample_count = $activeSamples.Count
        exe_path = $resolvedServerPath
        exe_sha256 = $serverSha256
        pack_path = $packPath
        pack_sha256 = $packSha256
        config_path = $configPath
        config_sha256 = $configHash
        engine_config_sha256 = $configInfo.EngineConfigSha256
        config = $config
        command_line_arguments = $serverArguments
        explicit_pack_argument_used = $false
        embedded_engine_commit = $readyStatus.engine_commit
        dictionary_size = $readyStatus.dictionary_size
        status_ready = $readyStatus
        status_after_attach = $attachedStatus
        status_after_query = $activeStatus
        status_after_detach = $detachedStatus
        session_count_ready = $readyStatus.session_count
        session_count_attached = $attachedStatus.session_count
        session_count_after_detach = $detachedStatus.session_count
        typed_preedit = $typedPreedit
        preedit_edit_method = "edit"
        preedit_edit_elapsed_ms = [Math]::Round($editElapsedMs, 3)
        first_refresh_rpc_elapsed_ms = [Math]::Round($refreshStopwatch.Elapsed.TotalMilliseconds, 3)
        first_query_elapsed_ms = [Math]::Round($queryStopwatch.Elapsed.TotalMilliseconds, 3)
        candidate_count = $allCandidates.Count
        candidate_preview = $candidatePreview
        candidates_selectable = $refreshView.candidates_selectable
        ready_memory = $readyMemory
        before_query_local = $beforeQueryAt.ToString("o")
        before_query_memory = $beforeQueryMemory
        after_refresh_local = $afterRefreshAt.ToString("o")
        after_refresh_memory = $afterRefreshMemory
        during_working_set_max_bytes = $duringWorkingSetMaximum
        during_private_usage_max_bytes = $duringPrivateUsageMaximum
        active_memory_csv = $samplesPath
        server_log = $logPath
        stdout_log = $stdoutPath
        stderr_log = $stderrPath
        host = $hostMetadata
        repository = $repositoryMetadata
    }
    $summaryPath = Join-Path $runDirectory "first-query.json"
    [System.IO.File]::WriteAllText(
        $summaryPath,
        (ConvertTo-Json -InputObject $summary -Depth 50),
        (New-Object System.Text.UTF8Encoding($false))
    )
    $reportWritten = $true
    Write-Output ("{0} first query '{1}': refresh={2} ms, candidates={3}, active max WorkingSetSize={4} bytes; report: {5}" -f $Label, $Query, [Math]::Round($refreshStopwatch.Elapsed.TotalMilliseconds, 3), $allCandidates.Count, $duringWorkingSetMaximum, $summaryPath)

    Send-EngineFrame -Stream $pipe -Message @{ kind = "shutdown" }
    $shutdownFrame = Receive-EngineFrame -Stream $pipe
    if ($shutdownFrame.kind -ne "shutdown") { throw "Expected shutdown response, received $($shutdownFrame.kind)" }
    [void]$process.WaitForExit(5000)
}
finally {
    if ($null -ne $sampler) {
        try { [void]$sampler.StopAndRead() } catch { }
    }
    if ($null -ne $pipe) {
        try { $pipe.Dispose() } catch { }
    }
    $process.Refresh()
    if (-not $process.HasExited) {
        try {
            [void](Invoke-EngineHandshake -PipeLeaf $pipeLeaf -ClientId "$clientId-shutdown" -Request @{ kind = "shutdown" })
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
