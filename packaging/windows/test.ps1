# Installs, updates and removes Hoardling for real, clicking through the
# uninstaller's windows. Needs a machine and a desktop without Hoardling.
# Arch is the processor of that machine.
param(
    [Parameter(Mandatory)] [string] $Version,
    [ValidateSet('x64', 'arm64')] [string] $Arch = 'x64'
)
$ErrorActionPreference = 'Stop'
Set-Location "$PSScriptRoot\..\.."

$setup = "$PWD\target\dist\Hoardling-$Version-setup.exe"
$work = "$PWD\target\packaging\test"
$app = "$env:LOCALAPPDATA\Programs\Hoardling"
$exe = "$app\hoardling.exe"
$data = "$env:APPDATA\Hoardling"
$editing = "$env:USERPROFILE\.hoardling"
$menu = "$([Environment]::GetFolderPath('Programs'))\Hoardling.lnk"
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$approved = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run'
$entries = 'Software\Microsoft\Windows\CurrentVersion\Uninstall'

foreach ($key in $run, $approved) {
    if (-not (Test-Path $key)) { $null = New-Item -Force $key }
}
if ((Test-Path $app) -or (Test-Path $data) -or (Test-Path $editing) -or $env:HOARDLING_DATA -or (Get-ItemProperty $run).Hoardling) {
    throw 'Hoardling is installed here, and this test would delete its clips.'
}
if (Test-Path $work) { Remove-Item -Recurse -Force $work }
$null = New-Item -ItemType Directory $work

Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class Desktop {
    delegate bool Each(IntPtr window, IntPtr unused);
    [DllImport("user32.dll")] static extern bool EnumWindows(Each each, IntPtr unused);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr parent, Each each, IntPtr unused);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr SendMessageTimeout(IntPtr window, int message, IntPtr w, StringBuilder l, int flags, int wait, out IntPtr answer);
    [DllImport("user32.dll")] static extern IntPtr SendMessage(IntPtr window, int message, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr window, int message, IntPtr w, IntPtr l);

    static string Text(IntPtr window) {
        var text = new StringBuilder(512);
        IntPtr length;
        SendMessageTimeout(window, 0x000D, (IntPtr)text.Capacity, text, 2, 500, out length);
        return text.ToString();
    }
    // The control with this text, in a visible window with this title.
    public static IntPtr Find(string title, string control) {
        var found = IntPtr.Zero;
        EnumWindows((top, _) => {
            if (!IsWindowVisible(top) || Text(top) != title) return true;
            EnumChildWindows(top, (child, __) => {
                if (Text(child).Replace("&", "") != control) return true;
                found = child;
                return false;
            }, IntPtr.Zero);
            return found == IntPtr.Zero;
        }, IntPtr.Zero);
        return found;
    }
    public static bool Ticked(IntPtr box) { return SendMessage(box, 0x00F0, IntPtr.Zero, IntPtr.Zero) == (IntPtr)1; }
    public static void Click(IntPtr button) { PostMessage(button, 0x00F5, IntPtr.Zero, IntPtr.Zero); }
}
'@

# Stands in for a running Hoardling. It quits when told to, unless it is stubborn.
# It writes down what it was asked and refuses commands it does not know.
$asked = "$work\asked.txt"
$env:STAND_IN_LOG = $asked
Set-Content "$work\stand-in.cs" @'
using System;
using System.IO;
using System.Threading;
static class StandIn {
    static int Main(string[] args) {
        File.AppendAllText(Environment.GetEnvironmentVariable("STAND_IN_LOG"), args[0] + "\n");
        var quit = new EventWaitHandle(false, EventResetMode.ManualReset, "HoardlingStandIn");
        if (args[0] == "quit-for-update") quit.Set();
        else if (args[0] == "stubborn") Thread.Sleep(300000);
        else if (args[0] == "patient") quit.WaitOne(300000);
        else return 2;
        return 0;
    }
}
'@
& "$env:windir\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe "/out:$work\stand-in.exe" "$work\stand-in.cs"

$failed = 0
function Check([string] $what, [bool] $passed) {
    if ($passed) { "ok: $what" } else { "FAILED: $what"; $script:failed++ }
}

function Run([string] $program, [string[]] $options) {
    $process = Start-Process $program $options -PassThru
    $null = $process.Handle
    if (-not $process.WaitForExit(180000)) { throw "$program did not finish" }
    $process.ExitCode
}

