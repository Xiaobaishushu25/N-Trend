# Build only. No SSH, upload, live directory writes or service commands.
[CmdletBinding()]
param(
    [string]$ToolRoot = "$PSScriptRoot\..\..\target\codex-perf-linux-tools",
    [ValidateRange(1, 64)][int]$Jobs = 6
)
$ErrorActionPreference = 'Stop'
$vars = @('Path', 'ZIG_GLOBAL_CACHE_DIR', 'AR_x86_64_unknown_linux_gnu',
          'X86_64_UNKNOWN_LINUX_GNU_OPENSSL_LIB_DIR', 'X86_64_UNKNOWN_LINUX_GNU_OPENSSL_INCLUDE_DIR')
$saved = @{}
foreach ($name in $vars) { $saved[$name] = [Environment]::GetEnvironmentVariable($name) }
Push-Location "$PSScriptRoot\..\.."
try {
    $root = (Resolve-Path -LiteralPath $ToolRoot).Path
    foreach ($file in @('bin\cargo-zigbuild.exe', 'zig-x86_64-windows-0.14.1\zig.exe',
                       'ubuntu-openssl\usr\include\openssl\ssl.h',
                       'ubuntu-openssl\usr\lib\x86_64-linux-gnu\libssl.so',
                       'ubuntu-openssl\usr\lib\x86_64-linux-gnu\libcrypto.so')) {
        if (!(Test-Path -LiteralPath (Join-Path $root $file))) { throw "Missing tool or sysroot file $file" }
    }
    $env:Path = "$root\bin;$root\zig-x86_64-windows-0.14.1;$env:Path"
    $env:ZIG_GLOBAL_CACHE_DIR = Join-Path $root 'zig-cache'
    $env:AR_x86_64_unknown_linux_gnu = (Get-Command llvm-ar).Source
    $env:X86_64_UNKNOWN_LINUX_GNU_OPENSSL_LIB_DIR = Join-Path $root 'ubuntu-openssl\usr\lib\x86_64-linux-gnu'
    $env:X86_64_UNKNOWN_LINUX_GNU_OPENSSL_INCLUDE_DIR = Join-Path $root 'ubuntu-openssl\usr\include'
    cargo zigbuild --locked --offline --release --target x86_64-unknown-linux-gnu.2.35 -p n-headless --target-dir target/linux-release -j $Jobs
    if ($LASTEXITCODE -ne 0) { throw 'Cross build failed. Do not deploy a previous artifact.' }
    $binary = (Resolve-Path 'target/linux-release/x86_64-unknown-linux-gnu/release/n-headless').Path
    $info = llvm-readobj --needed-libs $binary
    if ($LASTEXITCODE -ne 0 -or $info -notcontains 'Format: elf64-x86-64') { throw 'Unexpected binary format' }
    $info
    $sha = (Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath "$binary.sha256" -Encoding ascii -Value "$sha  n-headless"
    Write-Output "$binary  SHA256=$sha"
} finally {
    foreach ($name in $vars) { [Environment]::SetEnvironmentVariable($name, $saved[$name]) }
    Pop-Location
}
