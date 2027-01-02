use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use eframe::egui;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

static PIPE_COUNTER: AtomicU64 = AtomicU64::new(1);

pub fn find_tool_binary(name: &str) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(name));
            candidates.push(dir.join("bin").join(name));
            if let Some(root) = dir.parent().and_then(|p| p.parent()) {
                candidates.push(root.join("bin").join(name));
            }
        }
    }
    candidates.push(PathBuf::from("bin").join(name));
    candidates.push(PathBuf::from(name));

    candidates.into_iter().find(|p| p.exists())
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct MediaTrack {
    pub id: i64,
    #[serde(rename = "type")]
    pub track_type: String,
    pub title: Option<String>,
    pub lang: Option<String>,
    #[serde(default)]
    pub selected: bool,
}

impl MediaTrack {
    pub fn display_label(&self) -> String {
        let mut parts = vec![format!("#{}", self.id)];
        if let Some(lang) = &self.lang {
            if !lang.is_empty() {
                parts.push(lang.to_uppercase());
            }
        }
        if let Some(title) = &self.title {
            if !title.is_empty() {
                parts.push(title.clone());
            }
        }
        parts.join(" - ")
    }
}

#[derive(Debug, Clone)]
pub struct VideoSubTuning {
    pub sub_scale: f64,
    pub sub_delay_secs: f64,
    pub sub_pos: i64,
    pub audio_delay_secs: f64,
    pub brightness: i64,
    pub contrast: i64,
    pub saturation: i64,
    pub gamma: i64,
}

