# Measures one clipboard history manager on Windows. The method is in docs/performance.md.
#
# It overwrites the clipboard, and after each run it deletes the program's data folder.
# It refuses to start if that folder already exists or the program is already running,
# so use it on a throwaway machine or account.
#
# Example:
#   ./scripts/bench.ps1 -Program C:\x\tool\tool.exe `
#       -Database '%APPDATA%\tool\history.db' -Table clips
param(
    # The program, alone in its own folder. Each run starts a fresh copy of that folder.
    [string]$Program,
    # Defaults to the program's file name, as does -Label.
    [string]$ProcessName,
    # Where its history can be: SQLite files, %VARS% expanded, {app} is the program's folder.
    [string[]]$Database,
    # The table that gets one row per copy. The first name that exists is used.
    [string[]]$Table,
    [string]$Label,
    [string[]]$Arguments = @(),
    # The virtual key codes of the hotkey that shows the window. Without it, no window time.
    [int[]]$Hotkey = @(),
    # Called again with the same folder and label, it adds its runs to the earlier ones, so that
    # several programs can take turns.
    [string]$Out = 'bench-out',
    [int]$Runs = 3,
    [int]$Texts = 64,
    [int]$Images = 16,
    [int]$Seed = 20261225,
    [int]$SettleSeconds = 5,
    [int]$IdleSeconds = 60,
    # How often the window is opened.
    [int]$Openings = 6,
    # Pause after each recorded copy.
    [int]$GapMilliseconds = 1000,
    # Sleep between two looks for a new row. The same for every program.
    [int]$PollMilliseconds = 5,
    [switch]$SelfTest
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3

function Get-Spread([double[]]$Values) {
    $s = @($Values | Sort-Object)
    $mid = [int][math]::Floor($s.Count / 2)
    $median = if ($s.Count % 2) { $s[$mid] } else { ($s[$mid - 1] + $s[$mid]) / 2 }
    [ordered]@{ median = $median; min = $s[0]; max = $s[-1] }
}

# The same bytes for every program: only the seed decides them.
function New-ClipSet([int]$Seed, [int]$Texts, [int]$Images) {
    $random = [System.Random]::new($Seed)
    $words = 'the', 'build', 'river', 'note', 'table', 'green', 'copy', 'paste', 'window', 'value',
        'return', 'letter', 'monday', 'invoice', 'server', 'garden', 'quick', 'result', 'page', 'line'
    $clips = [System.Collections.Generic.List[object]]::new()
    for ($i = 0; $i -lt $Texts; $i++) {
        # Mostly short, some a page long, a few large.
        $length = if ($i % 40 -eq 39) { 100000 } elseif ($i % 10 -eq 9) { 4000 } else { $random.Next(20, 300) }
        $text = [System.Text.StringBuilder]::new("clip $i ")
        while ($text.Length -lt $length) { [void]$text.Append($words[$random.Next($words.Count)]).Append(' ') }
        $clips.Add([pscustomobject]@{ Kind = 'text'; Data = [System.Text.Encoding]::Unicode.GetBytes($text.ToString() + "`0") })
    }
    $sizes = @(@(320, 200), @(640, 400), @(800, 450), @(1280, 720), @(1920, 1080))
    for ($i = 0; $i -lt $Images; $i++) {
        $width, $height = $sizes[$i % $sizes.Count]
        $clips.Add([pscustomobject]@{ Kind = 'image'; Data = New-Dib $random $width $height })
    }
    , $clips
}

# A CF_DIB that looks roughly like a screenshot: flat blocks and a band of noise.
function New-Dib([System.Random]$Random, [int]$Width, [int]$Height) {
    $stride = [int]([math]::Floor(($Width * 3 + 3) / 4) * 4)
    $dib = [byte[]]::new(40 + $stride * $Height)
    $header = 40, $Width, $Height
    for ($i = 0; $i -lt 3; $i++) { [BitConverter]::GetBytes([int]$header[$i]).CopyTo($dib, $i * 4) }
    $dib[12] = 1
    $dib[14] = 24
    $row = [byte[]]::new($stride)
    for ($top = 0; $top -lt $Height; $top += 20) {
        for ($left = 0; $left -lt $Width; ) {
            $run = $Random.Next(8, 200)
            $b, $g, $r = $Random.Next(256), $Random.Next(256), $Random.Next(256)
            for ($x = $left; $x -lt [math]::Min($left + $run, $Width); $x++) {
                $row[$x * 3] = $b; $row[$x * 3 + 1] = $g; $row[$x * 3 + 2] = $r
            }
            $left += $run
        }
        for ($y = $top; $y -lt [math]::Min($top + 20, $Height); $y++) { [Array]::Copy($row, 0, $dib, 40 + $y * $stride, $stride) }
    }
    $noise = [byte[]]::new($stride * [int]($Height / 10))
    $Random.NextBytes($noise)
    [Array]::Copy($noise, 0, $dib, 40, $noise.Length)
    , $dib
}

function Get-SetHash($Clips) {
    $hash = [System.Security.Cryptography.IncrementalHash]::CreateHash('SHA256')
    foreach ($clip in $Clips) { $hash.AppendData($clip.Data) }
    [Convert]::ToHexString($hash.GetHashAndReset()).ToLower()
}

if ($SelfTest) {
    $spread = Get-Spread 5, 1, 9
    if ($spread.median -ne 5 -or $spread.min -ne 1 -or $spread.max -ne 9) { throw 'median of 3 is wrong' }
    if ((Get-Spread 4, 2).median -ne 3) { throw 'median of 2 is wrong' }
    $a = New-ClipSet 1 40 5
    if ($a.Count -ne 45) { throw 'wrong number of clips' }
    if ((Get-SetHash $a) -ne (Get-SetHash (New-ClipSet 1 40 5))) { throw 'the same seed gave other bytes' }
    if ((Get-SetHash $a) -eq (Get-SetHash (New-ClipSet 2 40 5))) { throw 'the seed changes nothing' }
    if ($a[40].Data.Length -ne 40 + 960 * 200) { throw 'wrong image size' }
    'self test passed'
    return
}

foreach ($name in 'Program', 'Database', 'Table') {
    if (-not (Get-Variable $name -ValueOnly)) { throw "-$name is required" }
}
if (-not $ProcessName) { $ProcessName = [System.IO.Path]::GetFileNameWithoutExtension($Program) }
if (-not $Label) { $Label = $ProcessName }

Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class Bench {
    [DllImport("user32.dll", SetLastError = true)] static extern bool OpenClipboard(IntPtr owner);
    [DllImport("user32.dll")] static extern bool EmptyClipboard();
    [DllImport("user32.dll")] static extern bool CloseClipboard();
    [DllImport("user32.dll", SetLastError = true)] static extern IntPtr SetClipboardData(uint format, IntPtr memory);
    [DllImport("kernel32.dll")] static extern IntPtr GlobalAlloc(uint flags, UIntPtr bytes);
    [DllImport("kernel32.dll")] static extern IntPtr GlobalLock(IntPtr memory);
    [DllImport("kernel32.dll")] static extern bool GlobalUnlock(IntPtr memory);

    public static void Put(IntPtr owner, uint format, byte[] data) {
        for (int i = 0; !OpenClipboard(owner); i++) {
            if (i == 500) throw new Exception("the clipboard stayed busy");
            Thread.Sleep(5);
        }
        try {
            EmptyClipboard();
            if (data == null) return;
            IntPtr memory = GlobalAlloc(2, (UIntPtr)data.Length);
            Marshal.Copy(data, 0, GlobalLock(memory), data.Length);
            GlobalUnlock(memory);
            if (SetClipboardData(format, memory) == IntPtr.Zero) throw new Exception("SetClipboardData failed");
        } finally { CloseClipboard(); }
    }

    [DllImport("winmm.dll")] public static extern uint timeBeginPeriod(uint milliseconds);

    // A job object holds a program and everything it starts, and keeps the CPU time of
    // processes that have already ended.
    [DllImport("kernel32.dll")] static extern IntPtr CreateJobObjectW(IntPtr attributes, IntPtr name);
    [DllImport("kernel32.dll")] static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
    [DllImport("kernel32.dll")] static extern bool TerminateJobObject(IntPtr job, uint code);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll")] static extern bool QueryInformationJobObject(IntPtr job, int kind, byte[] into, int bytes, IntPtr used);

    public static IntPtr NewJob(IntPtr process) {
        IntPtr job = CreateJobObjectW(IntPtr.Zero, IntPtr.Zero);
        if (!AssignProcessToJobObject(job, process)) throw new Exception("cannot put the program in a job");
        return job;
    }

    public static double JobCpuMilliseconds(IntPtr job) {
        var data = new byte[48];
        if (!QueryInformationJobObject(job, 1, data, data.Length, IntPtr.Zero)) throw new Exception("no job times");
        return (BitConverter.ToInt64(data, 0) + BitConverter.ToInt64(data, 8)) / 10000.0;
    }

    public static int[] JobProcesses(IntPtr job) {
        var data = new byte[8 + IntPtr.Size * 512];
        if (!QueryInformationJobObject(job, 3, data, data.Length, IntPtr.Zero)) throw new Exception("no job processes");
        var ids = new int[BitConverter.ToInt32(data, 4)];
        for (int i = 0; i < ids.Length; i++) ids[i] = (int)BitConverter.ToInt64(data, 8 + 8 * i);
        return ids;
    }

    public static void EndJob(IntPtr job) { TerminateJobObject(job, 0); CloseHandle(job); }

    [StructLayout(LayoutKind.Explicit, Size = 40)] struct Input {
        [FieldOffset(0)] public uint Type;
        [FieldOffset(8)] public ushort Key;
        [FieldOffset(12)] public uint Flags;
    }
    [DllImport("user32.dll")] static extern uint SendInput(uint count, Input[] inputs, int size);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);

    // Presses the keys in order and lets them go in reverse.
    public static bool Press(int[] keys) {
        var inputs = new Input[keys.Length * 2];
        for (int i = 0; i < inputs.Length; i++) {
            bool up = i >= keys.Length;
            inputs[i].Type = 1;
            inputs[i].Key = (ushort)keys[up ? inputs.Length - 1 - i : i];
            inputs[i].Flags = up ? 2u : 0u;
        }
        return SendInput((uint)inputs.Length, inputs, Marshal.SizeOf(typeof(Input))) == inputs.Length;
    }

    delegate bool EachWindow(IntPtr window, IntPtr state);
    [StructLayout(LayoutKind.Sequential)] struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] static extern bool EnumWindows(EachWindow each, IntPtr state);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr window, out Rect rect);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr window, int attribute, out int value, int bytes);

    // True if one of these processes has a window of some size that is shown and not cloaked.
    public static bool HasWindow(int[] processes) {
        bool found = false;
        EnumWindows((window, state) => {
            uint process;
            Rect r;
            int cloaked = 0;
            GetWindowThreadProcessId(window, out process);
            if (Array.IndexOf(processes, (int)process) >= 0 && IsWindowVisible(window) && GetWindowRect(window, out r)
                && r.Right - r.Left >= 100 && r.Bottom - r.Top >= 100) {
                DwmGetWindowAttribute(window, 14, out cloaked, 4);
                if (cloaked == 0) found = true;
            }
            return !found;
        }, IntPtr.Zero);
        return found;
    }

    // The SQLite that ships with Windows, only ever opened read-only.
    [DllImport("winsqlite3.dll")] static extern int sqlite3_open_v2(byte[] path, out IntPtr db, int flags, IntPtr vfs);
    [DllImport("winsqlite3.dll")] static extern int sqlite3_prepare_v2(IntPtr db, byte[] sql, int bytes, out IntPtr statement, IntPtr tail);
    [DllImport("winsqlite3.dll")] static extern int sqlite3_step(IntPtr statement);
    [DllImport("winsqlite3.dll")] static extern IntPtr sqlite3_column_text(IntPtr statement, int column);
    [DllImport("winsqlite3.dll")] static extern int sqlite3_finalize(IntPtr statement);
    [DllImport("winsqlite3.dll")] static extern int sqlite3_close(IntPtr db);

    static byte[] Utf8(string text) { return Encoding.UTF8.GetBytes(text + "\0"); }

    // The first column of every row, or null if the database cannot be read right now.
    public static string[] Query(string path, string sql) {
        IntPtr db = IntPtr.Zero, statement = IntPtr.Zero;
        var rows = new List<string>();
        try {
            if (sqlite3_open_v2(Utf8(path), out db, 1, IntPtr.Zero) != 0) return null;
            if (sqlite3_prepare_v2(db, Utf8(sql), -1, out statement, IntPtr.Zero) != 0) return null;
            int step;
            while ((step = sqlite3_step(statement)) == 100) rows.Add(Marshal.PtrToStringUTF8(sqlite3_column_text(statement, 0)));
            return step == 101 ? rows.ToArray() : null;
        } finally {
            sqlite3_finalize(statement);
            sqlite3_close(db);
        }
    }
}
'@
Add-Type -AssemblyName System.Windows.Forms, System.Drawing

