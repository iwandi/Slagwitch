# Builds LLVM + clang from source the way Slang's external/build-llvm.sh does,
# for building slang-llvm with SLANG_SLANG_LLVM_FLAVOR=USE_SYSTEM_LLVM.
#
#   powershell -File tools\build-llvm.ps1            # clone (if needed), configure, build, install
#
# Source:  third_party\src\llvm-project   (tag below)
# Build:   third_party\build\llvm
# Install: third_party\llvm-<version>
param(
    [string]$Tag = 'llvmorg-21.1.2',   # must match Slang's external/build-llvm.sh
    [string]$Config = 'Release'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'msvc-env.ps1')

$src = Join-Path $root 'third_party\src\llvm-project'
$build = Join-Path $root 'third_party\build\llvm'
$prefix = Join-Path $root ("third_party\llvm-" + $Tag.Replace('llvmorg-', ''))

if (-not (Test-Path $src)) {
    git -c advice.detachedHead=false clone https://github.com/llvm/llvm-project --branch $Tag --depth 1 $src
    if ($LASTEXITCODE) { throw "git clone failed" }
}

# Slang's CI sets CC/CXX=cl on Windows. LLVM's project() also enables generic ASM, which
# CMake cannot detect for MSVC on its own, so name cl explicitly (assembler sources use MASM).
$env:CC = 'cl'; $env:CXX = 'cl'

# Same options as Slang's build-llvm.sh
$args = @(
    '-S', "$src\llvm", '-B', $build, '-G', 'Ninja Multi-Config', '-DCMAKE_ASM_COMPILER=cl',
    '-DLLVM_BUILD_LLVM_C_DYLIB=0', '-DLLVM_INCLUDE_BENCHMARKS=0', '-DLLVM_INCLUDE_DOCS=0',
    '-DLLVM_INCLUDE_EXAMPLES=0', '-DLLVM_INCLUDE_TESTS=0', '-DLLVM_ENABLE_TERMINFO=0',
    '-DLLVM_FORCE_VC_REVISION=0', '-DLLVM_FORCE_VC_REPOSITORY=https://github.com/llvm/llvm-project',
    '-DLLVM_ENABLE_DIA_SDK=0', '-DCLANG_BUILD_TOOLS=0', '-DCLANG_ENABLE_STATIC_ANALYZER=0',
    '-DCLANG_ENABLE_ARCMT=0', '-DCLANG_INCLUDE_DOCS=0', '-DCLANG_INCLUDE_TESTS=0',
    '-DLLVM_ENABLE_PROJECTS=clang', '-DLLVM_TARGETS_TO_BUILD=X86;ARM;AArch64', '-DLLVM_BUILD_TOOLS=0',
    '-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded$<$<CONFIG:Debug>:Debug>',
    '-DLLVM_USE_CRT_RELEASE=MT', '-DLLVM_USE_CRT_DEBUG=MTd'
)
cmake @args
if ($LASTEXITCODE) { throw "LLVM configure failed" }
cmake --build $build --config $Config -j
if ($LASTEXITCODE) { throw "LLVM build failed" }
cmake --install $build --prefix $prefix --config $Config
if ($LASTEXITCODE) { throw "LLVM install failed" }
Write-Host "LLVM installed in $prefix"
