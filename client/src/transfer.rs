use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use futures_util::{stream, StreamExt};
use izleme_shared::encode_header_utf8;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::net::to_http_base_url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    Upload,
    Download,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferStatus {
    Active,
    Completed(PathBuf),
    Cancelled,
    Failed(String),
}

pub struct ActiveTransfer {
    pub id: String,
    pub file_name: String,
    pub direction: TransferDirection,
    pub total_bytes: u64,
    pub done_bytes: Arc<AtomicU64>,
    pub speed_bps: Arc<AtomicU64>,
    pub cancel: Arc<AtomicBool>,
    pub status: Arc<Mutex<TransferStatus>>,
}

impl ActiveTransfer {
    pub fn progress(&self) -> f32 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        (self.done_bytes.load(Ordering::Relaxed) as f64 / self.total_bytes as f64).clamp(0.0, 1.0)
            as f32
    }

    pub fn done(&self) -> u64 {
        self.done_bytes.load(Ordering::Relaxed)
    }

    pub fn speed(&self) -> u64 {
        self.speed_bps.load(Ordering::Relaxed)
    }

    pub fn current_status(&self) -> TransferStatus {
        self.status
            .lock()
            .map(|s| s.clone())
            .unwrap_or(TransferStatus::Cancelled)
    }

    pub fn cancel_now(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// İndirilen dosyalar için varsayılan klasör: `%USERPROFILE%\Downloads\Izleme`.
pub fn default_download_dir() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(profile).join("Downloads").join("Izleme");
        let _ = std::fs::create_dir_all(&p);
        return p;
    }
    let fallback = std::env::temp_dir().join("IzlemeDownloads");
    let _ = std::fs::create_dir_all(&fallback);
    fallback
}

