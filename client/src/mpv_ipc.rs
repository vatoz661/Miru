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
        is_seek: bool,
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

const SEEK_POS_REQ_ID: u64 = 9991;

/// Kör zamanlayıcı yerine hedef-karşılaştırmalı akıllı yankı filtresi:
/// Kendi gönderdiğimiz komutun yankısını yutar ama kullanıcının 100ms sonra yaptığı YENİ hamleyi asla yutmaz!
#[derive(Debug)]
struct SyncGuard {
    load_grace_until: Instant,
    programmatic_seek: Option<(f64, Instant)>,
    programmatic_pause: Option<(bool, Instant)>,
    programmatic_speed: Option<(f64, Instant)>,
}

impl SyncGuard {
    fn new() -> Self {
        Self {
            load_grace_until: Instant::now() + Duration::from_millis(900),
            programmatic_seek: None,
            programmatic_pause: None,
            programmatic_speed: None,
        }
    }

    fn in_load_grace(&self) -> bool {
        Instant::now() < self.load_grace_until
    }

    fn mark_load(&mut self) {
        self.load_grace_until = Instant::now() + Duration::from_millis(1100);
        self.programmatic_seek = None;
        self.programmatic_pause = None;
        self.programmatic_speed = None;
    }

    fn mark_seek(&mut self, target_secs: f64) {
        self.programmatic_seek = Some((target_secs.max(0.0), Instant::now()));
    }

    fn mark_pause(&mut self, paused: bool) {
        self.programmatic_pause = Some((paused, Instant::now()));
    }

    fn mark_speed(&mut self, speed: f64) {
        self.programmatic_speed = Some((speed, Instant::now()));
    }

    fn is_seek_echo(&mut self, settled_pos: f64) -> bool {
        if self.in_load_grace() {
            return true;
        }
        if let Some((target, at)) = self.programmatic_seek {
            if at.elapsed() < Duration::from_millis(1800) && (settled_pos - target).abs() < 0.9 {
                return true;
            }
            if at.elapsed() >= Duration::from_millis(1800) {
                self.programmatic_seek = None;
            }
        }
        false
    }

    fn is_pause_echo(&mut self, paused: bool) -> bool {
        if self.in_load_grace() {
            return true;
        }
        if let Some((expected, at)) = self.programmatic_pause {
            if at.elapsed() < Duration::from_millis(1200) && expected == paused {
                self.programmatic_pause = None;
                return true;
            }
        }
        false
    }

    fn is_speed_echo(&mut self, speed: f64) -> bool {
        if self.in_load_grace() {
            return true;
        }
        if let Some((expected, at)) = self.programmatic_speed {
            if at.elapsed() < Duration::from_millis(1200) && (expected - speed).abs() < 0.05 {
                self.programmatic_speed = None;
                return true;
            }
        }
        false
    }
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

        let mut guard = SyncGuard::new();
        let mut last_ui_push = Instant::now();
        // Art arda ok tuşu basışlarını birleştirip sarma bittikten sonra kesin time-pos sorgular
        let mut seek_settle_deadline: Option<tokio::time::Instant> = None;

        if let Some(cmd) = pending_cmd {
            if !handle_mpv_cmd(cmd, &mut writer, &mut guard).await {
                let _ = child.kill().await;
                send_evt(MpvEvent::ProcessExited);
                continue;
            }
        }

