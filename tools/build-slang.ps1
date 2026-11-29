# Builds Slang from source with slang-llvm linked against our own LLVM build
# (tools\build-llvm.ps1). No prebuilt binaries are fetched:
#   - SLANG_SLANG_LLVM_FLAVOR=USE_SYSTEM_LLVM (instead of downloading slang-llvm)
#   - SLANG_ENABLE_DXIL=OFF                  (would download prebuilt DXC; not needed for CPU)
#   - tests / examples / gfx / slang-rhi off (GPU test infrastructure, fetches more deps)
#
#   powershell -File tools\build-slang.ps1
#
# Source:  third_party\src\slang  (git tag v2026.8, with submodules)
# Install: third_party\slang-src-<version>
param(
    [string]$Version = '2026.8',
    [string]$LlvmVersion = '21.1.2',
    [string]$Config = 'Release'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'msvc-env.ps1')

$src = Join-Path $root 'third_party\src\slang'
$build = Join-Path $root 'third_party\build\slang'
$llvm = Join-Path $root "third_party\llvm-$LlvmVersion"
$prefix = Join-Path $root "third_party\slang-src-$Version"

if (-not (Test-Path $src)) {
    git clone --depth 1 --branch "v$Version" --recurse-submodules --shallow-submodules https://github.com/shader-slang/slang.git $src
    if ($LASTEXITCODE) { throw "git clone failed" }
}
if (-not (Test-Path "$llvm\lib\cmake\clang\ClangConfig.cmake")) { throw "LLVM/Clang not found in $llvm, run tools\build-llvm.ps1 first" }

# Slang-Eng patches (tools\patches\slang-<version>-*.patch), applied once.
foreach ($patch in Get-ChildItem (Join-Path $PSScriptRoot "patches\slang-$Version-*.patch")) {
    # Expected to fail on a fresh clone. PowerShell 5.1 turns native stderr into a terminating
    # error under 'Stop', even with 2>$null, so relax it for this probe.
    $ErrorActionPreference = 'Continue'
    git -C $src apply --reverse --check $patch.FullName 2>$null
    $ErrorActionPreference = 'Stop'
    if ($LASTEXITCODE -eq 0) { Write-Host "patch already applied: $($patch.Name)"; continue }
    git -C $src apply $patch.FullName
    if ($LASTEXITCODE) { throw "failed to apply $($patch.Name)" }
    Write-Host "applied patch: $($patch.Name)"
}

$args = @(
    '-S', $src, '-B', $build, '-G', 'Ninja Multi-Config',
    '-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded$<$<CONFIG:Debug>:Debug>',
    "-DCMAKE_PREFIX_PATH=$llvm",
    '-DSLANG_SLANG_LLVM_FLAVOR=USE_SYSTEM_LLVM',
    '-DSLANG_ENABLE_DXIL=OFF',
    '-DSLANG_ENABLE_TESTS=OFF', '-DSLANG_ENABLE_EXAMPLES=OFF', '-DSLANG_ENABLE_GFX=OFF',
    '-DSLANG_ENABLE_SLANG_RHI=OFF', '-DSLANG_ENABLE_SLANGD=OFF', '-DSLANG_ENABLE_SLANGI=OFF',
    '-DSLANG_ENABLE_SLANG_GLSLANG=OFF'
)
cmake @args
if ($LASTEXITCODE) { throw "Slang configure failed" }
cmake --build $build --config $Config -j
if ($LASTEXITCODE) { throw "Slang build failed" }
cmake --install $build --prefix $prefix --config $Config
if ($LASTEXITCODE) { throw "Slang install failed" }
# The default install only ships slang-llvm.h; copy the module next to slang.dll so
# slang finds it at runtime.
Copy-Item "$build\$Config\bin\slang-llvm.dll" "$prefix\bin\" -Force
Write-Host "Slang installed in $prefix"