/// Arkadaşın tam video/dosyayı bellek şişirmeden (64 KB streaming) sunucuya yüklemesi.
pub fn start_streaming_upload(
    server_url: &str,
    room_code: &str,
    sender_name: String,
    source_path: PathBuf,
    egui_ctx: egui::Context,
) -> Result<ActiveTransfer, String> {
    let meta = std::fs::metadata(&source_path)
        .map_err(|e| format!("Dosya bilgisi okunamadı: {e}"))?;
    let total_bytes = meta.len();
    if total_bytes == 0 {
        return Err("Boş dosya gönderilemez.".into());
    }

    let file_name = source_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "video.mkv".to_string());

    let upload_url = format!(
        "{}/transfer/{}/upload",
        to_http_base_url(server_url),
        room_code.trim().to_uppercase()
    );

    let done_bytes = Arc::new(AtomicU64::new(0));
    let speed_bps = Arc::new(AtomicU64::new(0));
    let cancel = Arc::new(AtomicBool::new(false));
    let status = Arc::new(Mutex::new(TransferStatus::Active));

    let done_bg = done_bytes.clone();
    let speed_bg = speed_bps.clone();
    let cancel_bg = cancel.clone();
    let status_bg = status.clone();
    let src_bg = source_path.clone();
    let fname_bg = file_name.clone();

    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            set_status(&status_bg, TransferStatus::Failed("Runtime hatası".into()));
            return;
        };

        rt.block_on(async move {
            let file = match tokio::fs::File::open(&src_bg).await {
                Ok(f) => f,
                Err(e) => {
                    set_status(&status_bg, TransferStatus::Failed(format!("Dosya açılamadı: {e}")));
                    egui_ctx.request_repaint();
                    return;
                }
            };

            let state = (
                file,
                vec![0u8; 64 * 1024],
                done_bg.clone(),
                speed_bg.clone(),
                cancel_bg.clone(),
                Instant::now(),
                0u64,
                egui_ctx.clone(),
            );

            let body_stream = stream::unfold(state, |(mut f, mut buf, done, spd, cnl, mut last_t, mut window_bytes, ctx)| async move {
                if cnl.load(Ordering::Relaxed) {
                    return Some((Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled")), (f, buf, done, spd, cnl, last_t, window_bytes, ctx)));
                }
                match f.read(&mut buf).await {
                    Ok(0) => None,
                    Ok(n) => {
                        done.fetch_add(n as u64, Ordering::Relaxed);
                        window_bytes += n as u64;
                        let elapsed = last_t.elapsed();
                        if elapsed >= Duration::from_millis(400) {
                            let bps = (window_bytes as f64 / elapsed.as_secs_f64()) as u64;
                            spd.store(bps, Ordering::Relaxed);
                            window_bytes = 0;
                            last_t = Instant::now();
                            ctx.request_repaint();
                        }
                        let chunk = buf[..n].to_vec();
                        Some((Ok(chunk), (f, buf, done, spd, cnl, last_t, window_bytes, ctx)))
                    }
                    Err(e) => Some((Err(e), (f, buf, done, spd, cnl, last_t, window_bytes, ctx))),
                }
            });

            let client = reqwest::Client::new();
            let res = client
                .post(&upload_url)
                .header("x-file-name-hex", encode_header_utf8(&fname_bg))
                .header("x-sender-name-hex", encode_header_utf8(&sender_name))
                .body(reqwest::Body::wrap_stream(body_stream))
                .send()
                .await;

            if cancel_bg.load(Ordering::Relaxed) {
                set_status(&status_bg, TransferStatus::Cancelled);
            } else {
                match res {
                    Ok(resp) if resp.status().is_success() => {
                        done_bg.store(total_bytes, Ordering::Relaxed);
                        set_status(&status_bg, TransferStatus::Completed(src_bg));
                    }
                    Ok(resp) => {
                        set_status(
                            &status_bg,
                            TransferStatus::Failed(format!("Sunucu hatası (HTTP {})", resp.status())),
                        );
                    }
                    Err(e) => {
                        set_status(
                            &status_bg,
                            TransferStatus::Failed(format!("Gönderim kesildi: {e}")),
                        );
                    }
                }
            }
            speed_bg.store(0, Ordering::Relaxed);
            egui_ctx.request_repaint();
        });
    });

    Ok(ActiveTransfer {
        id: format!("up_{}", izleme_shared::now_unix_ms()),
        file_name,
        direction: TransferDirection::Upload,
        total_bytes,
        done_bytes,
        speed_bps,
        cancel,
        status,
    })
}

