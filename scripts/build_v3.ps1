$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

Write-Host "[1/4] Building Relay v3 UI..."
npm --prefix ui run build
if ($LASTEXITCODE -ne 0) { throw "UI build failed with exit code $LASTEXITCODE" }

Write-Host "[2/4] Building Relay v3 Release binary (Rust + Tauri v2)..."
$TargetDir = Join-Path $env:USERPROFILE ".cargo-target\relay-v3"
$env:CARGO_TARGET_DIR = $TargetDir
cargo build --release -p relay-app
if ($LASTEXITCODE -ne 0) { throw "Cargo release build failed with exit code $LASTEXITCODE" }

Write-Host "[3/4] Staging dist\Relay-v3..."
$StageDir = Join-Path $RepoRoot "dist\Relay-v3"
$BinDir = Join-Path $StageDir "bin"
if (Test-Path $StageDir) { Remove-Item -Recurse -Force $StageDir }
New-Item -ItemType Directory -Force -Path $BinDir | Out-Null

$ReleaseExe = Join-Path $TargetDir "release\Relay.exe"
Copy-Item $ReleaseExe (Join-Path $StageDir "Relay.exe") -Force

# Copy WebView2Loader.dll beside Relay.exe (required for windows-gnu Tauri builds)
$Loader = Get-ChildItem -Path (Join-Path $TargetDir "release") -Recurse -Filter "WebView2Loader.dll" | Select-Object -First 1
if ($Loader) {
    Copy-Item $Loader.FullName (Join-Path $StageDir "WebView2Loader.dll") -Force
}

# Copy offline-ready bundled network binaries
foreach ($f in @("usque.exe", "sing-box.exe", "wintun.dll")) {
    $src = Join-Path $RepoRoot "bin\$f"
    if (-not (Test-Path $src)) { $src = Join-Path $RepoRoot $f }
    if (Test-Path $src) {
        Copy-Item $src (Join-Path $BinDir $f) -Force
    }
}

Write-Host "[4/4] Building RelaySetup.exe via Inno Setup..."
$Iscc = @(
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1

if ($Iscc) {
    $OutDir = Join-Path $RepoRoot "dist\installer"
    $TempName = "RelaySetup_stage"
    $TempExe = Join-Path $OutDir "$TempName.exe"
    $FinalExe = Join-Path $OutDir "RelaySetup.exe"
    if (Test-Path $TempExe) { Remove-Item -Force $TempExe }

    & $Iscc "/F$TempName" (Join-Path $RepoRoot "scripts\RelaySetup.iss")
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }

    $sizeMb = [math]::Round((Get-Item $TempExe).Length / 1MB, 2)
    if ($sizeMb -lt 15) { throw "Built installer looks truncated ($sizeMb MB)" }

    Start-Sleep -Milliseconds 600
    if (Test-Path $FinalExe) { Remove-Item -Force $FinalExe }
    Move-Item -Force $TempExe $FinalExe
    Write-Host "Installer built: $FinalExe ($sizeMb MB)"
} else {
    Write-Host "Inno Setup (ISCC.exe) not found; staged app ready at: $StageDir"
}