$history = Get-ItemProperty 'HKCU:\Software\Microsoft\Clipboard' -Name EnableClipboardHistory -ErrorAction Ignore
if ($history -and $history.EnableClipboardHistory -eq 1) { throw 'turn Windows clipboard history off first' }
if (Get-Process -Name $ProcessName -ErrorAction Ignore) { throw "$ProcessName is already running" }

$Program = (Resolve-Path $Program).Path
$source = Split-Path $Program
$Out = (New-Item -ItemType Directory -Force $Out).FullName
$app = Join-Path $Out "work-$Label"
$exe = Join-Path $app (Split-Path $Program -Leaf)
$databases = @($Database | ForEach-Object { [Environment]::ExpandEnvironmentVariables($_).Replace('{app}', $app) })
$external = @($databases | Where-Object { -not $_.StartsWith($app) } | ForEach-Object { Split-Path $_ })
foreach ($folder in $external) {
    if (Test-Path $folder) { throw "$folder already exists; this script would delete it" }
}

$window = [System.Windows.Forms.Form]::new()
$owner = $window.Handle
$clips = New-ClipSet $Seed $Texts $Images
$script:found = $null
$script:names = @()
$script:path = $null
$script:job = [IntPtr]::Zero
$script:polls = 0
# Looks at the history that found it busy, to tell a slow program from one that could not be read.
$script:unread = 0
[void][Bench]::timeBeginPeriod(1)

