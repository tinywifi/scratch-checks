# Builds hoardling.exe for release, with its icon and version details.
param(
    [Parameter(Mandatory)] [string] $Version,
    [ValidateSet('x64', 'arm64')] [string] $Arch = 'x64'
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Set-Location "$PSScriptRoot\..\.."

$target = @{ x64 = 'x86_64-pc-windows-msvc'; arm64 = 'aarch64-pc-windows-msvc' }[$Arch]
$work = New-Item -ItemType Directory -Force "target\packaging\$Arch"
$numbers = ($Version -replace '-.*').Replace('.', ',') + ',0'
$icon = "$PWD\packaging\icon\hoardling.ico".Replace('\', '\\')
@"
1 ICON "$icon"
1 VERSIONINFO
FILEVERSION $numbers
PRODUCTVERSION $numbers
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Hoardling contributors"
      VALUE "FileDescription", "Hoardling"
      VALUE "FileVersion", "$Version"
      VALUE "ProductName", "Hoardling"
      VALUE "ProductVersion", "$Version"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"@ | Set-Content "$work\hoardling.rc"
$rc = Get-Item "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\rc.exe" | Select-Object -Last 1
& $rc /nologo /c65001 /fo "$work\hoardling.res" "$work\hoardling.rc"

# The C runtime is linked in, so nobody has to install it first. This replaces the flags in
# .cargo/config.toml, so the one for ARM is repeated.
$env:RUSTFLAGS = '-C target-feature=+crt-static' + $(if ($Arch -eq 'arm64') { ',+aes' })
# DEPENDENTLOADFLAG makes Windows take the libraries the program imports from System32 only, never from beside it.
cargo rustc --release --locked -p hoardling --bin hoardling --target $target -- `
    -C "link-arg=$work\hoardling.res" `
    -C "link-arg=/DEPENDENTLOADFLAG:0x800"
