# Fails if a program imports a keyboard or mouse hook, which antivirus and
# anti-cheat programs take for spying, or a DLL that Windows might not have.
param([Parameter(Mandatory)] [string[]] $Programs)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

# Every one of these is part of every Windows 10 and 11. Before adding a name,
# make sure the same is true of it. The api-ms-win names are Windows too.
$windows = @(
    'advapi32', 'bcrypt', 'bcryptprimitives', 'combase', 'comctl32', 'comdlg32', 'crypt32',
    'd2d1', 'd3d11', 'dwmapi', 'dwrite', 'dxgi', 'gdi32', 'imm32', 'iphlpapi', 'kernel32', 'msimg32',
    'ncrypt', 'ntdll', 'ole32', 'oleacc', 'oleaut32', 'opengl32', 'powrprof', 'propsys',
    'psapi', 'rpcrt4', 'secur32', 'setupapi', 'shcore', 'shell32', 'shlwapi',
    'uiautomationcore', 'user32', 'userenv', 'uxtheme', 'version', 'windowscodecs', 'winmm',
    'ws2_32', 'wtsapi32'
) | ForEach-Object { "$_.dll" }

$dumpbin = & "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * `
    -find 'VC\Tools\MSVC\**\bin\Hostx64\x64\dumpbin.exe' | Select-Object -Last 1

$wrong = foreach ($program in $Programs) {
    # Lists delay-loaded DLLs as well.
    $imports = & $dumpbin /nologo /imports $program
    $libraries = @($imports -match '^ {4}\S+\.(dll|drv|cpl|ocx|exe)$' | ForEach-Object { $_.Trim().ToLower() })
    # Everything imports something, so an empty list means the output was not understood.
    if (-not $libraries) { throw "no imports found in $program" }
    foreach ($hook in $imports -match '\bSetWindowsHookEx[AW]\b') {
        "$program imports $(($hook.Trim() -split '\s+')[-1])"
    }
    foreach ($library in $libraries) {
        if ($library -notin $windows -and $library -notmatch '^api-ms-win-') {
            "$program needs $library, which is not known to come with Windows"
        }
    }
    "checked $program ($($libraries.Count) libraries)" | Write-Host
}
if ($wrong) { throw ($wrong -join "`n") }
