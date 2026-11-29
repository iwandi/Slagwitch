# Compiles the se-import shim (crates\se-import\shim\se_assimp.cpp) against the self-built Assimp
# (tools\build-assimp.ps1) into a static library. Called by crates\se-import\build.rs.
#   powershell -File tools\build-assimp-shim.ps1 -Out <dir> [-Version 6.0.6]
param(
    [Parameter(Mandatory = $true)][string]$Out,
    [string]$Version = '6.0.6'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'msvc-env.ps1') | Out-Null
$assimp = Join-Path $root "third_party\assimp-$Version"
$src = Join-Path $root 'crates\se-import\shim\se_assimp.cpp'
New-Item -ItemType Directory -Force $Out | Out-Null
$obj = Join-Path $Out 'se_assimp.obj'
# /MD: the DLL C runtime, as Rust's MSVC targets and the Assimp build use
cl /nologo /c /O2 /MD /EHsc /std:c++17 /I "$assimp\include" /Fo"$obj" $src
if ($LASTEXITCODE) { throw "shim compile failed" }
lib /nologo /OUT:"$(Join-Path $Out 'se_assimp.lib')" $obj
if ($LASTEXITCODE) { throw "shim lib failed" }