/// Paylaşılan dosyayı HTTP Range desteğiyle (yarıda kaldıysa kaldığı yerden devam ederek!) indirir.
pub fn start_resumable_download(
    server_url: &str,
    transfer_id: String,
    file_name: String,
    download_path: &str,
    total_bytes: u64,
    dest_path: PathBuf,
    egui_ctx: egui::Context,
) -> ActiveTransfer {
    let url = format!("{}{}", to_http_base_url(server_url), download_path);
    let existing_len = std::fs::metadata(&dest_path).map(|m| m.len()).unwrap_or(0);
    let resume_from = if existing_len > 0 && existing_len < total_bytes {
        existing_len
    } else {
        0
    };

    let done_bytes = Arc::new(AtomicU64::new(resume_from));
    let speed_bps = Arc::new(AtomicU64::new(0));
    let cancel = Arc::new(AtomicBool::new(false));
    let status = Arc::new(Mutex::new(TransferStatus::Active));

    let done_bg = done_bytes.clone();
    let speed_bg = speed_bps.clone();
    let cancel_bg = cancel.clone();
    let status_bg = status.clone();
    let dest_bg = dest_path.clone();

    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            set_status(&status_bg, TransferStatus::Failed("Runtime hatası".into()));
            return;
        };

        rt.block_on(async move {
            if let Some(parent) = dest_bg.parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }

            let client = reqwest::Client::new();
            let mut req = client.get(&url);
            if resume_from > 0 {
                req = req.header("Range", format!("bytes={resume_from}-"));
            }

            let resp = match req.send().await {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    set_status(
                        &status_bg,
                        TransferStatus::Failed(format!("İndirme hatası (HTTP {})", r.status())),
                    );
                    egui_ctx.request_repaint();
                    return;
                }
                Err(e) => {
                    set_status(
                        &status_bg,
                        TransferStatus::Failed(format!("Bağlantı hatası: {e}")),
                    );
                    egui_ctx.request_repaint();
                    return;
                }
            };

            let is_partial = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
            let file = if is_partial && resume_from > 0 {
                tokio::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&dest_bg)
                    .await
            } else {
                done_bg.store(0, Ordering::Relaxed);
                tokio::fs::File::create(&dest_bg).await
            };

            let mut file = match file {
                Ok(f) => f,
                Err(e) => {
                    set_status(
                        &status_bg,
                        TransferStatus::Failed(format!("Hedef dosya açılamadı: {e}")),
                    );
                    egui_ctx.request_repaint();
                    return;
                }
            };

            let mut stream = resp.bytes_stream();
            let mut last_t = Instant::now();
            let mut window_bytes = 0u64;

            while let Some(chunk_res) = stream.next().await {
                if cancel_bg.load(Ordering::Relaxed) {
                    let _ = file.flush().await;
                    set_status(&status_bg, TransferStatus::Cancelled);
                    speed_bg.store(0, Ordering::Relaxed);
                    egui_ctx.request_repaint();
                    return;
                }
                match chunk_res {
                    Ok(chunk) => {
                        if let Err(e) = file.write_all(&chunk).await {
                            set_status(
                                &status_bg,
                                TransferStatus::Failed(format!("Disk yazma hatası: {e}")),
                            );
                            speed_bg.store(0, Ordering::Relaxed);
                            egui_ctx.request_repaint();
                            return;
                        }
                        let n = chunk.len() as u64;
                        done_bg.fetch_add(n, Ordering::Relaxed);
                        window_bytes += n;
                        let elapsed = last_t.elapsed();
                        if elapsed >= Duration::from_millis(350) {
                            let bps = (window_bytes as f64 / elapsed.as_secs_f64()) as u64;
                            speed_bg.store(bps, Ordering::Relaxed);
                            window_bytes = 0;
                            last_t = Instant::now();
                            egui_ctx.request_repaint();
                        }
                    }
                    Err(e) => {
                        let _ = file.flush().await;
                        set_status(
                            &status_bg,
                            TransferStatus::Failed(format!(
                                "İndirme kesildi (tekrar basarsan kaldığı yerden devam eder): {e}"
                            )),
                        );
                        speed_bg.store(0, Ordering::Relaxed);
                        egui_ctx.request_repaint();
                        return;
                    }
                }
            }

            let _ = file.flush().await;
            set_status(&status_bg, TransferStatus::Completed(dest_bg));
            speed_bg.store(0, Ordering::Relaxed);
            egui_ctx.request_repaint();
        });
    });

    ActiveTransfer {
        id: transfer_id,
        file_name,
        direction: TransferDirection::Download,
        total_bytes,
        done_bytes,
        speed_bps,
        cancel,
        status,
    }
}

fn set_status(slot: &Arc<Mutex<TransferStatus>>, next: TransferStatus) {
    if let Ok(mut g) = slot.lock() {
        *g = next;
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_eta(remaining_bytes: u64, speed_bps: u64) -> String {
    if speed_bps == 0 {
        return "--".into();
    }
    let secs = remaining_bytes / speed_bps;
    if secs >= 3600 {
        format!("{}sa {}dk", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}dk {}sn", secs / 60, secs % 60)
    } else {
        format!("{secs}sn")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_file_sizes_and_eta() {
        assert_eq!(format_bytes(500), "500 B");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GB");
        assert_eq!(format_eta(10_000_000, 1_000_000), "10sn");
        assert_eq!(format_eta(125_000_000, 1_000_000), "2dk 5sn");
    }
}
