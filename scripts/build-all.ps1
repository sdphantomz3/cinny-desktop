param(
    [switch]$DebugBuild,
    [switch]$SkipNpmInstall
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
$rootPath = (Get-Location).Path

function Require-Command([string]$name) {
    if (-not (Get-Command $name -ErrorAction SilentlyContinue)) {
        throw "Required command '$name' was not found in PATH."
    }
}

Require-Command node
Require-Command npm

# 1. Ensure the Cinny frontend submodule is present.
if (-not (Test-Path (Join-Path $rootPath 'cinny\package.json'))) {
    Require-Command git
    Write-Host 'Initializing cinny submodule...'
    git submodule update --init --recursive
    if ($LASTEXITCODE -ne 0) { throw 'git submodule update failed.' }
}

# 2. Install node dependencies when missing.
if (-not $SkipNpmInstall) {
    if (-not (Test-Path (Join-Path $rootPath 'node_modules'))) {
        Write-Host 'Installing root npm dependencies...'
        npm ci
        if ($LASTEXITCODE -ne 0) { throw 'npm ci (root) failed.' }
    }
    if (-not (Test-Path (Join-Path $rootPath 'cinny\node_modules'))) {
        Write-Host 'Installing cinny npm dependencies...'
        Push-Location (Join-Path $rootPath 'cinny')
        try {
            npm ci
            if ($LASTEXITCODE -ne 0) { throw 'npm ci (cinny) failed.' }
        } finally {
            Pop-Location
        }
    }
}

# 3. Build the Cinny frontend and copy the standalone lock page into its dist.
Write-Host 'Building frontend...'
node scripts/build.mjs
if ($LASTEXITCODE -ne 0) { throw 'Frontend build failed.' }

# 4. Prepare the Rust toolchain environment.
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
if (Test-Path $cargoBin) {
    $env:Path = "$cargoBin;$env:Path"
}

$gccCandidates = @(
    (Join-Path $env:TEMP 'toolchain\w64\w64devkit\bin'),
    (Join-Path $env:TEMP 'toolchain\w64\w64devkit'),
    'C:\Projects\w64devkit\bin',
    'C:\Projects\w64devkit',
    'C:\Projects\w64devkit\w64devkit\bin'
)
foreach ($dir in $gccCandidates) {
    $gcc = Join-Path $dir 'gcc.exe'
    if (Test-Path $gcc) {
        $env:Path = "$dir;$env:Path"
        $env:CC = $gcc
        $env:CXX = (Join-Path $dir 'g++.exe')
        try {
            $libgcc = (& $gcc -print-libgcc-file-name 2>$null | Select-Object -First 1)
            if ($libgcc) {
                $libgccDir = Split-Path -Parent $libgcc
                $libgccEh = Join-Path $libgccDir 'libgcc_eh.a'
                if (-not (Test-Path $libgccEh)) {
                    $ar = Join-Path $dir 'x86_64-w64-mingw32-ar.exe'
                    if (-not (Test-Path $ar)) { $ar = Join-Path $dir 'ar.exe' }
                    if (Test-Path $ar) {
                        & $ar rcs $libgccEh 2>$null | Out-Null
                    }
                }
            }
        } catch {
            # best-effort workaround for mingw toolchains lacking libgcc_eh.a
        }
        break
    }
}

Require-Command cargo

# 5. Build the Rust/Tauri executable.
$cargoArgs = @(
    'build',
    '--manifest-path', 'src-tauri\Cargo.toml',
    '--no-default-features',
    '--features', 'custom-protocol'
)
if (-not $DebugBuild) {
    $cargoArgs += '--release'
}

Write-Host 'Building Rust application...'
& cargo @cargoArgs
if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE." }

# 6. Publish a portable folder.
$profile = if ($DebugBuild) { 'debug' } else { 'release' }
$targetDir = Join-Path $rootPath "src-tauri\target\$profile"
$outDir = Join-Path $rootPath 'dist-bin'
New-Item -ItemType Directory -Force $outDir | Out-Null

$exePath = Join-Path $targetDir 'cinny.exe'
if (-not (Test-Path $exePath)) { throw "Built executable not found: $exePath" }
Copy-Item $exePath (Join-Path $outDir 'Cinny.exe') -Force
$loader = Join-Path $targetDir 'WebView2Loader.dll'
if (Test-Path $loader) {
    Copy-Item $loader (Join-Path $outDir 'WebView2Loader.dll') -Force
}

Write-Host ''
Write-Host "Build complete: $(Join-Path $outDir 'Cinny.exe')"
Write-Host "Output folder:  $outDir"
