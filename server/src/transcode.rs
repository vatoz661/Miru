use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

use bytes::Bytes;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tracing::{info, warn};

/// Tek PC'den dosya yayınlama kalite profili.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamProfile {
    /// Orijinal dosya (Direct Play — yeniden kodlama yok, en yüksek kalite).
    Original,
    /// 1080p • 4.5 Mbps (Jellyfin canlı GPU/CPU transcode — dengeli).
    P1080_4500k,
    /// 720p • 2.5 Mbps (Jellyfin canlı GPU/CPU transcode — düşük ping, önerilen).
    P720_2500k,
    /// 480p • 1.2 Mbps (Çok düşük upload / Radmin relay dostu).
    P480_1200k,
}

impl StreamProfile {
    pub fn as_id(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::P1080_4500k => "1080p",
            Self::P720_2500k => "720p",
            Self::P480_1200k => "480p",
        }
    }

    pub fn from_id(id: &str) -> Self {
        match id {
            "original" => Self::Original,
            "1080p" => Self::P1080_4500k,
            "480p" => Self::P480_1200k,
            _ => Self::P720_2500k,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Orijinal (Direct Play)",
            Self::P1080_4500k => "1080p • 4.5 Mbps",
            Self::P720_2500k => "720p • 2.5 Mbps (Düşük Ping)",
            Self::P480_1200k => "480p • 1.2 Mbps (Ultra Hafif)",
        }
    }

    pub fn is_transcode(self) -> bool {
        !matches!(self, Self::Original)
    }

    fn params(self) -> (u32, &'static str, &'static str) {
        match self {
            Self::Original => (1080, "4500k", "9000k"),
            Self::P1080_4500k => (1080, "4500k", "9000k"),
            Self::P720_2500k => (720, "2500k", "5000k"),
            Self::P480_1200k => (480, "1200k", "2400k"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoEncoder {
    Nvenc,
    Amf,
    Qsv,
    CpuX264,
}

impl VideoEncoder {
    pub fn label(self) -> &'static str {
        match self {
            Self::Nvenc => "NVIDIA NVENC (GPU)",
            Self::Amf => "AMD AMF (GPU)",
            Self::Qsv => "Intel QSV (GPU)",
            Self::CpuX264 => "CPU (libx264)",
        }
    }
}

pub fn find_ffmpeg_binary() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("ffmpeg.exe"));
            candidates.push(dir.join("bin").join("ffmpeg.exe"));
            if let Some(root) = dir.parent().and_then(|p| p.parent()) {
                candidates.push(root.join("bin").join("ffmpeg.exe"));
            }
        }
    }
    candidates.push(PathBuf::from("bin").join("ffmpeg.exe"));
    candidates.push(PathBuf::from("ffmpeg.exe"));
    candidates.into_iter().find(|p| p.exists())
}

/// Bilgisayardaki en hızlı çalışan donanım GPU kodlayıcısını 1 karelik hızlı testle algılar.
pub fn detect_best_encoder() -> Option<VideoEncoder> {
    static CACHED: OnceLock<Option<VideoEncoder>> = OnceLock::new();
    *CACHED.get_or_init(|| {
        let ffmpeg = find_ffmpeg_binary()?;
        for (enc, codec_name) in [
            (VideoEncoder::Nvenc, "h264_nvenc"),
            (VideoEncoder::Amf, "h264_amf"),
            (VideoEncoder::Qsv, "h264_qsv"),
        ] {
            if probe_encoder(&ffmpeg, codec_name) {
                info!("Canlı transcode için GPU kodlayıcı algılandı: {}", enc.label());
                return Some(enc);
            }
        }
        info!("GPU kodlayıcı bulunamadı; CPU libx264 kullanılacak.");
        Some(VideoEncoder::CpuX264)
    })
}

fn probe_encoder(ffmpeg: &Path, codec: &str) -> bool {
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        "color=c=black:s=256x144:d=0.1",
        "-frames:v",
        "1",
        "-c:v",
        codec,
        "-f",
        "null",
        "-",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd.status().map(|s| s.success()).unwrap_or(false)
}

/// Jellyfin tarzı canlı Matroska transcode akışı başlatır (tüm ses + .ass altyazıları korur!).
/// İstemci bağlantısı kesildiğinde veya yeni seek geldiğinde ffmpeg süreci anında temizlenir.
pub fn spawn_transcode_stream(
    file_path: PathBuf,
    start_secs: f64,
    profile: StreamProfile,
) -> Result<impl futures_util::Stream<Item = Result<Bytes, std::io::Error>>, String> {
    let ffmpeg = find_ffmpeg_binary()
        .ok_or_else(|| "ffmpeg.exe bulunamadı; canlı transcode yapılamıyor.".to_string())?;
    let encoder = detect_best_encoder().unwrap_or(VideoEncoder::CpuX264);
    let (max_h, bitrate, bufsize) = profile.params();

    let mut cmd = tokio::process::Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error"]);

    if start_secs > 0.1 {
        cmd.args(["-ss", &format!("{start_secs:.3}")]);
    }

    cmd.arg("-i").arg(&file_path);
    // Orijinal zaman damgalarını koru -> mpv time-pos ve .ass altyazılar birebir hizalı kalır!
    cmd.args([
        "-copyts",
        "-map",
        "0:v:0",
        "-map",
        "0:a?",
        "-map",
        "0:s?",
        "-vf",
        &format!("scale=-2:'min({max_h},ih)'"),
        "-pix_fmt",
        "yuv420p",
    ]);

    match encoder {
        VideoEncoder::Nvenc => {
            cmd.args([
                "-c:v", "h264_nvenc", "-preset", "p4", "-tune", "ll", "-rc", "vbr", "-b:v",
                bitrate, "-maxrate", bitrate, "-bufsize", bufsize,
            ]);
        }
        VideoEncoder::Amf => {
            cmd.args([
                "-c:v", "h264_amf", "-quality", "speed", "-rc", "cbr", "-b:v", bitrate,
                "-maxrate", bitrate, "-bufsize", bufsize,
            ]);
        }
        VideoEncoder::Qsv => {
            cmd.args([
                "-c:v", "h264_qsv", "-preset", "veryfast", "-b:v", bitrate, "-maxrate", bitrate,
                "-bufsize", bufsize,
            ]);
        }
        VideoEncoder::CpuX264 => {
            cmd.args([
                "-c:v", "libx264", "-preset", "veryfast", "-tune", "zerolatency", "-b:v", bitrate,
                "-maxrate", bitrate, "-bufsize", bufsize,
            ]);
        }
    }

    cmd.args([
        "-c:a",
        "aac",
        "-b:a",
        "160k",
        "-ac",
        "2",
        "-c:s",
        "copy",
        "-f",
        "matroska",
        "pipe:1",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("FFmpeg transcode başlatılamadı: {e}"))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "FFmpeg stdout alınamadı.".to_string())?;

    // Küçük tampon + 16 KB paketler -> düşük gecikme ve sıfır zombi süreç!
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(8);

    tokio::spawn(async move {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match stdout.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(Ok(Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                        // İzleyici seek yaptı veya kapattı -> ffmpeg sürecini anında öldür!
                        break;
                    }
                }
                Err(e) => {
                    warn!("Transcode okuma hatası: {e}");
                    let _ = tx.send(Err(e)).await;
                    break;
                }
            }
        }
        let _ = child.kill().await;
    });

    Ok(tokio_stream::wrappers::ReceiverStream::new(rx))
}