# A program that does nothing also ends with 0, so what it says counts.
function VersionOf([string] $program) {
    $process = Start-Process $program '--version' -PassThru -RedirectStandardOutput "$work\said.txt"
    if (-not $process.WaitForExit(180000)) { throw "$program did not finish" }
    "$(Get-Content "$work\said.txt")"
}

function Install([string[]] $more = @()) {
    Run $setup (@('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=`"$work\setup.log`"") + $more)
}

# The uninstaller works from a copy of itself, which outlives the first process.
function WaitForCopy { Get-Process '_unins*' | Wait-Process -Timeout 60 }

function Uninstall {
    Run "$app\unins000.exe" '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=`"$work\uninstall.log`""
    WaitForCopy
}

function StartStandIn([string] $mood = 'patient') {
    Copy-Item "$work\stand-in.exe" $exe -Force
    Start-Process $exe $mood -PassThru
    Start-Sleep 1
}

function WaitFor([string] $title, [string] $control) {
    foreach ($try in 1..150) {
        $found = [Desktop]::Find($title, $control)
        if ($found -ne [IntPtr]::Zero) { return $found }
        Start-Sleep -Milliseconds 200
    }
    throw "no '$control' in a window called '$title'"
}

function UninstallByHand([bool] $tick) {
    Start-Process "$app\unins000.exe"
    $box = WaitFor 'Uninstall Hoardling' 'Delete my clips and settings too'
    Check 'the box starts empty' (-not [Desktop]::Ticked($box))
    if ($tick) {
        [Desktop]::Click($box)
        Start-Sleep 1
        Check 'the box can be ticked' ([Desktop]::Ticked($box))
    }
    [Desktop]::Click((WaitFor 'Uninstall Hoardling' 'Continue'))
    [Desktop]::Click((WaitFor 'Hoardling Uninstall' 'Yes'))
}

function LastWindow {
    [Desktop]::Click((WaitFor 'Hoardling Uninstall' 'OK'))
    WaitForCopy
}

# For clips the uninstaller must not delete: it says where they are, without a box.
function UninstallWithoutBox([string] $folder) {
    Start-Process "$app\unins000.exe"
    $null = WaitFor 'Uninstall' "Your clips and settings are in $folder and stay there."
    Check 'it says where the clips are and shows no box' ([Desktop]::Find('Uninstall Hoardling', 'Delete my clips and settings too') -eq [IntPtr]::Zero)
    [Desktop]::Click((WaitFor 'Uninstall' 'OK'))
    [Desktop]::Click((WaitFor 'Hoardling Uninstall' 'Yes'))
    LastWindow
}

function MakeClips([string] $folder) {
    $null = New-Item -ItemType Directory "$folder\backups"
    Set-Content "$folder\hoardling.db" 'clips'
    Set-Content "$folder\backups\old.db" 'older clips'
}

function Hashes { (Get-ChildItem -Recurse -File $data | Get-FileHash | ForEach-Object { "$($_.Path) $($_.Hash)" }) -join "`n" }

function MenuTarget {
    $folder = (New-Object -ComObject Shell.Application).NameSpace((Split-Path $menu))
    $folder.ParseName((Split-Path -Leaf $menu)).GetLink.Path
}

function LoginEntry { (Get-ItemProperty $run).Hoardling }

# The processor a program was built for, as its header says.
function BuiltFor([string] $program) {
    $bytes = [IO.File]::ReadAllBytes($program)
    $machine = [BitConverter]::ToUInt16($bytes, [BitConverter]::ToInt32($bytes, 0x3C) + 4)
    @{ 0x8664 = 'x64'; 0xAA64 = 'arm64' }[[int] $machine]
}

function CheckRemoved {
    Check 'the program folder is gone' (-not (Test-Path $app))
    Check 'the Start menu entry is gone' (-not (Test-Path $menu))
    Check 'the uninstall entry is gone' (-not (Get-ChildItem "HKCU:\$entries" -ErrorAction Ignore | Where-Object { $_.GetValue('DisplayName') -like 'Hoardling*' }))
}

'== a first install'
MakeClips $data
$before = Hashes
Check 'setup succeeds' ((Install) -eq 0)
Check 'it installed for this user only' ([bool](Select-String 'Administrative install mode: No' "$work\setup.log"))
Check 'the program is there' (Test-Path $exe)
Check "it is the $Arch program" ((BuiltFor $exe) -eq $Arch)
Check 'the licences are there' ((Test-Path "$app\LICENSE.txt") -and (Test-Path "$app\THIRD-PARTY-NOTICES.txt"))
Check 'it is not a portable copy' (-not (Test-Path "$app\portable"))
Check 'the Start menu entry opens it' ((MenuTarget) -eq $exe)
$entry = @(Get-ChildItem "HKCU:\$entries" | Where-Object { $_.GetValue('DisplayName') -like 'Hoardling*' })
Check 'there is one uninstall entry' ($entry.Count -eq 1)
Check 'it names the version' ($entry[0].GetValue('DisplayVersion') -eq $Version)
Check 'it names the publisher' ($entry[0].GetValue('Publisher') -eq 'Hoardling contributors')
Check 'it names the folder' ($entry[0].GetValue('InstallLocation') -eq "$app\")
# In kilobytes, so at least the program itself.
Check 'it names the size' ($entry[0].GetValue('EstimatedSize') -ge (Get-Item $exe).Length / 1KB)
Check 'it says how to remove it silently' ($entry[0].GetValue('QuietUninstallString') -eq "`"$app\unins000.exe`" /SILENT")
Check 'nothing is registered for the whole machine' (-not (Get-ChildItem "HKLM:\$entries", "HKLM:\$($entries -replace 'Software', 'Software\WOW6432Node')" | Where-Object { $_.GetValue('DisplayName') -like 'Hoardling*' }))
Check 'the program has its version details' ((Get-Item $exe).VersionInfo.ProductVersion -eq $Version)
Check 'the program needs no separate C runtime' (-not [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($exe)).ToLower().Contains('vcruntime140'))
Check 'the program says its version' ((VersionOf $exe) -eq "hoardling $Version")
$packaged = (Get-FileHash $exe).Hash

'== updating a running copy'
$process = StartStandIn
Check 'setup succeeds' ((Install) -eq 0)
Check 'the running copy quit' $process.HasExited
Check 'the program was replaced' ((Get-FileHash $exe).Hash -eq $packaged)

'== updating a copy that will not quit'
$process = StartStandIn 'stubborn'
Check 'setup gives up' ((Install) -ne 0)
Check 'the running copy was left alone' (-not $process.HasExited)
Check 'uninstalling gives up' ((Uninstall) -ne 0)
Check 'the running copy was left alone' (-not $process.HasExited)
Check 'the program is still there' ((Test-Path $exe) -and (Test-Path $menu))
Check 'a forced update succeeds' ((Install '/FORCECLOSEAPPLICATIONS') -eq 0)
Check 'the running copy was closed' ($process.WaitForExit(5000))
Check 'the program was replaced' ((Get-FileHash $exe).Hash -eq $packaged)
Check 'no update touched the clips' ((Hashes) -eq $before)

'== a silent uninstall'
Set-ItemProperty $run Hoardling "`"$exe`" --hidden"
Set-ItemProperty $approved Hoardling ([byte[]](3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0))
$process = StartStandIn
Check 'the uninstaller succeeds' ((Uninstall) -eq 0)
Check 'the running copy quit' $process.HasExited
Check 'it was asked to give Win+V back after it quit' (((Get-Content $asked | Select-Object -Last 2) -join ' ') -eq 'quit-for-update give-back-win-v')
CheckRemoved
Check 'the login entry is gone' (-not (LoginEntry) -and -not (Get-ItemProperty $approved).Hoardling)
Check 'the clips were kept' ((Hashes) -eq $before)

'== uninstalling by hand, box left empty'
$null = Install
Set-ItemProperty $run Hoardling '"D:\Portable\hoardling.exe" --hidden'
$null = New-Item -ItemType Directory "$editing\editing\one"
Set-Content "$editing\editing\one\clip.txt" 'changed in another program'
UninstallByHand $false
LastWindow
CheckRemoved
Check 'the clips were kept' ((Hashes) -eq $before)
Check 'a clip changed in another program was kept' (Test-Path "$editing\editing\one\clip.txt")
Check "a portable copy's login entry was kept" ([bool](LoginEntry))
Remove-ItemProperty $run Hoardling

'== uninstalling by hand, box ticked, one file in use'
$null = Install
$inUse = [IO.File]::Open("$data\hoardling.db", 'Open', 'Read', 'None')
UninstallByHand $true
$null = WaitFor 'Uninstall' "Some of your clips or settings could not be deleted. They are still in $data. Another program may be using them."
Check 'it says that clips are left' $true
[Desktop]::Click((WaitFor 'Uninstall' 'OK'))
LastWindow
CheckRemoved
Check 'the file in use is still there' (Test-Path "$data\hoardling.db")
Check 'a clip changed in another program is gone' (-not (Test-Path $editing))
$inUse.Close()

'== uninstalling by hand, box ticked'
$null = Install
$elsewhere = "$work\elsewhere"
MakeClips $elsewhere
$null = New-Item -ItemType Junction "$data\link" -Target $elsewhere
UninstallByHand $true
$null = WaitFor 'Uninstall' 'Something in your clips folder was a link to another place. The files it pointed to are still there. Delete them yourself if you want them gone.'
Check 'it says that linked files are left' $true
[Desktop]::Click((WaitFor 'Uninstall' 'OK'))
LastWindow
CheckRemoved
Check 'the clips are gone' (-not (Test-Path $data))
Check 'a folder linked from there was not emptied' ((Test-Path "$elsewhere\hoardling.db") -and (Test-Path "$elsewhere\backups\old.db"))

'== the clips folder is a link to another folder'
$null = Install
$null = New-Item -ItemType Junction $data -Target $elsewhere
$before = Hashes
UninstallWithoutBox $data
CheckRemoved
Check 'the link and the clips were kept' ($before -and (Hashes) -eq $before)
[IO.Directory]::Delete($data)

'== the clips are where HOARDLING_DATA says'
$null = Install
MakeClips $data
$before = Hashes
$env:HOARDLING_DATA = $elsewhere
UninstallWithoutBox $elsewhere
$env:HOARDLING_DATA = ''
CheckRemoved
Check 'the clips there were kept' (Test-Path "$elsewhere\hoardling.db")
Check 'the usual folder was kept' ((Hashes) -eq $before)

'== a portable marker in the program folder'
$null = Install
Set-Content "$app\portable" ''
MakeClips "$app\data"
Check 'setup refuses to install over it' ((Install) -ne 0)
UninstallWithoutBox "$app\data"
Check 'the program is gone' (-not (Test-Path $exe))
Check 'its clips were kept' (Test-Path "$app\data\hoardling.db")
Check 'the usual folder was kept' ((Hashes) -eq $before)
Remove-Item -Recurse $app

'== setup pointed at a portable copy'
$portable = "$work\portable copy"
$null = New-Item -ItemType Directory $portable
Set-Content "$portable\portable" ''
Check 'setup refuses' ((Install "/DIR=`"$portable`"") -ne 0)
Check 'nothing was added' (((Get-ChildItem $portable).Name -join ' ') -eq 'portable')
CheckRemoved

'== a folder with spaces and other letters'
$app = "$work\Zoë Müller's 東京\Hoardling"
$exe = "$app\hoardling.exe"
Check 'setup succeeds' ((Install "/DIR=`"$app`"") -eq 0)
Check 'the Start menu entry opens it' ((MenuTarget) -eq $exe)
Set-ItemProperty $run Hoardling "`"$exe`" --hidden"
$process = StartStandIn
Check 'an update finds it again' ((Install) -eq 0)
Check 'the running copy quit' $process.HasExited
Check 'the program was replaced' ((Get-FileHash $exe).Hash -eq $packaged)
Check 'the uninstaller succeeds' ((Uninstall) -eq 0)
CheckRemoved
Check 'the login entry is gone' (-not (LoginEntry))
Remove-Item -Recurse $data

'== the portable zip'
Expand-Archive "target\dist\Hoardling-$Version-$Arch-portable.zip" "$work\bärbar"
$files = (Get-ChildItem -Recurse -File "$work\bärbar\Hoardling").Name | Sort-Object
Check 'it has the program, both licence files and the marker' (($files -join ' ') -eq 'hoardling.exe LICENSE.txt portable THIRD-PARTY-NOTICES.txt')
Check "its program is the $Arch one" ((BuiltFor "$work\bärbar\Hoardling\hoardling.exe") -eq $Arch)
Check 'its program says its version' ((VersionOf "$work\bärbar\Hoardling\hoardling.exe") -eq "hoardling $Version")

'== the program itself, which had a stand-in above'
$exe = "$work\bärbar\Hoardling\hoardling.exe"
$process = Start-Process $exe '--hidden' -PassThru
$null = $process.Handle
Start-Sleep 10
Check 'it starts and stays' (-not $process.HasExited)
Check 'the portable copy keeps its clips beside itself' (Test-Path "$work\bärbar\Hoardling\data\hoardling.db")
Check 'it takes the command to quit' ((Run $exe 'quit') -eq 0)
Check 'it has quit' ($process.WaitForExit(10000))
if (-not $process.HasExited) { $process.Kill() }

if ($failed) { throw "$failed checks failed" }