# One cheap look at whether this desktop takes synthetic input at all.
function Test-Input {
    $form = [System.Windows.Forms.Form]::new()
    $box = [System.Windows.Forms.TextBox]::new()
    $form.Controls.Add($box)
    $form.TopMost = $true
    $form.Show()
    [void][Bench]::SetForegroundWindow($form.Handle)
    [void]$box.Focus()
    [System.Windows.Forms.Application]::DoEvents()
    [void][Bench]::Press(@(0x41))
    for ($i = 0; $i -lt 100 -and -not $box.Text; $i++) {
        [System.Windows.Forms.Application]::DoEvents()
        Start-Sleep -Milliseconds 10
    }
    $typed = $box.Text -eq 'a'
    $form.Close()
    $typed
}

function Set-Clip($Clip) {
    [Bench]::Put($owner, $(if ($Clip.Kind -eq 'text') { 13 } else { 8 }), $Clip.Data)
}

function Set-Text([string]$Text) {
    [Bench]::Put($owner, 13, [System.Text.Encoding]::Unicode.GetBytes("$Text`0"))
}

# Rows in the history table: the outside sign that a copy was taken. -1: not readable now.
function Get-RowsNow {
    if (-not $script:path -or -not [System.IO.File]::Exists($script:path)) {
        $script:path = $databases | Where-Object { [System.IO.File]::Exists($_) } | Select-Object -First 1
        if (-not $script:path) { return 0 }
    }
    $path = $script:path
    if (-not $script:found) {
        $script:names = [Bench]::Query($path, "select name from sqlite_master where type='table'")
        $script:found = $Table | Where-Object { $script:names -contains $_ } | Select-Object -First 1
        if (-not $script:found) { return -1 }
    }
    $count = [Bench]::Query($path, "select count(*) from `"$($script:found)`"")
    if ($null -eq $count) { -1 } else { [int]$count[0] }
}

function Get-Rows {
    for ($i = 0; $i -lt 500; $i++) {
        $rows = Get-RowsNow
        if ($rows -ge 0) { return $rows }
        Start-Sleep -Milliseconds 10
    }
    throw "cannot count rows of '$Table' in '$databases'; tables there: $script:names"
}

# Milliseconds until the table has more rows than $Above, or $null after $Milliseconds.
function Wait-Rows([int]$Above, [int]$Milliseconds) {
    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    do {
        $rows = Get-RowsNow
        $seen = $rows -gt $Above
        $script:polls++
        if ($rows -lt 0) { $script:unread++ }
        if ($seen) { break }
        [System.Windows.Forms.Application]::DoEvents()
        [System.Threading.Thread]::Sleep($PollMilliseconds)
    } while ($watch.ElapsedMilliseconds -lt $Milliseconds)
    if ($seen) { $watch.Elapsed.TotalMilliseconds }
}

function Start-Program {
    $options = @{ FilePath = $exe; WorkingDirectory = $app; PassThru = $true }
    if ($Arguments) { $options.ArgumentList = $Arguments }
    # A helper started in the microseconds before this would be missed.
    $script:job = [Bench]::NewJob((Start-Process @options).Handle)
}

# Ends the program and everything it started.
function Stop-Program {
    if ($script:job -eq [IntPtr]::Zero) { return }
    $processes = @(Get-TreeProcesses)
    [Bench]::EndJob($script:job)
    $script:job = [IntPtr]::Zero
    $processes | ForEach-Object { $_.WaitForExit() }
}

function Get-TreeProcesses {
    [Bench]::JobProcesses($script:job) | ForEach-Object { Get-Process -Id $_ -ErrorAction Ignore }
}

# Summed over the program's whole process tree.
function Get-Usage {
    $processes = @(Get-TreeProcesses)
    if (-not $processes) { throw "$ProcessName is not running" }
    $private = 0
    foreach ($process in $processes) {
        $private += (Get-CimInstance Win32_PerfRawData_PerfProc_Process -Filter "IDProcess=$($process.Id)").WorkingSetPrivate
    }
    [pscustomobject]@{
        Private = $private / 1MB
        Commit = ($processes | Measure-Object PrivateMemorySize64 -Sum).Sum / 1MB
        # Each process's own high-water marks since it started, added up.
        PeakWorkingSet = ($processes | Measure-Object PeakWorkingSet64 -Sum).Sum / 1MB
        PeakCommit = ($processes | Measure-Object PeakPagedMemorySize64 -Sum).Sum / 1MB
        Cpu = [Bench]::JobCpuMilliseconds($script:job)
        Processes = @($processes | ForEach-Object ProcessName)
        Threads = ($processes | ForEach-Object { $_.Threads.Count } | Measure-Object -Sum).Sum
        Handles = ($processes | Measure-Object HandleCount -Sum).Sum
        Window = [Bench]::HasWindow([Bench]::JobProcesses($script:job))
    }
}

function Test-Window { [Bench]::HasWindow([Bench]::JobProcesses($script:job)) }

# Waits until the window is shown, or until it is gone. False after $Milliseconds.
function Wait-Window([bool]$Shown, [int]$Milliseconds) {
    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    while ((Test-Window) -ne $Shown) {
        if ($watch.ElapsedMilliseconds -ge $Milliseconds) { return $false }
        [System.Windows.Forms.Application]::DoEvents()
        [System.Threading.Thread]::Sleep(1)
    }
    $true
}

function Save-Screen([string]$Name) {
    $area = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $picture = [System.Drawing.Bitmap]::new($area.Width, $area.Height)
    $graphics = [System.Drawing.Graphics]::FromImage($picture)
    $graphics.CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
    $picture.Save((Join-Path $Out "$Name.png"))
    $graphics.Dispose()
    $picture.Dispose()
}

# Opens and closes the window several times: milliseconds from the hotkey until it is shown, the
# first time apart, and the memory with the window open and after it was closed.
function Measure-Openings {
    $result = @{ First = $null; Later = $null; Open = $null; Closed = $null; Rested = $null }
    if (-not $Hotkey) { return $result }
    $times = @()
    $why = if (-not $inputWorks) { 'the desktop takes no keys' } elseif (Test-Window) { 'one was open already' }
    for ($i = 0; $i -lt $Openings -and -not $why; $i++) {
        $watch = [System.Diagnostics.Stopwatch]::StartNew()
        if (-not [Bench]::Press($Hotkey)) { $why = 'the keys were not sent'; break }
        if (-not (Wait-Window $true 3000)) { $why = 'none was shown within 3 s'; break }
        $times += $watch.Elapsed.TotalMilliseconds
        Start-Sleep -Seconds 1
        if ($i -eq 0) {
            Save-Screen "$Label-window"
            $result.Open = Get-Usage
        }
        # Some close with Esc, some with the hotkey.
        [void][Bench]::Press(@(0x1B))
        if (-not (Wait-Window $false 1000)) { [void][Bench]::Press($Hotkey) }
        if (-not (Wait-Window $false 1000)) { $why = 'it did not close'; break }
        Start-Sleep -Seconds 1
    }
    if ($why) {
        Write-Host "window of $Label, opening $($times.Count + 1): $why"
        Save-Screen "$Label-problem"
        Get-HistoryFiles | Where-Object { $_.Extension -in '.toml', '.ini', '.json' -and $_.Length -lt 4KB } |
            ForEach-Object { Write-Host "$($_.Name):`n$(Get-Content $_ -Raw)" }
    }
    if ($times) { $result.First = $times[0] }
    if ($times.Count -gt 1) { $result.Later = (Get-Spread $times[1..($times.Count - 1)]).median }
    if (-not $why) {
        Start-Sleep -Seconds $SettleSeconds
        $result.Closed = Get-Usage
        # Longer than a program may wait before it gives back what the window used.
        Start-Sleep -Seconds ($IdleSeconds + 10)
        $result.Rested = Get-Usage
    }
    $result
}

