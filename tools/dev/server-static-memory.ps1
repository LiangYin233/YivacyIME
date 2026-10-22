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

if (-not ([System.Management.Automation.PSTypeName]'YivacyServerStaticMemory.Native').Type) {
    $nativeSource = @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;

namespace YivacyServerStaticMemory {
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

    [StructLayout(LayoutKind.Sequential)]
    public struct MemoryBasicInformation {
        public IntPtr BaseAddress;
        public IntPtr AllocationBase;
        public uint AllocationProtect;
        public UIntPtr RegionSize;
        public uint State;
        public uint Protect;
        public uint Type;
    }

    [StructLayout(LayoutKind.Sequential)]
    internal struct SystemInformation {
        public ushort ProcessorArchitecture;
        public ushort Reserved;
        public uint PageSize;
        public IntPtr MinimumApplicationAddress;
        public IntPtr MaximumApplicationAddress;
        public UIntPtr ActiveProcessorMask;
        public uint NumberOfProcessors;
        public uint ProcessorType;
        public uint AllocationGranularity;
        public ushort ProcessorLevel;
        public ushort ProcessorRevision;
    }

    public static class Native {
        private const uint ProcessVmRead = 0x0010;
        private const uint ProcessQueryInformation = 0x0400;
        private const uint MemCommit = 0x1000;
        private const uint MemMapped = 0x40000;
        private const uint MemImage = 0x1000000;

        [DllImport("psapi.dll", SetLastError = true)]
        private static extern bool GetProcessMemoryInfo(
            IntPtr process,
            out ProcessMemoryCountersEx counters,
            uint size
        );

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern IntPtr OpenProcess(uint access, bool inheritHandle, int processId);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool CloseHandle(IntPtr handle);

        [DllImport("kernel32.dll")]
        private static extern void GetSystemInfo(out SystemInformation information);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern UIntPtr VirtualQueryEx(
            IntPtr process,
            IntPtr address,
            out MemoryBasicInformation information,
            UIntPtr length
        );

        [DllImport("psapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern uint GetMappedFileNameW(
            IntPtr process,
            IntPtr address,
            StringBuilder fileName,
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

        public static string[] ReadMappedFilePaths(int processId) {
            IntPtr process = OpenProcess(ProcessQueryInformation | ProcessVmRead, false, processId);
            if (process == IntPtr.Zero) {
                throw new Win32Exception(Marshal.GetLastWin32Error());
            }
            try {
                SystemInformation system;
                GetSystemInfo(out system);
                ulong address = unchecked((ulong)system.MinimumApplicationAddress.ToInt64());
                ulong maximum = unchecked((ulong)system.MaximumApplicationAddress.ToInt64());
                int informationSize = Marshal.SizeOf(typeof(MemoryBasicInformation));
                var paths = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
                bool firstQuery = true;
                while (address <= maximum) {
                    MemoryBasicInformation region;
                    UIntPtr queried = VirtualQueryEx(
                        process,
                        new IntPtr(unchecked((long)address)),
                        out region,
                        new UIntPtr((uint)informationSize)
                    );
                    if (queried == UIntPtr.Zero) {
                        if (firstQuery) {
                            throw new Win32Exception(Marshal.GetLastWin32Error());
                        }
                        break;
                    }
                    firstQuery = false;
                    if (region.State == MemCommit && (region.Type == MemMapped || region.Type == MemImage)) {
                        var name = new StringBuilder(32768);
                        if (GetMappedFileNameW(process, region.BaseAddress, name, (uint)name.Capacity) > 0) {
                            paths.Add(name.ToString());
                        }
                    }
                    ulong next = unchecked((ulong)region.BaseAddress.ToInt64()) + region.RegionSize.ToUInt64();
                    if (next <= address) {
                        break;
                    }
                    address = next;
                }
                var result = new List<string>(paths);
                result.Sort(StringComparer.OrdinalIgnoreCase);
                return result.ToArray();
            }
            finally {
                CloseHandle(process);
            }
        }
    }
}
'@
    Add-Type -TypeDefinition $nativeSource -Language CSharp
}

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
    $json = ConvertTo-Json -InputObject $Message -Depth 20 -Compress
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
    $json = [System.Text.Encoding]::UTF8.GetString($payload)
    return ConvertFrom-Json -InputObject $json
}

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

function Get-FileSha256 {
    param([string]$Path)
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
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
            $memory = [YivacyServerStaticMemory.Native]::ReadProcessMemory($process.Id)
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
        $mappedFilePaths = @([YivacyServerStaticMemory.Native]::ReadMappedFilePaths($process.Id))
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
