# Izleme — Radmin VPN / LAN Birlikte Anime & Film (Saf Rust + mpv IPC + WebRTC UDP)

Node.js, Electron ve bulut sunucu gerektirmeyen; **Radmin VPN**, Tailscale, Hamachi veya yerel ağ (LAN) üzerinden arkadaşınla düşük gecikmeyle anime, film ve video izlemeni sağlayan **saf Rust** masaüstü uygulaması.

## Öne Çıkan Özellikler

* **Tek Pencere Native `mpv.exe` (`--wid`) + Windows Named Pipe IPC:** Ayrı pencere karmaşası ve çirkin varsayılan `mpv` arayüzü (`--osc=no`) yok! Gerçek donanım hızlandırmalı `mpv.exe` doğrudan `Izleme.exe` penceresinin içine native Win32 child pencere olarak gömülür. Alt oynatma çubuğu + sağda açılıp kapanan **4 sekmeli Birleşik Panel** (`Sohbet` | `Ses & Altyazı` | `Bölümler` | `Ayarlar`) sayesinde izlerken tüm ses kanallarına, altyazılara, gecikme/renk ayarlarına ve oda ayarlarına tek ekrandan ulaşırsın. Tam ekranda (`F` / çift tık) paneller ve alt çubuk otomatik gizlenir.
* **Yankısız Akıllı Senkronizasyon:** Sunucu komutları gönderene geri yansıtmaz (`broadcast_except`). Küçük zaman kaymalarında (`0.45–1.8 sn`) sert `seek` yerine yumuşak hız telafisi (`1.04x / 0.96x`) uygular.
* **WebRTC UDP Sesli Ekran Paylaşımı (Sıfır Node.js):** Yerleşik Rust sunucusunun sunduğu saf HTML5 WebRTC sayfası ile Chrome/Edge GPU hızlandırmalı **1080p 60fps + sistem sesi** paylaşımı (~50–120 ms UDP P2P).
* **Tek `.exe` Yerleşik Ev Sahibi Sunucusu:** Ayrı sunucu programı açmana gerek yok. *"Odayı Başlat"* dediğinde sunucu otomatik açılır, **Radmin VPN (`26.x.x.x`)** IP'ni algılar ve tek tıkla kopyalanabilir davet kodu (`26.x.x.x:8080/KOD`) üretir.
* **4 Farklı İzleme Modu:**
  1. **Yerel Eşleştir (0 Ping):** Aynı MKV/MP4 dosyası iki bilgisayarda da varsa sıfır bant genişliğiyle senkronize oynatma.
  2. **Dosya Yayınla (Tek PC — Upload Hız Sınırlı):** Dosya sadece sendeyse, ayarlanabilir upload sınırı (4 / 8 / 15 Mbps) sayesinde Radmin pingini şişirmeden HTTP Range akışıyla orijinal MKV yayını.
  3. **YouTube / Direkt Video / HLS Linkleri:** `yt-dlp` entegrasyonu ile doğrudan `mpv.exe` içinde oynatma.
  4. **Sesli Ekran Paylaşımı (WebRTC UDP):** Tarayıcıdaki anime/film sitelerini sesli ve akıcı paylaşma.
* **Anime & Sinema Konforu:** Çoklu bölüm çalma listesi + otomatik sonraki bölüm, **OP Atla (+85sn)**, harici `.ass`/`.srt` altyazıyı arkadaşına otomatik aktarma, sürükle-bırak (Drag & Drop), canlı altyazı/görüntü ayarları ve Radmin IP geçmişi.

---

## Proje Yapısı

```text
├── shared/     # Ortak WebSocket, senkronizasyon, altyazı ve WebRTC sinyal protokolü
├── server/     # Saf Rust (tokio + axum) yerleşik/bağımsız sunucu + WebRTC HTML5 sayfası
├── client/     # Saf Rust (eframe/egui) masaüstü uygulaması + mpv Named Pipe IPC motoru
└── scripts/    # Native araç indirici (mpv.exe, yt-dlp.exe) ve taşınabilir paketleyici
```

---

## Kaynak Koddan Derleme (Windows)

### Gereksinimler
* [Rust (stable MSVC)](https://rustup.rs/) ve Visual Studio C++ Build Tools

### 1. Harici Medya Motorlarını İndir (`mpv.exe` ve `yt-dlp.exe`)
```powershell
powershell -ExecutionPolicy Bypass -File scripts/setup_media_tools.ps1
```

### 2. Testleri Çalıştır ve Release Derle
```powershell
cargo test --workspace
cargo build --release -p izleme-client
```

### 3. Taşınabilir Klasör & ZIP Paketi Oluştur
```powershell
powershell -ExecutionPolicy Bypass -File scripts/build_portable.ps1
```
Çıktılar `dist/Izleme/` ve `dist/Izleme-Portable.zip` konumunda oluşur.

---

## Radmin VPN ile Hızlı Kullanım

1. İkiniz de **Radmin VPN** üzerinde aynı ağa katılın.
2. **Ev Sahibi:** `Izleme.exe` → **Ana Sayfa** → **Oda Kur (Ev Sahibi)** → yeşil `Radmin VPN (26.x.x.x)` IP'sini seç → **Odayı Başlat** → **Daveti Kopyala**.
3. **Arkadaşın:** `Izleme.exe` → **Arkadaşına Bağlan** → gelen daveti (`26.x.x.x:8080/KOD`) yapıştır → **Katıl**.

*(İlk açılışta Windows Güvenlik Duvarı izin isterse onaylayın.)*

## Lisans

Bu proje [MIT Lisansı](LICENSE) ile lisanslanmıştır.
