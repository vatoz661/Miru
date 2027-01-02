# Izleme V2 - Taşınabilir (Portable) Windows Paketi ve ZIP Oluşturucu
# Kullanım: powershell -ExecutionPolicy Bypass -File scripts/build_portable.ps1

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
$RootDir = Split-Path -Parent $PSScriptRoot
$ExePath = Join-Path $RootDir "target\release\Izleme.exe"
$BinDir = Join-Path $RootDir "bin"
$DistRoot = Join-Path $RootDir "dist"
$AppDir = Join-Path $DistRoot "Izleme"
$ZipPath = Join-Path $DistRoot "Izleme-Portable.zip"

if (-not (Test-Path $ExePath)) {
    throw "Release Izleme.exe bulunamadi: $ExePath"
}

if (Test-Path $AppDir) {
    Remove-Item $AppDir -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $AppDir | Out-Null

Copy-Item $ExePath -Destination (Join-Path $AppDir "Izleme.exe") -Force

foreach ($tool in @("mpv.exe", "yt-dlp.exe", "ffmpeg.exe")) {
    $src = Join-Path $BinDir $tool
    if (Test-Path $src) {
        Copy-Item $src -Destination (Join-Path $AppDir $tool) -Force
    } else {
        Write-Warning "Uyari: $tool bulunamadi ($src)"
    }
}

$GuideText = @"
============================================================
  IZLEME V2 - Radmin VPN Birlikte Anime & Film
  (Gercek mpv.exe IPC + WebRTC UDP Sesli Ekran Paylasimi)
============================================================

KURULUM GEREKTIRMEZ! Sadece Izleme.exe dosyasina cift tikla.

NASIL KULLANILIR? (Radmin VPN ile)
------------------------------------------------------------
1) Ikiniz de Radmin VPN'de ayni aga katilin.
2) EV SAHIBI (Odayi kuran):
   - Izleme.exe'yi ac -> "Ana Sayfa" -> "Oda Kur (Ev Sahibi)".
   - Listeden yesil "Radmin VPN (26.x.x.x)" IP'sini sec.
   - "Odayi Baslat" butonuna bas (Guvenlik duvari sorarsa Izin Ver).
   - Ust cubuktan "Daveti Kopyala" diyip arkadasina gonder.

3) ARKADASIN (Katilan):
   - Izleme.exe'yi ac -> "Arkadasina Baglan" sekmesine gec.
   - Gelen daveti (orn: 26.x.x.x:8080/K7M9P2) yapistir -> "Katil".

IZLEME MODLARI (HANGISINI NE ZAMAN KULLANMALI?)
------------------------------------------------------------
1. Yerel Eslestir (0 Ping — En Stabil!):
   Ayni MKV/MP4 dosyasi ikinizde de varsa 0 bant genisligi ile
   gercek mpv.exe penceresinde sifir donmayla senkronize izleyin.
   (mpv icinde Space / ok tuslari / F tam ekran direkt calisir!)

2. Sesli Ekran Paylas (WebRTC UDP — En Dusuk Gecikme!):
   Tarayicidan anime sitesi veya film aciyorsaniz tek tikla
   Chrome/Edge GPU hizlandirmali 1080p 60fps + sistem sesi yayini!

3. Dosya Yayinla (Tek PC — Upload Hiz Sinirli):
   Dosya sadece sendeyse, Ayarlar'dan upload sinirini (orn. 8 Mbps)
   secerek Radmin pingini sisirmeden arkadasina izletebilirsin.

4. YouTube / Link & Ortak Altyazi:
   YouTube linki yapistir veya .ass/.srt altyazi dosyasini pencereye
   surukle-birak — altyazi arkadasinin mpv.exe'sine otomatik gider!
"@

Set-Content -Path (Join-Path $AppDir "NASIL_KULLANILIR.txt") -Value $GuideText -Encoding UTF8

if (Test-Path $ZipPath) {
    Remove-Item $ZipPath -Force
}
Add-Type -AssemblyName System.IO.Compression.FileSystem
[System.IO.Compression.ZipFile]::CreateFromDirectory($AppDir, $ZipPath, [System.IO.Compression.CompressionLevel]::Optimal, $true)

Write-Host ""
Write-Host "Izleme V2 tasinabilir paketi hazirlandi!" -ForegroundColor Green
Write-Host "Klasor : $AppDir" -ForegroundColor Cyan
Write-Host "ZIP    : $ZipPath" -ForegroundColor Cyan
Get-ChildItem $AppDir | Select-Object Name, @{Name="MB";Expression={[math]::Round($_.Length / 1MB, 2)}} | Format-Table -AutoSize
Get-Item $ZipPath | Select-Object Name, @{Name="MB";Expression={[math]::Round($_.Length / 1MB, 2)}} | Format-Table -AutoSize
