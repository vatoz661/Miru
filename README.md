# Izleme — Radmin VPN / LAN Birlikte Anime & Film (Saf Rust + mpv IPC + WebRTC UDP)

Node.js, Electron ve bulut sunucu gerektirmeyen; **Radmin VPN**, Tailscale, Hamachi veya yerel ağ (LAN) üzerinden arkadaşınla düşük gecikmeyle anime, film ve video izlemeni sağlayan **saf Rust** masaüstü uygulaması.

## Öne Çıkan Özellikler

* **Tek Pencere Native `mpv.exe` (`--wid`) + Windows Named Pipe IPC:** Ayrı pencere karmaşası ve çirkin varsayılan `mpv` arayüzü (`--osc=no`) yok! Gerçek donanım hızlandırmalı `mpv.exe` doğrudan `Izleme.exe` penceresinin içine native Win32 child pencere olarak gömülür. Alt oynatma çubuğu + sağda açılıp kapanan **4 sekmeli Birleşik Panel** (`Sohbet` | `Ses & Altyazı` | `Bölümler` | `Ayarlar`) sayesinde izlerken tüm ses kanallarına, altyazılara, gecikme/renk ayarlarına ve oda ayarlarına tek ekrandan ulaşırsın. Tam ekranda (`F` / çift tık) paneller ve alt çubuk otomatik gizlenir.
* **Yankısız Akıllı Senkronizasyon:** Sunucu komutları gönderene geri yansıtmaz (`broadcast_except`), hedef-karşılaştırmalı akıllı yankı filtresi ve 5 saniyelik kendini onaran Ev Sahibi Heartbeat'i kullanır. Oynatma hızına **asla** otomatik müdahale etmez (ses/müzik tonu bozulmaz); sadece gerçek kaymalarda (`> 2.0 sn`) temiz seek uygular.
* **WebRTC UDP Sesli Ekran Paylaşımı (Sıfır Node.js):** Yerleşik Rust sunucusunun sunduğu saf HTML5 WebRTC sayfası ile Chrome/Edge GPU hızlandırmalı **1080p 60fps + sistem sesi** paylaşımı (~50–120 ms UDP P2P).
* **Tek `.exe` Yerleşik Ev Sahibi Sunucusu:** Ayrı sunucu programı açmana gerek yok. *"Odayı Başlat"* dediğinde sunucu otomatik açılır, **Radmin VPN (`26.x.x.x`)** IP'ni algılar ve tek tıkla kopyalanabilir davet kodu (`26.x.x.x:8080/KOD`) üretir.
* **4 Farklı İzleme Modu:**
  1. **Yerel Eşleştir (0 Ping):** Aynı MKV/MP4 dosyası iki bilgisayarda da varsa sıfır bant genişliğiyle senkronize oynatma.
  2. **Dosya Yayınla (Tek PC — Jellyfin Tarzı Canlı GPU Transcode & 16KB Pacing):** Dosya sadece sendeyse, ekran kartınla (NVIDIA NVENC / AMD AMF / Intel QSV, yoksa CPU `libx264`) 20 Mbps MKV'yi canlı olarak **720p 2.5 Mbps / 1080p 4.5 Mbps / 480p 1.2 Mbps**'e indirerek (`.ass` altyazı ve ses kanalları korunur!) veya Orijinal modda 16 KB token-bucket hız dengeleyiciyle ping şişmeden yayınla.
  3. **Doğrudan P2P (Otomatik UPnP — Radmin'siz):** Modem destekliyorsa tek tıkla UPnP port yönlendirmesi açarak Radmin VPN'e gerek kalmadan doğrudan P2P bağlantı kur.
  4. **YouTube / Direkt Video / HLS Linkleri:** `yt-dlp` entegrasyonu ile doğrudan `mpv.exe` içinde oynatma.
  5. **Sesli Ekran Paylaşımı (WebRTC UDP):** Tarayıcıdaki anime/film sitelerini sesli ve akıcı paylaşma.
* **Çift Yönlü Tam Dosya Paylaşımı (`Dosyalar` Sekmesi):** İnternet zayıfsa veya büyük bir MKV'yi stream etmek istemiyorsan, dosyayı doğrudan arkadaşına (veya arkadaşın sana!) gönderebilirsin. Bellek şişirmeden (`< 2 MB RAM`) parça parça akar, bağlantı kopsa bile kaldığı byte'tan devam eder (**HTTP Range Resume**) ve inince tek tık **`▶ 0 Ping İzle`** ile yerel eşleştirmede açılır.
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