# Every file the program made: what is new beside it, and its data folders.
function Get-HistoryFiles {
    $shipped = @(Get-ChildItem $source -Recurse -File | ForEach-Object { [System.IO.Path]::GetRelativePath($source, $_.FullName) })
    Get-ChildItem $app -Recurse -File | Where-Object { [System.IO.Path]::GetRelativePath($app, $_.FullName) -notin $shipped }
    $external | Where-Object { Test-Path $_ } | ForEach-Object { Get-ChildItem $_ -Recurse -File }
}

function Show-NewFiles([datetime]$Since) {
    $app, $env:APPDATA, $env:LOCALAPPDATA | ForEach-Object {
        Get-ChildItem $_ -Recurse -File -ErrorAction Ignore | Where-Object { $_.LastWriteTime -gt $Since }
    } | Where-Object { $_.Name -match '\.(db|sqlite|ini|toml|json|dat|log)' } |
        Select-Object -First 20 | ForEach-Object { Write-Host "new file: $($_.FullName) $($_.Length)" }
}

# Its folder and its data, none of which were there before this script started.
function Remove-Traces {
    foreach ($folder in @($app) + $external) {
        for ($i = 0; (Test-Path $folder) -and $i -lt 20; $i++) {
            Remove-Item $folder -Recurse -Force -ErrorAction Ignore
            Start-Sleep -Milliseconds 250
        }
    }
}

