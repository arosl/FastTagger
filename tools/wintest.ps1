# tools/wintest.ps1 - the Windows side of tools/wintest.sh. It runs on the Windows machine, in the
# folder that wintest.sh unpacked there, and starts each test program of manifest.tsv the way
# `cargo test` starts it: in the folder of its package, with CARGO_MANIFEST_DIR set to that
# folder. Windows PowerShell 5.1 runs it; nothing is installed.
#
#   -Root DIR         the unpacked folder: bin\, src\, runtime\, the manifests and, if the private
#                     corpus came along, corpus\
#   -Manifest FILE    the list of runs inside Root (default: manifest.tsv)
#   -Out NAME         the folder for the results inside Root (default: results)
#   -TimeoutSec N     the time limit of one run (default 3600)
#   -OtherVolumes DIRS
#                     folders on other file systems than the tests' own, with ";" between them,
#                     for the test of what the folder check says there (the network share and the
#                     volume with exFAT that -Prepare made)
#   -Share DIRS       a network share and the folder that it is of, with ";" between them, for the
#                     tests of what another computer does behind the share
#   -SyncRoot DIR     a folder that Windows takes for one of a synchronisation program
#   -OtherOwner FILE  a file that belongs to another account and that this account may write
#                     to, for the test of a photo whose owner cannot be kept
#   -SmallVolume DIR  a folder on a small volume of its own that everybody can write to, for the
#                     test of a disk that is really full. It must have permissions (NTFS; on a
#                     Mac mount the image with owners on: hdiutil attach -owners on), or the
#                     test reports NOT_RUN
#   -HeicDecoders WHAT
#                     which extensions of the Microsoft Store that decode HEICs the account has:
#                     none, heif, hevc or both (the tests of the pictures of HEICs)
#   -VirusScanner WHAT
#                     the virus scanner that watches every file in real time, as the administrator
#                     found it (empty: none is known), for the test of a batch written meanwhile
#   -Map WHAT         SHARE|PORT|ACCOUNT|PASSWORD: connect this logon session to the network share
#                     SHARE of another server at PORT (net use /TCPPORT, Windows 11 24H2 and later)
#                     before the runs, make SHARE\photos and SHARE\volume, print what the
#                     connection is, and remove the connection after the runs (tools/samba_share.sh)
#   -Prepare DIR      as an administrator: make DIR a network share of this machine that
#                     everybody can write to, with the file other-owner\photo.jpg in it (it
#                     belongs to the administrator), and attach two small volumes, one with NTFS
#                     and one with exFAT (virtual disks in the files DIR-ntfs.vhd and
#                     DIR-exfat.vhd). Make DIR-sync the root of a sync that no program does, and
#                     DIR-marked for the tests of a folder with the mark of such a program. Print
#                     "share NAME", "small DRIVE", "exfat DRIVE", "sync-root DIR" and
#                     "marked-folder DIR" (empty when there is none) and do nothing else
#   -Trace DIR        as an administrator: trace the file operations of the processes that ask for
#                     it in DIR (a folder that everybody can write to), one after the other, until
#                     DIR\quit is there or -TimeoutSec has passed, and do nothing else. The test
#                     that asks and what it gets: IoTrace in crates/fasttagger/tests/scale.rs
#
# A manifest has one run per line, with tabs between: the name of the run, the program in bin\
# without .exe, the folder of its package below src\, its arguments, and environment variables
# as NAME=VALUE joined by "|" (a value may hold %OUT%, which stands for the results folder).
# The output of a run goes to <name>.log; results.tsv gets its name, exit status and seconds;
# system.txt says what the machine is.
param(
    [Parameter(Mandatory = $true)] [string] $Root,
    [string] $Manifest = 'manifest.tsv',
    [string] $Out = 'results',
    [int] $TimeoutSec = 3600,
    [string] $OtherVolumes = '',
    [string] $Share = '',
    [string] $SyncRoot = '',
    [string] $OtherOwner = '',
    [string] $SmallVolume = '',
    [string] $HeicDecoders = '',
    [string] $VirusScanner = '',
    [string] $Map = '',
    [string] $Prepare = '',
    [string] $Trace = ''
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

if ($Prepare) {
    New-Item -ItemType Directory -Force -Path $Prepare | Out-Null
    # S-1-1-0 is "Everyone" in every language: full control of the folder and of what is in it.
    & icacls.exe $Prepare /grant '*S-1-1-0:(OI)(CI)F' | Out-Null
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    if (-not (Get-SmbShare -Name 'fasttagger-test' -ErrorAction SilentlyContinue)) {
        New-SmbShare -Name 'fasttagger-test' -Path $Prepare -FullAccess '*S-1-1-0' | Out-Null
    }
    # An empty file of the administrator's. The test writes a picture into it; whose it is stays.
    New-Item -ItemType Directory -Force -Path (Join-Path $Prepare 'other-owner') | Out-Null
    New-Item -ItemType File -Force -Path (Join-Path $Prepare 'other-owner\photo.jpg') | Out-Null
    # A small volume of its own: a virtual disk in a file, with one partition, under the last drive
    # letter that is free. NTFS is for the test of a disk that is really full, exFAT for the runs on
    # another file system. A machine where this does not work gets no such volume, and what needs it
    # reports NOT_RUN.
    function New-SmallVolume([string] $FileSystem, [int] $MegaBytes, [string] $Type) {
        try {
            $letter = [char[]](90..68) | Where-Object { -not (Test-Path -LiteralPath "${_}:\") } | Select-Object -First 1
            $image = "$Prepare-$FileSystem.vhd"
            $steps = @(
                "create vdisk file=`"$image`" maximum=$MegaBytes type=$Type"
                "select vdisk file=`"$image`""
                'attach vdisk'
                'create partition primary'
                "format fs=$FileSystem quick label=FTSMALL"
                "assign letter=$letter"
            )
            $list = Join-Path $env:TEMP "fasttagger-$FileSystem.txt"
            Set-Content -LiteralPath $list -Value $steps -Encoding ASCII
            & diskpart.exe /s $list | Out-Null
            if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath "${letter}:\")) { return '' }
            # exFAT has no access control list: everybody can write there as it is.
            if ($FileSystem -eq 'ntfs') {
                & icacls.exe "${letter}:\" /grant '*S-1-1-0:(OI)(CI)F' | Out-Null
                if ($LASTEXITCODE -ne 0) { return '' }
            }
            return "${letter}:\"
        } catch {
            return ''
        }
    }
    $small = New-SmallVolume 'ntfs' 96 'fixed'
    # The whole recovery suite runs on this one, many tests at a time: its size is not what is tested.
    $exfat = New-SmallVolume 'exfat' 2048 'expandable'
    # The root of a sync of Windows' Cloud Files API, which OneDrive and its kind use: a folder that a
    # synchronisation program manages, as far as the system knows. No program is behind it, and
    # nothing in it is ever fetched from anywhere. Empty when this machine makes none.
    function New-SyncRoot([string] $Folder) {
        try {
            Add-Type -Namespace FastTaggerTest -Name CloudFiles -MemberDefinition @'
[StructLayout(LayoutKind.Sequential)]
public struct Registration {
    public uint StructSize;
    [MarshalAs(UnmanagedType.LPWStr)] public string ProviderName;
    [MarshalAs(UnmanagedType.LPWStr)] public string ProviderVersion;
    public IntPtr SyncRootIdentity;
    public uint SyncRootIdentityLength;
    public IntPtr FileIdentity;
    public uint FileIdentityLength;
    public Guid ProviderId;
}
[StructLayout(LayoutKind.Sequential)]
public struct Policies {
    public uint StructSize;
    public ushort Hydration, HydrationModifier, Population, PopulationModifier;
    public uint InSync, HardLink, PlaceholderManagement;
}
[DllImport("cldapi.dll", CharSet = CharSet.Unicode)]
public static extern int CfRegisterSyncRoot(string path, ref Registration registration, ref Policies policies, uint flags);
'@
            New-Item -ItemType Directory -Force -Path $Folder | Out-Null
            & icacls.exe $Folder /grant '*S-1-1-0:(OI)(CI)F' | Out-Null
            if ($LASTEXITCODE) { return '' }
            $registration = New-Object FastTaggerTest.CloudFiles+Registration
            $registration.StructSize = [Runtime.InteropServices.Marshal]::SizeOf($registration)
            $registration.ProviderName = 'FastTagger tests'
            $registration.ProviderVersion = '1'
            $registration.ProviderId = [Guid]'6c6c3c5e-6e0b-4a53-9a2f-0d7f3c1b5a11'
            $policies = New-Object FastTaggerTest.CloudFiles+Policies
            $policies.StructSize = [Runtime.InteropServices.Marshal]::SizeOf($policies)
            # Always full: what is in the folder is on the disk, and nobody is asked for it.
            $policies.Hydration = 3
            $policies.Population = 3
            $done = [FastTaggerTest.CloudFiles]::CfRegisterSyncRoot($Folder, [ref] $registration, [ref] $policies, 0)
            if ($done -ne 0) { return '' }
            return $Folder
        } catch {
            return ''
        }
    }
    $syncRoot = New-SyncRoot "$Prepare-sync"
    # A folder outside of it, whose folders the tests give the mark of such a program by themselves.
    $marked = "$Prepare-marked"
    New-Item -ItemType Directory -Force -Path $marked | Out-Null
    & icacls.exe $marked /grant '*S-1-1-0:(OI)(CI)F' | Out-Null
    if ($LASTEXITCODE) { $marked = '' }
    'share \\localhost\fasttagger-test'
    "small $small"
    "exfat $exfat"
    "sync-root $syncRoot"
    "marked-folder $marked"
    exit 0
}

if ($Trace) {
    $session = 'fasttagger-file-io'
    # Where the trace itself is written is the administrator's own.
    $recorded = Join-Path $env:TEMP "$session-$PID.etl"
    # The end of a session says what was lost, as numbers; logman only prints text.
    Add-Type -Namespace FastTaggerTest -Name Sessions -MemberDefinition '[DllImport("advapi32.dll", CharSet = CharSet.Unicode)] public static extern uint ControlTraceW(ulong handle, string name, IntPtr properties, uint control);'
    # Ends the session and gives the numbers of lost events and lost buffers, or nothing when there
    # was no such session. The offsets are those of EVENT_TRACE_PROPERTIES in a 64-bit process,
    # which is 120 bytes long; the names of the session and of its file follow it.
    function Stop-Session {
        $size = 120 + 2 * 2048
        $properties = [Runtime.InteropServices.Marshal]::AllocHGlobal($size)
        try {
            [Runtime.InteropServices.Marshal]::Copy((New-Object byte[] $size), 0, $properties, $size)
            [Runtime.InteropServices.Marshal]::WriteInt32($properties, 0, $size)
            [Runtime.InteropServices.Marshal]::WriteInt32($properties, 112, 120)
            [Runtime.InteropServices.Marshal]::WriteInt32($properties, 116, 120 + 2048)
            $status = [FastTaggerTest.Sessions]::ControlTraceW(0, $session, $properties, 1)
            if ($status -ne 0) { return $null }
            return @{
                events = [Runtime.InteropServices.Marshal]::ReadInt32($properties, 88)
                written = [Runtime.InteropServices.Marshal]::ReadInt32($properties, 92)
                buffers = [Runtime.InteropServices.Marshal]::ReadInt32($properties, 96)
            }
        } finally {
            [Runtime.InteropServices.Marshal]::FreeHGlobal($properties)
        }
    }
    # A file appears with its whole text: the other side waits for its name.
    function Set-Answer([string] $Name, [string] $Text) {
        $path = Join-Path $Trace $Name
        [IO.File]::WriteAllText("$path.part", $Text)
        [IO.File]::Move("$path.part", $path)
    }
    # The reader of the trace is compiled: a trace of 10,000 photos holds millions of events of the
    # process, and a loop of PowerShell over EventLogReader took more than half an hour for them.
    # It goes through the file once with the consumer functions of ETW (OpenTrace,
    # ProcessTrace), and asks TDH for the fields of the few kinds of events that it counts. The
    # offsets are those of EVENT_RECORD and EVENT_TRACE_LOGFILEW in a 64-bit process.
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Collections.Specialized;
using System.Runtime.InteropServices;
using System.Text.RegularExpressions;

namespace FastTaggerTest {
    // What the trace holds of one process, between the marks of one of its threads.
    public class FileTrace {
        [UnmanagedFunctionPointer(CallingConvention.Winapi)]
        delegate void EventRecordCallback(IntPtr record);
        [StructLayout(LayoutKind.Sequential)]
        struct Descriptor { public IntPtr Name; public uint ArrayIndex; public uint Reserved; }

        [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern ulong OpenTraceW(IntPtr logfile);
        [DllImport("advapi32.dll")]
        static extern int ProcessTrace(ulong[] handles, int count, IntPtr start, IntPtr end);
        [DllImport("advapi32.dll")]
        static extern int CloseTrace(ulong handle);
        [DllImport("tdh.dll")]
        static extern int TdhGetPropertySize(IntPtr record, int contexts, IntPtr context, int descriptors, ref Descriptor descriptor, out int size);
        [DllImport("tdh.dll")]
        static extern int TdhGetProperty(IntPtr record, int contexts, IntPtr context, int descriptors, ref Descriptor descriptor, int size, IntPtr buffer);

        // Microsoft-Windows-Kernel-File, {edd08927-9cc4-4e65-b970-c2560fb5c289}, as the two halves
        // of the GUID in memory.
        static readonly byte[] Provider = new Guid("edd08927-9cc4-4e65-b970-c2560fb5c289").ToByteArray();
        static readonly long ProviderLow = BitConverter.ToInt64(Provider, 0);
        static readonly long ProviderHigh = BitConverter.ToInt64(Provider, 8);
        static readonly string[] Names = {
            "read_calls", "read_bytes", "write_calls", "write_bytes",
            "paging_read_calls", "paging_read_bytes", "paging_write_calls", "paging_write_bytes",
            "opens", "other_operations"
        };
        const int BufferSize = 65536;

        readonly int process;
        readonly Regex mark;
        readonly List<string> order = new List<string>();
        readonly Dictionary<string, long[]> ownCounts = new Dictionary<string, long[]>();
        readonly Dictionary<string, long[]> allCounts = new Dictionary<string, long[]>();
        readonly Dictionary<string, List<string>> files = new Dictionary<string, List<string>>();
        IntPtr buffer, fileName, ioSize, ioFlags;
        string phase;
        long[] own, all;
        List<string> opened;
        string error;

        public long Thread = -1;
        public long Events;
        public long BuffersInFile;

        FileTrace(int process) {
            this.process = process;
            mark = new Regex(@"\\fasttagger-scale-" + process + "-(begin|end)-([a-z ]+)$");
        }

        public static FileTrace Read(string path, int process) {
            FileTrace trace = new FileTrace(process);
            trace.Run(path);
            return trace;
        }

        // For each phase in its order: the counts of the thread that left the marks, those of the
        // process, and the last parts of the first 20 names that the thread opened.
        public OrderedDictionary Phases() {
            OrderedDictionary phases = new OrderedDictionary();
            foreach (string named in order) {
                OrderedDictionary one = new OrderedDictionary();
                one["window_thread"] = Table(ownCounts[named]);
                one["process"] = Table(allCounts[named]);
                one["files_of_window_thread"] = files[named];
                phases[named] = one;
            }
            return phases;
        }

        static OrderedDictionary Table(long[] counts) {
            OrderedDictionary table = new OrderedDictionary();
            for (int i = 0; i < Names.Length; i++) table[Names[i]] = counts[i];
            return table;
        }

        void Run(string path) {
            const int size = 448;
            IntPtr logfile = Marshal.AllocHGlobal(size);
            IntPtr name = Marshal.StringToHGlobalUni(path);
            buffer = Marshal.AllocHGlobal(BufferSize);
            fileName = Marshal.StringToHGlobalUni("FileName");
            ioSize = Marshal.StringToHGlobalUni("IOSize");
            ioFlags = Marshal.StringToHGlobalUni("IOFlags");
            EventRecordCallback callback = OnEvent;
            try {
                Marshal.Copy(new byte[size], 0, logfile, size);
                Marshal.WriteIntPtr(logfile, 0, name);
                // PROCESS_TRACE_MODE_EVENT_RECORD
                Marshal.WriteInt32(logfile, 28, 0x10000000);
                Marshal.WriteIntPtr(logfile, 424, Marshal.GetFunctionPointerForDelegate(callback));
                ulong handle = OpenTraceW(logfile);
                if (handle == ulong.MaxValue) throw new Exception("OpenTrace: error " + Marshal.GetLastWin32Error());
                try {
                    // The header of the file, which OpenTrace filled in: PointerSize and BuffersWritten.
                    if (Marshal.ReadInt32(logfile, 120 + 44) != 8) throw new Exception("the header of the trace is not where it was looked for");
                    BuffersInFile = Marshal.ReadInt32(logfile, 120 + 36);
                    int status = ProcessTrace(new ulong[] { handle }, 1, IntPtr.Zero, IntPtr.Zero);
                    if (status != 0) throw new Exception("ProcessTrace: error " + status);
                } finally {
                    CloseTrace(handle);
                }
            } finally {
                GC.KeepAlive(callback);
                Marshal.FreeHGlobal(logfile);
                Marshal.FreeHGlobal(name);
                Marshal.FreeHGlobal(buffer);
                Marshal.FreeHGlobal(fileName);
                Marshal.FreeHGlobal(ioSize);
                Marshal.FreeHGlobal(ioFlags);
            }
            if (error != null) throw new Exception(error);
            if (phase != null) throw new Exception("the phase '" + phase + "' does not end");
            if (Thread < 0) throw new Exception("the trace holds no mark");
        }

        // An exception must not leave the callback, which the system calls: the first one ends the
        // counting, and Run throws it.
        void OnEvent(IntPtr record) {
            if (error != null) return;
            try {
                Take(record);
            } catch (Exception e) {
                error = e.Message;
            }
        }

        void Take(IntPtr record) {
            // EVENT_HEADER: ThreadId at 8, ProcessId at 12, ProviderId at 24, the Id of the event at 40.
            if (Marshal.ReadInt32(record, 12) != process) return;
            if (Marshal.ReadInt64(record, 24) != ProviderLow || Marshal.ReadInt64(record, 32) != ProviderHigh) return;
            Events++;
            int id = (ushort) Marshal.ReadInt16(record, 40);
            long thread = (uint) Marshal.ReadInt32(record, 8);
            string file = "";
            if (id == 12) {
                file = Text(record, fileName);
                Match found = mark.Match(file);
                if (found.Success) {
                    if (Thread < 0) Thread = thread;
                    if (thread != Thread) throw new Exception("two threads left marks");
                    string named = found.Groups[2].Value;
                    if (found.Groups[1].Value == "begin") {
                        if (phase != null || ownCounts.ContainsKey(named)) throw new Exception("the phase '" + named + "' begins at a wrong place");
                        phase = named;
                        own = new long[Names.Length];
                        all = new long[Names.Length];
                        opened = new List<string>();
                        order.Add(named);
                        ownCounts[named] = own;
                        allCounts[named] = all;
                        files[named] = opened;
                    } else {
                        if (phase != named) throw new Exception("the phase '" + named + "' ends at a wrong place");
                        phase = null;
                    }
                    return;
                }
            }
            if (phase == null) return;
            long bytes = 0;
            bool paging = false;
            if (id == 15 || id == 16) {
                bytes = Number(record, ioSize);
                // IRP_PAGING_IO
                paging = (Number(record, ioFlags) & 2) != 0;
            }
            Add(all, id, bytes, paging);
            if (thread == Thread) {
                Add(own, id, bytes, paging);
                // Only the last part of a name: the rest may name an account.
                if (file.Length > 0 && opened.Count < 20) opened.Add(file.Substring(file.LastIndexOf('\\') + 1));
            }
        }

        static void Add(long[] counts, int id, long bytes, bool paging) {
            switch (id) {
                case 12: counts[8]++; break;
                case 15:
                    if (paging) { counts[4]++; counts[5] += bytes; } else { counts[0]++; counts[1] += bytes; }
                    break;
                case 16:
                    if (paging) { counts[6]++; counts[7] += bytes; } else { counts[2]++; counts[3] += bytes; }
                    break;
                // The end of an operation, the two records of a name, and the second record of an
                // open that made a file are no operations of their own.
                case 10: case 11: case 24: case 30: break;
                default: counts[9]++; break;
            }
        }

        // A field of the event that is a number of at most 8 bytes.
        long Number(IntPtr record, IntPtr name) {
            Descriptor field = Field(name);
            Marshal.WriteInt64(buffer, 0, 0);
            int status = TdhGetProperty(record, 0, IntPtr.Zero, 1, ref field, 8, buffer);
            if (status != 0) throw new Exception("TdhGetProperty: error " + status);
            return Marshal.ReadInt64(buffer, 0);
        }

        // A field of the event that is a string of UTF-16.
        string Text(IntPtr record, IntPtr name) {
            Descriptor field = Field(name);
            int size;
            int status = TdhGetPropertySize(record, 0, IntPtr.Zero, 1, ref field, out size);
            if (status != 0) throw new Exception("TdhGetPropertySize: error " + status);
            if (size > BufferSize) throw new Exception("a name of " + size + " bytes");
            status = TdhGetProperty(record, 0, IntPtr.Zero, 1, ref field, size, buffer);
            if (status != 0) throw new Exception("TdhGetProperty: error " + status);
            return Marshal.PtrToStringUni(buffer, size / 2).TrimEnd('\0');
        }

        static Descriptor Field(IntPtr name) {
            Descriptor field;
            field.Name = name;
            // ULONG_MAX: the field is no array.
            field.ArrayIndex = uint.MaxValue;
            field.Reserved = 0;
            return field;
        }
    }
}
'@
    # What the trace holds of one process, between the marks of one of its threads, and how long
    # reading it took.
    function Read-Trace([int] $Process, $Lost) {
        $clock = [Diagnostics.Stopwatch]::StartNew()
        $read = [FastTaggerTest.FileTrace]::Read($recorded, $Process)
        $phases = $read.Phases()
        [ordered]@{
            window_thread_id = $read.Thread
            events_of_the_process = $read.Events
            events_lost = $Lost.events
            buffers_lost = $Lost.buffers
            buffers_written = $Lost.written
            trace_bytes = (Get-Item -LiteralPath $recorded).Length
            buffers_in_file = $read.BuffersInFile
            read_seconds = [Math]::Round($clock.Elapsed.TotalSeconds, 1)
            phases = $phases
        } | ConvertTo-Json -Depth 5
    }

    $null = Stop-Session    # what an earlier run may have left
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSec)
    $running = 0
    try {
        while ([DateTime]::UtcNow -lt $deadline -and -not (Test-Path -LiteralPath (Join-Path $Trace 'quit'))) {
            Start-Sleep -Milliseconds 100
            foreach ($request in Get-ChildItem -LiteralPath $Trace -File | Where-Object { $_.Name -match '^[0-9]{1,9}\.(start|stop)$' }) {
                $process, $what = $request.Name -split '\.'
                Remove-Item -LiteralPath $request.FullName
                try {
                    if ($what -eq 'start') {
                        # A process that ended before it said "stop" leaves its trace behind.
                        $null = Stop-Session
                        if (Test-Path -LiteralPath $recorded) { Remove-Item -LiteralPath $recorded }
                        # FILEIO, CREATE, READ and WRITE, and the names of files. The level is informational.
                        & logman.exe start $session -ets -p Microsoft-Windows-Kernel-File 0x3B0 4 -o $recorded -bs 1024 -nb 64 256 | Out-Null
                        if ($LASTEXITCODE) { throw "logman start: exit status $LASTEXITCODE" }
                        $running = [int] $process
                        Set-Answer "$process.started" ''
                    } else {
                        if ($running -ne [int] $process) { throw "process $process is not being traced" }
                        $running = 0
                        $lost = Stop-Session
                        if ($null -eq $lost) { throw 'the session was not there any more' }
                        Set-Answer "$process.json" (Read-Trace ([int] $process) $lost)
                        Remove-Item -LiteralPath $recorded
                        Write-Output "wintest: the file operations of process $process were traced"
                    }
                } catch {
                    Set-Answer "$process.failed" "$_"
                    Write-Output "wintest: the trace of process ${process}: $_"
                }
            }
        }
    } finally {
        $null = Stop-Session
        Remove-Item -LiteralPath $recorded -ErrorAction SilentlyContinue
    }
    exit 0
}

$outDir = Join-Path $Root $Out
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

# What the machine is, for the record of the run. A standard account may not ask the management
# service, so everything here comes from the environment, the registry and .NET.
$version = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$administrator = (New-Object Security.Principal.WindowsPrincipal($identity)).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
Add-Type -AssemblyName Microsoft.VisualBasic
$memory = (New-Object Microsoft.VisualBasic.Devices.ComputerInfo).TotalPhysicalMemory
$drive = New-Object IO.DriveInfo ([IO.Path]::GetPathRoot($Root))
@(
    "system: $($version.ProductName) $($version.DisplayVersion), build $($version.CurrentBuild).$($version.UBR) ($([Environment]::OSVersion.VersionString))"
    "processor: $($env:PROCESSOR_IDENTIFIER), $($env:NUMBER_OF_PROCESSORS) logical processors, $($env:PROCESSOR_ARCHITECTURE)"
    "memory: $([Math]::Round($memory / 1GB, 1)) GB"
    "volume of the tests: $($drive.Name) $($drive.DriveFormat), $($drive.DriveType), $([Math]::Round($drive.AvailableFreeSpace / 1GB, 1)) GB free"
    "account: $(if ($administrator) { 'administrator' } else { 'standard user' })"
) | Set-Content -LiteralPath (Join-Path $outDir 'system.txt') -Encoding UTF8

$env:FASTTAGGER_DEV_RUNTIME_BASE = Join-Path $Root 'runtime'
$env:RUST_BACKTRACE = '1'
if (Test-Path -LiteralPath (Join-Path $Root 'corpus\manifest.toml')) {
    $env:FASTTAGGER_CORPUS = Join-Path $Root 'corpus'
}
if ($OtherVolumes) { $env:FASTTAGGER_TEST_OTHER_VOLUMES = $OtherVolumes }
if ($Share) { $env:FASTTAGGER_TEST_SHARE = $Share }
if ($SyncRoot) { $env:FASTTAGGER_TEST_SYNC_ROOT = $SyncRoot }
if ($OtherOwner) { $env:FASTTAGGER_TEST_OTHER_OWNER = $OtherOwner }
if ($SmallVolume) { $env:FASTTAGGER_TEST_SMALL_VOLUME = $SmallVolume }
if ($HeicDecoders) { $env:FASTTAGGER_TEST_HEIC_DECODERS = $HeicDecoders }
if ($VirusScanner) { $env:FASTTAGGER_TEST_VIRUS_SCANNER = $VirusScanner }

$mapped = ''
if ($Map) {
    # A connection belongs to the logon session that makes it: each SSH command has one of its own,
    # so the runs of this list are made in the session that connects.
    $mapped, $port, $account, $password = $Map -split '\|', 4
    $said = & net.exe use $mapped $password /user:$account /TCPPORT:$port /persistent:no 2>&1
    if ($LASTEXITCODE) {
        Write-Output "wintest: the share $mapped could not be connected: $said"
        exit 1
    }
    # A standard account may not ask the management service, which Get-SmbConnection does; net use
    # says what the connection is.
    & net.exe use $mapped 2>&1 | Set-Content -LiteralPath (Join-Path $outDir 'connection.txt') -Encoding UTF8
    Write-Output "wintest: connected to $mapped at port $port"
    New-Item -ItemType Directory -Force -Path "$mapped\photos", "$mapped\volume" | Out-Null
}

$failed = 0
$results = Join-Path $outDir 'results.tsv'
Set-Content -LiteralPath $results -Value $null
foreach ($line in Get-Content -LiteralPath (Join-Path $Root $Manifest)) {
    if (-not $line.Trim()) { continue }
    $name, $program, $package, $arguments, $environment = $line -split "`t"
    $exe = Join-Path $Root "bin\$program.exe"
    $log = Join-Path $outDir "$name.log"
    $folder = Join-Path $Root "src\$package"
    $env:CARGO_MANIFEST_DIR = $folder
    # A variable of the run takes the place of one of the whole list until the run ends.
    $set = @{}
    foreach ($pair in ($environment -split '\|')) {
        if (-not $pair) { continue }
        $variable, $value = $pair -split '=', 2
        $set[$variable] = [Environment]::GetEnvironmentVariable($variable, 'Process')
        [Environment]::SetEnvironmentVariable($variable, $value.Replace('%OUT%', $outDir), 'Process')
    }
    # cmd.exe writes both output streams to one file, in the order in which they were written.
    $command = "/d /s /c `"`"$exe`" $arguments > `"$log`" 2>&1`""
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $process = Start-Process -FilePath $env:ComSpec -ArgumentList $command -WorkingDirectory $folder -NoNewWindow -PassThru
    $null = $process.Handle   # without this, Windows PowerShell forgets the exit status
    if ($process.WaitForExit($TimeoutSec * 1000)) {
        $code = $process.ExitCode
    } else {
        # The time limit: the test program, and a second process of it that a test started, are
        # ended by their name.
        Get-Process -Name $program -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
        $process.WaitForExit(10000) | Out-Null
        Add-Content -LiteralPath $log -Value "wintest: ended after the time limit of $TimeoutSec s"
        $code = 124
    }
    $watch.Stop()
    foreach ($variable in $set.Keys) { [Environment]::SetEnvironmentVariable($variable, $set[$variable], 'Process') }
    Add-Content -LiteralPath $results -Value ("{0}`t{1}`t{2:F1}" -f $name, $code, $watch.Elapsed.TotalSeconds)
    Write-Output ("wintest: {0}: exit {1} after {2:F1} s" -f $name, $code, $watch.Elapsed.TotalSeconds)
    if ($code -ne 0) { $failed++ }
}
if ($mapped) {
    # What the runs left there stays with the server, whose volume goes with it.
    & net.exe use $mapped /delete /y 2>&1 | Out-Null
}
exit ([Math]::Min($failed, 1))
