# Compiles the se-font shim (crates\se-font\shim\se_msdf.cpp) against the self-built msdfgen and
# FreeType (tools\build-msdfgen.ps1, tools\build-freetype.ps1) into a static library. Called by
# crates\se-font\build.rs.
#   powershell -File tools\build-msdf-shim.ps1 -Out <dir> [-Version 1.13.1] [-FreetypeVersion 2.15.0]
param(
    [Parameter(Mandatory = $true)][string]$Out,
    [string]$Version = '1.13.1',
    [string]$FreetypeVersion = '2.15.0'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'msvc-env.ps1') | Out-Null
$msdfgen = Join-Path $root "third_party\msdfgen-$Version"
$freetype = Join-Path $root "third_party\freetype-$FreetypeVersion"
$src = Join-Path $root 'crates\se-font\shim\se_msdf.cpp'
New-Item -ItemType Directory -Force $Out | Out-Null
$obj = Join-Path $Out 'se_msdf.obj'
# /MD: the DLL C runtime, as Rust's MSVC targets and the library builds use
cl /nologo /c /O2 /MD /EHsc /std:c++17 /I "$msdfgen\include" /I "$msdfgen\include\msdfgen" /I "$freetype\include\freetype2" /Fo"$obj" $src
if ($LASTEXITCODE) { throw "shim compile failed" }
lib /nologo /OUT:"$(Join-Path $Out 'se_msdf.lib')" $obj
if ($LASTEXITCODE) { throw "shim lib failed" }