function Invoke-Run {
    Stop-Program
    Remove-Traces
    Copy-Item $source $app -Recurse
    [Bench]::Put($owner, 0, $null)
    $began = Get-Date
    Start-Program
    Start-Sleep -Seconds $SettleSeconds
    $start = Get-Usage

    $missed = 0
    $inARow = 0
    $cpu = @{}
    $copies = @{}
    $record = @{ text = @(); image = @() }
    $slow = @()
    foreach ($kind in 'text', 'image') {
        $before = (Get-Usage).Cpu
        $mine = @($clips | Where-Object Kind -eq $kind)
        foreach ($clip in $mine) {
            $rows = Get-Rows
            $script:unread = 0
            Set-Clip $clip
            $took = Wait-Rows $rows 5000
            if ($null -ne $took) {
                $inARow = 0
                $record[$kind] += $took
                if ($took -gt 200) {
                    $slow += '{0} {1} of {2} bytes: {3:0} ms, not readable {4} times' -f $kind, $record[$kind].Count, $clip.Data.Length, $took, $script:unread
                }
            } else {
                $missed++
                if (++$inARow -eq 3) {
                    Show-NewFiles $began
                    throw "three copies in a row were not recorded ($kind, $(Get-Rows) rows)"
                }
            }
            if ($missed -gt 10) { throw "$missed copies were not recorded" }
            Start-Sleep -Milliseconds $GapMilliseconds
        }
        # Work a program puts off, such as making a thumbnail, still counts.
        Start-Sleep -Seconds 3
        $copies[$kind] = $mine.Count
        $cpu[$kind] = (Get-Usage).Cpu - $before
    }

    # Half a second of looking for a row that will not come, to see how far apart looks are.
    $script:polls = 0
    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    [void](Wait-Rows ([int]::MaxValue) 500)
    $step = $watch.Elapsed.TotalMilliseconds / $script:polls
    $peak = Get-Usage

    Start-Sleep -Seconds $SettleSeconds
    $quiet = (Get-Usage).Cpu
    Start-Sleep -Seconds $IdleSeconds
    $after = Get-Usage
    $files = @(Get-HistoryFiles)
    $rows = Get-Rows

    # Last, because opening the window changes the figures above.
    $opened = Measure-Openings

    Stop-Program
    [Bench]::Put($owner, 0, $null)
    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    Start-Program
    $try = 0
    do {
        Set-Text "start $((Get-Date).Ticks) $try"
        $try++
        if ($watch.Elapsed.TotalSeconds -gt 30) { throw 'nothing was recorded within 30 s of a restart' }
    } until ($null -ne (Wait-Rows $rows 100))
    $startTime = $watch.Elapsed.TotalMilliseconds
    Stop-Program

    [ordered]@{
        privateStartMB = $start.Private
        commitStartMB = $start.Commit
        privateAfterMB = $after.Private
        commitAfterMB = $after.Commit
        peakWorkingSetMB = $peak.PeakWorkingSet
        peakCommitMB = $peak.PeakCommit
        textRecordMs = (Get-Spread $record.text).median
        textRecordMaxMs = (Get-Spread $record.text).max
        imageRecordMs = (Get-Spread $record.image).median
        imageRecordMaxMs = (Get-Spread $record.image).max
        pollStepMs = $step
        windowFirstMs = $opened.First
        windowLaterMs = $opened.Later
        privateOpenMB = $opened.Open?.Private
        commitOpenMB = $opened.Open?.Commit
        privateClosedMB = $opened.Closed?.Private
        privateRestedMB = $opened.Rested?.Private
        commitRestedMB = $opened.Rested?.Commit
        processes = $after.Processes
        startAttempts = $try
        idleCpuMs = $after.Cpu - $quiet
        textCpuMs = $cpu.text / [math]::Max(1, $copies.text)
        imageCpuMs = $cpu.image / [math]::Max(1, $copies.image)
        threads = $after.Threads
        handles = $after.Handles
        startMs = $startTime
        historyMB = ($files | Measure-Object Length -Sum).Sum / 1MB
        missed = $missed
        rows = $rows
        slow = $slow
        # Every copy in its order, rounded.
        textMs = @($record.text | ForEach-Object { [math]::Round($_, 1) })
        imageMs = @($record.image | ForEach-Object { [math]::Round($_, 1) })
        visibleWindow = $start.Window
        files = @($files | ForEach-Object { "$($_.Name) $($_.Length)" })
    }
}