impl Default for VideoSubTuning {
    fn default() -> Self {
        Self {
            sub_scale: 1.0,
            sub_delay_secs: 0.0,
            sub_pos: 100,
            audio_delay_secs: 0.0,
            brightness: 0,
            contrast: 0,
            saturation: 0,
            gamma: 0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MpvSnapshot {
    pub running: bool,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub paused: bool,
    pub speed: f64,
    pub buffering: bool,
    pub eof_reached: bool,
    pub media_title: String,
    pub audio_tracks: Vec<MediaTrack>,
    pub sub_tracks: Vec<MediaTrack>,
}

#[derive(Debug)]
pub enum MpvEvent {
    StateUpdated(MpvSnapshot),
    /// Kullanıcı doğrudan video yüzeyinden duraklattı, oynattı, sardı veya hızı değiştirdi!
    LocalUserAction {
        is_playing: bool,
        position_secs: f64,
        speed: f64,
    },
    /// Kullanıcı gömülü video üzerinde F tuşuna veya çift tıklamaya bastı -> ana pencereyi tam ekran yap.
    ToggleFullscreenRequested,
    ProcessExited,
    Error(String),
}

#[derive(Debug)]
enum MpvCmd {
    LoadMedia {
        target: String,
        paused: bool,
        hwdec: String,
        wid: Option<i64>,
    },
    /// Uzaktan gelen senkronizasyon komutu (yerel yankı algılamasını geçici bastırır).
    ApplyRemoteSync {
        is_playing: bool,
        seek_to: Option<f64>,
        speed: f64,
    },
    /// Küçük kayma için yumuşak hız ayarı (seek atmadan sessizce eşitler).
    SetSpeedSilent(f64),
    SetPausedLocal(bool),
    SeekLocal(f64),
    SetSpeedLocal(f64),
    SetVolume(f64),
    AddSubtitle(String),
    SetAudioTrack(i64),
    SetSubTrack(i64),
    ApplyTuning(VideoSubTuning),
    ShowOsd {
        text: String,
        duration_ms: u32,
    },
    Stop,
    CloseWindow,
}

pub struct MpvController {
    cmd_tx: mpsc::UnboundedSender<MpvCmd>,
    evt_rx: mpsc::UnboundedReceiver<MpvEvent>,
    pub mpv_available: bool,
    pub ytdlp_available: bool,
}

impl MpvController {
    pub fn spawn(egui_ctx: egui::Context) -> Self {
        let mpv_available = find_tool_binary("mpv.exe").is_some();
        let ytdlp_available = find_tool_binary("yt-dlp.exe").is_some();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (evt_tx, evt_rx) = mpsc::unbounded_channel();

        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("mpv IPC tokio runtime başlatılamadı");
            rt.block_on(ipc_manager_loop(cmd_rx, evt_tx, egui_ctx));
        });

        Self {
            cmd_tx,
            evt_rx,
            mpv_available,
            ytdlp_available,
        }
    }

    pub fn load_media(&self, target: &str, paused: bool, hwdec: &str, wid: Option<i64>) {
        let _ = self.cmd_tx.send(MpvCmd::LoadMedia {
            target: target.to_string(),
            paused,
            hwdec: hwdec.to_string(),
            wid,
        });
    }

    pub fn apply_remote_sync(&self, is_playing: bool, seek_to: Option<f64>, speed: f64) {
        let _ = self.cmd_tx.send(MpvCmd::ApplyRemoteSync {
            is_playing,
            seek_to,
            speed,
        });
    }

    pub fn set_speed_silent(&self, speed: f64) {
        let _ = self.cmd_tx.send(MpvCmd::SetSpeedSilent(speed));
    }

    pub fn set_paused_local(&self, paused: bool) {
        let _ = self.cmd_tx.send(MpvCmd::SetPausedLocal(paused));
    }

    pub fn seek_local(&self, secs: f64) {
        let _ = self.cmd_tx.send(MpvCmd::SeekLocal(secs));
    }

    pub fn set_speed_local(&self, speed: f64) {
        let _ = self.cmd_tx.send(MpvCmd::SetSpeedLocal(speed));
    }

    pub fn set_volume(&self, vol: f64) {
        let _ = self.cmd_tx.send(MpvCmd::SetVolume(vol));
    }

    pub fn add_subtitle(&self, path: &str) {
        let _ = self.cmd_tx.send(MpvCmd::AddSubtitle(path.to_string()));
    }

    pub fn set_audio_track(&self, id: i64) {
        let _ = self.cmd_tx.send(MpvCmd::SetAudioTrack(id));
    }

    pub fn set_sub_track(&self, id: i64) {
        let _ = self.cmd_tx.send(MpvCmd::SetSubTrack(id));
    }

    pub fn apply_tuning(&self, tuning: VideoSubTuning) {
        let _ = self.cmd_tx.send(MpvCmd::ApplyTuning(tuning));
    }

    pub fn show_osd(&self, text: &str, duration_ms: u32) {
        let _ = self.cmd_tx.send(MpvCmd::ShowOsd {
            text: text.to_string(),
            duration_ms,
        });
    }

    pub fn stop(&self) {
        let _ = self.cmd_tx.send(MpvCmd::Stop);
    }

    pub fn close_window(&self) {
        let _ = self.cmd_tx.send(MpvCmd::CloseWindow);
    }

    pub fn poll_events(&mut self) -> Vec<MpvEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.evt_rx.try_recv() {
            out.push(ev);
        }
        out
    }
}

impl Drop for MpvController {
    fn drop(&mut self) {
        self.close_window();
    }
}

#[cfg(windows)]
async fn launch_and_connect_mpv(
    hwdec: &str,
    wid: Option<i64>,
) -> Result<
    (
        tokio::process::Child,
        tokio::net::windows::named_pipe::NamedPipeClient,
    ),
    String,
