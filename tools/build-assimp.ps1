# Builds Assimp from source as a static library for the asset importer (crates/se-import), with
# the DLL C runtime (/MD) that Rust's MSVC targets link against. No prebuilt binaries:
#   - importers: glTF, FBX, OBJ, Collada, PLY, STL (ASSIMP_BUILD_ALL_IMPORTERS_BY_DEFAULT=OFF)
#   - no exporters, tools, tests or samples; the bundled zlib
#
#   powershell -File tools\build-assimp.ps1
#
# Source:  third_party\src\assimp  (git tag v6.0.6)
# Install: third_party\assimp-<version>
param(
    [string]$Version = '6.0.6',
    [string]$Config = 'Release'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'msvc-env.ps1')

$src = Join-Path $root 'third_party\src\assimp'
$build = Join-Path $root 'third_party\build\assimp'
$prefix = Join-Path $root "third_party\assimp-$Version"

if (-not (Test-Path $src)) {
    git clone --depth 1 --branch "v$Version" https://github.com/assimp/assimp.git $src
    if ($LASTEXITCODE) { throw "git clone failed" }
}

$importers = 'GLTF', 'FBX', 'OBJ', 'COLLADA', 'PLY', 'STL'
$args = @(
    '-S', $src, '-B', $build, '-G', 'Ninja Multi-Config',
    '-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL',
    '-DBUILD_SHARED_LIBS=OFF',
    '-DASSIMP_BUILD_ZLIB=ON',
    '-DASSIMP_BUILD_TESTS=OFF', '-DASSIMP_BUILD_SAMPLES=OFF', '-DASSIMP_BUILD_ASSIMP_TOOLS=OFF',
    '-DASSIMP_NO_EXPORT=ON', '-DASSIMP_WARNINGS_AS_ERRORS=OFF', '-DASSIMP_INSTALL_PDB=OFF',
    '-DASSIMP_BUILD_ALL_IMPORTERS_BY_DEFAULT=OFF'
) + ($importers | ForEach-Object { "-DASSIMP_BUILD_${_}_IMPORTER=ON" })
cmake @args
if ($LASTEXITCODE) { throw "Assimp configure failed" }
cmake --build $build --config $Config -j
if ($LASTEXITCODE) { throw "Assimp build failed" }
cmake --install $build --prefix $prefix --config $Config
if ($LASTEXITCODE) { throw "Assimp install failed" }
# the bundled zlib is not installed with the library
Get-ChildItem -Recurse "$build\contrib\zlib" -Filter 'zlibstatic*.lib' | Copy-Item -Destination "$prefix\lib\" -Force
Write-Host "Assimp installed in $prefix"