$os = Get-CimInstance Win32_OperatingSystem
$cpuInfo = @(Get-CimInstance Win32_Processor)[0]
$report = [ordered]@{
    label = $Label
    version = (Get-Item $Program).VersionInfo.ProductVersion
    machine = [ordered]@{
        os = "$($os.Caption) $($os.Version)"
        cpu = $cpuInfo.Name.Trim()
        logicalProcessors = $cpuInfo.NumberOfLogicalProcessors
        ramGB = [math]::Round($os.TotalVisibleMemorySize / 1MB, 1)
    }
    set = [ordered]@{ gapMs = $GapMilliseconds; seed = $Seed; texts = $Texts; images = $Images; sha256 = Get-SetHash $clips }
    programMB = (Get-ChildItem $source -Recurse -File | Measure-Object Length -Sum).Sum / 1MB
    runs = @()
    summary = [ordered]@{}
}

$json = Join-Path $Out "$Label.json"
if (Test-Path $json) {
    $earlier = Get-Content $json -Raw | ConvertFrom-Json -AsHashtable
    if ($earlier.set.sha256 -ne $report.set.sha256 -or $earlier.set.gapMs -ne $GapMilliseconds) {
        throw "$json holds runs with other copies"
    }
    $report.runs = @($earlier.runs)
}