> {
    let mpv_path = find_tool_binary("mpv.exe").ok_or_else(|| {
        "mpv.exe bulunamadı. scripts/setup_media_tools.ps1 ile otomatik indirebilirsin.".to_string()
    })?;

    let seq = PIPE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pipe_name = format!(r"\\.\pipe\izleme-mpv-{}-{seq}", std::process::id());

    let mut cmd = tokio::process::Command::new(mpv_path);
    cmd.args([
        "--idle=yes",
        "--force-window=yes",
        "--keep-open=yes",
        "--osc=no",
        "--osd-bar=no",
        "--osd-font=Segoe UI",
        "--osd-font-size=22",
        "--osd-color=#F4F6FFFF",
        "--osd-border-size=1.5",
        "--osd-align-x=left",
        "--osd-align-y=bottom",
        "--osd-margin-x=20",
        "--osd-margin-y=20",
        "--background-color=#0B0D14",
        &format!("--hwdec={hwdec}"),
        "--sub-auto=fuzzy",
        "--sub-ass=yes",
        "--cache=yes",
        "--cache-secs=12",
        "--demuxer-max-bytes=24MiB",
        "--volume-max=150",
        &format!("--input-ipc-server={pipe_name}"),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());

    if let Some(hwnd) = wid {
        cmd.arg(format!("--wid={hwnd}"));
    } else {
        cmd.arg("--title=Izleme — mpv Oynatıcı");
    }

    if let Some(ytdlp) = find_tool_binary("yt-dlp.exe") {
        let escaped = ytdlp.to_string_lossy().replace('\\', "/");
        cmd.arg("--ytdl=yes");
        cmd.arg(format!("--script-opts=ytdl_hook-ytdl_path={escaped}"));
    }

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("mpv.exe başlatılamadı: {e}"))?;

    for _ in 0..75 {
        if let Ok(Some(_)) = child.try_wait() {
            return Err("mpv.exe beklenmedik şekilde kapandı.".into());
        }
        match tokio::net::windows::named_pipe::ClientOptions::new().open(&pipe_name) {
            Ok(client) => return Ok((child, client)),
            Err(_) => tokio::time::sleep(Duration::from_millis(80)).await,
        }
    }

    let _ = child.kill().await;
    Err("mpv.exe IPC kanalına bağlanılamadı (zaman aşımı).".into())
}

#[cfg(windows)]
async fn write_ipc_json<W: AsyncWriteExt + Unpin>(writer: &mut W, payload: Value) -> bool {
    let mut line = payload.to_string();
    line.push('\n');
    writer.write_all(line.as_bytes()).await.is_ok()
}

