$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    $pkg = Get-Content -Raw (Join-Path $repoRoot "package.json") | ConvertFrom-Json
    $version = [string]$pkg.version
    if ([string]::IsNullOrWhiteSpace($version)) {
        throw "Could not read version from package.json"
    }

    $remapFlags = [System.Collections.Generic.List[string]]::new()
    $addRemap = {
        param([string]$from, [string]$to)
        if ([string]::IsNullOrWhiteSpace($from)) { return }
        $remapFlags.Add("--remap-path-prefix=$from=$to")
        $slash = $from -replace '\\', '/'
        if ($slash -ne $from) {
            $remapFlags.Add("--remap-path-prefix=$slash=$to")
        }
    }

    & $addRemap $repoRoot "/src"
    if ($env:CARGO_HOME) {
        & $addRemap $env:CARGO_HOME "/cargo"
    } elseif ($env:USERPROFILE) {
        & $addRemap (Join-Path $env:USERPROFILE ".cargo") "/cargo"
    }
    if ($env:RUSTUP_HOME) {
        & $addRemap $env:RUSTUP_HOME "/rustup"
    } elseif ($env:USERPROFILE) {
        & $addRemap (Join-Path $env:USERPROFILE ".rustup") "/rustup"
    }
    if ($env:USERPROFILE) {
        & $addRemap $env:USERPROFILE "/user"
    }

    $sep = [string][char]0x1F
    $prevEncoded = $env:CARGO_ENCODED_RUSTFLAGS
    $prevRustFlags = $env:RUSTFLAGS
    $existingFlags = @()
    if ($prevEncoded) {
        $existingFlags = $prevEncoded.Split([char]0x1F)
    } elseif ($prevRustFlags) {
        $existingFlags = $prevRustFlags -split '\s+'
    }
    $allFlags = @($remapFlags) + @($existingFlags | Where-Object { $_ -and $_.Trim() -ne "" })
    Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
    $env:CARGO_ENCODED_RUSTFLAGS = ($allFlags -join $sep)
    try {
        $cargoArgs = @()
        if ($env:CARGO_BUILD_JOBS -eq "2") {
            [System.Diagnostics.Process]::GetCurrentProcess().PriorityClass = 'BelowNormal'
            $cargoArgs = @("--", "--jobs", "2")
        }
        & npm run tauri -- build --no-bundle @cargoArgs
        if ($LASTEXITCODE -ne 0) {
            throw "tauri build --no-bundle failed with exit code $LASTEXITCODE"
        }
    } finally {
        if ($null -ne $prevEncoded) { $env:CARGO_ENCODED_RUSTFLAGS = $prevEncoded } else { Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue }
        if ($null -ne $prevRustFlags) { $env:RUSTFLAGS = $prevRustFlags } else { Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue }
    }

    $targetDir = if ($env:CARGO_TARGET_DIR) {
        $env:CARGO_TARGET_DIR
    } else {
        Join-Path $repoRoot "src-tauri\target"
    }
    $builtExe = Join-Path $targetDir "release\HyggerPresence.exe"
    if (-not (Test-Path -LiteralPath $builtExe)) {
        throw "Expected release binary not found: $builtExe"
    }

    $outDir = Join-Path $repoRoot "outputs\v$version"
    if (Test-Path -LiteralPath $outDir) {
        Get-ChildItem -LiteralPath $outDir -Force | Remove-Item -Recurse -Force
    } else {
        New-Item -ItemType Directory -Force -Path $outDir | Out-Null
    }

    $destExe = Join-Path $outDir "HyggerPresence.exe"
    Copy-Item -LiteralPath $builtExe -Destination $destExe -Force

    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $stream = [System.IO.File]::OpenRead($destExe)
        try {
            $hash = ([System.BitConverter]::ToString($sha.ComputeHash($stream))).Replace("-", "")
        } finally {
            $stream.Dispose()
        }
    } finally {
        $sha.Dispose()
    }
    $size = (Get-Item -LiteralPath $destExe).Length
    Write-Host "Built standalone release: $destExe ($size bytes)"
    Write-Host "SHA-256: $hash"
} finally {
    Pop-Location
}