$inputWorks = Test-Input
Write-Host "desktop accepts input: $inputWorks"
$report.inputWorks = $inputWorks

$rowsOf = [ordered]@{
    privateStartMB = 'Private working set, idle after start (MB)'
    commitStartMB = 'Commit, idle after start (MB)'
    privateAfterMB = 'Private working set, idle after the copies (MB)'
    commitAfterMB = 'Commit, idle after the copies (MB)'
    peakWorkingSetMB = 'Peak working set up to the end of the copies, shared pages included (MB)'
    peakCommitMB = 'Peak commit up to the end of the copies (MB)'
    textRecordMs = 'Text copy to recorded, median (ms)'
    textRecordMaxMs = 'Text copy to recorded, slowest (ms)'
    imageRecordMs = 'Image copy to recorded, median (ms)'
    imageRecordMaxMs = 'Image copy to recorded, slowest (ms)'
    pollStepMs = 'Polling step while waiting for a record (ms)'
    windowFirstMs = 'Hotkey to window shown, first time (ms)'
    windowLaterMs = "Hotkey to window shown, median of $($Openings - 1) more times (ms)"
    privateOpenMB = 'Private working set, window open (MB)'
    commitOpenMB = 'Commit, window open (MB)'
    privateClosedMB = "Private working set, $SettleSeconds s after the window was closed (MB)"
    privateRestedMB = "Private working set, $($SettleSeconds + $IdleSeconds + 10) s after the window was closed (MB)"
    commitRestedMB = "Commit, $($SettleSeconds + $IdleSeconds + 10) s after the window was closed (MB)"
    idleCpuMs = "CPU time in $IdleSeconds s idle (ms)"
    textCpuMs = 'CPU time per text copy (ms)'
    imageCpuMs = 'CPU time per image copy (ms)'
    threads = 'Threads'
    handles = 'Handles'
    startMs = "Restart with $($Texts + $Images) clips to first copy recorded (ms)"
    historyMB = "History on disk after $($Texts + $Images) copies (MB)"
    missed = 'Copies not recorded'
}

