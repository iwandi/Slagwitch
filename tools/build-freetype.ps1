# Builds FreeType from source as a static library for the SDF font atlases (crates/se-font), with
# the DLL C runtime (/MD) that Rust's MSVC targets link against. No prebuilt binaries:
#   - no zlib, bzip2, PNG, HarfBuzz or Brotli (plain TrueType/OpenType/CFF outlines)
#
#   powershell -File tools\build-freetype.ps1
#
# Source:  third_party\src\freetype  (git tag VER-2-15-0)
# Install: third_party\freetype-<version>
param(
    [string]$Version = '2.15.0',
    [string]$Config = 'Release'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'msvc-env.ps1')

$src = Join-Path $root 'third_party\src\freetype'
$build = Join-Path $root 'third_party\build\freetype'
$prefix = Join-Path $root "third_party\freetype-$Version"

if (-not (Test-Path $src)) {
    $tag = 'VER-' + ($Version -replace '\.', '-')
    git clone --depth 1 --branch $tag https://github.com/freetype/freetype.git $src
    if ($LASTEXITCODE) { throw "git clone failed" }
}

$args = @(
    '-S', $src, '-B', $build, '-G', 'Ninja Multi-Config',
    '-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL',
    '-DBUILD_SHARED_LIBS=OFF',
    '-DFT_DISABLE_ZLIB=ON', '-DFT_DISABLE_BZIP2=ON', '-DFT_DISABLE_PNG=ON',
    '-DFT_DISABLE_HARFBUZZ=ON', '-DFT_DISABLE_BROTLI=ON'
)
cmake @args
if ($LASTEXITCODE) { throw "FreeType configure failed" }
cmake --build $build --config $Config -j
if ($LASTEXITCODE) { throw "FreeType build failed" }
cmake --install $build --prefix $prefix --config $Config
if ($LASTEXITCODE) { throw "FreeType install failed" }
Write-Host "FreeType installed in $prefix"
