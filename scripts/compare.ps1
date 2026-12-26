# Measures Hoardling, Ditto and SparkClip on one Windows machine with bench.ps1, which says what
# that does to the clipboard and to their data. The programs take turns, so that a change of the
# machine during the run meets all of them.
#
# Example:
#   ./scripts/compare.ps1 -Hoardling target\x86_64-pc-windows-msvc\release\hoardling.exe
param(
    # Without it only the other two are measured.
    [string]$Hoardling,
    [string]$Out = 'bench-out',
    [int]$Rounds = 3,
    # Who has the first turn on the machine, when nothing has been loaded yet.
    [string]$First = 'Hoardling',
    # More arguments for bench.ps1, such as @{ Texts = 450; GapMilliseconds = 500 }.
    [hashtable]$More = @{}
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3

# The release builds of the others, pinned by version and hash. Never committed.
$programs = @(
    @{
        Exe = 'Ditto\Ditto.exe'
        Url = 'https://github.com/sabrogden/Ditto/releases/download/3.25.113.0/DittoPortable_3_25_113_0.zip'
        Sha256 = 'c21dc05f27f744813e0f19d2d20842546baea160ab366382548aa283e2636216'
        Options = @{
            Label = 'Ditto'
            Database = '{app}\Ditto.db', '%APPDATA%\Ditto\Ditto.db'
            Table = 'Main'
            Hotkey = 0x11, 0xC0 # Ctrl+`
        }
    }
    @{
        Exe = 'sparkclip.exe'
        Url = 'https://github.com/rostikowb/sparkclip/releases/download/v0.1.4/sparkclip.exe'
        Sha256 = '1aecb2749dc3295acaf22300190b80f1715a02074e05f19d9bc2c6a8bc8c4763'
        Options = @{
            Label = 'SparkClip'
            Database = '%APPDATA%\SparkClip\history.db', '%LOCALAPPDATA%\SparkClip\history.db', '{app}\history.db'
            Table = 'clips', 'history', 'items', 'entries', 'clipboard_items', 'clipboard_history'
            Arguments = '--minimized'
            Hotkey = 0x5B, 0x56 # Win+V
        }
    }
)
if ($Hoardling) {
    $programs = @(@{
        Exe = 'hoardling.exe'
        Built = (Resolve-Path $Hoardling).Path
        Options = @{
            Label = 'Hoardling'
            Database = '%APPDATA%\Hoardling\hoardling.db'
            Table = 'clips'
            Arguments = '--hidden'
            Hotkey = 0x12, 0x10, 0x56 # Alt+Shift+V
        }
    }) + $programs
}

& "$PSScriptRoot/bench.ps1" -SelfTest
$Out = (New-Item -ItemType Directory -Force $Out).FullName

foreach ($program in $programs) {
    $folder = (New-Item -ItemType Directory -Force (Join-Path $Out "programs/$($program.Options.Label)")).FullName
    $program.Path = Join-Path $folder $program.Exe
    if ($program.ContainsKey('Built')) { Copy-Item $program.Built $program.Path; continue }
    $file = Join-Path $Out (Split-Path $program.Url -Leaf)
    Invoke-WebRequest $program.Url -OutFile $file
    if ((Get-FileHash $file).Hash -ne $program.Sha256) { throw "$file has another hash" }
    if ($file.EndsWith('.zip')) { Expand-Archive $file $folder -Force } else { Copy-Item $file $program.Path }
}

# To see that each one was measured and nothing else.
Get-ChildItem (Join-Path $Out programs) -Recurse -File -Filter *.exe |
    ForEach-Object { Write-Host "$($_.Name) $($_.Length) bytes $((Get-FileHash $_).Hash)" }

$start = [math]::Max(0, @($programs.Options.Label).IndexOf($First))
$failed = @()
for ($round = 0; $round -lt $Rounds; $round++) {
    # Another program goes first in every round.
    for ($i = 0; $i -lt $programs.Count; $i++) {
        $program = $programs[($start + $round + $i) % $programs.Count]
        $options = $program.Options
        Write-Host "round $($round + 1) of $Rounds, $($options.Label), $(Get-Date -Format HH:mm:ss)"
        try {
            & "$PSScriptRoot/bench.ps1" @options @More -Program $program.Path -Runs 1 -Out $Out | Out-Null
        } catch {
            Write-Host "$($options.Label) failed: $_"
            Write-Host $_.ScriptStackTrace
            $failed += "$($options.Label) in round $($round + 1)"
        }
    }
}
if ($failed) { throw "not measured: $($failed -join ', ')" }
