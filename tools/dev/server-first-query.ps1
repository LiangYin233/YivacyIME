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
$runDirectory = Join-Path $resolvedReportDirectory "run-01"
$dataDirectory = Join-Path $runDirectory "data"
New-Item -ItemType Directory -Path $dataDirectory -Force | Out-Null

$nativeSource = @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Threading;

namespace YivacyServerFirstQuery {
    [StructLayout(LayoutKind.Sequential)]
    public struct ProcessMemoryCountersEx {
        public uint Cb;
        public uint PageFaultCount;
        public UIntPtr PeakWorkingSetSize;
        public UIntPtr WorkingSetSize;
        public UIntPtr QuotaPeakPagedPoolUsage;
        public UIntPtr QuotaPagedPoolUsage;
        public UIntPtr QuotaPeakNonPagedPoolUsage;
        public UIntPtr QuotaNonPagedPoolUsage;
        public UIntPtr PagefileUsage;
        public UIntPtr PeakPagefileUsage;
        public UIntPtr PrivateUsage;
    }

    public sealed class MemorySample {
        public ulong WorkingSetSize { get; set; }
        public ulong PeakWorkingSetSize { get; set; }
        public ulong PrivateUsage { get; set; }
    }

    public sealed class TimedMemorySample {
        public string TimestampLocal { get; set; }
        public double ElapsedMs { get; set; }
        public ulong WorkingSetSize { get; set; }
        public ulong PeakWorkingSetSize { get; set; }
        public ulong PrivateUsage { get; set; }
    }

    public static class Native {
        [DllImport("psapi.dll", SetLastError = true)]
        private static extern bool GetProcessMemoryInfo(
            IntPtr process,
            out ProcessMemoryCountersEx counters,
            uint size
        );

        public static MemorySample ReadProcessMemory(int processId) {
            using (var process = Process.GetProcessById(processId)) {
                ProcessMemoryCountersEx counters = new ProcessMemoryCountersEx();
                counters.Cb = (uint)Marshal.SizeOf(typeof(ProcessMemoryCountersEx));
                if (!GetProcessMemoryInfo(process.Handle, out counters, counters.Cb)) {
                    throw new Win32Exception(Marshal.GetLastWin32Error());
                }
                return new MemorySample {
                    WorkingSetSize = counters.WorkingSetSize.ToUInt64(),
                    PeakWorkingSetSize = counters.PeakWorkingSetSize.ToUInt64(),
                    PrivateUsage = counters.PrivateUsage.ToUInt64()
                };
            }
        }
    }

    public sealed class ActiveMemorySampler {
        private readonly int processId;
        private readonly int intervalMilliseconds;
        private readonly object gate = new object();
        private readonly List<TimedMemorySample> samples = new List<TimedMemorySample>();
        private readonly Stopwatch stopwatch = new Stopwatch();
        private readonly Thread thread;
        private volatile bool stopRequested;
        private string error;

        public string Error { get { return error; } }

        public ActiveMemorySampler(int processId, int intervalMilliseconds) {
            this.processId = processId;
            this.intervalMilliseconds = intervalMilliseconds;
            thread = new Thread(SampleLoop);
            thread.IsBackground = true;
            stopwatch.Start();
            thread.Start();
        }

        private void SampleLoop() {
            while (!stopRequested) {
                try {
                    MemorySample memory = Native.ReadProcessMemory(processId);
                    var sample = new TimedMemorySample {
                        TimestampLocal = DateTimeOffset.Now.ToString("o"),
                        ElapsedMs = stopwatch.Elapsed.TotalMilliseconds,
                        WorkingSetSize = memory.WorkingSetSize,
                        PeakWorkingSetSize = memory.PeakWorkingSetSize,
                        PrivateUsage = memory.PrivateUsage
                    };
                    lock (gate) {
                        samples.Add(sample);
                    }
                }
                catch (Exception failure) {
                    error = failure.ToString();
                    return;
                }
                Thread.Sleep(intervalMilliseconds);
            }
        }

        public TimedMemorySample[] StopAndRead() {
            stopRequested = true;
            if (!thread.Join(5000)) {
                throw new TimeoutException("Active memory sampler did not stop");
            }
            lock (gate) {
                return samples.ToArray();
            }
        }
    }
}
'@
Add-Type -TypeDefinition $nativeSource -Language CSharp

function Read-ExactBytes {
    param([System.IO.Stream]$Stream, [int]$Length)
    $buffer = New-Object byte[] $Length
    $offset = 0
    while ($offset -lt $Length) {
        $read = $Stream.Read($buffer, $offset, $Length - $offset)
        if ($read -le 0) { throw "Engine pipe closed in the middle of a frame" }
        $offset += $read
    }
    return ,$buffer
}

function Send-EngineFrame {
    param([System.IO.Stream]$Stream, [hashtable]$Message)
    $json = ConvertTo-Json -InputObject $Message -Depth 30 -Compress
    $payload = [System.Text.Encoding]::UTF8.GetBytes($json)
    if ($payload.Length -eq 0 -or $payload.Length -gt 65536) {
        throw "Engine frame payload is outside the 1..65536 byte limit"
    }
    $header = [BitConverter]::GetBytes([uint32]$payload.Length)
    if ([BitConverter]::IsLittleEndian) { [Array]::Reverse($header) }
    $Stream.Write($header, 0, $header.Length)
    $Stream.Write($payload, 0, $payload.Length)
    $Stream.Flush()
}

