[CmdletBinding()]
param(
    [string]$MsysRoot = 'C:\msys64',
    [string]$Dependencies = "$env:LOCALAPPDATA\ButterpolloRust\sdk",
    [string]$TargetDirectory = "$env:LOCALAPPDATA\ButterpolloRust\target",
    [string]$PyrowaveRoot = $env:BUTTERPOLLO_PYROWAVE_ROOT,
    # FFmpeg's LGPL AC3 and E-AC3 codecs for audio passthrough (rust/tools/build_ffmpeg.sh).
    [string]$FfmpegRoot = $env:BUTTERPOLLO_FFMPEG_ROOT,
    # Third-party tools folder (nefconc.exe and the Playnite plugin from
    # Vibepollo 2.0.0); fetched and pinned when -FetchDependencies is passed.
    [string]$DriverRoot = $env:BUTTERPOLLO_DRIVER_ROOT,
    # The NVIDIA component instead of the host: the NGX adapter
    # (rust/truehdr-runtime, linking NVIDIA's RTX Video SDK) with NVIDIA's
    # runtime DLLs, in rubylight-nvidia-component-<version>.zip, which the
    # console downloads from the release. The signed host and installer never
    # carry it (docs/code-signing-policy.md).
    [switch]$Nvidia,
    # An extracted RTX Video SDK 1.1.0; fetched and checked when not given.
    [string]$NvidiaRoot = $env:NV_RTX_VIDEO_SDK,
    # An MSVC CRT and Windows SDK folder for the adapter, outside a VS developer shell.
    [string]$MsvcSdk = $env:BUTTERPOLLO_MSVC_ROOT,
    [switch]$FetchDependencies,
    [switch]$DebugBuild,
    # Parallel host codegen for disposable CI packages only.
    [switch]$ValidationBuild,
    # Also build installed_driver_probe.exe, which rust/release/driver_update.py runs
    # beside the package. It is never part of the package.
    [switch]$DriverProbe,
    [switch]$SkipTests,
    [switch]$Package,
    # CI runs the stages in parallel jobs: Test (tests), Lint (clippy) and
    # Build (the release build and -Package). All runs them in order.
    [ValidateSet('All', 'Test', 'Lint', 'Build')]
    [string]$Stage = 'All',
    [ValidateRange(1, 256)][int]$Jobs = ([Math]::Max(4, [Math]::Min(16, [Environment]::ProcessorCount - $(if ($env:RUBYLIGHT_RESERVED_THREADS -match '^\d+$') { [int]$env:RUBYLIGHT_RESERVED_THREADS } elseif ([Environment]::ProcessorCount -ge 8) { 2 } else { 0 }))))
)
$ErrorActionPreference = 'Stop'
if ($Package -and $env:RLVD_IDDCX_LIB) {
    # A driver built against that IddCx stub is probe-only: IddCxDeviceInitConfig rejects its client config.
    throw 'RLVD_IDDCX_LIB is set (a probe-only driver build); unset it before packaging'
}
if ($Package -and $env:BUTTERPOLLO_SHADER_PLACEHOLDERS) {
    # The build script refuses it for release builds only; -DebugBuild would package empty shaders.
    throw 'BUTTERPOLLO_SHADER_PLACEHOLDERS is set (shaders for Clippy only); unset it before packaging'
}
$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).ProviderPath
# Stay in this shell so callers retain the SDK environment, as before.
. (Join-Path $repo 'rust\release\check_streams.ps1')
$lockDirectory = if ($env:RUBYLIGHT_LOCK_DIRECTORY) { $env:RUBYLIGHT_LOCK_DIRECTORY } else { 'C:\src\butterpollo-release' }
Initialize-CheckLocks $lockDirectory
$buildLease = Enter-CheckBuildLock -RespectPriority -Owner "build.ps1 $Stage $repo"
$previousBuildOwner = $env:RUBYLIGHT_BUILD_LOCK_OWNER
$previousBuildPath = $env:RUBYLIGHT_BUILD_LOCK_PATH
$env:RUBYLIGHT_BUILD_LOCK_OWNER = Read-Lock $script:CheckBuildLock
$env:RUBYLIGHT_BUILD_LOCK_PATH = [IO.Path]::GetFullPath($script:CheckBuildLock)
try {
$env:CARGO_BUILD_JOBS = [string]$Jobs
$env:CMAKE_BUILD_PARALLEL_LEVEL = [string]$Jobs
$env:PYROWAVE_JOBS = [string]$Jobs
$env:FFMPEG_JOBS = [string]$Jobs
$toolchain = '+1.98.1-x86_64-pc-windows-gnu'
function Assert-NativeExit([string]$Operation) {
    if ($LASTEXITCODE -ne 0) { throw "$Operation failed with exit code $LASTEXITCODE" }
}
function Assert-DriverVersion([string]$Inf, [string]$Expected) {
    # Check the final INF before setup or signing consumes it. A kit version
    # here can outrank the release driver on the next upgrade.
    $versions = @(Select-String -LiteralPath $Inf -Pattern '^\s*DriverVer\s*=')
    if ($versions.Count -ne 1 -or
        $versions[0].Line -notmatch ('^\s*DriverVer\s*=\s*[^,]+,\s*' + [regex]::Escape($Expected) + '\s*$')) {
        throw "Expected DriverVer $Expected in $(Split-Path -Leaf $Inf)"
    }
}
function Get-PinnedArchive([string]$Url, [string]$Destination, [string]$Hash) {
    if (!(Test-Path -LiteralPath $Destination)) { Invoke-WebRequest -Uri $Url -OutFile $Destination -TimeoutSec 180 }
    if ((Get-FileHash -LiteralPath $Destination -Algorithm SHA256).Hash.ToLowerInvariant() -ne $Hash) {
        throw "Checksum mismatch: $Destination"
    }
}
New-Item -ItemType Directory -Path $Dependencies, $TargetDirectory -Force | Out-Null
$Dependencies = (Resolve-Path -LiteralPath $Dependencies).ProviderPath
$TargetDirectory = (Resolve-Path -LiteralPath $TargetDirectory).ProviderPath
$env:PATH = "$MsysRoot\ucrt64\bin;$env:USERPROFILE\.cargo\bin;" + $env:PATH
$env:LIBCLANG_PATH = "$MsysRoot\ucrt64\bin"
$env:BUTTERPOLLO_VULKAN_INCLUDE = "$MsysRoot\ucrt64\include"
$env:CARGO_TARGET_DIR = $TargetDirectory
# Use lld for GNU host builds/tests when MSYS2 provides it; rust/service/build.ps1 clears this
# for the deterministic service executable, and WDK drivers use the MSVC target.
$existingGnuFlags = if ($env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS) { $env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS.Trim() } else { '' }
if ((Test-Path -LiteralPath "$MsysRoot\ucrt64\bin\ld.lld.exe") -and ($existingGnuFlags -notmatch '-fuse-ld=')) {
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS = if ($existingGnuFlags) { "$existingGnuFlags -Clink-arg=-fuse-ld=lld" } else { '-Clink-arg=-fuse-ld=lld' }
}
if ($Nvidia) {
    # The NVIDIA component (rust/core/media-policy/src/nvidia_component.rs), and no host:
    # the NGX adapter (rust/truehdr-runtime, an MSVC DLL linking NVIDIA's RTX
    # Video SDK) with NVIDIA's runtime DLLs and licence, in the one archive
    # the console downloads from the release. NVIDIA's files go out only
    # beside the adapter, never on their own (the SDK licence's section 4b).
    if (!$NvidiaRoot) {
        # NVIDIA's RTX Video SDK 1.1.0 (TrueHDR and VSR), pinned by hash.
        $archive = Join-Path $Dependencies 'RTX_Video_SDK_v1.1.0.zip'
        if (!(Test-Path -LiteralPath $archive)) {
            $redirect = Invoke-WebRequest 'https://api.ngc.nvidia.com/v2/models/nvidia/multimedia/dlpp/versions/1.5/files/RTX_Video_SDK_v1.1.0.zip' -TimeoutSec 180
            Invoke-WebRequest -Uri ([string]$redirect.Headers.Location) -OutFile $archive -TimeoutSec 180
        }
        if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant() -ne 'abf4f34e2b5a618e355b0d5a0365d8ecc3db4396e756e4c850a867e1ae2ed69e') {
            throw "Checksum mismatch: $archive"
        }
        $NvidiaRoot = Join-Path $Dependencies 'rtx-video-sdk-1.1.0'
        if (!(Test-Path -LiteralPath (Join-Path $NvidiaRoot 'include\nvsdk_ngx_defs_vsr.h'))) {
            Expand-Archive -LiteralPath $archive -DestinationPath $NvidiaRoot -Force
        }
    }
    Push-Location -LiteralPath $repo
    try {
        $env:NV_RTX_VIDEO_SDK = $NvidiaRoot
        # The static C runtime: a PC without the Visual C++ Redistributable could not load an
        # adapter that needs MSVCP140.dll and VCRUNTIME140.dll.
        $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-C target-feature=+crt-static'
        if ($MsvcSdk) {
            $sysroot = & rustc $toolchain --print sysroot
            $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = Join-Path $sysroot 'lib\rustlib\x86_64-pc-windows-gnu\bin\rust-lld.exe'
            $env:LIB = "$MsvcSdk\crt\lib\x86_64;$MsvcSdk\sdk\lib\um\x86_64;$MsvcSdk\sdk\lib\ucrt\x86_64;" + $env:LIB
        }
        $adapterManifest = Join-Path $repo 'rust\truehdr-runtime\Cargo.toml'
        & cargo $toolchain fmt --manifest-path $adapterManifest -- --check
        Assert-NativeExit 'NVIDIA adapter formatting'
        if (!$SkipTests) {
            & cargo $toolchain clippy --manifest-path $adapterManifest --target x86_64-pc-windows-msvc --locked -- -D warnings
            Assert-NativeExit 'NVIDIA adapter lint'
            & cargo $toolchain test --manifest-path $adapterManifest --target x86_64-pc-windows-msvc --locked
            Assert-NativeExit 'NVIDIA adapter tests'
        }
        & cargo $toolchain build --manifest-path $adapterManifest --target x86_64-pc-windows-msvc --release --locked
        Assert-NativeExit 'NVIDIA adapter build'
        # NVIDIA's files must be exactly the ones the host trusts.
        $pinned = [regex]::Matches(
            [IO.File]::ReadAllText((Join-Path $repo 'rust\core\media-policy\src\nvidia_component.rs')),
            'name: "([^"]+)",\s*size: ([0-9_]+),\s*sha256: "([0-9a-f]{64})"')
        if ($pinned.Count -ne 3) { throw "Expected 3 pinned NVIDIA files in nvidia_component.rs, found $($pinned.Count)" }
        $version = (Select-String -LiteralPath (Join-Path $repo 'Cargo.toml') -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
        $component = Join-Path $TargetDirectory 'nvidia-component'
        if (Test-Path -LiteralPath $component) { Remove-Item -LiteralPath $component -Recurse -Force }
        New-Item -ItemType Directory -Path $component | Out-Null
        Copy-Item -LiteralPath (Join-Path $TargetDirectory 'x86_64-pc-windows-msvc\release\butterpollo_truehdr.dll') -Destination $component
        $expected = @{ 'butterpollo_truehdr.dll' = (Get-FileHash -LiteralPath (Join-Path $component 'butterpollo_truehdr.dll') -Algorithm SHA256).Hash.ToLowerInvariant() }
        foreach ($pin in $pinned) {
            $name = $pin.Groups[1].Value
            $source = if ($name -like '*.pdf') { Join-Path $NvidiaRoot $name } else { Join-Path $NvidiaRoot "bin\Windows\x64\rel\$name" }
            $file = Get-Item -LiteralPath $source
            $hash = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($file.Length -ne [int64]($pin.Groups[2].Value -replace '_') -or $hash -ne $pin.Groups[3].Value) {
                throw "$name in the RTX Video SDK is not the file nvidia_component.rs pins"
            }
            Copy-Item -LiteralPath $source -Destination $component
            $expected[$name] = $hash
        }
        $archive = Join-Path $TargetDirectory "rubylight-nvidia-component-$version.zip"
        if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive -Force }
        Compress-Archive -LiteralPath (Get-ChildItem -LiteralPath $component -File).FullName -DestinationPath $archive -CompressionLevel Optimal
        # What the host will take from it: each file once, at the top level, unchanged.
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $zip = [IO.Compression.ZipFile]::OpenRead($archive)
        try {
            $names = @($zip.Entries | ForEach-Object FullName | Sort-Object)
            if (($names -join '|') -ne (($expected.Keys | Sort-Object) -join '|')) { throw "The NVIDIA component archive holds $($names -join ', ')" }
            foreach ($entry in $zip.Entries) {
                $stream = $entry.Open()
                try { $hash = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash.ToLowerInvariant() } finally { $stream.Dispose() }
                if ($hash -ne $expected[$entry.FullName]) { throw "$($entry.FullName) changed in the NVIDIA component archive" }
            }
        } finally { $zip.Dispose() }
        Write-Output "NVIDIA component: $archive"
    } finally { Pop-Location }
    return
}
if ($FetchDependencies) {
    # CI stores only the installed prefixes. Keep downloads and work trees in runner temp.
    $sdkWork = $Dependencies
    if ($env:GITHUB_ACTIONS -eq 'true' -and $env:RUNNER_TEMP) {
        $sdkWork = Join-Path $env:RUNNER_TEMP 'butterpollo-sdk-work'
        New-Item -ItemType Directory -Path $sdkWork -Force | Out-Null
    }
    if (!$PyrowaveRoot) {
        $PyrowaveRoot = Join-Path $Dependencies 'pyrowave-a32b05e0'
        $cygpath = "$MsysRoot\usr\bin\cygpath.exe"
        $prefix = & $cygpath -u $PyrowaveRoot
        $buildScript = & $cygpath -u (Join-Path $repo 'rust\tools\build_pyrowave.sh')
        $env:PYROWAVE_WORKDIR = & $cygpath -u (Join-Path $sdkWork 'pyrowave-work')
        $env:MSYSTEM = 'UCRT64'
        & "$MsysRoot\usr\bin\bash.exe" $buildScript 'a32b05e03d70826b19d4d11ff74fe166ed74371b' $prefix
        Assert-NativeExit 'PyroWave SDK build'
    }
    if (!$FfmpegRoot) {
        # The official source release, built with only the AC3 and E-AC3 codecs (LGPL).
        $FfmpegRoot = Join-Path $Dependencies 'ffmpeg-8.1.3'
        $tarball = Join-Path $sdkWork 'ffmpeg-8.1.3.tar.xz'
        $ffmpegSha256 = '7138d28c96d9d3e3af4ee3d8cad72741f8ffb40da90c1112235dea3ecd3178a3'
        $cygpath = "$MsysRoot\usr\bin\cygpath.exe"
        $ffmpegScript = & $cygpath -u (Join-Path $repo 'rust\tools\build_ffmpeg.sh')
        $ffmpegPrefix = & $cygpath -u $FfmpegRoot
        $env:FFMPEG_WORKDIR = & $cygpath -u (Join-Path $sdkWork 'ffmpeg-work')
        # Check the restored prefix against the pin and configure flags before downloading.
        # MSYS sha256sum fails in a scheduled task without a console.
        $env:FFMPEG_SOURCE_SHA256 = $ffmpegSha256
        $env:MSYSTEM = 'UCRT64'
        $ffmpegReady = $false
        if ($env:GITHUB_ACTIONS -eq 'true' -and (Test-Path -LiteralPath $FfmpegRoot)) {
            & "$MsysRoot\usr\bin\bash.exe" $ffmpegScript --check $ffmpegPrefix
            if ($LASTEXITCODE -ne 2) { Assert-NativeExit 'FFmpeg SDK check' }
            $ffmpegReady = $LASTEXITCODE -eq 0
        }
        if (!$ffmpegReady) {
            Get-PinnedArchive 'https://ffmpeg.org/releases/ffmpeg-8.1.3.tar.xz' $tarball $ffmpegSha256
            & "$MsysRoot\usr\bin\bash.exe" $ffmpegScript (& $cygpath -u $tarball) $ffmpegPrefix
            Assert-NativeExit 'FFmpeg AC3 build'
        }
    }
}
$runTests = !$SkipTests -and $Stage -in 'All', 'Test'
$runLint = !$SkipTests -and $Stage -in 'All', 'Lint'
$runBuild = $Stage -in 'All', 'Build'
if ($Package -and !$runBuild) { throw "-Package needs the Build stage, not $Stage" }
# Only the package carries the drivers.
function Expand-VibepolloDrivers([string]$Version, [string]$Hash) {
    $expanded = Join-Path $sdkWork "vibepollo-$Version-msi"
    $drivers = Join-Path $expanded 'Apollo\drivers'
    $stamp = Join-Path $expanded '.source-sha256'
    if ((Test-Path -LiteralPath $stamp) -and
        (Test-Path -LiteralPath (Join-Path $drivers 'sunshine\nefconc.exe')) -and
        ((Get-Content -LiteralPath $stamp -Raw).Trim() -eq $Hash)) {
        return $drivers
    }
    $setup = Join-Path $sdkWork "VibepolloSetup-v$Version.exe"
    Get-PinnedArchive "https://github.com/Nonary/Vibepollo/releases/download/$Version/VibepolloSetup-v$Version.exe" $setup $Hash
    $msi = Join-Path $sdkWork "vibepollo-$Version-payload.msi"
    $resource = [Reflection.Assembly]::LoadFile($setup).GetManifestResourceStream('Payload.msi')
    $file = [IO.File]::Create($msi)
    try { $resource.CopyTo($file) } finally { $file.Dispose(); $resource.Dispose() }
    if (Test-Path -LiteralPath $expanded) { Remove-Item -LiteralPath $expanded -Recurse -Force }
    $process = Start-Process msiexec.exe -ArgumentList "/a `"$msi`" /qn TARGETDIR=`"$expanded`"" -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw "Extracting the Vibepollo $Version driver packages failed with $($process.ExitCode)" }
    Set-Content -LiteralPath $stamp -Value $Hash -Encoding ascii
    $drivers
}
if ($FetchDependencies -and !$DriverRoot -and $runBuild) {
    # nefconc.exe and the Playnite plugin from Vibepollo 2.0.0. Rubylight's own
    # virtual display and virtual gamepad drivers are built from source below.
    $DriverRoot = Expand-VibepolloDrivers '2.0.0' '7b3500ec0c774644ce5a435a48f61c046c48494d0f18b67afa0b3561931794b7'
}
if (!$PyrowaveRoot) { throw 'Provide the PyroWave SDK path, or use -FetchDependencies' }
$pyrowaveInfo = Join-Path $PyrowaveRoot 'share\pyrowave-shared\build-info.txt'
if (!(Test-Path -LiteralPath $pyrowaveInfo)) { throw 'PyroWave SDK build-info.txt is missing; rebuild using -FetchDependencies' }
$pyrowaveIdentity = Get-Content -LiteralPath $pyrowaveInfo -Raw
foreach ($identity in @(
    'pyrowave_commit=a32b05e03d70826b19d4d11ff74fe166ed74371b',
    'granite_commit=53090429539bf3404250d18fe58db971f0907c04',
    'patches=0002-payload-data-444-sizing,0003-decoder-reject-short-block,0006-encoder-rate-allocation-and-detail-shaders'
)) {
    if ($pyrowaveIdentity -notmatch ('(?m)^' + [regex]::Escape($identity) + '\r?$')) {
        throw "PyroWave SDK does not match the pinned build: expected $identity. Rebuild using -FetchDependencies without -PyrowaveRoot."
    }
}
$env:BUTTERPOLLO_PYROWAVE_ROOT = $PyrowaveRoot
if (!$FfmpegRoot) { throw 'Provide the FFmpeg AC3 build path, or use -FetchDependencies' }
$ffmpegInfo = Join-Path $FfmpegRoot 'share\licenses\ffmpeg\build-info.txt'
if (!(Test-Path -LiteralPath $ffmpegInfo)) { throw 'FFmpeg build-info.txt is missing; rebuild using -FetchDependencies' }
$ffmpegIdentity = Get-Content -LiteralPath $ffmpegInfo -Raw
foreach ($identity in @(
    'source_sha256=7138d28c96d9d3e3af4ee3d8cad72741f8ffb40da90c1112235dea3ecd3178a3',
    'license=LGPL version 2.1 or later'
)) {
    if ($ffmpegIdentity -notmatch ('(?m)^' + [regex]::Escape($identity) + '\r?$')) {
        throw "FFmpeg does not match the pinned LGPL build: expected $identity. Rebuild using -FetchDependencies without -FfmpegRoot."
    }
}
$ffmpegDlls = @('avcodec-62.dll', 'avutil-60.dll')
# The ignored FFmpeg tests decode what the host encodes; the test step below runs them.
$env:BUTTERPOLLO_TEST_FFMPEG_ROOT = Join-Path $FfmpegRoot 'bin'
Push-Location -LiteralPath $repo
try {
    # Workspace members only: --all would also check client/ (the protocol path
    # dependency's whole workspace), which keeps its own formatting.
    & cargo $toolchain fmt -- --check
    Assert-NativeExit 'Rust formatting'
    # The service and driver workspaces keep their own manifests.
    $serviceManifest = Join-Path $repo 'rust\service\Cargo.toml'
    & cargo $toolchain fmt --manifest-path $serviceManifest -- --check
    Assert-NativeExit 'Service formatting'
    $vgamepadManifest = Join-Path $repo 'rust\drivers\rubylight-vgamepad\Cargo.toml'
    & cargo $toolchain fmt --manifest-path $vgamepadManifest -- --check
    Assert-NativeExit 'Virtual gamepad driver formatting'
    if ($runTests) {
        & (Join-Path $repo 'rust\drivers\usbip\test_usbip.ps1')
        $testsFailed = $false
        $useNextest = ($env:RUBYLIGHT_NO_NEXTEST -ne '1') -and (Get-Command cargo-nextest -ErrorAction SilentlyContinue)
        $nextestConfig = Join-Path $repo '.config\nextest.toml'
        if ($useNextest) {
            $nextestCommon = @()
            if (Test-Path -LiteralPath $nextestConfig) {
                $nextestCommon = @('--config-file', $nextestConfig, '--profile', 'ci')
            }
            $nextestArgs = @('nextest', 'run') + $nextestCommon + @('--workspace', '--locked')
            & cargo $toolchain @nextestArgs
            # 100: everything was built and a test failed. The short suites below still report then.
            $testsFailed = $LASTEXITCODE -eq 100
            if (!$testsFailed) { Assert-NativeExit 'Rust tests' }
            & cargo $toolchain test --workspace --doc --locked
            Assert-NativeExit 'Rust doctests'
            $serviceNextestArgs = @('nextest', 'run') + $nextestCommon + @('--manifest-path', $serviceManifest, '--locked')
            & cargo $toolchain @serviceNextestArgs
            Assert-NativeExit 'Service tests'
        } else {
            & cargo $toolchain test --workspace --locked
            Assert-NativeExit 'Rust tests'
            & cargo $toolchain test --manifest-path $serviceManifest --locked
            Assert-NativeExit 'Service tests'
        }
        # The ignored FFmpeg AC3 and ANNOUNCE tests. --workspace like the run
        # above reuses its build: -p would unify features differently and
        # rebuild the workspace crates. The encode-cost benchmark also needs
        # libopus and is run by hand.
        & cargo $toolchain test --workspace --locked -- --ignored ffmpeg:: audio_encoder::tests::ffmpeg_ --skip passthrough_encode_cost
        Assert-NativeExit 'FFmpeg tests'
        if ($testsFailed) { throw 'Rust tests failed (see the nextest summary above)' }
    }
    if ($runLint) {
        # --keep-going: one broken crate does not hide the findings of the others.
        & cargo $toolchain clippy --workspace --all-targets --keep-going --locked -- -D warnings
        Assert-NativeExit 'Rust lint'
        & cargo $toolchain clippy --manifest-path $serviceManifest --all-targets --locked -- -D warnings
        Assert-NativeExit 'Service lint'
    }
    if (!$runBuild) { return }
    # Build all shipped host, installer, Vulkan layer and diagnostic probe targets in one
    # invocation so workspace features unify once (skipping LTO-linking 48 internal dev probes).
    $buildArgs = @('build',
        '-p', 'butterpollo', '-p', 'butterpollo-setup', '-p', 'butterpollo-vulkan-layer', '-p', 'butterpollo-probes', '-p', 'rubylight-mcp',
        '--lib',
        '--bin', 'butterpollo',
        '--bin', 'butterpollo-start',
        '--bin', 'butterpollo-setup',
        '--bin', 'butterpollo-performance',
        '--bin', 'butterpollo-protocol-performance',
        '--bin', 'butterpollo-video-packet-performance',
        '--bin', 'rubylight-mcp',
        '--locked')
    if ($DriverProbe) { $buildArgs += '--bin', 'installed_driver_probe' }
    $profile = 'debug'
    if (!$DebugBuild) { $buildArgs += '--release'; $profile = 'release' }
    if ($ValidationBuild) {
        # Only for this repository's own packages, each by name, so that main's cached
        # dependencies fit. A wider override with the dependencies set back to 1 also
        # changed build scripts and proc macros, whose default is not 1, and with them
        # recompiled 244 cached crates. The service, drivers and shipping profile stay as they are.
        $graph = & cargo $toolchain metadata --format-version 1 --locked
        Assert-NativeExit 'Dependency graph'
        foreach ($own in (($graph | ConvertFrom-Json).packages | Where-Object { !$_.source })) {
            $buildArgs += @('--config', "profile.release.package.$($own.name).codegen-units=16")
        }
    }
    & cargo $toolchain @buildArgs
    Assert-NativeExit 'Rust host build'
    $output = Join-Path $TargetDirectory $profile
    # The service's own script makes the same file from the same inputs, in a
    # clean environment and its own target folder, debug packages included.
    & (Get-Process -Id $PID).Path -NoProfile -ExecutionPolicy Bypass -File (Join-Path $repo 'rust\service\build.ps1') -TargetDirectory (Join-Path $TargetDirectory 'service')
    Assert-NativeExit 'Service build'
    Copy-Item -LiteralPath (Join-Path $TargetDirectory 'service\release\butterpollo-service.exe') -Destination $output
    $runtimeDlls = @('libopus-0.dll','libpyrowave-shared-1.dll') + $ffmpegDlls
    Copy-Item -LiteralPath (Join-Path "$MsysRoot\ucrt64\bin" 'libopus-0.dll') -Destination $output
    Copy-Item -LiteralPath (Join-Path $PyrowaveRoot 'bin\libpyrowave-shared-1.dll') -Destination $output
    foreach ($dll in $ffmpegDlls) { Copy-Item -LiteralPath (Join-Path $FfmpegRoot "bin\$dll") -Destination $output }
    if ($Package) {
        $distribution = Join-Path $TargetDirectory "butterpollo-rust-$profile"
        if (Test-Path -LiteralPath $distribution) {
            $resolvedDistribution = (Resolve-Path -LiteralPath $distribution).ProviderPath
            if (!$resolvedDistribution.StartsWith($TargetDirectory.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) { throw 'Package cleanup escaped its output directory' }
            Remove-Item -LiteralPath $resolvedDistribution -Recurse -Force
        }
        New-Item -ItemType Directory -Path "$distribution\assets\web", "$distribution\licenses" -Force | Out-Null
        # With the diagnostic probes from rust/probes and the standalone MCP server.
        foreach ($exe in @('butterpollo.exe', 'butterpollo-service.exe', 'butterpollo-setup.exe', 'butterpollo-performance.exe', 'butterpollo-protocol-performance.exe', 'butterpollo-video-packet-performance.exe', 'rubylight-mcp.exe')) { Copy-Item -LiteralPath (Join-Path $output $exe) -Destination $distribution }
        # The previous release's service, checked against its SHA256SUMS, while
        # the service's version is unchanged: a new windres or CI image cannot
        # change its file. CI fails when it cannot read that release; a local
        # build without network keeps the fresh one.
        $previousService = @((Join-Path $repo 'rust\release\previous_service.py'), '--exe', (Join-Path $distribution 'butterpollo-service.exe'), '--cache', (Join-Path $TargetDirectory 'previous-release'))
        if ($env:GITHUB_ACTIONS -eq 'true') { $previousService += '--required' }
        if ($env:BUTTERPOLLO_RELEASES_JSON) { $previousService += '--releases', $env:BUTTERPOLLO_RELEASES_JSON }
        & python @previousService
        Assert-NativeExit 'Previous release service'
        Copy-Item -LiteralPath (Join-Path $output 'butterpollo-start.exe') -Destination (Join-Path $distribution 'Start Rubylight.exe')
        Copy-Item -LiteralPath (Join-Path $PyrowaveRoot 'share\pyrowave-shared\build-info.txt') -Destination "$distribution\licenses\pyrowave-build-info.txt"
        foreach ($dll in $runtimeDlls) { Copy-Item -LiteralPath (Join-Path $output $dll) -Destination $distribution }
        New-Item -ItemType Directory -Path "$distribution\vulkan-layer" -Force | Out-Null
        Copy-Item -LiteralPath (Join-Path $output 'butterpollo_vulkan_layer.dll') -Destination "$distribution\vulkan-layer"
        Copy-Item -LiteralPath (Join-Path $repo 'rust\vulkan-layer\VkLayer_butterpollo_hdr.json') -Destination "$distribution\vulkan-layer"
        Get-ChildItem -LiteralPath (Join-Path $repo 'rust\assets\package') -File | Where-Object { $_.Extension -in '.png','.ico' } | Copy-Item -Destination "$distribution\assets"
        Copy-Item -LiteralPath (Join-Path $repo 'rust\assets\package\remote-session') -Destination "$distribution\assets\remote-session" -Recurse -Force
        # The web console, built in a copy: node_modules made by a WSL checkout
        # holds Linux binaries.
        $webBuild = Join-Path $TargetDirectory 'web-build'
        & robocopy (Join-Path $repo 'rust\web') $webBuild /MIR /XD node_modules dist /NFL /NDL /NJH /NJS /NP | Out-Null
        if ($LASTEXITCODE -ge 8) { throw "Copying the web console failed with $LASTEXITCODE" }
        Push-Location -LiteralPath $webBuild
        try {
            $lockHash = (Get-FileHash -LiteralPath (Join-Path $webBuild 'package-lock.json') -Algorithm SHA256).Hash.ToLowerInvariant()
            $webStamp = Join-Path $webBuild 'node_modules\.package-lock.sha256'
            if (!(Test-Path -LiteralPath $webStamp) -or ((Get-Content -LiteralPath $webStamp -Raw).Trim() -ne $lockHash)) {
                & npm ci --no-audit --no-fund
                Assert-NativeExit 'Web console dependencies'
                Set-Content -LiteralPath $webStamp -Value $lockHash -Encoding ascii
            }
            & npm run build
            Assert-NativeExit 'Web console build'
        } finally { Pop-Location }
        Copy-Item -Path (Join-Path $webBuild 'dist\*') -Destination "$distribution\assets\web" -Recurse -Force
        Copy-Item -LiteralPath (Join-Path $repo 'LICENSE') -Destination "$distribution\licenses\Butterpollo.txt"
        Copy-Item -LiteralPath (Join-Path $repo 'rust\README.md') -Destination $distribution
        Copy-Item -LiteralPath (Join-Path $repo 'rust\RELEASE_NOTES.md') -Destination $distribution
        Copy-Item -LiteralPath (Join-Path $repo 'rust\PERFORMANCE.md') -Destination $distribution
        Copy-Item -LiteralPath (Join-Path $repo 'docs\features.md') -Destination $distribution
        New-Item -ItemType Directory -Path "$distribution\tools" -Force | Out-Null
        Copy-Item -LiteralPath (Join-Path $repo 'rust\tests\collect_environment.ps1') -Destination "$distribution\tools"
        Copy-Item -LiteralPath (Join-Path $repo 'rust\tests\ENVIRONMENT_REPORT.md') -Destination "$distribution\tools\README.md"
        Copy-Item -LiteralPath (Join-Path $repo 'rust\compatibility') -Destination "$distribution\compatibility" -Recurse
        Copy-Item -LiteralPath (Join-Path $repo 'rust\THIRD_PARTY.md') -Destination "$distribution\licenses"
        foreach ($header in @('nvEncodeAPI.h', 'dynlink_cuda.h')) {
            $text = [IO.File]::ReadAllText((Join-Path $repo "rust\windows\abi\include\$header"))
            $notice = $text.Substring(0, $text.IndexOf('*/') + 2)
            $notice | Set-Content -LiteralPath "$distribution\licenses\$header.txt" -Encoding utf8
        }
        Copy-Item -LiteralPath (Join-Path $repo 'rust\service.ps1') -Destination $distribution
        Copy-Item -LiteralPath (Join-Path $repo 'Cargo.lock') -Destination "$distribution\licenses"
        if (Test-Path -LiteralPath (Join-Path $PyrowaveRoot 'share\licenses')) { Copy-Item -LiteralPath (Join-Path $PyrowaveRoot 'share\licenses') -Destination "$distribution\licenses\pyrowave" -Recurse -Force }
        Copy-Item -LiteralPath (Join-Path $FfmpegRoot 'share\licenses\ffmpeg') -Destination "$distribution\licenses\ffmpeg" -Recurse -Force
        foreach ($library in @('gcc-libs','libwinpthread','winpthreads','opus')) {
            $source = Join-Path "$MsysRoot\ucrt64\share\licenses" $library
            if (Test-Path -LiteralPath $source) { Copy-Item -LiteralPath $source -Destination "$distribution\licenses\$library" -Recurse -Force }
        }
        New-Item -ItemType Directory -Path "$distribution\drivers" -Force | Out-Null
        if ($DriverRoot) {
            # The Playnite plugin from the Vibepollo 2.0.0 tools extract; the host installs it into Playnite.
            $playnitePlugin = Join-Path (Split-Path -Parent $DriverRoot) 'plugins\playnite\SunshinePlaynite'
            if (Test-Path -LiteralPath $playnitePlugin) {
                New-Item -ItemType Directory -Path "$distribution\plugins\playnite" -Force | Out-Null
                Copy-Item -LiteralPath $playnitePlugin -Destination "$distribution\plugins\playnite\SunshinePlaynite" -Recurse -Force
            }
            @(
                'Playnite plugin (plugins\playnite): Sunshine Playnite Connector from the Vibepollo 2.0.0 release (GPL-3.0).',
                'nefconc.exe: https://github.com/nefarius/nefcon by Nefarius Software Solutions.'
            ) | Set-Content -LiteralPath "$distribution\licenses\drivers.txt" -Encoding utf8
        }
        # Rubylight's own display and virtual gamepad drivers, unsigned: setup
        # installs each with its install-local.ps1 (signing the catalog on the
        # user's PC), and removes earlier drivers once each new device runs. A
        # signed release replaces both catalogs with SignPath's / Certum's
        # (rust/release/sign-artifacts.ps1), which install-local.ps1 then keeps.
        $release = (Select-String -LiteralPath (Join-Path $repo 'Cargo.toml') -Pattern '^version = "(\d+)\.(\d+)\.(\d+)').Matches[0].Groups
        $hour = [int]((Get-Date).ToUniversalTime() - [datetime]'2026-01-01').TotalHours
        $driverVersion = "$($release[1].Value).$($release[2].Value).$($release[3].Value).$hour"
        if (!$DriverRoot) { throw 'The drivers need nefconc.exe: pass -DriverRoot or -FetchDependencies' }
        $vdisplay = Join-Path $repo 'rust\drivers\rubylight-vdisplay'
        & (Get-Process -Id $PID).Path -NoProfile -ExecutionPolicy Bypass -File (Join-Path $vdisplay 'build-package.ps1') -Version $driverVersion
        Assert-NativeExit 'Display driver build'
        $displayDriver = Join-Path $distribution 'drivers\rubylight-display'
        New-Item -ItemType Directory -Path $displayDriver -Force | Out-Null
        Copy-Item -Path (Join-Path $vdisplay 'target\package\*') -Destination $displayDriver
        Assert-DriverVersion "$displayDriver\rubylight_vdisplay.inf" $driverVersion
        Copy-Item -LiteralPath (Join-Path $vdisplay 'install-local.ps1') -Destination $displayDriver
        Copy-Item -LiteralPath (Join-Path $DriverRoot 'sunshine\nefconc.exe') -Destination $displayDriver
        Copy-Item -LiteralPath (Join-Path $vdisplay 'LICENSE-MIT') -Destination "$distribution\licenses\rubylight-display-MIT.txt"
        $vgamepad = Join-Path $repo 'rust\drivers\rubylight-vgamepad'
        & (Get-Process -Id $PID).Path -NoProfile -ExecutionPolicy Bypass -File (Join-Path $vgamepad 'build-package.ps1') -Version $driverVersion
        Assert-NativeExit 'Virtual gamepad driver build'
        $gamepadDriver = Join-Path $distribution 'drivers\rubylight-gamepad'
        New-Item -ItemType Directory -Path $gamepadDriver -Force | Out-Null
        Copy-Item -Path (Join-Path $vgamepad 'target\package\*') -Destination $gamepadDriver
        Assert-DriverVersion "$gamepadDriver\rubylight_vgamepad.inf" $driverVersion
        Copy-Item -LiteralPath (Join-Path $vgamepad 'install-local.ps1') -Destination $gamepadDriver
        Copy-Item -LiteralPath (Join-Path $DriverRoot 'sunshine\nefconc.exe') -Destination $gamepadDriver
        Copy-Item -LiteralPath (Join-Path $vgamepad 'LICENSE-MIT') -Destination "$distribution\licenses\rubylight-gamepad-MIT.txt"
        # The shared USB/IP installer is carried offline in both packages.
        # Bundling validates the original release without running it.
        & (Join-Path $repo 'rust\drivers\usbip\bundle.ps1') -Cache $Dependencies `
            -Destination (Join-Path $distribution 'drivers\usbip')
        Copy-Item -LiteralPath (Join-Path $repo 'rust\drivers\usbip\LICENSE.txt') -Destination "$distribution\licenses\usbip-win2.txt"
        $metadata = & cargo $toolchain metadata --format-version 1 --locked
        Assert-NativeExit 'Dependency manifest'
        $serviceMetadata = & cargo $toolchain metadata --format-version 1 --locked --manifest-path $serviceManifest
        Assert-NativeExit 'Service dependency manifest'
        $packages = @(($metadata | ConvertFrom-Json).packages)
        $known = @{}
        # Not $package: that is this script's -Package switch.
        foreach ($dependency in $packages) { $known["$($dependency.name) $($dependency.version)"] = $true }
        $packages += @(($serviceMetadata | ConvertFrom-Json).packages | Where-Object { !$known["$($_.name) $($_.version)"] })
        $packages | Select-Object name, version, license, repository, source | ConvertTo-Json | Set-Content -LiteralPath "$distribution\licenses\rust-dependencies.json" -Encoding utf8
        $version = (Select-String -LiteralPath (Join-Path $repo 'Cargo.toml') -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
        & (Join-Path $repo 'rust\release\package.ps1') -Distribution $distribution -TargetDirectory $TargetDirectory `
            -Stub (Join-Path $output 'butterpollo-setup.exe') -Version $version -ProfileName $profile
    }
    Write-Output "Rust executables: $output"
} finally { Pop-Location }
} finally {
    try { Exit-CheckLocks $buildLease -NoPause }
    finally {
        $env:RUBYLIGHT_BUILD_LOCK_OWNER = $previousBuildOwner
        $env:RUBYLIGHT_BUILD_LOCK_PATH = $previousBuildPath
    }
}
