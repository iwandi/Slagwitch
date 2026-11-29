# Imports the MSVC x64 developer environment (cl, link, ml64) into the current PowerShell
# session and puts the VS-bundled CMake + Ninja first on PATH. Dot-source it:
#   . tools\msvc-env.ps1
$ErrorActionPreference = 'Stop'
$installer = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer"
$vs = & "$installer\vswhere.exe" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vs) { throw "No Visual Studio with the C++ x64 toolset found" }
$vcvars = Join-Path $vs 'VC\Auxiliary\Build\vcvars64.bat'
# vcvars calls vswhere itself and expects it on PATH
cmd /c "set `"PATH=$installer;%PATH%`" && `"$vcvars`" >nul && set" | ForEach-Object {
    if ($_ -match '^([^=]+)=(.*)$') { Set-Item -Path "env:$($Matches[1])" -Value $Matches[2] }
}
# Prefer VS-bundled CMake/Ninja over a system CMake (a CMake 4.1.0-rc2 on PATH failed
# to detect an ASM compiler for LLVM).
$cm = Join-Path $vs 'Common7\IDE\CommonExtensions\Microsoft\CMake'
$env:PATH = "$cm\CMake\bin;$cm\Ninja;$env:PATH"
Write-Host "MSVC environment loaded from $vs ($((cmake --version | Select-Object -First 1)))"