try {
    for ($run = 1; $run -le $Runs; $run++) {
        $report.runs += Invoke-Run
        foreach ($key in $rowsOf.Keys) {
            $values = @($report.runs | ForEach-Object { $_[$key] })
            $report.summary[$key] = if ($values -contains $null) { $null } else { Get-Spread $values }
        }
        # Written after every run, so a job that is cut short still leaves figures.
        $report | ConvertTo-Json -Depth 6 | Set-Content $json
        $lines = @("| Figure | $Label, median (lowest to highest) of $($report.runs.Count) runs |", '|---|---|')
        foreach ($key in $rowsOf.Keys) {
            $s = $report.summary[$key]
            if ($null -eq $s) { $lines += "| $($rowsOf[$key]) | not measured |"; continue }
            $lines += '| {0} | {1:0.##} ({2:0.##} to {3:0.##}) |' -f $rowsOf[$key], $s.median, $s.min, $s.max
        }
        $lines += '| Program on disk (MB) | {0:0.##} |' -f $report.programMB
        $lines | Set-Content (Join-Path $Out "$Label.md")
        Write-Host "run $run of $Runs done"
        $lines | Write-Host
    }
} finally {
    Stop-Program
    Remove-Traces
}
Get-Content (Join-Path $Out "$Label.md")
