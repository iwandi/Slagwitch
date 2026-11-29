# Links a Slang LLVM object (slangc -target object-code -emit-cpu-via-llvm) into a DLL
# that exports every kernel entry point (`name`, `name_Group`).
#
#   powershell -File tools\link-kernel-dll.ps1 -Obj kernels.obj -Out kernels.dll
#
# slangc's shader-sharedlib target always uses the MSVC C++ downstream, even with
# -emit-cpu-via-llvm; the LLVM path only produces objects, so we link them ourselves.
param(
    [Parameter(Mandatory)][string]$Obj,
    [Parameter(Mandatory)][string]$Out
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'msvc-env.ps1') | Out-Null

# Defined (SECTn), external symbols that are entry points: skip Slang-mangled internals
# (_S...) and CRT markers.
$exports = dumpbin /nologo /symbols $Obj |
    Where-Object { $_ -match 'SECT[0-9A-F]+\s+notype \(\)\s+External\s+\|\s+(\S+)$' } |
    ForEach-Object { $Matches[1] } |
    Where-Object { $_ -notmatch '^_S' }
if (-not $exports) { throw "no entry points found in $Obj" }

$args = @('/nologo', '/DLL', "/OUT:$Out", $Obj, 'libcmt.lib', 'kernel32.lib') + ($exports | ForEach-Object { "/EXPORT:$_" })
link @args
if ($LASTEXITCODE) { throw "link failed for $Obj" }
Write-Host "linked $Out with $($exports.Count) exports"
