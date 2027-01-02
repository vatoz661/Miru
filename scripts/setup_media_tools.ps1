# Izleme V2 - Native Medya Motorlarını (mpv.exe, yt-dlp.exe) İndirme Scripti
# Kullanım: powershell -ExecutionPolicy Bypass -File scripts/setup_media_tools.ps1

$ErrorActionPreference = "Stop"
$RootDir = Split-Path -Parent $PSScriptRoot
$BinDir = Join-Path $RootDir "bin"
New-Item -ItemType Directory -Force -Path $BinDir | Out-Null

Write-Host "Hedef klasor: $BinDir" -ForegroundColor Cyan

# 1) yt-dlp.exe (YouTube ve video linkleri)
$YtDlpPath = Join-Path $BinDir "yt-dlp.exe"
if (-not (Test-Path $YtDlpPath)) {
    Write-Host "[1/2] yt-dlp.exe indiriliyor..." -ForegroundColor Yellow
    curl.exe -L --fail --retry 3 --output $YtDlpPath "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe"
    if ($LASTEXITCODE -ne 0) { throw "yt-dlp.exe indirilemedi." }
    Write-Host "yt-dlp.exe hazir." -ForegroundColor Green
} else {
    Write-Host "[1/2] yt-dlp.exe zaten mevcut." -ForegroundColor Green
}

# 2) mpv.exe (shinchiro/mpv-winbuild-cmake resmi Windows oynatici)
$MpvExePath = Join-Path $BinDir "mpv.exe"
if (-not (Test-Path $MpvExePath)) {
    Write-Host "[2/2] En guncel mpv.exe surumu GitHub'dan araniyor..." -ForegroundColor Yellow
    $headers = @{ "User-Agent" = "izleme-setup" }
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/shinchiro/mpv-winbuild-cmake/releases/latest" -Headers $headers
    $asset = $release.assets | Where-Object { $_.name -match "^mpv-x86_64-\d+.*\.7z$" -and $_.name -notmatch "v3" } | Select-Object -First 1
    if (-not $asset) {
        $asset = $release.assets | Where-Object { $_.name -match "^mpv-x86_64.*\.7z$" } | Select-Object -First 1
    }
    if (-not $asset) {
        throw "GitHub surumunde mpv-x86_64 .7z dosyasi bulunamadi."
    }

    $tmpArchive = Join-Path $BinDir $asset.name
    $tmpExtract = Join-Path $BinDir "_mpv_exe_tmp"
    Write-Host "Indiriliyor: $($asset.name)" -ForegroundColor Yellow
    curl.exe -L --fail --retry 3 --output $tmpArchive $asset.browser_download_url
    if ($LASTEXITCODE -ne 0) { throw "mpv.exe arsivi indirilemedi." }

    New-Item -ItemType Directory -Force -Path $tmpExtract | Out-Null
    tar -xf $tmpArchive -C $tmpExtract
    $foundExe = Get-ChildItem -Path $tmpExtract -Recurse -Filter "mpv.exe" | Select-Object -First 1
    if (-not $foundExe) {
        throw "Arsiv icinde mpv.exe bulunamadi."
    }
    Copy-Item $foundExe.FullName -Destination $MpvExePath -Force
    Remove-Item $tmpExtract -Recurse -Force
    Remove-Item $tmpArchive -Force
    Write-Host "mpv.exe hazir." -ForegroundColor Green
} else {
    Write-Host "[2/3] mpv.exe zaten mevcut." -ForegroundColor Green
}

# 3) ffmpeg.exe (Jellyfin tarzı canlı GPU/CPU transcode - ping koruyucu)
$FfmpegPath = Join-Path $BinDir "ffmpeg.exe"
if (-not (Test-Path $FfmpegPath)) {
    Write-Host "[3/3] En guncel ffmpeg essentials (.7z) GitHub'dan araniyor..." -ForegroundColor Yellow
    $headers = @{ "User-Agent" = "izleme-setup" }
    $ffRelease = Invoke-RestMethod -Uri "https://api.github.com/repos/GyanD/codexffmpeg/releases/latest" -Headers $headers
    $ffAsset = $ffRelease.assets | Where-Object { $_.name -match "essentials_build\.7z$" } | Select-Object -First 1
    if (-not $ffAsset) { throw "ffmpeg essentials paketi bulunamadi." }
    $tmpArc = Join-Path $BinDir $ffAsset.name
    $tmpExtract = Join-Path $BinDir "_ffmpeg_tmp"
    curl.exe -L --fail --retry 3 --output $tmpArc $ffAsset.browser_download_url
    if ($LASTEXITCODE -ne 0) { throw "ffmpeg arsivi indirilemedi." }
    New-Item -ItemType Directory -Force -Path $tmpExtract | Out-Null
    tar -xf $tmpArc -C $tmpExtract
    $foundFf = Get-ChildItem -Path $tmpExtract -Recurse -Filter "ffmpeg.exe" | Select-Object -First 1
    if (-not $foundFf) { throw "Arsiv icinde ffmpeg.exe bulunamadi." }
    Copy-Item $foundFf.FullName -Destination $FfmpegPath -Force
    Remove-Item $tmpExtract -Recurse -Force
    Remove-Item $tmpArc -Force
    Write-Host "ffmpeg.exe hazir." -ForegroundColor Green
} else {
    Write-Host "[3/3] ffmpeg.exe zaten mevcut." -ForegroundColor Green
}

Write-Host ""
Write-Host "Izleme medya motorlari hazir!" -ForegroundColor Cyan
Get-ChildItem $BinDir -Include "mpv.exe","yt-dlp.exe","ffmpeg.exe" -Name | ForEach-Object {
    $f = Get-Item (Join-Path $BinDir $_)
    [PSCustomObject]@{ Name = $f.Name; MB = [math]::Round($f.Length / 1MB, 2) }
} | Format-Table -AutoSize