function Receive-EngineFrame {
    param([System.IO.Stream]$Stream)
    [byte[]]$header = Read-ExactBytes -Stream $Stream -Length 4
    if ([BitConverter]::IsLittleEndian) { [Array]::Reverse($header) }
    $length = [BitConverter]::ToUInt32($header, 0)
    if ($length -eq 0 -or $length -gt 65536) {
        throw "Engine server returned an invalid frame length: $length"
    }
    [byte[]]$payload = Read-ExactBytes -Stream $Stream -Length ([int]$length)
    return ConvertFrom-Json -InputObject ([System.Text.Encoding]::UTF8.GetString($payload))
}

function Get-FileSha256 {
    param([string]$Path)
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-HostMetadata {
    $os = Get-CimInstance Win32_OperatingSystem
    $computer = Get-CimInstance Win32_ComputerSystem
    $processors = @(Get-CimInstance Win32_Processor | ForEach-Object { $_.Name.Trim() } | Select-Object -Unique)
    return [ordered]@{
        windows_caption = $os.Caption
        windows_version = $os.Version
        windows_build = $os.BuildNumber
        cpu_models = $processors
        logical_processors = $computer.NumberOfLogicalProcessors
        installed_memory_bytes = [uint64]$computer.TotalPhysicalMemory
    }
}

function Get-RepositoryMetadata {
    param([string]$RepositoryRoot)
    $head = (& git -C $RepositoryRoot rev-parse HEAD).Trim()
    $statusLines = @(& git -C $RepositoryRoot status --short)
    return [ordered]@{
        measurement_worktree_head = $head
        measurement_worktree_dirty = ($statusLines.Count -gt 0)
        measurement_worktree_status_short = $statusLines
    }
}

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
    $deadline = [DateTimeOffset]::UtcNow.AddSeconds($StartupTimeoutSeconds)
    $readyStatus = $null
    while ([DateTimeOffset]::UtcNow -lt $deadline) {
        $process.Refresh()
        if ($process.HasExited) { throw "Server exited before ready with code $($process.ExitCode)" }
        $pipe = [System.IO.Pipes.NamedPipeClientStream]::new(".", $pipeLeaf, [System.IO.Pipes.PipeDirection]::InOut, [System.IO.Pipes.PipeOptions]::None)
        try {
            $pipe.Connect(250)
        }
        catch {
            $pipe.Dispose()
            $pipe = $null
            Start-Sleep -Milliseconds 100
            continue
        }
        Send-EngineFrame -Stream $pipe -Message @{ kind = "hello"; payload = @{ client_id = $clientId } }
        $hello = Receive-EngineFrame -Stream $pipe
        if ($hello.kind -ne "hello") { throw "Expected hello response, received $($hello.kind)" }
        Send-EngineFrame -Stream $pipe -Message @{ kind = "status" }
        $statusFrame = Receive-EngineFrame -Stream $pipe
        if ($statusFrame.kind -ne "status") { throw "Expected status response, received $($statusFrame.kind)" }
        $readyStatus = $statusFrame.payload.status
        break
    }
    if ($null -eq $readyStatus) { throw "Server did not become ready within $StartupTimeoutSeconds seconds" }
    if ($readyStatus.dictionary_size -ne $ExpectedDictionarySize) {
        throw "Status dictionary_size=$($readyStatus.dictionary_size), expected $ExpectedDictionarySize"
    }
    if ($readyStatus.session_count -ne 0) { throw "Ready status session_count must be 0" }

    $configPath = Join-Path $dataDirectory "config.json"
    if (-not (Test-Path -LiteralPath $configPath -PathType Leaf)) { throw "Runtime config was not created" }
    $config = Get-Content -LiteralPath $configPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($config.default_dictionary_enabled -ne $true) { throw "Default dictionary is not enabled" }
    if (@($config.dictionary_ids).Count -ne 0) { throw "User dictionaries are selected" }
    if ($null -ne $config.octagram_model_id) { throw "An Octagram model is selected" }
    if ($config.learning_enabled -ne $true) { throw "Default learning is not enabled" }
    $configHash = Get-FileSha256 -Path $configPath
    Copy-Item -LiteralPath $configPath -Destination (Join-Path $runDirectory "config.json")

    $readyAt = [DateTimeOffset]::Now
    $readyMemory = [YivacyServerFirstQuery.Native]::ReadProcessMemory($process.Id)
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
    $beforeQueryMemory = [YivacyServerFirstQuery.Native]::ReadProcessMemory($process.Id)
    $sampler = [YivacyServerFirstQuery.ActiveMemorySampler]::new($process.Id, $ActiveSampleIntervalMilliseconds)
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
        if ($frame.kind -eq "candidate_page") {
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
    $afterRefreshMemory = [YivacyServerFirstQuery.Native]::ReadProcessMemory($process.Id)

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
            $cleanupPipe = [System.IO.Pipes.NamedPipeClientStream]::new(".", $pipeLeaf, [System.IO.Pipes.PipeDirection]::InOut, [System.IO.Pipes.PipeOptions]::None)
            $cleanupPipe.Connect(1000)
            Send-EngineFrame -Stream $cleanupPipe -Message @{ kind = "hello"; payload = @{ client_id = "$clientId-shutdown" } }
            [void](Receive-EngineFrame -Stream $cleanupPipe)
            Send-EngineFrame -Stream $cleanupPipe -Message @{ kind = "shutdown" }
            [void](Receive-EngineFrame -Stream $cleanupPipe)
            $cleanupPipe.Dispose()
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
