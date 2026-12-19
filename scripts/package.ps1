# Builds dist\MouseCross-Setup.exe — a one-click installer for a fresh Windows PC.
# Requires: Rust (this machine only) and Inno Setup 6 (`winget install JRSoftware.InnoSetup`).

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"

# Static CRT: target PCs must not need VCRUNTIME140.dll / VC++ Redistributable.
$env:RUSTFLAGS = "-C target-feature=+crt-static"

Write-Host "== cargo build --release (crt-static) =="
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

$targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root "target" }
$exe = Join-Path $targetRoot "release\mousecross.exe"
if (-not (Test-Path $exe)) { throw "missing $exe" }

$staging = Join-Path $root "dist\staging"
New-Item -ItemType Directory -Force $staging | Out-Null
Copy-Item $exe (Join-Path $staging "mousecross.exe") -Force

$ascii = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes((Join-Path $staging "mousecross.exe")))
if ($ascii -match "VCRUNTIME140") {
    throw "mousecross.exe still imports VCRUNTIME140.dll (crt-static did not apply)"
}
Write-Host "OK: no VCRUNTIME140.dll import"

$ico = Get-ChildItem (Join-Path $targetRoot "release\build") -Recurse -Filter "app.ico" | Select-Object -First 1
if (-not $ico) { throw "app.ico not found under target\release\build (did the build script run?)" }
Copy-Item $ico.FullName (Join-Path $staging "app.ico") -Force

$stagedExe = Join-Path $staging "mousecross.exe"
if ($env:MOUSECROSS_THUMBPRINT) {
    $signtool = @(
        "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe"
    ) | Get-Item -ErrorAction SilentlyContinue | Sort-Object FullName -Descending | Select-Object -First 1
    if (-not $signtool) { throw "signtool.exe not found but MOUSECROSS_THUMBPRINT is set" }
    & $signtool.FullName sign /sha1 $env:MOUSECROSS_THUMBPRINT /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 $stagedExe
    if ($LASTEXITCODE -ne 0) { throw "signtool failed for $stagedExe" }
}

$iss = Join-Path $root "installer\mousecross.iss"

$iscc = @(
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles}\Inno Setup 6\ISCC.exe",
    "${env:LocalAppData}\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 7\ISCC.exe",
    "${env:ProgramFiles}\Inno Setup 7\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1

if (-not $iscc) {
    Write-Host "Inno Setup not found; installing via winget…"
    winget install --id JRSoftware.InnoSetup --accept-source-agreements --accept-package-agreements --silent
    $iscc = @(
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "${env:ProgramFiles}\Inno Setup 6\ISCC.exe",
        "${env:LocalAppData}\Programs\Inno Setup 6\ISCC.exe"
    ) | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $iscc) { throw "ISCC.exe still not found after winget install. Open a new terminal and retry." }

Write-Host "== $iscc =="
$outDir = Join-Path $env:TEMP "mc-setup-out"
New-Item -ItemType Directory -Force $outDir | Out-Null
Get-ChildItem $outDir -Filter "MouseCross-Setup.exe" -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
& $iscc "/O$outDir" $iss
if ($LASTEXITCODE -ne 0) { throw "Inno Setup compile failed" }

$built = Join-Path $outDir "MouseCross-Setup.exe"
if (-not (Test-Path $built)) { throw "installer was not produced: $built" }

$destDir = Join-Path $root "dist"
New-Item -ItemType Directory -Force $destDir | Out-Null
$out = Join-Path $destDir "MouseCross-Setup.exe"
Copy-Item $built $out -Force
$desktopSetup = Join-Path ([Environment]::GetFolderPath("Desktop")) "MouseCross-Setup.exe"
try {
    Copy-Item $built $desktopSetup -Force
} catch {
    $ver = (Select-String -Path (Join-Path $root "Cargo.toml") -Pattern '^version\s*=\s*"([^"]+)"').Matches.Groups[1].Value
    $desktopSetup = Join-Path ([Environment]::GetFolderPath("Desktop")) "MouseCross-Setup-$ver.exe"
    Copy-Item $built $desktopSetup -Force
    Write-Host "Masaustu Setup kilitliydi; $desktopSetup yazildi."
}

# Drop a copy on a LAN share so the other PC can install without USB / chat.
# Override with $env:MOUSECROSS_UPDATE_SHARE (folder that the peer can open).
function Publish-UpdateShare([string]$src) {
    $share = $env:MOUSECROSS_UPDATE_SHARE
    if (-not $share) {
        $candidates = @(
            "\\desktop-q953jqp\MouseCross",
            "\\laptop-puhj2f7e\MouseCross"
        )
        $share = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    }
    if (-not $share) { return $null }
    New-Item -ItemType Directory -Force $share | Out-Null
    $dest = Join-Path $share "MouseCross-Setup.exe"
    Copy-Item $src $dest -Force
    $dest
}
$shared = Publish-UpdateShare $built

# Optional Authenticode sign. A trusted code-signing certificate is required;
# a self-signed cert does not satisfy SmartScreen. Set MOUSECROSS_THUMBPRINT
# to the cert thumbprint in Cert:\CurrentUser\My (or LocalMachine\My).
if ($env:MOUSECROSS_THUMBPRINT) {
    $signtool = @(
        "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe"
    ) | Get-Item -ErrorAction SilentlyContinue | Sort-Object FullName -Descending | Select-Object -First 1
    if (-not $signtool) { throw "signtool.exe not found but MOUSECROSS_THUMBPRINT is set" }
    foreach ($target in @($out, (Join-Path ([Environment]::GetFolderPath("Desktop")) "MouseCross-Setup.exe"))) {
        & $signtool.FullName sign /sha1 $env:MOUSECROSS_THUMBPRINT /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 $target
        if ($LASTEXITCODE -ne 0) { throw "signtool failed for $target" }
    }
    Write-Host "Signed with thumbprint $($env:MOUSECROSS_THUMBPRINT)"
} else {
    Write-Host "Imza atilmadi: bu bilgisayarda kod imzalama sertifikasi secilmedi (MOUSECROSS_THUMBPRINT)."
}

Get-Item $out | Format-List Name, Length, FullName
Write-Host ""
Write-Host "Hazir."
Write-Host "  $out"
Write-Host "  $desktopSetup"
if ($shared) {
    Write-Host "  $shared"
    Write-Host "Karsi PC: bu yolu ac, cift tikla, UAC'ye izin ver."
} else {
    Write-Host "Paylasim yok. Bir kez: sag tik klasor -> Ozellikler -> Paylasim -> MouseCross"
    Write-Host "Sonra MOUSECROSS_UPDATE_SHARE=\\DIGER-PC\MouseCross ile paketle."
}
