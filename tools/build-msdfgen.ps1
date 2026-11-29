# Builds msdfgen (core + extensions) from source as static libraries for the SDF font atlases
# (crates/se-font), against the self-built FreeType (tools\build-freetype.ps1), with the DLL C
# runtime (/MD). No prebuilt binaries:
#   - no standalone tool, Skia, SVG files (tinyxml2), PNG, OpenMP or vcpkg
#
#   powershell -File tools\build-msdfgen.ps1
#
# Source:  third_party\src\msdfgen  (git tag v1.13.1)
# Install: third_party\msdfgen-<version>
param(
    [string]$Version = '1.13.1',
    [string]$FreetypeVersion = '2.15.0',
    [string]$Config = 'Release'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'msvc-env.ps1')

$src = Join-Path $root 'third_party\src\msdfgen'
$build = Join-Path $root 'third_party\build\msdfgen'
$prefix = Join-Path $root "third_party\msdfgen-$Version"
$freetype = Join-Path $root "third_party\freetype-$FreetypeVersion"
if (-not (Test-Path "$freetype\include\freetype2\ft2build.h")) {
    throw "self-built FreeType not found in ${freetype}: run tools\build-freetype.ps1"
}

if (-not (Test-Path $src)) {
    git clone --depth 1 --branch "v$Version" https://github.com/Chlumsky/msdfgen.git $src
    if ($LASTEXITCODE) { throw "git clone failed" }
}

$args = @(
    '-S', $src, '-B', $build, '-G', 'Ninja Multi-Config',
    "-DCMAKE_PREFIX_PATH=$freetype",
    '-DBUILD_SHARED_LIBS=OFF', '-DMSDFGEN_DYNAMIC_RUNTIME=ON',
    '-DMSDFGEN_CORE_ONLY=OFF', '-DMSDFGEN_BUILD_STANDALONE=OFF', '-DMSDFGEN_USE_VCPKG=OFF',
    '-DMSDFGEN_USE_OPENMP=OFF', '-DMSDFGEN_USE_SKIA=OFF', '-DMSDFGEN_DISABLE_SVG=ON',
    '-DMSDFGEN_DISABLE_PNG=ON', '-DMSDFGEN_INSTALL=ON'
)
cmake @args
if ($LASTEXITCODE) { throw "msdfgen configure failed" }
cmake --build $build --config $Config -j
if ($LASTEXITCODE) { throw "msdfgen build failed" }
cmake --install $build --prefix $prefix --config $Config
if ($LASTEXITCODE) { throw "msdfgen install failed" }
Write-Host "msdfgen installed in $prefix"
