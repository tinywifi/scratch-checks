# Builds small programs that check-imports.ps1 has to refuse, and one it has to
# pass, for both processors.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Set-Location "$PSScriptRoot\..\.."

$work = "$PWD\target\packaging\imports"
$null = New-Item -ItemType Directory -Force $work

# The call never happens, but the program has to import the function to be able to.
$hook = @'
#[link(name = "user32")]
unsafe extern "system" {
    fn HOOK(kind: i32, call: usize, module: usize, thread: u32) -> usize;
}
fn main() {
    if std::env::args().count() > 9 {
        unsafe { HOOK(0, 0, 0, 0) };
    }
}
'@
# Delay-loaded imports are listed apart from the others, so they get cases of
# their own. winhttp.dll is not on the list of DLLs that the check accepts.
$late = @'
#[link(name = "winhttp")]
unsafe extern "system" {
    fn WinHttpCloseHandle(handle: usize) -> i32;
}
fn main() {
    if std::env::args().count() > 9 {
        unsafe { WinHttpCloseHandle(0) };
    }
}
'@
function Delayed([string] $dll) { '-C', "link-arg=/DELAYLOAD:$dll", '-C', 'link-arg=delayimp.lib' }
$cases = @(
    @{ name = 'plain'; source = 'fn main() {}'; static = $true; refusal = $null }
    @{ name = 'hook-w'; source = $hook.Replace('HOOK', 'SetWindowsHookExW'); static = $true; refusal = 'imports SetWindowsHookExW' }
    @{ name = 'hook-a'; source = $hook.Replace('HOOK', 'SetWindowsHookExA'); static = $true; refusal = 'imports SetWindowsHookExA' }
    # Without the C runtime linked in, a program needs vcruntime140.dll.
    @{ name = 'runtime'; source = 'fn main() { println!(); }'; static = $false; refusal = 'needs vcruntime140\.dll' }
    @{ name = 'delayed'; source = $late; static = $true; refusal = 'needs winhttp\.dll'; more = Delayed 'winhttp.dll' }
    @{ name = 'delayed-hook'; source = $hook.Replace('HOOK', 'SetWindowsHookExW'); static = $true; refusal = 'imports SetWindowsHookExW'; more = Delayed 'user32.dll' }
)

foreach ($target in 'x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc') {
    foreach ($case in $cases) {
        $program = "$work\$($case.name)-$target.exe"
        Set-Content "$work\$($case.name).rs" $case.source
        $crt = if ($case.static) { '+crt-static' } else { '-crt-static' }
        $more = if ($case.more) { $case.more } else { @() }
        rustc --edition 2024 --target $target -C "target-feature=$crt" @more -o $program "$work\$($case.name).rs"
        $said = $null
        try { & "$PSScriptRoot\check-imports.ps1" $program } catch { $said = "$_" }
        if ($case.refusal) {
            if ($said -notmatch $case.refusal) { throw "$($case.name) for $target was not refused: $said" }
        } elseif ($said) {
            throw "$($case.name) for $target was refused: $said"
        }
        "ok: $($case.name) for $target"
    }
}