#[cfg(windows)]
async fn ipc_manager_loop(
    mut cmd_rx: mpsc::UnboundedReceiver<MpvCmd>,
    evt_tx: mpsc::UnboundedSender<MpvEvent>,
    egui_ctx: egui::Context,
) {
    let send_evt = |ev: MpvEvent| {
        let _ = evt_tx.send(ev);
        egui_ctx.request_repaint();
    };

    while let Some(first_cmd) = cmd_rx.recv().await {
        let (hwdec, wid, pending_cmd) = match first_cmd {
            MpvCmd::LoadMedia {
                target,
                paused,
                hwdec,
                wid,
            } => (
                hwdec.clone(),
                wid,
                Some(MpvCmd::LoadMedia {
                    target,
                    paused,
                    hwdec,
                    wid,
                }),
            ),
            MpvCmd::CloseWindow | MpvCmd::Stop => continue,
            other => ("auto-safe".to_string(), None, Some(other)),
        };

        let (mut child, pipe) = match launch_and_connect_mpv(&hwdec, wid).await {
            Ok(pair) => pair,
            Err(e) => {
                send_evt(MpvEvent::Error(e));
                continue;
            }
        };

        let (read_half, mut writer) = tokio::io::split(pipe);
        let mut lines = BufReader::new(read_half).lines();

        // mpv özelliklerini izlemeye al (sıfır polling!)
        let observed = [
            (1, "pause"),
            (2, "time-pos"),
            (3, "duration"),
            (4, "speed"),
            (5, "paused-for-cache"),
            (6, "eof-reached"),
            (7, "media-title"),
            (8, "track-list"),
            (9, "fullscreen"),
        ];
        for (id, prop) in observed {
            let _ = write_ipc_json(&mut writer, json!({ "command": ["observe_property", id, prop] })).await;
        }
        let mut last_mpv_fs: Option<bool> = None;

        let mut snap = MpvSnapshot {
            running: true,
            speed: 1.0,
            paused: true,
            ..Default::default()
        };
        send_evt(MpvEvent::StateUpdated(snap.clone()));

        // Uzaktan veya uygulama butonlarından gelen komutlarda mpv'nin yankısını bastırma penceresi
        let mut suppress_until = Instant::now() + Duration::from_millis(900);
        let mut last_ui_push = Instant::now();
        let mut pending_seek_emit = false;

        if let Some(cmd) = pending_cmd {
            if !handle_mpv_cmd(cmd, &mut writer, &mut suppress_until).await {
                let _ = child.kill().await;
                send_evt(MpvEvent::ProcessExited);
                continue;
            }
        }

        loop {
            tokio::select! {
                maybe_cmd = cmd_rx.recv() => {
                    match maybe_cmd {
                        Some(MpvCmd::CloseWindow) | None => {
                            let _ = write_ipc_json(&mut writer, json!({ "command": ["quit"] })).await;
                            let _ = child.kill().await;
                            snap.running = false;
                            send_evt(MpvEvent::StateUpdated(snap.clone()));
                            send_evt(MpvEvent::ProcessExited);
                            break;
                        }
                        Some(cmd) => {
                            if !handle_mpv_cmd(cmd, &mut writer, &mut suppress_until).await {
                                break;
                            }
                        }
                    }
                }
                line_res = lines.next_line() => {
                    match line_res {
                        Ok(Some(line)) => {
                            let Ok(val) = serde_json::from_str::<Value>(&line) else {
                                continue;
                            };
                            let Some(event_name) = val.get("event").and_then(|v| v.as_str()) else {
                                continue;
                            };

                            let is_suppressed = Instant::now() < suppress_until;

                            match event_name {
                                "property-change" => {
                                    let prop = val.get("name").and_then(|v| v.as_str()).unwrap_or("");
                                    let data = val.get("data");
                                    match prop {
                                        "pause" => {
                                            if let Some(p) = data.and_then(|d| d.as_bool()) {
                                                let changed = snap.paused != p;
                                                snap.paused = p;
                                                send_evt(MpvEvent::StateUpdated(snap.clone()));
                                                if changed && !is_suppressed && snap.duration_secs > 0.0 {
                                                    send_evt(MpvEvent::LocalUserAction {
                                                        is_playing: !p,
                                                        position_secs: snap.position_secs,
                                                        speed: snap.speed,
                                                    });
                                                }
                                            }
                                        }
                                        "time-pos" => {
                                            if let Some(pos) = data.and_then(|d| d.as_f64()) {
                                                snap.position_secs = pos;
                                                if pending_seek_emit && !is_suppressed {
                                                    pending_seek_emit = false;
                                                    send_evt(MpvEvent::LocalUserAction {
                                                        is_playing: !snap.paused,
                                                        position_secs: snap.position_secs,
                                                        speed: snap.speed,
                                                    });
                                                }
                                                // Arayüzü saniyede ~4 kez güncelle (CPU %0'a yakın kalır!)
                                                if last_ui_push.elapsed() >= Duration::from_millis(250) {
                                                    last_ui_push = Instant::now();
                                                    send_evt(MpvEvent::StateUpdated(snap.clone()));
                                                }
                                            }
                                        }
                                        "duration" => {
                                            if let Some(dur) = data.and_then(|d| d.as_f64()) {
                                                snap.duration_secs = dur;
                                                send_evt(MpvEvent::StateUpdated(snap.clone()));
                                            }
                                        }
                                        "speed" => {
                                            if let Some(spd) = data.and_then(|d| d.as_f64()) {
                                                let changed = (snap.speed - spd).abs() > 0.06;
                                                snap.speed = spd;
                                                send_evt(MpvEvent::StateUpdated(snap.clone()));
                                                if changed && !is_suppressed && snap.duration_secs > 0.0 {
                                                    send_evt(MpvEvent::LocalUserAction {
                                                        is_playing: !snap.paused,
                                                        position_secs: snap.position_secs,
                                                        speed: snap.speed,
                                                    });
                                                }
                                            }
                                        }
                                        "paused-for-cache" => {
                                            if let Some(b) = data.and_then(|d| d.as_bool()) {
                                                snap.buffering = b;
                                                send_evt(MpvEvent::StateUpdated(snap.clone()));
                                            }
                                        }
                                        "eof-reached" => {
                                            if let Some(e) = data.and_then(|d| d.as_bool()) {
                                                snap.eof_reached = e;
                                                send_evt(MpvEvent::StateUpdated(snap.clone()));
                                            }
                                        }
                                        "media-title" => {
                                            if let Some(t) = data.and_then(|d| d.as_str()) {
                                                snap.media_title = t.to_string();
                                                send_evt(MpvEvent::StateUpdated(snap.clone()));
                                            }
                                        }
                                        "fullscreen" => {
                                            if let Some(fs) = data.and_then(|d| d.as_bool()) {
                                                if let Some(prev) = last_mpv_fs {
                                                    if prev != fs {
                                                        send_evt(MpvEvent::ToggleFullscreenRequested);
                                                    }
                                                }
                                                last_mpv_fs = Some(fs);
                                            }
                                        }
                                        "track-list" => {
                                            if let Some(arr) = data {
                                                if let Ok(tracks) = serde_json::from_value::<Vec<MediaTrack>>(arr.clone()) {
                                                    snap.audio_tracks = tracks
                                                        .iter()
                                                        .filter(|t| t.track_type == "audio")
                                                        .cloned()
                                                        .collect();
                                                    snap.sub_tracks = tracks
                                                        .iter()
                                                        .filter(|t| t.track_type == "sub")
                                                        .cloned()
                                                        .collect();
                                                    send_evt(MpvEvent::StateUpdated(snap.clone()));
                                                }
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                "seek" => {
                                    if !is_suppressed && snap.duration_secs > 0.0 {
                                        pending_seek_emit = true;
                                    }
                                }
                                "playback-restart" => {
                                    if pending_seek_emit && !is_suppressed {
                                        pending_seek_emit = false;
                                        send_evt(MpvEvent::LocalUserAction {
                                            is_playing: !snap.paused,
                                            position_secs: snap.position_secs,
                                            speed: snap.speed,
                                        });
                                    }
                                }
                                "shutdown" => {
                                    break;
                                }
                                _ => {}
                            }
                        }
                        Ok(None) | Err(_) => {
                            break;
                        }
                    }
                }
            }
        }

        let _ = child.kill().await;
        snap.running = false;
        send_evt(MpvEvent::StateUpdated(snap));
        send_evt(MpvEvent::ProcessExited);
    }
}

#[cfg(windows)]
async fn handle_mpv_cmd<W: AsyncWriteExt + Unpin>(
    cmd: MpvCmd,
    writer: &mut W,
    suppress_until: &mut Instant,
) -> bool {
    match cmd {
        MpvCmd::CloseWindow => true,
        MpvCmd::LoadMedia { target, paused, .. } => {
            *suppress_until = Instant::now() + Duration::from_millis(1200);
            let ok1 = write_ipc_json(writer, json!({ "command": ["set_property", "pause", paused] })).await;
            let ok2 = write_ipc_json(writer, json!({ "command": ["loadfile", target, "replace"] })).await;
            ok1 && ok2
        }
        MpvCmd::ApplyRemoteSync {
            is_playing,
            seek_to,
            speed,
        } => {
            *suppress_until = Instant::now() + Duration::from_millis(700);
            let mut ok = write_ipc_json(writer, json!({ "command": ["set_property", "speed", speed] })).await;
            if let Some(pos) = seek_to {
                ok = ok
                    && write_ipc_json(
                        writer,
                        json!({ "command": ["seek", pos.max(0.0), "absolute", "exact"] }),
                    )
                    .await;
            }
            ok && write_ipc_json(
                writer,
                json!({ "command": ["set_property", "pause", !is_playing] }),
            )
            .await
        }
        MpvCmd::SetSpeedSilent(speed) => {
            *suppress_until = Instant::now() + Duration::from_millis(400);
            write_ipc_json(writer, json!({ "command": ["set_property", "speed", speed] })).await
        }
        MpvCmd::SetPausedLocal(paused) => {
            *suppress_until = Instant::now() + Duration::from_millis(450);
            write_ipc_json(writer, json!({ "command": ["set_property", "pause", paused] })).await
        }
        MpvCmd::SeekLocal(secs) => {
            *suppress_until = Instant::now() + Duration::from_millis(550);
            write_ipc_json(
                writer,
                json!({ "command": ["seek", secs.max(0.0), "absolute", "exact"] }),
            )
            .await
        }
        MpvCmd::SetSpeedLocal(speed) => {
            *suppress_until = Instant::now() + Duration::from_millis(450);
            write_ipc_json(writer, json!({ "command": ["set_property", "speed", speed] })).await
        }
        MpvCmd::SetVolume(vol) => {
            write_ipc_json(
                writer,
                json!({ "command": ["set_property", "volume", vol.clamp(0.0, 150.0)] }),
            )
            .await
        }
        MpvCmd::AddSubtitle(path) => {
            write_ipc_json(writer, json!({ "command": ["sub-add", path, "select"] })).await
        }
        MpvCmd::SetAudioTrack(id) => {
            if id <= 0 {
                write_ipc_json(writer, json!({ "command": ["set_property", "aid", "no"] })).await
            } else {
                write_ipc_json(writer, json!({ "command": ["set_property", "aid", id] })).await
            }
        }
        MpvCmd::SetSubTrack(id) => {
            if id <= 0 {
                write_ipc_json(writer, json!({ "command": ["set_property", "sid", "no"] })).await
            } else {
                write_ipc_json(writer, json!({ "command": ["set_property", "sid", id] })).await
            }
        }
        MpvCmd::ApplyTuning(t) => {
            let props = [
                ("sub-scale", json!(t.sub_scale.clamp(0.4, 3.0))),
                ("sub-delay", json!(t.sub_delay_secs.clamp(-10.0, 10.0))),
                ("sub-pos", json!(t.sub_pos.clamp(0, 100))),
                ("audio-delay", json!(t.audio_delay_secs.clamp(-5.0, 5.0))),
                ("brightness", json!(t.brightness.clamp(-100, 100))),
                ("contrast", json!(t.contrast.clamp(-100, 100))),
                ("saturation", json!(t.saturation.clamp(-100, 100))),
                ("gamma", json!(t.gamma.clamp(-100, 100))),
            ];
            let mut ok = true;
            for (k, v) in props {
                ok = ok && write_ipc_json(writer, json!({ "command": ["set_property", k, v] })).await;
            }
            ok
        }
        MpvCmd::ShowOsd { text, duration_ms } => {
            write_ipc_json(
                writer,
                json!({ "command": ["show-text", text, duration_ms] }),
            )
            .await
        }
        MpvCmd::Stop => {
            *suppress_until = Instant::now() + Duration::from_millis(600);
            write_ipc_json(writer, json!({ "command": ["stop"] })).await
        }
    }
}

#[cfg(not(windows))]
async fn ipc_manager_loop(
    _cmd_rx: mpsc::UnboundedReceiver<MpvCmd>,
    _evt_tx: mpsc::UnboundedSender<MpvEvent>,
    _egui_ctx: egui::Context,
) {
}