        loop {
            let settle_sleep = async {
                if let Some(deadline) = seek_settle_deadline {
                    tokio::time::sleep_until(deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };

            tokio::select! {
                _ = settle_sleep => {
                    seek_settle_deadline = None;
                    // mpv'den kesin sarılmış time-pos değerini sorgula (duraklatılmışken bile 100% doğru!)
                    let _ = write_ipc_json(
                        &mut writer,
                        json!({ "command": ["get_property", "time-pos"], "request_id": SEEK_POS_REQ_ID }),
                    ).await;
                }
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
                            if !handle_mpv_cmd(cmd, &mut writer, &mut guard).await {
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

                            // Kesin post-seek time-pos cevabı geldi!
                            if val.get("request_id").and_then(|v| v.as_u64()) == Some(SEEK_POS_REQ_ID) {
                                if let Some(exact_pos) = val.get("data").and_then(|d| d.as_f64()) {
                                    snap.position_secs = exact_pos;
                                    send_evt(MpvEvent::StateUpdated(snap.clone()));
                                    if snap.duration_secs > 0.0 && !guard.is_seek_echo(exact_pos) {
                                        send_evt(MpvEvent::LocalUserAction {
                                            is_playing: !snap.paused,
                                            position_secs: exact_pos,
                                            speed: snap.speed,
                                            is_seek: true,
                                        });
                                    }
                                }
                                continue;
                            }

                            let Some(event_name) = val.get("event").and_then(|v| v.as_str()) else {
                                continue;
                            };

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
                                                if changed && snap.duration_secs > 0.0 && !guard.is_pause_echo(p) {
                                                    send_evt(MpvEvent::LocalUserAction {
                                                        is_playing: !p,
                                                        position_secs: snap.position_secs,
                                                        speed: snap.speed,
                                                        is_seek: false,
                                                    });
                                                }
                                            }
                                        }
                                        "time-pos" => {
                                            if let Some(pos) = data.and_then(|d| d.as_f64()) {
                                                snap.position_secs = pos;
                                                if last_ui_push.elapsed() >= Duration::from_millis(200) {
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
                                                if changed && snap.duration_secs > 0.0 && !guard.is_speed_echo(spd) {
                                                    send_evt(MpvEvent::LocalUserAction {
                                                        is_playing: !snap.paused,
                                                        position_secs: snap.position_secs,
                                                        speed: snap.speed,
                                                        is_seek: false,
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
                                    if !guard.in_load_grace() && snap.duration_secs > 0.0 {
                                        // 160ms birleştirme penceresi: hızlı → → → basışlarını tek temiz senkrona birleştirir
                                        seek_settle_deadline =
                                            Some(tokio::time::Instant::now() + Duration::from_millis(160));
                                    }
                                }
                                "playback-restart" => {
                                    if seek_settle_deadline.is_some() {
                                        let soon = tokio::time::Instant::now() + Duration::from_millis(60);
                                        if let Some(cur) = seek_settle_deadline {
                                            if soon < cur {
                                                seek_settle_deadline = Some(soon);
                                            }
                                        }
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
    guard: &mut SyncGuard,
) -> bool {
    match cmd {
        MpvCmd::CloseWindow => true,
        MpvCmd::LoadMedia { target, paused, .. } => {
            guard.mark_load();
            let ok1 = write_ipc_json(writer, json!({ "command": ["set_property", "pause", paused] })).await;
            let ok2 = write_ipc_json(writer, json!({ "command": ["loadfile", target, "replace"] })).await;
            ok1 && ok2
        }
        MpvCmd::ApplyRemoteSync {
            is_playing,
            seek_to,
            speed,
        } => {
            guard.mark_speed(speed);
            guard.mark_pause(!is_playing);
            let mut ok = write_ipc_json(writer, json!({ "command": ["set_property", "speed", speed] })).await;
            if let Some(pos) = seek_to {
                guard.mark_seek(pos);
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
            guard.mark_speed(speed);
            write_ipc_json(writer, json!({ "command": ["set_property", "speed", speed] })).await
        }
        MpvCmd::SetPausedLocal(paused) => {
            guard.mark_pause(paused);
            write_ipc_json(writer, json!({ "command": ["set_property", "pause", paused] })).await
        }
        MpvCmd::SeekLocal(secs) => {
            guard.mark_seek(secs);
            write_ipc_json(
                writer,
                json!({ "command": ["seek", secs.max(0.0), "absolute", "exact"] }),
            )
            .await
        }
        MpvCmd::SetSpeedLocal(speed) => {
            guard.mark_speed(speed);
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
            guard.mark_load();
            write_ipc_json(writer, json!({ "command": ["stop"] })).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_guard_suppresses_own_seek_echo_but_never_swallows_new_user_seek() {
        let mut guard = SyncGuard {
            load_grace_until: Instant::now() - Duration::from_secs(1),
            programmatic_seek: None,
            programmatic_pause: None,
            programmatic_speed: None,
        };
        guard.mark_seek(120.0);
        // mpv aynı hedefe (120.15s) yerleştiyse -> kendi yankımız, yut
        assert!(guard.is_seek_echo(120.15));
        // Kullanıcı 100ms sonra +5sn daha (125.2s) ileri bastıysa -> ASLA yutma!
        assert!(!guard.is_seek_echo(125.2));
    }

    #[test]
    fn smart_guard_suppresses_matching_pause_but_forwards_opposite() {
        let mut guard = SyncGuard {
            load_grace_until: Instant::now() - Duration::from_secs(1),
            programmatic_seek: None,
            programmatic_pause: None,
            programmatic_speed: None,
        };
        guard.mark_pause(true);
        assert!(!guard.is_pause_echo(false)); // Kullanıcı tersine bastıysa geçir
        assert!(guard.is_pause_echo(true));   // Kendi yankımızı bir kez yut
        assert!(!guard.is_pause_echo(true));  // Sonraki hamle geçer
    }
}

#[cfg(not(windows))]
async fn ipc_manager_loop(
    _cmd_rx: mpsc::UnboundedReceiver<MpvCmd>,
    _evt_tx: mpsc::UnboundedSender<MpvEvent>,
    _egui_ctx: egui::Context,
) {
}
