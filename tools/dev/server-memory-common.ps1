if (-not ([System.Management.Automation.PSTypeName]'YivacyServerMemory.Native').Type) {
    $nativeSource = @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

namespace YivacyServerMemory {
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
    $json = ConvertTo-Json -InputObject $Message -Depth 30 -Compress
    $payload = [System.Text.Encoding]::UTF8.GetBytes($json)
    if ($payload.Length -eq 0 -or $payload.Length -gt 1048576) {
        throw "Engine frame payload is outside the 1..1048576 byte limit"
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
    if ($length -eq 0 -or $length -gt 1048576) {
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

function Connect-EnginePipe {
    param([string]$PipeLeaf)
    return [System.IO.Pipes.NamedPipeClientStream]::new(
        ".",
        $PipeLeaf,
        [System.IO.Pipes.PipeDirection]::InOut,
        [System.IO.Pipes.PipeOptions]::None
    )
}

function Open-EngineMeasurementConnection {
    param([string]$PipeLeaf, [string]$ClientId, [int]$TimeoutMilliseconds = 5000)
    $pipe = Connect-EnginePipe -PipeLeaf $PipeLeaf
    try {
        $pipe.Connect($TimeoutMilliseconds)
        Send-EngineFrame -Stream $pipe -Message @{ kind = "hello"; payload = @{ client_id = $ClientId } }
        $hello = Receive-EngineFrame -Stream $pipe
        if ($hello.kind -ne "hello") { throw "Expected hello response, received $($hello.kind)" }
        return $pipe
    } catch { $pipe.Dispose(); throw }
}

function Invoke-EngineHandshake {
    param([string]$PipeLeaf, [string]$ClientId, [hashtable]$Request)
    $pipe = Open-EngineMeasurementConnection -PipeLeaf $PipeLeaf -ClientId $ClientId
    try {
        Send-EngineFrame -Stream $pipe -Message $Request
        return Receive-EngineFrame -Stream $pipe
    } finally { $pipe.Dispose() }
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
        try {
            $pipe = Open-EngineMeasurementConnection -PipeLeaf $PipeLeaf -ClientId $ClientId -TimeoutMilliseconds 250
        }
        catch {
            Start-Sleep -Milliseconds 100
            continue
        }
        try {
            Send-EngineFrame -Stream $pipe -Message @{ kind = "status" }
            $response = Receive-EngineFrame -Stream $pipe
            if ($response.kind -ne "status") { throw "Expected status response, received $($response.kind)" }
            return [pscustomobject]@{ Status = $response.payload.status; Pipe = $pipe }
        }
        catch {
            $pipe.Dispose()
            throw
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
    if ($config.protocol_version -ne 1) {
        throw "The isolated runtime config must use protocol version 1"
    }
    if ($null -ne $config.octagram_model_id) { throw "The isolated runtime config selected an Octagram model" }
    $octagramDirectory = Join-Path $DataDirectory "octagram"
    $grammarFiles = @(Get-ChildItem -LiteralPath $octagramDirectory -Recurse -File -Filter "*.gram")
    if ($grammarFiles.Count -ne 0) { throw "An Octagram model file exists in the isolated data directory" }
    $enginePath = Join-Path $DataDirectory "engine.json"
    $engine = Get-Content -LiteralPath $enginePath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($engine.learning.enabled -ne $true) { throw "Default learning is not enabled in engine.json" }
    Copy-Item -LiteralPath $enginePath -Destination (Join-Path $RunDirectory "engine.json")
    Copy-Item -LiteralPath $configPath -Destination (Join-Path $RunDirectory "config.json")
    return [pscustomobject]@{
        Config = $config
        ConfigPath = $configPath
        ConfigSha256 = Get-FileSha256 -Path $configPath
        EngineConfigSha256 = Get-FileSha256 -Path $enginePath
        OctagramFilesInDataDirectory = $grammarFiles.Count
    }
}

function Get-BundledDictionaryDirectory {
    param([string]$ProgramDirectory)
    $dictionaryDirectory = Join-Path $ProgramDirectory "assets/dictionary"
    if (-not (Test-Path -LiteralPath $dictionaryDirectory -PathType Container)) {
        throw "The bundled dictionary sources must be under assets/dictionary beside the server: $dictionaryDirectory"
    }
    $sources = @(Get-ChildItem -LiteralPath $dictionaryDirectory -File -Filter "*.dict.yaml")
    if ($sources.Count -eq 0) {
        throw "No *.dict.yaml dictionary sources are present under $dictionaryDirectory"
    }
    return $dictionaryDirectory
}

function Initialize-ServerMeasurement {
    param([string]$ServerPath, [string]$ReportDirectory)
    $resolvedServerPath = (Resolve-Path $ServerPath).Path
    $serverDirectory = Split-Path -Parent $resolvedServerPath
    $dictionaryDirectory = Get-BundledDictionaryDirectory -ProgramDirectory $serverDirectory
    $resolvedReportDirectory = [System.IO.Path]::GetFullPath($ReportDirectory)
    if (Test-Path -LiteralPath $resolvedReportDirectory) {
        throw "Report directory already exists: $resolvedReportDirectory"
    }
    New-Item -ItemType Directory -Path $resolvedReportDirectory | Out-Null

    return [pscustomobject]@{ ServerPath = $resolvedServerPath; DictionaryDirectory = $dictionaryDirectory; ReportDirectory = $resolvedReportDirectory }
}

function Initialize-MeasurementData {
    param([string]$ServerPath, [string]$DataDirectory)
    $programDirectory = Split-Path -Parent $ServerPath
    $sourceDirectory = Get-BundledDictionaryDirectory -ProgramDirectory $programDirectory
    $targetDictionary = Join-Path $DataDirectory "dictionary"
    if (Test-Path -LiteralPath $targetDictionary) {
        Remove-Item -LiteralPath $targetDictionary -Recurse -Force
    }
    New-Item -ItemType Directory -Path $targetDictionary -Force | Out-Null
    Copy-Item -Path (Join-Path $sourceDirectory "*.dict.yaml") -Destination $targetDictionary
    $licensesPath = Join-Path $sourceDirectory "LICENSES"
    if (Test-Path -LiteralPath $licensesPath -PathType Leaf) {
        Copy-Item -LiteralPath $licensesPath -Destination (Join-Path $targetDictionary "LICENSES")
    }
    $builder = Join-Path $programDirectory "yivacy.exe"
    if (-not (Test-Path -LiteralPath $builder -PathType Leaf)) {
        throw "The dictionary builder must be beside the server: $builder"
    }
    & $builder dict build --source $targetDictionary --out (Join-Path $targetDictionary "build")
    if ($LASTEXITCODE -ne 0) { throw "Dictionary build failed for $targetDictionary" }
    Copy-Item -LiteralPath (Join-Path $programDirectory "config.default.json") -Destination (Join-Path $DataDirectory "config.json")
}

function Start-MeasurementServer {
    param([string]$ServerPath, [string[]]$Arguments, [string]$StdoutPath, [string]$StderrPath)
    $quotedArguments = @($Arguments | ForEach-Object { '"' + $_.Replace('"', '\"') + '"' }) -join " "
    return Start-Process -FilePath $ServerPath -ArgumentList $quotedArguments -WorkingDirectory (Split-Path -Parent $ServerPath) -PassThru -WindowStyle Hidden -RedirectStandardOutput $StdoutPath -RedirectStandardError $StderrPath
}

function Stop-MeasurementServer {
    param([System.Diagnostics.Process]$Process, [string]$PipeLeaf, [string]$ClientId)
    $Process.Refresh()
    if (-not $Process.HasExited) {
        try {
            $shutdown = Invoke-EngineHandshake -PipeLeaf $PipeLeaf -ClientId "$ClientId-shutdown" -Request @{ kind = "shutdown" }
            if ($shutdown.kind -ne "shutdown") { throw "Expected shutdown response, received $($shutdown.kind)" }
            [void]$Process.WaitForExit(5000)
        }
        catch {
            $Process.Refresh()
        }
    }
    if (-not $Process.HasExited) {
        Stop-Process -Id $Process.Id -Force
        [void]$Process.WaitForExit(5000)
    }
    $Process.Dispose()
}
