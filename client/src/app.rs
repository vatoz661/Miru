use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, Key, Layout, RichText, Stroke};
use izleme_server::{
    detect_best_encoder, find_ffmpeg_binary, EmbeddedServer, LocalSharePageServer, StreamProfile,
    VideoEncoder,
};
use izleme_shared::{
    now_unix_ms, ChatMessage, ClientMessage, MediaSource, PlaybackState, RoomUser, ServerMessage,
    SharedFileTransfer, SharedSubtitle,
};
use serde::{Deserialize, Serialize};

use crate::lan::{detect_local_ips, parse_invite, DetectedIp};
use crate::mpv_ipc::{MpvController, MpvEvent, MpvSnapshot, VideoSubTuning};
use crate::net::{to_http_base_url, to_ws_url, NetClient, NetEvent};
use crate::theme::{
    self, ACCENT, ACCENT_SOFT, BG_CARD, BG_MAIN, BG_PANEL, BORDER, DANGER, SUCCESS, TEXT_MUTED,
    WARNING,
};
use crate::transfer::{
    default_download_dir, format_bytes, format_eta, start_resumable_download,
    start_streaming_upload, ActiveTransfer, TransferDirection, TransferStatus,
};
use crate::upnp::{open_upnp_port_blocking, UpnpMapping};
use crate::video_host::{global_cursor_pos, VideoHost};

const KEY_SERVER_URL: &str = "izleme_server_url";
const KEY_USERNAME: &str = "izleme_username";
const KEY_HOST_PORT: &str = "izleme_host_port";
const KEY_RECENT_CONNS: &str = "izleme_recent_connections";
const KEY_HWDEC: &str = "izleme_hwdec";
const KEY_AUTO_NEXT: &str = "izleme_auto_next";
const KEY_UPLOAD_MBPS: &str = "izleme_upload_mbps";
const KEY_OSD_CHAT: &str = "izleme_osd_chat";
const KEY_STREAM_PROFILE: &str = "izleme_stream_profile";

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppScreen {
    Lobby,
    Cinema,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LobbyTab {
    Host,
    Join,
}

/// Tek pencere içindeki birleşik sağ çekmece sekmeleri (sıfır ayrı pencere, sıfır popup çakışması!).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrawerTab {
    Chat,
    AudioSub,
    Playlist,
    Files,
    Settings,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct RecentConnection {
    invite: String,
    label: String,
    last_used_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum QueueItemKind {
    HostStream(PathBuf),
    LocalSync(PathBuf),
    Url(String),
}

#[derive(Debug, Clone)]
struct QueueItem {
    title: String,
    kind: QueueItemKind,
}

impl QueueItem {
    fn badge(&self) -> (&'static str, Color32) {
        match &self.kind {
            QueueItemKind::HostStream(_) => ("Tek PC", ACCENT),
            QueueItemKind::LocalSync(_) => ("0 Ping", SUCCESS),
            QueueItemKind::Url(_) => ("Link", Color32::from_rgb(56, 165, 245)),
        }
    }
}

pub struct IzlemeApp {
    screen: AppScreen,
    lobby_tab: LobbyTab,
    drawer_open: bool,
    drawer_tab: DrawerTab,

    // Kalıcı ayarlar
    server_url: String,
    host_port_input: String,
    username: String,
    invite_or_ip_input: String,
    room_code_input: String,
    room_password_input: String,
    hwdec_mode: String,
    max_upload_mbps: u64,
    stream_profile: StreamProfile,
    ffmpeg_available: bool,
    detected_encoder: Option<VideoEncoder>,
    encoder_probe_rx: Option<std::sync::mpsc::Receiver<Option<VideoEncoder>>>,
    osd_chat_enabled: bool,
    recent_connections: Vec<RecentConnection>,

    // Radmin VPN / Yerel Ağ / UPnP Doğrudan P2P & sunucular
    detected_ips: Vec<DetectedIp>,
    selected_ip_idx: usize,
    hosted_server: Option<EmbeddedServer>,
    local_share_ui: Option<LocalSharePageServer>,
    upnp_mapping: Option<UpnpMapping>,
    upnp_pending_rx: Option<std::sync::mpsc::Receiver<Result<UpnpMapping, String>>>,
    transcode_seek_nonce: u64,

    // Bağlantı & oda durumu
    net: NetClient,
    conn_state: ConnectionState,
    room_code: Option<String>,
    my_user_id: Option<String>,
    users: Vec<RoomUser>,
    playback: PlaybackState,
    last_applied_seq: u64,
    chat_messages: Vec<ChatMessage>,
    chat_input: String,
    status_banner: Option<(String, Color32)>,

    // Saat & gecikme telafisi
    clock_offset_ms: i64,
    rtt_ms: Option<u64>,

    // Tek pencereye gömülü native Win32 mpv.exe (--wid)
    video_host: VideoHost,
    mpv: MpvController,
    mpv_state: MpvSnapshot,
    tuning: VideoSubTuning,
    loaded_local_path: Option<PathBuf>,
    loaded_media_key: String,
    last_drift_check: Instant,
    last_host_heartbeat: Instant,
    pending_seek_target: Option<(f64, Instant)>,
    last_buffering_reported: bool,
    eof_handled_for_key: String,
    last_sub_version: u64,
    pending_self_sub_name: Option<String>,

    // Çalma listesi & dosya paylaşımı
    playlist: Vec<QueueItem>,
    playlist_index: Option<usize>,
    auto_next: bool,
    url_input: String,
    shared_files: Vec<SharedFileTransfer>,
    active_transfers: Vec<ActiveTransfer>,

    // Tam ekran & oynatıcı kontrolleri
    is_fullscreen: bool,
    last_cursor_pos: Option<(i32, i32)>,
    last_mouse_activity: Instant,
    is_scrubbing: bool,
    scrub_value: f64,
    volume_ui: f64,
    volume_before_mute: f64,
    speed_ui: f64,
}

impl IzlemeApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply_cinema_theme(&cc.egui_ctx);

        let saved_server = cc
            .storage
            .and_then(|s| s.get_string(KEY_SERVER_URL))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_default();

        let username = cc
            .storage
            .and_then(|s| s.get_string(KEY_USERNAME))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "İzleyici".to_string());

        let host_port_input = cc
            .storage
            .and_then(|s| s.get_string(KEY_HOST_PORT))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "8080".to_string());

        let hwdec_mode = cc
            .storage
            .and_then(|s| s.get_string(KEY_HWDEC))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "auto-safe".to_string());

        let auto_next = cc
            .storage
            .and_then(|s| s.get_string(KEY_AUTO_NEXT))
            .map(|v| v != "false")
            .unwrap_or(true);

        let max_upload_mbps = cc
            .storage
            .and_then(|s| s.get_string(KEY_UPLOAD_MBPS))
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(8);

        let osd_chat_enabled = cc
            .storage
            .and_then(|s| s.get_string(KEY_OSD_CHAT))
            .map(|v| v != "false")
            .unwrap_or(true);

        let recent_connections: Vec<RecentConnection> = cc
            .storage
            .and_then(|s| s.get_string(KEY_RECENT_CONNS))
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();

        let ffmpeg_available = find_ffmpeg_binary().is_some();
        let stream_profile = cc
            .storage
            .and_then(|s| s.get_string(KEY_STREAM_PROFILE))
            .map(|id| StreamProfile::from_id(&id))
            .unwrap_or(if ffmpeg_available {
                StreamProfile::P720_2500k
            } else {
                StreamProfile::Original
            });

        // GPU kodlayıcıyı arka planda bir kez algıla (açılışı hiç bekletmez!)
        let encoder_probe_rx = if ffmpeg_available {
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx_clone = cc.egui_ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(detect_best_encoder());
                ctx_clone.request_repaint();
            });
            Some(rx)
        } else {
            None
        };

        let net = NetClient::spawn(cc.egui_ctx.clone());
        let mpv = MpvController::spawn(cc.egui_ctx.clone());
        let local_share_ui = LocalSharePageServer::start().ok();
        let detected_ips = detect_local_ips();

        Self {
            screen: AppScreen::Lobby,
            lobby_tab: LobbyTab::Host,
            drawer_open: true,
            drawer_tab: DrawerTab::Chat,
            server_url: if saved_server.is_empty() {
                "http://127.0.0.1:8080".to_string()
            } else {
                saved_server.clone()
            },
            host_port_input,
            username,
            invite_or_ip_input: saved_server,
            room_code_input: String::new(),
            room_password_input: String::new(),
            hwdec_mode,
            max_upload_mbps,
            stream_profile,
            ffmpeg_available,
            detected_encoder: None,
            encoder_probe_rx,
            osd_chat_enabled,
            recent_connections,
            detected_ips,
            selected_ip_idx: 0,
            hosted_server: None,
            local_share_ui,
            upnp_mapping: None,
            upnp_pending_rx: None,
            transcode_seek_nonce: 1,
            net,
            conn_state: ConnectionState::Disconnected,
            room_code: None,
            my_user_id: None,
            users: Vec::new(),
            playback: PlaybackState::default(),
            last_applied_seq: 0,
            chat_messages: Vec::new(),
            chat_input: String::new(),
            status_banner: None,
            clock_offset_ms: 0,
            rtt_ms: None,
            video_host: VideoHost::default(),
            mpv,
            mpv_state: MpvSnapshot::default(),
            tuning: VideoSubTuning::default(),
            loaded_local_path: None,
            loaded_media_key: String::new(),
            last_drift_check: Instant::now(),
            last_host_heartbeat: Instant::now(),
            pending_seek_target: None,
            last_buffering_reported: false,
            eof_handled_for_key: String::new(),
            last_sub_version: 0,
            pending_self_sub_name: None,
            playlist: Vec::new(),
            playlist_index: None,
            auto_next,
            url_input: String::new(),
            shared_files: Vec::new(),
            active_transfers: Vec::new(),
            is_fullscreen: false,
            last_cursor_pos: global_cursor_pos(),
            last_mouse_activity: Instant::now(),
            is_scrubbing: false,
            scrub_value: 0.0,
            volume_ui: 100.0,
            volume_before_mute: 100.0,
            speed_ui: 1.0,
        }
    }

    fn toggle_drawer_tab(&mut self, tab: DrawerTab) {
        if self.drawer_open && self.drawer_tab == tab {
            self.drawer_open = false;
        } else {
            self.drawer_open = true;
            self.drawer_tab = tab;
        }
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.is_fullscreen = !self.is_fullscreen;
        self.last_mouse_activity = Instant::now();
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.is_fullscreen));
    }

    fn record_recent_connection(&mut self, invite: &str) {
        let clean = invite.trim().to_string();
        if clean.is_empty()
            || clean.starts_with("127.0.0.1")
            || clean.starts_with("http://127.0.0.1")
        {
            return;
        }
        let label = clean.split('/').next().unwrap_or(&clean).to_string();
        self.recent_connections.retain(|r| r.invite != clean);
        self.recent_connections.insert(
            0,
            RecentConnection {
                invite: clean,
                label,
                last_used_ms: now_unix_ms(),
            },
        );
        self.recent_connections.truncate(8);
    }

    fn current_invite_string(&self) -> Option<String> {
        let code = self.room_code.as_deref()?;
        if let Some(srv) = &self.hosted_server {
            if let Some(ip_info) = self.detected_ips.get(self.selected_ip_idx) {
                return Some(format!("{}/{code}", ip_info.display_with_port(srv.port)));
            }
            return Some(format!("127.0.0.1:{}/{code}", srv.port));
        }
        let clean = self
            .server_url
            .trim()
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .trim_end_matches('/');
        Some(format!("{clean}/{code}"))
    }

    fn estimated_server_now_ms(&self) -> u64 {
        let local = now_unix_ms() as i64;
        (local + self.clock_offset_ms).max(0) as u64
    }

    fn refresh_detected_ips(&mut self) {
        let mut ips = detect_local_ips();
        if let Some(m) = &self.upnp_mapping {
            let label = if m.maybe_cgnat {
                "UPnP Dış IP (CGNAT Olabilir)"
            } else {
                "Doğrudan P2P (UPnP — Radmin'siz!)"
            };
            ips.retain(|x| x.ip != m.external_ip);
            ips.insert(
                0,
                DetectedIp {
                    ip: m.external_ip,
                    label,
                    priority: 0,
                },
            );
            self.selected_ip_idx = 0;
        }
        self.detected_ips = ips;
        if self.selected_ip_idx >= self.detected_ips.len() {
            self.selected_ip_idx = 0;
        }
    }

    fn start_upnp_port_map(&mut self, ctx: &egui::Context) {
        let port: u16 = match self.host_port_input.trim().parse() {
            Ok(p) if p >= 1024 => p,
            _ => {
                self.status_banner = Some(("Geçerli bir port girin (1024 - 65535).".into(), DANGER));
                return;
            }
        };
        if let Some(old) = self.upnp_mapping.take() {
            old.remove_async();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx_c = ctx.clone();
        self.upnp_pending_rx = Some(rx);
        self.status_banner = Some(("Modemde UPnP doğrudan P2P portu açılıyor...".into(), WARNING));
        std::thread::spawn(move || {
            let res = open_upnp_port_blocking(port);
            let _ = tx.send(res);
            ctx_c.request_repaint();
        });
    }

    fn poll_background_probes(&mut self) {
        if let Some(rx) = &self.encoder_probe_rx {
            if let Ok(enc) = rx.try_recv() {
                self.detected_encoder = enc;
                self.encoder_probe_rx = None;
            }
        }
        if let Some(rx) = &self.upnp_pending_rx {
            if let Ok(res) = rx.try_recv() {
                self.upnp_pending_rx = None;
                match res {
                    Ok(mapping) => {
                        let msg = if mapping.maybe_cgnat {
                            format!(
                                "UPnP açıldı ({}) fakat ISS CGNAT arkasında olabilir. Doğrudan bağlanmazsa Radmin VPN seç.",
                                mapping.external_ip
                            )
                        } else {
                            format!(
                                "Doğrudan P2P (UPnP) hazır: {}:{} — Radmin VPN olmadan bağlanabilirsiniz!",
                                mapping.external_ip, mapping.port
                            )
                        };
                        let col = if mapping.maybe_cgnat { WARNING } else { SUCCESS };
                        self.upnp_mapping = Some(mapping);
                        self.refresh_detected_ips();
                        self.status_banner = Some((msg, col));
                    }
                    Err(e) => {
                        self.status_banner = Some((
                            format!("{e} (Radmin VPN + 720p Transcode ile düşük pingte devam edebilirsin)"),
                            WARNING,
                        ));
                    }
                }
            }
        }
    }

    fn is_viewing_transcode_stream(&self) -> Option<String> {
        if self.hosted_server.is_some() {
            return None;
        }
        if let MediaSource::HostStream {
            media_path,
            transcode: true,
            ..
        } = &self.playback.media
        {
            Some(media_path.clone())
        } else {
            None
        }
    }

    fn reload_transcode_at(&mut self, media_path: &str, start_secs: f64, paused: bool) {
        self.transcode_seek_nonce += 1;
        let url = format!(
            "{}{}?start={:.2}&v={}",
            to_http_base_url(&self.server_url),
            media_path,
            start_secs.max(0.0),
            self.transcode_seek_nonce
        );
        let wid = self.video_host.wid();
        self.mpv.load_media(&url, paused, &self.hwdec_mode, wid);
        self.mpv.apply_tuning(self.tuning.clone());
        self.mpv_state.position_secs = start_secs.max(0.0);
        if !self.is_scrubbing {
            self.scrub_value = start_secs.max(0.0);
        }
    }

    fn start_host_room(&mut self) {
        let port: u16 = match self.host_port_input.trim().parse() {
            Ok(p) if p >= 1024 => p,
            _ => {
                self.status_banner = Some((
                    "Geçerli bir port girin (1024 - 65535 arası, örn: 8080).".into(),
                    DANGER,
                ));
                return;
            }
        };

        self.hosted_server = None;

        match EmbeddedServer::start(port) {
            Ok(srv) => {
                srv.set_max_upload_mbps(self.max_upload_mbps);
                srv.set_stream_profile(self.stream_profile);
                self.refresh_detected_ips();
                self.hosted_server = Some(srv);
                self.server_url = format!("http://127.0.0.1:{port}");
                let pass = if self.room_password_input.trim().is_empty() {
                    None
                } else {
                    Some(self.room_password_input.clone())
                };
                self.net.connect(
                    &self.server_url,
                    Some(ClientMessage::CreateRoom {
                        username: self.username.clone(),
                        password: pass,
                    }),
                );
            }
            Err(err) => {
                self.status_banner = Some((err, DANGER));
            }
        }
    }

    fn join_friend_room(&mut self) {
        let raw_invite = self.invite_or_ip_input.trim().to_string();
        let (parsed_url, parsed_code) = parse_invite(&raw_invite);
        if parsed_url.is_empty() {
            self.status_banner = Some((
                "Arkadaşının Radmin VPN IP adresini gir (örn: 26.x.x.x:8080/KOD).".into(),
                DANGER,
            ));
            return;
        }

        let final_code = parsed_code.or_else(|| {
            let c = self.room_code_input.trim().to_uppercase();
            if c.is_empty() { None } else { Some(c) }
        });

        let Some(room_code) = final_code else {
            self.status_banner = Some((
                "Oda kodunu gir veya davet metnini '26.x.x.x:8080/KOD' biçiminde yapıştır.".into(),
                DANGER,
            ));
            return;
        };

        let clean_host = parsed_url
            .trim_start_matches("http://")
            .trim_start_matches("https://");
        self.record_recent_connection(&format!("{clean_host}/{room_code}"));

        self.hosted_server = None;
        self.server_url = parsed_url;
        self.room_code_input = room_code.clone();

        let pass = if self.room_password_input.trim().is_empty() {
            None
        } else {
            Some(self.room_password_input.clone())
        };

        self.net.connect(
            &self.server_url,
            Some(ClientMessage::JoinRoom {
                room_code,
                username: self.username.clone(),
                password: pass,
            }),
        );
    }

    fn leave_current_room(&mut self, ctx: &egui::Context) {
        if self.is_fullscreen {
            self.toggle_fullscreen(ctx);
        }
        if let Some(srv) = &self.hosted_server {
            srv.set_hosted_file(None);
        }
        if let Some(mapping) = self.upnp_mapping.take() {
            mapping.remove_async();
        }
        self.net.send(ClientMessage::LeaveRoom);
        self.net.disconnect();
        self.room_code = None;
        self.my_user_id = None;
        self.users.clear();
        self.hosted_server = None;
        self.mpv.stop();
        self.video_host.hide();
        self.loaded_media_key.clear();
        self.loaded_local_path = None;
        self.eof_handled_for_key.clear();
        self.last_sub_version = 0;
        self.pending_self_sub_name = None;
        self.last_applied_seq = 0;
        self.shared_files.clear();
        for tr in &self.active_transfers {
            tr.cancel_now();
        }
        self.active_transfers.clear();
        self.playback = PlaybackState::default();
        self.screen = AppScreen::Lobby;
    }

    fn open_webrtc_share(&mut self, as_host: bool) {
        let Some(code) = self.room_code.clone() else {
            self.status_banner = Some((
                "WebRTC ekran paylaşımı için önce bir oda kur veya odaya katıl.".into(),
                WARNING,
            ));
            return;
        };

        let ws_url = to_ws_url(&self.server_url);
        let role = if as_host { "host" } else { "viewer" };

        let share_url = if let Some(local_ui) = &self.local_share_ui {
            format!(
                "http://127.0.0.1:{}/share?room={}&role={}&ws={}",
                local_ui.port,
                code,
                role,
                percent_encode_query(&ws_url)
            )
        } else {
            format!(
                "{}/share?room={}&role={}",
                to_http_base_url(&self.server_url),
                code,
                role
            )
        };

        if as_host {
            if let Some(my_id) = self.my_user_id.clone() {
                self.mpv.stop();
                self.net.send(ClientMessage::SetMedia {
                    media: MediaSource::WebRtcShare {
                        host_id: my_id,
                        host_name: self.username.clone(),
                    },
                });
            }
        }

        open_in_default_browser(&share_url);
        self.status_banner = Some((
            if as_host {
                "WebRTC (UDP + Sistem Sesi) paylaşımı tarayıcıda açıldı!".into()
            } else {
                "Canlı WebRTC ekran yayını tarayıcıda açıldı!".into()
            },
            SUCCESS,
        ));
    }

    fn process_network_events(&mut self) {
        for evt in self.net.poll_events() {
            match evt {
                NetEvent::Connecting => {
                    self.conn_state = ConnectionState::Connecting;
                    self.status_banner = Some(("Bağlanılıyor...".into(), WARNING));
                }
                NetEvent::Connected => {
                    self.conn_state = ConnectionState::Connected;
                    self.status_banner = None;
                }
                NetEvent::Disconnected(reason) => {
                    self.conn_state = ConnectionState::Disconnected;
                    self.room_code = None;
                    self.my_user_id = None;
                    self.users.clear();
                    self.hosted_server = None;
                    self.mpv.stop();
                    self.video_host.hide();
                    self.loaded_media_key.clear();
                    self.last_sub_version = 0;
                    self.last_applied_seq = 0;
                    self.status_banner = Some((reason, DANGER));
                    self.screen = AppScreen::Lobby;
                }
                NetEvent::Message(msg) => self.handle_server_message(msg),
                NetEvent::SubtitleUploaded { file_name } => {
                    self.status_banner = Some((
                        format!("Altyazı arkadaşına gönderildi: {file_name}"),
                        SUCCESS,
                    ));
                }
                NetEvent::SubtitleDownloaded {
                    path,
                    file_name,
                    sender_name,
                } => {
                    self.mpv.add_subtitle(&path.to_string_lossy());
                    self.mpv.apply_tuning(self.tuning.clone());
                    let msg = format!("Ortak altyazı yüklendi ({sender_name}): {file_name}");
                    if self.osd_chat_enabled {
                        self.mpv.show_osd(&msg, 4000);
                    }
                    self.status_banner = Some((msg, SUCCESS));
                }
                NetEvent::SubtitleError(err) => {
                    self.status_banner = Some((err, WARNING));
                }
            }
        }
    }

    fn process_mpv_events(&mut self, ctx: &egui::Context) {
        for ev in self.mpv.poll_events() {
            match ev {
                MpvEvent::StateUpdated(snap) => {
                    self.mpv_state = snap;
                    if !self.is_scrubbing {
                        self.scrub_value = self.mpv_state.position_secs;
                    }
                }
                MpvEvent::LocalUserAction {
                    is_playing,
                    position_secs,
                    speed,
                    is_seek,
                } => {
                    if !matches!(
                        self.playback.media,
                        MediaSource::None | MediaSource::WebRtcShare { .. }
                    ) {
                        self.playback.is_playing = is_playing;
                        self.playback.position_secs = position_secs;
                        self.playback.speed = speed;
                        self.playback.updated_at_ms = self.estimated_server_now_ms();
                        self.speed_ui = speed;
                        self.pending_seek_target = None;
                        self.emit_sync(is_playing, position_secs, speed, is_seek);
                    }
                }
                MpvEvent::ToggleFullscreenRequested => {
                    self.toggle_fullscreen(ctx);
                }
                MpvEvent::ProcessExited => {
                    self.mpv_state.running = false;
                    self.loaded_media_key.clear();
                }
                MpvEvent::Error(err) => {
                    self.status_banner = Some((err, DANGER));
                }
            }
        }
    }

    fn handle_shared_subtitle(&mut self, subtitle: SharedSubtitle) {
        if subtitle.version <= self.last_sub_version {
            return;
        }
        self.last_sub_version = subtitle.version;

        if let Some(pending) = &self.pending_self_sub_name {
            if *pending == subtitle.file_name && subtitle.sender_name == self.username.trim() {
                self.pending_self_sub_name = None;
                return;
            }
        }

        self.net.download_subtitle(
            &self.server_url,
            &subtitle.download_path,
            subtitle.version,
            subtitle.file_name,
            subtitle.sender_name,
        );
    }

    fn handle_server_message(&mut self, msg: ServerMessage) {
        match msg {
            ServerMessage::RoomJoined {
                your_user_id,
                snapshot,
                server_time_ms,
            } => {
                self.my_user_id = Some(your_user_id);
                self.room_code = Some(snapshot.room_code);
                self.users = snapshot.users;
                self.chat_messages = snapshot.chat_history;
                self.shared_files = snapshot.shared_files;
                self.clock_offset_ms = server_time_ms as i64 - now_unix_ms() as i64;
                self.status_banner = None;
                self.last_sub_version = 0;
                self.last_applied_seq = 0;
                self.screen = AppScreen::Cinema;
                self.drawer_open = true;
                self.drawer_tab = DrawerTab::Chat;
                self.apply_remote_playback(snapshot.playback, None, true, true, false);
                if let Some(sub) = snapshot.active_subtitle {
                    self.handle_shared_subtitle(sub);
                }
            }
            ServerMessage::UsersUpdated { users } => {
                self.users = users;
            }
            ServerMessage::PlaybackUpdated {
                playback,
                actor_id,
                actor_name,
                server_time_ms,
                is_seek,
                is_heartbeat,
            } => {
                let _ = server_time_ms;
                let media_changed = self.playback.media != playback.media;
                if playback.seq > 0 && playback.seq < self.last_applied_seq {
                    return;
                }
                if !media_changed && self.my_user_id.as_deref() == Some(actor_id.as_str()) {
                    return;
                }
                self.last_applied_seq = playback.seq;

                if !is_heartbeat {
                    let action_text = if media_changed {
                        format!("{actor_name} medyayı değiştirdi")
                    } else if is_seek {
                        format!("{actor_name} sardı ({})", format_time(playback.position_secs))
                    } else if playback.is_playing {
                        format!("{actor_name} oynattı ({})", format_time(playback.position_secs))
                    } else {
                        format!(
                            "{actor_name} duraklattı ({})",
                            format_time(playback.position_secs)
                        )
                    };
                    if self.osd_chat_enabled && self.mpv_state.running {
                        self.mpv.show_osd(&action_text, 2400);
                    }
                    self.status_banner = Some((action_text, TEXT_MUTED));
                }
                self.apply_remote_playback(
                    playback,
                    Some(&actor_id),
                    false,
                    is_seek,
                    is_heartbeat,
                );
            }
            ServerMessage::ChatBroadcast { message } => {
                if self.osd_chat_enabled
                    && self.mpv_state.running
                    && !message.is_system
                    && (self.is_fullscreen || !self.drawer_open || self.drawer_tab != DrawerTab::Chat)
                    && self.my_user_id.as_deref() != Some(message.sender_id.as_str())
                {
                    self.mpv
                        .show_osd(&format!("{}: {}", message.sender_name, message.text), 5500);
                }
                self.chat_messages.push(message);
                if self.chat_messages.len() > 200 {
                    self.chat_messages.remove(0);
                }
            }
            ServerMessage::SubtitleShared { subtitle } => {
                self.handle_shared_subtitle(subtitle);
            }
            ServerMessage::FileTransferAdded { file } => {
                self.shared_files.retain(|f| f.id != file.id);
                let note = format!(
                    "Yeni dosya paylaşıldı ({}): {} ({})",
                    file.sender_name,
                    file.file_name,
                    format_bytes(file.size_bytes)
                );
                if self.osd_chat_enabled && self.mpv_state.running {
                    self.mpv.show_osd(&note, 4500);
                }
                self.status_banner = Some((note, SUCCESS));
                self.shared_files.push(file);
            }
            ServerMessage::FileTransferRemoved { transfer_id } => {
                self.shared_files.retain(|f| f.id != transfer_id);
            }
            ServerMessage::Pong {
                client_time_ms,
                server_time_ms,
            } => {
                let now = now_unix_ms();
                let rtt = now.saturating_sub(client_time_ms);
                self.rtt_ms = Some(rtt);
                let midpoint = client_time_ms + rtt / 2;
                self.clock_offset_ms = server_time_ms as i64 - midpoint as i64;
            }
            ServerMessage::WebRtcSignal { .. } => {}
            ServerMessage::Error { message } => {
                self.status_banner = Some((message, DANGER));
            }
        }
    }

    fn apply_remote_playback(
        &mut self,
        new_state: PlaybackState,
        actor_id: Option<&str>,
        force_load: bool,
        is_seek: bool,
        is_heartbeat: bool,
    ) {
        let media_changed = force_load || self.playback.media != new_state.media;
        self.playback = new_state.clone();
        self.speed_ui = new_state.speed;
        self.pending_seek_target = None;
        let wid = self.video_host.wid();

        if media_changed {
            self.eof_handled_for_key.clear();
            match &new_state.media {
                MediaSource::None => {
                    self.mpv.stop();
                    self.loaded_media_key.clear();
                    self.loaded_local_path = None;
                }
                MediaSource::Url { url, .. } => {
                    if self.loaded_media_key != *url {
                        self.mpv
                            .load_media(url, !new_state.is_playing, &self.hwdec_mode, wid);
                        self.loaded_media_key = url.clone();
                        self.loaded_local_path = None;
                    }
                }
                MediaSource::HostStream {
                    file_name,
                    media_path,
                    transcode,
                } => {
                    if self.hosted_server.is_none() {
                        let start_pos = new_state.estimated_position(self.estimated_server_now_ms());
                        if *transcode {
                            let key = format!("host_transcode:{file_name}:{media_path}");
                            if self.loaded_media_key != key {
                                self.loaded_media_key = key;
                                self.loaded_local_path = None;
                                self.reload_transcode_at(media_path, start_pos, !new_state.is_playing);
                            }
                        } else {
                            let stream_url =
                                format!("{}{}", to_http_base_url(&self.server_url), media_path);
                            let key = format!("host_stream:{file_name}:{stream_url}");
                            if self.loaded_media_key != key {
                                self.mpv.load_media(
                                    &stream_url,
                                    !new_state.is_playing,
                                    &self.hwdec_mode,
                                    wid,
                                );
                                self.loaded_media_key = key;
                                self.loaded_local_path = None;
                            }
                        }
                    }
                }
                MediaSource::LocalFile { file_name, .. } => {
                    let already_loaded = self
                        .loaded_local_path
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy() == *file_name)
                        .unwrap_or(false);
                    if !already_loaded {
                        self.mpv.stop();
                        self.loaded_media_key.clear();
                        self.loaded_local_path = None;
                    }
                }
                MediaSource::WebRtcShare { host_id, .. } => {
                    self.mpv.stop();
                    self.loaded_media_key = "webrtc_share".into();
                    let i_am_host = self.my_user_id.as_deref() == Some(host_id.as_str());
                    if !i_am_host {
                        self.status_banner = Some((
                            "Arkadaşın sesli WebRTC ekran yayını başlattı — ortadaki butona basıp izle!"
                                .into(),
                            SUCCESS,
                        ));
                    }
                }
            }
        }

        if matches!(
            new_state.media,
            MediaSource::WebRtcShare { .. } | MediaSource::None
        ) {
            return;
        }
        if matches!(new_state.media, MediaSource::LocalFile { .. })
            && self.loaded_local_path.is_none()
        {
            return;
        }
        if media_changed && actor_id.is_some() && actor_id == self.my_user_id.as_deref() {
            return;
        }

        let target_pos = new_state.estimated_position(self.estimated_server_now_ms());
        let diff = (self.mpv_state.position_secs - target_pos).abs();

        // Canlı Jellyfin transcode akışında izleyici tarafında seek -> `?start=` ile yeniden başlat!
        if let Some(media_path) = self.is_viewing_transcode_stream() {
            if media_changed {
                return;
            }
            if is_seek || (is_heartbeat && diff > 3.0) {
                self.reload_transcode_at(&media_path, target_pos, !new_state.is_playing);
                return;
            }
            if is_heartbeat {
                if self.mpv_state.paused == new_state.is_playing {
                    self.mpv.apply_remote_sync(new_state.is_playing, None, new_state.speed);
                }
                return;
            }
            self.mpv.apply_remote_sync(new_state.is_playing, None, new_state.speed);
            return;
        }

        if is_heartbeat && !media_changed {
            // Heartbeat sadece belirgin kayma veya play/pause uyuşmazlığı varsa düzeltir (sıfır zıplama!)
            if self.mpv_state.paused == new_state.is_playing {
                self.mpv
                    .apply_remote_sync(new_state.is_playing, Some(target_pos), new_state.speed);
            } else if diff > 1.6 {
                self.mpv
                    .apply_remote_sync(new_state.is_playing, Some(target_pos), new_state.speed);
            }
            return;
        }

        // Açık ileri/geri sarma (is_seek) geldiğinde eşik beklemeden KOŞULSUZ kesin seek uygula!
        let seek_to = if is_seek || media_changed || diff > 0.5 {
            Some(target_pos)
        } else {
            None
        };
        if seek_to.is_some() {
            self.mpv_state.position_secs = target_pos;
            if !self.is_scrubbing {
                self.scrub_value = target_pos;
            }
        }
        self.mpv
            .apply_remote_sync(new_state.is_playing, seek_to, new_state.speed);
    }

    fn i_am_room_host(&self) -> bool {
        self.users
            .iter()
            .any(|u| u.is_host && Some(u.id.as_str()) == self.my_user_id.as_deref())
    }

    fn poll_drift_and_eof(&mut self) {
        if self.auto_next
            && self.mpv_state.eof_reached
            && !self.loaded_media_key.is_empty()
            && self.eof_handled_for_key != self.loaded_media_key
        {
            self.eof_handled_for_key = self.loaded_media_key.clone();
            if let Some(idx) = self.playlist_index {
                if idx + 1 < self.playlist.len() {
                    self.play_playlist_index(idx + 1, true);
                    return;
                }
            }
        }

        if self.room_code.is_some() {
            if self.mpv_state.buffering != self.last_buffering_reported {
                self.last_buffering_reported = self.mpv_state.buffering;
                self.net.send(ClientMessage::UpdateStatus {
                    is_buffering: self.mpv_state.buffering,
                    local_file_ready: self.loaded_local_path.is_some(),
                });
            }

            let is_syncable = matches!(
                self.playback.media,
                MediaSource::Url { .. }
                    | MediaSource::LocalFile { .. }
                    | MediaSource::HostStream { .. }
            );
            let local_ok = !matches!(self.playback.media, MediaSource::LocalFile { .. })
                || self.loaded_local_path.is_some();

            // Ev sahibi her 5 saniyede bir referans zamanını gönderir -> tek taraflı kaymalar kendini onarır!
            if is_syncable
                && local_ok
                && self.i_am_room_host()
                && self.mpv_state.running
                && self.mpv_state.duration_secs > 0.0
                && !self.is_scrubbing
                && !self.mpv_state.buffering
                && !self.mpv_state.eof_reached
                && self.last_host_heartbeat.elapsed() >= Duration::from_secs(5)
            {
                self.last_host_heartbeat = Instant::now();
                let is_playing = !self.mpv_state.paused;
                self.playback.is_playing = is_playing;
                self.playback.position_secs = self.mpv_state.position_secs;
                self.playback.updated_at_ms = self.estimated_server_now_ms();
                self.net.send(ClientMessage::Heartbeat {
                    is_playing,
                    position_secs: self.mpv_state.position_secs,
                    speed: self.speed_ui,
                });
            }

            if is_syncable
                && local_ok
                && !self.i_am_room_host()
                && self.mpv_state.running
                && self.playback.is_playing
                && !self.is_scrubbing
                && !self.mpv_state.buffering
                && !self.mpv_state.eof_reached
                && self.last_drift_check.elapsed() >= Duration::from_secs(2)
            {
                self.last_drift_check = Instant::now();
                let expected = self.playback.estimated_position(self.estimated_server_now_ms());
                let abs_delta = (expected - self.mpv_state.position_secs).abs();

                // Hıza ASLA otomatik dokunma! Sadece gerçek kayma (> 2.0 sn) varsa temiz seek at.
                if abs_delta > 2.0 {
                    if let Some(media_path) = self.is_viewing_transcode_stream() {
                        self.reload_transcode_at(&media_path, expected, false);
                    } else {
                        self.mpv
                            .apply_remote_sync(true, Some(expected), self.playback.speed);
                    }
                }
            }
        }
    }

    fn emit_sync(&self, is_playing: bool, position_secs: f64, speed: f64, is_seek: bool) {
        if self.room_code.is_some() {
            self.net.send(ClientMessage::SyncAction {
                is_playing,
                position_secs: position_secs.max(0.0),
                speed,
                is_seek,
            });
        }
    }

    fn play_playlist_index(&mut self, index: usize, auto_start: bool) {
        let Some(item) = self.playlist.get(index).cloned() else {
            return;
        };
        self.playlist_index = Some(index);
        self.eof_handled_for_key.clear();
        self.screen = AppScreen::Cinema;
        let wid = self.video_host.wid();

        match item.kind {
            QueueItemKind::HostStream(path) => {
                if let Some(srv) = &self.hosted_server {
                    srv.set_hosted_file(Some(path.clone()));
                }
                let path_str = path.to_string_lossy().to_string();
                self.mpv
                    .load_media(&path_str, !auto_start, &self.hwdec_mode, wid);
                self.mpv.apply_tuning(self.tuning.clone());
                self.loaded_media_key = format!("host_local:{path_str}");
                self.loaded_local_path = Some(path);

                if self.room_code.is_some() {
                    if self.hosted_server.is_some() {
                        let use_transcode =
                            self.stream_profile.is_transcode() && self.ffmpeg_available;
                        self.net.send(ClientMessage::SetMedia {
                            media: MediaSource::HostStream {
                                file_name: item.title.clone(),
                                media_path: if use_transcode {
                                    "/media/transcode".into()
                                } else {
                                    "/media/current".into()
                                },
                                transcode: use_transcode,
                            },
                        });
                    } else {
                        self.net.send(ClientMessage::SetMedia {
                            media: MediaSource::LocalFile {
                                file_name: item.title.clone(),
                                duration_secs: None,
                            },
                        });
                    }
                    if auto_start {
                        self.emit_sync(true, 0.0, self.speed_ui, true);
                    }
                } else {
                    self.playback.media = MediaSource::LocalFile {
                        file_name: item.title.clone(),
                        duration_secs: None,
                    };
                    self.playback.is_playing = auto_start;
                }
            }
            QueueItemKind::LocalSync(path) => {
                let path_str = path.to_string_lossy().to_string();
                self.mpv
                    .load_media(&path_str, !auto_start, &self.hwdec_mode, wid);
                self.mpv.apply_tuning(self.tuning.clone());
                self.loaded_media_key = path_str;
                self.loaded_local_path = Some(path);

                if self.room_code.is_some() {
                    self.net.send(ClientMessage::SetMedia {
                        media: MediaSource::LocalFile {
                            file_name: item.title.clone(),
                            duration_secs: None,
                        },
                    });
                    if auto_start {
                        self.emit_sync(true, 0.0, self.speed_ui, true);
                    }
                } else {
                    self.playback.media = MediaSource::LocalFile {
                        file_name: item.title.clone(),
                        duration_secs: None,
                    };
                    self.playback.is_playing = auto_start;
                }
            }
            QueueItemKind::Url(url) => {
                if self.room_code.is_some() {
                    self.net.send(ClientMessage::SetMedia {
                        media: MediaSource::Url {
                            url,
                            title: Some(item.title.clone()),
                        },
                    });
                    if auto_start {
                        self.emit_sync(true, 0.0, self.speed_ui, true);
                    }
                } else {
                    self.mpv
                        .load_media(&url, !auto_start, &self.hwdec_mode, wid);
                    self.mpv.apply_tuning(self.tuning.clone());
                    self.loaded_media_key = url.clone();
                    self.playback.media = MediaSource::Url {
                        url,
                        title: Some(item.title.clone()),
                    };
                    self.playback.is_playing = auto_start;
                }
            }
        }

        self.status_banner = Some((format!("Açıldı: {}", item.title), SUCCESS));
    }

    fn add_files_to_playlist(&mut self, host_stream: bool) {
        let Some(mut files) = rfd::FileDialog::new()
            .add_filter(
                "Video Dosyaları",
                &["mkv", "mp4", "webm", "avi", "mov", "m4v", "ts", "flv"],
            )
            .pick_files()
        else {
            return;
        };

        files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
        let was_empty = self.playlist.is_empty();
        for path in files {
            let title = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "video".into());
            let kind = if host_stream {
                QueueItemKind::HostStream(path)
            } else {
                QueueItemKind::LocalSync(path)
            };
            self.playlist.push(QueueItem { title, kind });
        }

        if was_empty && !self.playlist.is_empty() {
            self.play_playlist_index(0, false);
        }
    }

    fn pick_and_stream_hosted_video(&mut self) {
        if self.hosted_server.is_none() && self.room_code.is_some() {
            self.status_banner = Some((
                "Doğrudan dosya yayını sadece odayı kuran (Ev Sahibi) bilgisayardan yapılabilir."
                    .into(),
                WARNING,
            ));
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .add_filter(
                "Video Dosyaları",
                &["mkv", "mp4", "webm", "avi", "mov", "m4v", "ts", "flv"],
            )
            .pick_file()
        else {
            return;
        };

        let title = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "video".into());

        self.playlist.push(QueueItem {
            title,
            kind: QueueItemKind::HostStream(path),
        });
        let idx = self.playlist.len() - 1;
        self.play_playlist_index(idx, false);
    }

    fn pick_local_video(&mut self, broadcast_to_room: bool) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter(
                "Video Dosyaları",
                &["mkv", "mp4", "webm", "avi", "mov", "m4v", "ts", "flv"],
            )
            .pick_file()
        else {
            return;
        };

        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "video".into());

        if broadcast_to_room {
            self.playlist.push(QueueItem {
                title: file_name,
                kind: QueueItemKind::LocalSync(path),
            });
            let idx = self.playlist.len() - 1;
            self.play_playlist_index(idx, false);
        } else {
            let wid = self.video_host.wid();
            let path_str = path.to_string_lossy().to_string();
            self.mpv
                .load_media(&path_str, !self.playback.is_playing, &self.hwdec_mode, wid);
            self.mpv.apply_tuning(self.tuning.clone());
            self.loaded_media_key = path_str;
            self.loaded_local_path = Some(path);
            self.net.send(ClientMessage::UpdateStatus {
                is_buffering: false,
                local_file_ready: true,
            });
            let target = self.playback.estimated_position(self.estimated_server_now_ms());
            self.mpv
                .apply_remote_sync(self.playback.is_playing, Some(target), self.playback.speed);
        }
    }

    fn pick_and_send_files(&mut self, ctx: &egui::Context) {
        let Some(code) = self.room_code.clone() else {
            self.status_banner = Some((
                "Dosya göndermek için önce bir odaya katıl veya oda kur.".into(),
                WARNING,
            ));
            return;
        };

        let Some(files) = rfd::FileDialog::new()
            .add_filter(
                "Video / Altyazı / Tüm Dosyalar",
                &["mkv", "mp4", "webm", "avi", "mov", "ass", "srt", "vtt", "zip", "7z", "rar"],
            )
            .add_filter("Tüm Dosyalar", &["*"])
            .pick_files()
        else {
            return;
        };

        for path in files {
            if let Some(srv) = &self.hosted_server {
                // Ev sahibiysen sıfır kopyalamayla doğrudan diskinden indirilebilir yap!
                match srv.register_local_transfer(&code, &self.username, path) {
                    Ok(info) => {
                        self.status_banner = Some((
                            format!("Paylaşıldı (arkadaşın indirebilir): {}", info.file_name),
                            SUCCESS,
                        ));
                    }
                    Err(e) => {
                        self.status_banner = Some((e, DANGER));
                    }
                }
            } else {
                // Arkadaşsan parça parça (64 KB streaming) ev sahibine yükle!
                match start_streaming_upload(
                    &self.server_url,
                    &code,
                    self.username.clone(),
                    path,
                    ctx.clone(),
                ) {
                    Ok(tr) => {
                        self.active_transfers.insert(0, tr);
                    }
                    Err(e) => {
                        self.status_banner = Some((e, DANGER));
                    }
                }
            }
        }
    }

    fn open_downloaded_video_local_sync(&mut self, path: PathBuf) {
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "video.mkv".into());

        // Eğer odada zaten aynı dosya LocalFile olarak bekleniyorsa direkt eşleştir, yoksa odaya LocalFile aç!
        let matching_existing = matches!(
            &self.playback.media,
            MediaSource::LocalFile { file_name: existing, .. } if existing == &file_name
        );

        if matching_existing && self.loaded_local_path.is_none() {
            let wid = self.video_host.wid();
            let path_str = path.to_string_lossy().to_string();
            self.mpv
                .load_media(&path_str, !self.playback.is_playing, &self.hwdec_mode, wid);
            self.mpv.apply_tuning(self.tuning.clone());
            self.loaded_media_key = path_str;
            self.loaded_local_path = Some(path);
            self.net.send(ClientMessage::UpdateStatus {
                is_buffering: false,
                local_file_ready: true,
            });
            let target = self.playback.estimated_position(self.estimated_server_now_ms());
            self.mpv
                .apply_remote_sync(self.playback.is_playing, Some(target), self.playback.speed);
        } else {
            self.playlist.push(QueueItem {
                title: file_name,
                kind: QueueItemKind::LocalSync(path),
            });
            let idx = self.playlist.len() - 1;
            self.play_playlist_index(idx, false);
        }
    }

    fn pick_external_subtitle(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Altyazı Dosyaları", &["ass", "ssa", "srt", "vtt", "sub"])
            .pick_file()
        else {
            return;
        };
        self.load_and_share_subtitle(path);
    }

    fn load_and_share_subtitle(&mut self, path: PathBuf) {
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "altyazi.srt".into());

        self.mpv.add_subtitle(&path.to_string_lossy());
        self.mpv.apply_tuning(self.tuning.clone());

        if let Some(code) = self.room_code.clone() {
            match std::fs::read(&path) {
                Ok(bytes) if !bytes.is_empty() && bytes.len() <= 24 * 1024 * 1024 => {
                    self.pending_self_sub_name = Some(file_name.clone());
                    self.net.upload_subtitle(
                        &self.server_url,
                        &code,
                        file_name.clone(),
                        self.username.clone(),
                        bytes,
                    );
                    self.status_banner = Some((
                        format!("Altyazı yüklendi ve arkadaşına aktarılıyor: {file_name}"),
                        SUCCESS,
                    ));
                }
                Ok(_) => {
                    self.status_banner = Some((
                        format!("Altyazı sadece yerel yüklendi (boyut sınırı): {file_name}"),
                        WARNING,
                    ));
                }
                Err(e) => {
                    self.status_banner = Some((format!("Altyazı okunamadı: {e}"), DANGER));
                }
            }
        } else {
            self.status_banner = Some((format!("Altyazı eklendi: {file_name}"), SUCCESS));
        }
    }

    fn handle_drag_and_drop(&mut self, ctx: &egui::Context) -> bool {
        let (is_hovering, dropped) =
            ctx.input(|i| (!i.raw.hovered_files.is_empty(), i.raw.dropped_files.clone()));

        if is_hovering {
            // Sürükleme katmanı görünürken Win32 video penceresini geçici gizle ki yazı üstte net görünsün
            self.video_host.hide();
            let screen = ctx.screen_rect();
            egui::Area::new(egui::Id::new("drag_drop_overlay"))
                .order(egui::Order::Foreground)
                .fixed_pos(screen.min)
                .interactable(false)
                .show(ctx, |ui| {
                    let painter = ui.painter();
                    painter.rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(11, 13, 24, 220));
                    painter.rect_stroke(
                        screen.shrink(18.0),
                        16.0,
                        Stroke::new(3.0_f32, ACCENT),
                        egui::StrokeKind::Inside,
                    );
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(screen), |ui| {
                        ui.centered_and_justified(|ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(screen.height() * 0.38);
                                ui.label(
                                    RichText::new("Dosyayı Buraya Bırak")
                                        .size(26.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new(
                                        "Video (.mkv / .mp4) → Tek Pencerede Aç / Sıraya Ekle  •  Altyazı (.ass / .srt) → Yükle & Arkadaşına Gönder",
                                    )
                                    .size(13.5)
                                    .color(TEXT_MUTED),
                                );
                            });
                        });
                    });
                });
        }

        if dropped.is_empty() {
            return is_hovering;
        }

        let mut video_files: Vec<PathBuf> = Vec::new();
        let mut sub_files: Vec<PathBuf> = Vec::new();

        for f in dropped {
            let Some(path) = f.path else { continue };
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            match ext.as_str() {
                "mkv" | "mp4" | "webm" | "avi" | "mov" | "m4v" | "ts" | "flv" => {
                    video_files.push(path);
                }
                "ass" | "ssa" | "srt" | "vtt" | "sub" => {
                    sub_files.push(path);
                }
                _ => {}
            }
        }

        if !video_files.is_empty() {
            video_files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
            let waiting_local_match = matches!(self.playback.media, MediaSource::LocalFile { .. })
                && self.loaded_local_path.is_none()
                && self.hosted_server.is_none()
                && self.room_code.is_some();

            if video_files.len() == 1 && waiting_local_match {
                let wid = self.video_host.wid();
                let path = video_files.remove(0);
                let path_str = path.to_string_lossy().to_string();
                self.mpv
                    .load_media(&path_str, !self.playback.is_playing, &self.hwdec_mode, wid);
                self.mpv.apply_tuning(self.tuning.clone());
                self.loaded_media_key = path_str;
                self.loaded_local_path = Some(path);
                self.net.send(ClientMessage::UpdateStatus {
                    is_buffering: false,
                    local_file_ready: true,
                });
                let target = self.playback.estimated_position(self.estimated_server_now_ms());
                self.mpv
                    .apply_remote_sync(self.playback.is_playing, Some(target), self.playback.speed);
                self.screen = AppScreen::Cinema;
            } else {
                let use_host_stream = self.hosted_server.is_some() || self.room_code.is_none();
                let start_idx = self.playlist.len();
                for path in video_files {
                    let title = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "video".into());
                    let kind = if use_host_stream {
                        QueueItemKind::HostStream(path)
                    } else {
                        QueueItemKind::LocalSync(path)
                    };
                    self.playlist.push(QueueItem { title, kind });
                }
                self.play_playlist_index(start_idx, false);
            }
        }

        for sub in sub_files {
            self.load_and_share_subtitle(sub);
        }

        is_hovering
    }

    fn toggle_mute(&mut self) {
        if self.volume_ui > 0.0 {
            self.volume_before_mute = self.volume_ui;
            self.volume_ui = 0.0;
        } else {
            self.volume_ui = self.volume_before_mute.max(50.0);
        }
        self.mpv.set_volume(self.volume_ui);
    }

    fn toggle_play_pause(&mut self) {
        if matches!(
            self.playback.media,
            MediaSource::None | MediaSource::WebRtcShare { .. }
        ) {
            return;
        }
        let next_playing = !self.playback.is_playing;
        let pos = self.mpv_state.position_secs;
        self.playback.is_playing = next_playing;
        self.playback.position_secs = pos;
        self.playback.updated_at_ms = self.estimated_server_now_ms();
        self.mpv.set_paused_local(!next_playing);
        self.emit_sync(next_playing, pos, self.speed_ui, false);
    }

    fn seek_relative(&mut self, delta_secs: f64) {
        if matches!(
            self.playback.media,
            MediaSource::None | MediaSource::WebRtcShare { .. }
        ) {
            return;
        }
        // Art arda hızlı +10sn / -10sn / → / ← basışlarında bayat mpv süresi yerine son hedef üzerine ekle!
        let base = match self.pending_seek_target {
            Some((prev, at)) if at.elapsed() < Duration::from_millis(900) => prev,
            _ => self.mpv_state.position_secs,
        };
        let max_dur = if self.mpv_state.duration_secs > 0.0 {
            self.mpv_state.duration_secs
        } else {
            f64::MAX
        };
        let target = (base + delta_secs).clamp(0.0, max_dur);

        self.pending_seek_target = Some((target, Instant::now()));
        self.mpv_state.position_secs = target;
        self.scrub_value = target;
        self.playback.position_secs = target;
        self.playback.updated_at_ms = self.estimated_server_now_ms();
        if let Some(media_path) = self.is_viewing_transcode_stream() {
            self.reload_transcode_at(&media_path, target, !self.playback.is_playing);
        } else {
            self.mpv.seek_local(target);
        }
        self.emit_sync(self.playback.is_playing, target, self.speed_ui, true);
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() {
            return;
        }
        if self.screen == AppScreen::Cinema {
            if ctx.input(|i| i.key_pressed(Key::Space)) {
                self.last_mouse_activity = Instant::now();
                self.toggle_play_pause();
            }
            if ctx.input(|i| i.key_pressed(Key::ArrowRight)) {
                self.last_mouse_activity = Instant::now();
                self.seek_relative(5.0);
            }
            if ctx.input(|i| i.key_pressed(Key::ArrowLeft)) {
                self.last_mouse_activity = Instant::now();
                self.seek_relative(-5.0);
            }
            if ctx.input(|i| i.key_pressed(Key::F11) || i.key_pressed(Key::F)) {
                self.toggle_fullscreen(ctx);
            }
            if ctx.input(|i| i.key_pressed(Key::Escape)) && self.is_fullscreen {
                self.toggle_fullscreen(ctx);
            }
            if ctx.input(|i| i.key_pressed(Key::M)) {
                self.toggle_mute();
            }
            if ctx.input(|i| i.key_pressed(Key::C)) && !self.is_fullscreen {
                self.toggle_drawer_tab(DrawerTab::Chat);
            }
            if ctx.input(|i| i.key_pressed(Key::N)) {
                if let Some(idx) = self.playlist_index {
                    if idx + 1 < self.playlist.len() {
                        self.play_playlist_index(idx + 1, true);
                    }
                }
            }
            if ctx.input(|i| i.key_pressed(Key::P)) {
                if let Some(idx) = self.playlist_index {
                    if idx > 0 {
                        self.play_playlist_index(idx - 1, true);
                    }
                }
            }
        }
    }

    fn render_lobby(&mut self, ctx: &egui::Context) {
        self.video_host.hide();
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG_MAIN).inner_margin(28.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new("IZLEME")
                                .size(32.0)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.label(
                            RichText::new(
                                "Tek Pencere Native Sinema • Radmin VPN • mpv + WebRTC UDP",
                            )
                            .size(13.5)
                            .color(TEXT_MUTED),
                        );
                        ui.add_space(20.0);

                        egui::Frame::NONE
                            .fill(BG_PANEL)
                            .corner_radius(12.0)
                            .stroke(Stroke::new(1.0_f32, BORDER))
                            .inner_margin(22.0)
                            .show(ui, |ui| {
                                ui.set_width(540.0);
                                ui.with_layout(Layout::top_down(Align::LEFT), |ui| {
                                    ui.horizontal(|ui| {
                                        let tab_w = (ui.available_width() - 8.0) / 2.0;
                                        let host_btn = egui::Button::new(
                                            RichText::new("Oda Kur (Ev Sahibi)")
                                                .strong()
                                                .color(Color32::WHITE),
                                        )
                                        .fill(if self.lobby_tab == LobbyTab::Host {
                                            ACCENT
                                        } else {
                                            BG_CARD
                                        })
                                        .min_size(egui::vec2(tab_w, 36.0));
                                        if ui.add(host_btn).clicked() {
                                            self.lobby_tab = LobbyTab::Host;
                                        }

                                        let join_btn = egui::Button::new(
                                            RichText::new("Arkadaşına Bağlan")
                                                .strong()
                                                .color(Color32::WHITE),
                                        )
                                        .fill(if self.lobby_tab == LobbyTab::Join {
                                            ACCENT
                                        } else {
                                            BG_CARD
                                        })
                                        .min_size(egui::vec2(tab_w, 36.0));
                                        if ui.add(join_btn).clicked() {
                                            self.lobby_tab = LobbyTab::Join;
                                        }
                                    });

                                    ui.add_space(14.0);
                                    ui.label(
                                        RichText::new("Kullanıcı Adın")
                                            .color(TEXT_MUTED)
                                            .size(12.0),
                                    );
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.username)
                                            .desired_width(f32::INFINITY)
                                            .hint_text("Örn: İzleyici"),
                                    );
                                    ui.add_space(10.0);

                                    let busy = self.conn_state == ConnectionState::Connecting;

                                    match self.lobby_tab {
                                        LobbyTab::Host => {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(
                                                        "Algılanan Radmin VPN / Ağ IP Adresleri",
                                                    )
                                                    .color(TEXT_MUTED)
                                                    .size(12.0),
                                                );
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        if ui.small_button("Yenile").clicked() {
                                                            self.refresh_detected_ips();
                                                        }
                                                        let upnp_busy =
                                                            self.upnp_pending_rx.is_some();
                                                        if ui
                                                            .add_enabled(
                                                                !upnp_busy,
                                                                egui::Button::new(
                                                                    RichText::new(if upnp_busy {
                                                                        "UPnP Açılıyor..."
                                                                    } else {
                                                                        "UPnP P2P Aç (Radmin'siz)"
                                                                    })
                                                                    .size(11.5)
                                                                    .color(Color32::WHITE),
                                                                )
                                                                .fill(Color32::from_rgb(
                                                                    32, 128, 92,
                                                                )),
                                                            )
                                                            .on_hover_text(
                                                                "Modeminden UPnP ile portu otomatik açıp Radmin VPN olmadan doğrudan P2P bağlan",
                                                            )
                                                            .clicked()
                                                        {
                                                            self.start_upnp_port_map(ctx);
                                                        }
                                                    },
                                                );
                                            });

                                            egui::Frame::NONE
                                                .fill(BG_CARD)
                                                .corner_radius(8.0)
                                                .inner_margin(10.0)
                                                .show(ui, |ui| {
                                                    ui.set_width(ui.available_width());
                                                    if self.detected_ips.is_empty() {
                                                        ui.label(
                                                            RichText::new(
                                                                "Ağ IP'si bulunamadı. Radmin VPN'i açıp 'Yenile' butonuna bas.",
                                                            )
                                                            .color(WARNING)
                                                            .size(12.0),
                                                        );
                                                    } else {
                                                        for (idx, item) in
                                                            self.detected_ips.iter().enumerate()
                                                        {
                                                            let is_radmin = item.priority == 0;
                                                            let lbl = format!(
                                                                "{}  —  {}",
                                                                item.ip, item.label
                                                            );
                                                            let text = if is_radmin {
                                                                RichText::new(lbl)
                                                                    .strong()
                                                                    .color(SUCCESS)
                                                            } else {
                                                                RichText::new(lbl)
                                                                    .color(Color32::WHITE)
                                                            };
                                                            if ui
                                                                .radio_value(
                                                                    &mut self.selected_ip_idx,
                                                                    idx,
                                                                    text,
                                                                )
                                                                .clicked()
                                                            {
                                                                self.selected_ip_idx = idx;
                                                            }
                                                        }
                                                    }
                                                });

                                            ui.add_space(10.0);
                                            ui.horizontal(|ui| {
                                                ui.vertical(|ui| {
                                                    ui.label(
                                                        RichText::new("Port")
                                                            .color(TEXT_MUTED)
                                                            .size(12.0),
                                                    );
                                                    ui.add(
                                                        egui::TextEdit::singleline(
                                                            &mut self.host_port_input,
                                                        )
                                                        .desired_width(110.0),
                                                    );
                                                });
                                                ui.vertical(|ui| {
                                                    ui.label(
                                                        RichText::new("Oda Şifresi (İsteğe Bağlı)")
                                                            .color(TEXT_MUTED)
                                                            .size(12.0),
                                                    );
                                                    ui.add(
                                                        egui::TextEdit::singleline(
                                                            &mut self.room_password_input,
                                                        )
                                                        .password(true)
                                                        .desired_width(415.0)
                                                        .hint_text("Boş bırakılabilir"),
                                                    );
                                                });
                                            });

                                            ui.add_space(14.0);
                                            let btn = egui::Button::new(
                                                RichText::new(
                                                    "Odayı Başlat (Bu Bilgisayar Sunucu Olur)",
                                                )
                                                .size(14.5)
                                                .strong()
                                                .color(Color32::WHITE),
                                            )
                                            .fill(ACCENT)
                                            .min_size(egui::vec2(ui.available_width(), 42.0));
                                            if ui.add_enabled(!busy, btn).clicked() {
                                                self.start_host_room();
                                            }
                                        }
                                        LobbyTab::Join => {
                                            ui.label(
                                                RichText::new(
                                                    "Arkadaşının Davet Kodu veya Radmin IP Adresi",
                                                )
                                                .color(TEXT_MUTED)
                                                .size(12.0),
                                            );
                                            ui.add(
                                                egui::TextEdit::singleline(
                                                    &mut self.invite_or_ip_input,
                                                )
                                                .desired_width(f32::INFINITY)
                                                .hint_text("26.142.88.15:8080/K7M9P2"),
                                            );
                                            ui.add_space(10.0);
                                            ui.horizontal(|ui| {
                                                ui.vertical(|ui| {
                                                    ui.label(
                                                        RichText::new("Oda Kodu (Davette yoksa)")
                                                            .color(TEXT_MUTED)
                                                            .size(12.0),
                                                    );
                                                    ui.add(
                                                        egui::TextEdit::singleline(
                                                            &mut self.room_code_input,
                                                        )
                                                        .desired_width(220.0)
                                                        .hint_text("Örn: K7M9P2"),
                                                    );
                                                });
                                                ui.vertical(|ui| {
                                                    ui.label(
                                                        RichText::new("Oda Şifresi (Varsa)")
                                                            .color(TEXT_MUTED)
                                                            .size(12.0),
                                                    );
                                                    ui.add(
                                                        egui::TextEdit::singleline(
                                                            &mut self.room_password_input,
                                                        )
                                                        .password(true)
                                                        .desired_width(305.0)
                                                        .hint_text("Boş bırakılabilir"),
                                                    );
                                                });
                                            });

                                            ui.add_space(14.0);
                                            let btn = egui::Button::new(
                                                RichText::new("Radmin / LAN Üzerinden Odaya Katıl")
                                                    .size(14.5)
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            )
                                            .fill(Color32::from_rgb(46, 134, 222))
                                            .min_size(egui::vec2(ui.available_width(), 42.0));
                                            if ui
                                                .add_enabled(
                                                    !busy
                                                        && !self
                                                            .invite_or_ip_input
                                                            .trim()
                                                            .is_empty(),
                                                    btn,
                                                )
                                                .clicked()
                                            {
                                                self.join_friend_room();
                                            }
                                        }
                                    }

                                    ui.add_space(12.0);
                                    ui.horizontal(|ui| {
                                        if ui
                                            .button("Tek Kişilik Video Aç / Önizle")
                                            .clicked()
                                        {
                                            self.screen = AppScreen::Cinema;
                                            self.drawer_open = true;
                                            self.drawer_tab = DrawerTab::AudioSub;
                                        }
                                    });

                                    if let Some((text, color)) = &self.status_banner {
                                        ui.add_space(10.0);
                                        ui.label(RichText::new(text).color(*color).size(13.0));
                                    }
                                });
                            });

                        // Son Bağlantı Geçmişi
                        if !self.recent_connections.is_empty() {
                            ui.add_space(14.0);
                            egui::Frame::NONE
                                .fill(BG_PANEL)
                                .corner_radius(12.0)
                                .stroke(Stroke::new(1.0_f32, BORDER))
                                .inner_margin(16.0)
                                .show(ui, |ui| {
                                    ui.set_width(540.0);
                                    ui.with_layout(Layout::top_down(Align::LEFT), |ui| {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("Son Bağlanılan Radmin IP Geçmişi")
                                                    .strong()
                                                    .size(13.5)
                                                    .color(Color32::WHITE),
                                            );
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    if ui.small_button("Temizle").clicked() {
                                                        self.recent_connections.clear();
                                                    }
                                                },
                                            );
                                        });
                                        ui.add_space(6.0);
                                        let mut connect_inv = None;
                                        let mut remove_idx = None;
                                        for (idx, rec) in
                                            self.recent_connections.iter().enumerate()
                                        {
                                            egui::Frame::NONE
                                                .fill(BG_CARD)
                                                .corner_radius(7.0)
                                                .inner_margin(8.0)
                                                .show(ui, |ui| {
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            RichText::new(&rec.invite)
                                                                .color(Color32::WHITE),
                                                        );
                                                        ui.with_layout(
                                                            Layout::right_to_left(Align::Center),
                                                            |ui| {
                                                                if ui.small_button("Sil").clicked()
                                                                {
                                                                    remove_idx = Some(idx);
                                                                }
                                                                if ui
                                                                    .add(
                                                                        egui::Button::new(
                                                                            RichText::new("Bağlan")
                                                                                .color(
                                                                                    Color32::WHITE,
                                                                                ),
                                                                        )
                                                                        .fill(ACCENT),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    connect_inv =
                                                                        Some(rec.invite.clone());
                                                                }
                                                            },
                                                        );
                                                    });
                                                });
                                            ui.add_space(4.0);
                                        }
                                        if let Some(i) = remove_idx {
                                            self.recent_connections.remove(i);
                                        }
                                        if let Some(inv) = connect_inv {
                                            self.invite_or_ip_input = inv;
                                            self.lobby_tab = LobbyTab::Join;
                                            self.join_friend_room();
                                        }
                                    });
                                });
                        }

                        ui.add_space(14.0);
                        self.render_tool_status_strip(ui, 540.0);
                    });
                });
            });
    }

    fn render_cinema(&mut self, ctx: &egui::Context, is_dragging_files: bool) {
        let show_bottom_controls = !self.is_fullscreen
            || self.is_scrubbing
            || self.last_mouse_activity.elapsed() < Duration::from_millis(2600);

        // 1) İnce Üst Sinema Barı (Tam ekranda gizlenir)
        if !self.is_fullscreen {
            egui::TopBottomPanel::top("cinema_top_bar")
                .frame(
                    egui::Frame::NONE
                        .fill(BG_PANEL)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .inner_margin(egui::Margin::symmetric(12, 8)),
                )
                .show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("IZLEME")
                                .strong()
                                .size(15.0)
                                .color(Color32::WHITE),
                        );
                        ui.separator();

                        if let Some(invite) = self.current_invite_string() {
                            if self.hosted_server.is_some() {
                                ui.label(RichText::new("● EV SAHİBİ").strong().size(11.5).color(SUCCESS));
                            }
                            ui.label(
                                RichText::new(&invite)
                                    .strong()
                                    .size(12.5)
                                    .color(Color32::WHITE),
                            );
                            if ui.small_button("Kopyala").clicked() {
                                ctx.copy_text(invite);
                                self.status_banner = Some(("Radmin daveti kopyalandı!".into(), SUCCESS));
                            }
                            if let Some(rtt) = self.rtt_ms {
                                ui.label(
                                    RichText::new(format!("{rtt}ms"))
                                        .size(11.5)
                                        .color(if rtt < 80 { SUCCESS } else { WARNING }),
                                );
                            }
                        } else if ui.small_button("← Lobiye Dön / Oda Kur").clicked() {
                            self.screen = AppScreen::Lobby;
                        }

                        ui.separator();

                        if ui
                            .button("Yerel Eşleştir")
                            .on_hover_text("Aynı video iki PC'de de varsa 0 ping ile senkronize izle")
                            .clicked()
                        {
                            self.pick_local_video(true);
                        }
                        if (self.hosted_server.is_some() || self.room_code.is_none())
                            && ui
                                .button("Dosya Yayınla")
                                .on_hover_text("Dosya sadece sendeyse upload sınırlı Radmin akışı başlat")
                                .clicked()
                        {
                            self.pick_and_stream_hosted_video();
                        }
                        if ui.button("Link / YouTube").clicked() {
                            self.drawer_open = true;
                            self.drawer_tab = DrawerTab::Playlist;
                        }
                        if self.room_code.is_some()
                            && ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("WebRTC Ekran").color(Color32::WHITE),
                                    )
                                    .fill(Color32::from_rgb(38, 114, 194)),
                                )
                                .on_hover_text("Sistem sesli 1080p 60fps UDP ekran paylaşımı")
                                .clicked()
                        {
                            self.open_webrtc_share(true);
                        }

                        // Sağda birleşik sekmeli çekmece anahtarları
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if self.room_code.is_some()
                                && ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Ayrıl").color(Color32::WHITE),
                                        )
                                        .fill(Color32::from_rgb(100, 36, 46)),
                                    )
                                    .clicked()
                            {
                                self.leave_current_room(ctx);
                                return;
                            }

                            if ui.button("⛶ Tam Ekran").clicked() {
                                self.toggle_fullscreen(ctx);
                            }

                            let files_lbl = if self.shared_files.is_empty() {
                                "Dosyalar".to_string()
                            } else {
                                format!("Dosyalar ({})", self.shared_files.len())
                            };
                            let tabs: [(DrawerTab, &str); 5] = [
                                (DrawerTab::Settings, "Ayarlar"),
                                (DrawerTab::Files, &files_lbl),
                                (DrawerTab::Playlist, "Bölümler"),
                                (DrawerTab::AudioSub, "Ses & Altyazı"),
                                (DrawerTab::Chat, "Sohbet"),
                            ];
                            for (tab, lbl) in tabs {
                                let active = self.drawer_open && self.drawer_tab == tab;
                                let btn = egui::Button::new(
                                    RichText::new(lbl).color(if active {
                                        Color32::WHITE
                                    } else {
                                        TEXT_MUTED
                                    }),
                                )
                                .fill(if active { ACCENT_SOFT } else { BG_CARD })
                                .stroke(if active {
                                    Stroke::new(1.0_f32, ACCENT)
                                } else {
                                    Stroke::NONE
                                });
                                if ui.add(btn).clicked() {
                                    self.toggle_drawer_tab(tab);
                                }
                            }
                        });
                    });
                });
        }

        // 2) Birleşik Sağ Sekmeli Panel (Sohbet | Ses & Altyazı | Bölümler | Ayarlar — video yanında!)
        if self.drawer_open && !self.is_fullscreen {
            egui::SidePanel::right("unified_right_drawer")
                .default_width(340.0)
                .min_width(280.0)
                .max_width(440.0)
                .frame(
                    egui::Frame::NONE
                        .fill(BG_PANEL)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .inner_margin(12.0),
                )
                .show(ctx, |ui| {
                    match self.drawer_tab {
                        DrawerTab::Chat => self.render_drawer_chat(ui),
                        DrawerTab::AudioSub => self.render_drawer_audio_sub(ui),
                        DrawerTab::Playlist => self.render_drawer_playlist(ui),
                        DrawerTab::Files => self.render_drawer_files(ui, ctx),
                        DrawerTab::Settings => self.render_drawer_settings(ui),
                    }
                });
        }

        // 3) Alt Birleşik Oynatıcı Kontrol Çubuğu (Tam ekranda fare durunca otomatik gizlenir!)
        if show_bottom_controls {
            egui::TopBottomPanel::bottom("cinema_bottom_bar")
                .frame(
                    egui::Frame::NONE
                        .fill(BG_PANEL)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .inner_margin(egui::Margin::symmetric(14, 8)),
                )
                .show(ctx, |ui| {
                    self.render_bottom_controls(ui, ctx);
                });
        }

        // 4) Orta Video Sahnesi (Native Win32 mpv.exe --wid=<HWND>)
        let mut stage_rect = egui::Rect::NOTHING;
        let waiting_local_match = matches!(self.playback.media, MediaSource::LocalFile { .. })
            && self.loaded_local_path.is_none();
        let is_webrtc = matches!(self.playback.media, MediaSource::WebRtcShare { .. });
        let is_empty = matches!(self.playback.media, MediaSource::None);
        let show_embedded_video =
            self.mpv_state.running && !is_empty && !is_webrtc && !waiting_local_match && !is_dragging_files;

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::from_rgb(7, 9, 14)))
            .show(ctx, |ui| {
                stage_rect = ui.available_rect_before_wrap();

                if !show_embedded_video {
                    self.render_stage_placeholder(ui, waiting_local_match);
                }
            });

        self.video_host
            .sync_rect(stage_rect, ctx.pixels_per_point(), show_embedded_video);
    }

    fn render_stage_placeholder(&mut self, ui: &mut egui::Ui, waiting_local_match: bool) {
        ui.centered_and_justified(|ui| {
            egui::Frame::NONE
                .fill(BG_PANEL)
                .corner_radius(14.0)
                .stroke(Stroke::new(1.0_f32, BORDER))
                .inner_margin(28.0)
                .show(ui, |ui| {
                    ui.set_max_width(480.0);
                    ui.vertical_centered(|ui| {
                        if let MediaSource::WebRtcShare { host_id, host_name } =
                            self.playback.media.clone()
                        {
                            let i_am_host = self.my_user_id.as_deref() == Some(host_id.as_str());
                            ui.label(
                                RichText::new(if i_am_host {
                                    "WebRTC UDP Ekran Paylaşımı Aktif".to_string()
                                } else {
                                    format!("{host_name} Sesli Ekran Paylaşımı Başlattı!")
                                })
                                .size(18.0)
                                .strong()
                                .color(Color32::WHITE),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(
                                    "1080p 60fps + sistem sesi doğrudan Radmin VPN üzerinden UDP ile aktarılır.",
                                )
                                .color(TEXT_MUTED),
                            );
                            ui.add_space(14.0);
                            let lbl = if i_am_host {
                                "Paylaşım Sekmesini Tekrar Aç"
                            } else {
                                "Canlı Yayını İzle (UDP, Sesli)"
                            };
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(lbl).strong().color(Color32::WHITE),
                                    )
                                    .fill(SUCCESS)
                                    .min_size(egui::vec2(260.0, 38.0)),
                                )
                                .clicked()
                            {
                                self.open_webrtc_share(i_am_host);
                            }
                        } else if waiting_local_match {
                            let fname = match &self.playback.media {
                                MediaSource::LocalFile { file_name, .. } => file_name.clone(),
                                _ => String::new(),
                            };
                            ui.label(
                                RichText::new("Yerel Dosya Eşleştirme")
                                    .size(18.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(format!(
                                    "Odada seçilen dosya: {fname}\nBilgisayarındaki aynı video dosyasını seç veya bu pencereye sürükleyip bırak."
                                ))
                                .color(TEXT_MUTED),
                            );
                            ui.add_space(14.0);
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Bilgisayarımdan Dosyayı Seç")
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(ACCENT)
                                    .min_size(egui::vec2(240.0, 38.0)),
                                )
                                .clicked()
                            {
                                self.pick_local_video(false);
                            }
                        } else {
                            ui.label(
                                RichText::new("Sinema Odası Hazır")
                                    .size(20.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(
                                    "Bir MKV/MP4 dosyasını doğrudan bu pencereye sürükleyip bırakabilir veya aşağıdan kaynak seçebilirsin.",
                                )
                                .color(TEXT_MUTED),
                            );
                            ui.add_space(16.0);
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Yerel Eşleştir (0 Ping)")
                                                .strong()
                                                .color(Color32::WHITE),
                                        )
                                        .fill(Color32::from_rgb(32, 140, 96)),
                                    )
                                    .clicked()
                                {
                                    self.pick_local_video(true);
                                }
                                if (self.hosted_server.is_some() || self.room_code.is_none())
                                    && ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Dosya Yayınla (Tek PC)")
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            )
                                            .fill(ACCENT),
                                        )
                                        .clicked()
                                {
                                    self.pick_and_stream_hosted_video();
                                }
                                if ui.button("YouTube / Link").clicked() {
                                    self.drawer_open = true;
                                    self.drawer_tab = DrawerTab::Playlist;
                                }
                            });
                        }

                        if let Some((msg, col)) = &self.status_banner {
                            ui.add_space(12.0);
                            ui.label(RichText::new(msg).color(*col).size(12.5));
                        }
                    });
                });
        });
    }

    fn render_bottom_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let duration = self.mpv_state.duration_secs.max(1.0);
        // Satır 1: Süre çubuğu
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format_time(self.scrub_value))
                    .monospace()
                    .size(12.5)
                    .color(Color32::WHITE),
            );
            let slider_w = (ui.available_width() - 66.0).max(80.0);
            ui.style_mut().spacing.slider_width = slider_w;
            let resp = ui.add(
                egui::Slider::new(&mut self.scrub_value, 0.0..=duration)
                    .show_value(false)
                    .trailing_fill(true),
            );
            if resp.drag_started() {
                self.is_scrubbing = true;
            }
            if resp.drag_stopped() || (resp.clicked() && !resp.dragged()) {
                self.is_scrubbing = false;
                let target = self.scrub_value;
                self.pending_seek_target = Some((target, Instant::now()));
                self.mpv_state.position_secs = target;
                self.playback.position_secs = target;
                self.playback.updated_at_ms = self.estimated_server_now_ms();
                if let Some(media_path) = self.is_viewing_transcode_stream() {
                    self.reload_transcode_at(&media_path, target, !self.playback.is_playing);
                } else {
                    self.mpv.seek_local(target);
                }
                self.emit_sync(self.playback.is_playing, target, self.speed_ui, true);
            }
            ui.label(
                RichText::new(format_time(self.mpv_state.duration_secs))
                    .monospace()
                    .size(12.5)
                    .color(TEXT_MUTED),
            );
        });

        ui.add_space(4.0);

        // Satır 2: Oynatma, OP Atla, Ses, Hız ve Tek-Tık Ses/Altyazı Paneli
        ui.horizontal_wrapped(|ui| {
            let play_label = if self.playback.is_playing {
                "⏸ Duraklat"
            } else {
                "▶ Oynat"
            };
            if ui
                .add(
                    egui::Button::new(RichText::new(play_label).strong().color(Color32::WHITE))
                        .fill(ACCENT),
                )
                .clicked()
            {
                self.toggle_play_pause();
            }

            if ui.button("-10sn").clicked() {
                self.seek_relative(-10.0);
            }
            if ui.button("+10sn").clicked() {
                self.seek_relative(10.0);
            }
            if ui
                .button("OP +85sn")
                .on_hover_text("Anime açılış/kapanış jeneriğini atla")
                .clicked()
            {
                self.seek_relative(85.0);
            }

            if let Some(idx) = self.playlist_index {
                if idx > 0 && ui.button("⏮").on_hover_text("Önceki Bölüm").clicked() {
                    self.play_playlist_index(idx - 1, true);
                }
                if idx + 1 < self.playlist.len()
                    && ui.button("⏭").on_hover_text("Sonraki Bölüm").clicked()
                {
                    self.play_playlist_index(idx + 1, true);
                }
            }

            ui.separator();

            if ui
                .button(if self.volume_ui <= 0.0 { "🔇" } else { "🔊" })
                .on_hover_text("Sessize al (M)")
                .clicked()
            {
                self.toggle_mute();
            }
            ui.style_mut().spacing.slider_width = 88.0;
            if ui
                .add(egui::Slider::new(&mut self.volume_ui, 0.0..=150.0).suffix("%"))
                .changed()
            {
                self.mpv.set_volume(self.volume_ui);
            }

            ui.separator();

            // Aktif hız göstergesi ve hızlı Ses/Altyazı çekmece açıcısı (sıfır ComboBox clipping!)
            if !self.is_fullscreen {
                let sub_btn_lbl = format!("Ses & Altyazı ({:.2}x)", self.speed_ui);
                let active = self.drawer_open && self.drawer_tab == DrawerTab::AudioSub;
                if ui
                    .add(
                        egui::Button::new(RichText::new(sub_btn_lbl).color(Color32::WHITE)).fill(
                            if active { ACCENT_SOFT } else { BG_CARD },
                        ),
                    )
                    .clicked()
                {
                    self.toggle_drawer_tab(DrawerTab::AudioSub);
                }
            }

            if !self.mpv_state.media_title.is_empty() {
                ui.label(
                    RichText::new(&self.mpv_state.media_title)
                        .size(11.5)
                        .color(TEXT_MUTED),
                );
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let fs_lbl = if self.is_fullscreen {
                    "Tam Ekrandan Çık (Esc)"
                } else {
                    "⛶ Tam Ekran"
                };
                if ui.button(fs_lbl).clicked() {
                    self.toggle_fullscreen(ctx);
                }
            });
        });
    }

    fn render_drawer_chat(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new(format!("Odadakiler ({})", self.users.len()))
                .strong()
                .size(13.5)
                .color(Color32::WHITE),
        );
        ui.add_space(4.0);

        egui::Frame::NONE
            .fill(BG_CARD)
            .corner_radius(8.0)
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if self.users.is_empty() {
                    ui.label(RichText::new("Tek kişilik önizleme modu").size(12.0).color(TEXT_MUTED));
                } else {
                    for u in &self.users {
                        ui.horizontal(|ui| {
                            let role = if u.is_host { "★ " } else { "• " };
                            ui.label(
                                RichText::new(format!("{role}{}", u.name)).color(Color32::WHITE),
                            );
                            if u.is_buffering {
                                ui.label(RichText::new("(yükleniyor)").size(11.0).color(WARNING));
                            } else if matches!(self.playback.media, MediaSource::LocalFile { .. }) {
                                let (lbl, col) = if u.local_file_ready {
                                    ("hazır", SUCCESS)
                                } else {
                                    ("dosya bekliyor", WARNING)
                                };
                                ui.label(RichText::new(format!("({lbl})")).size(11.0).color(col));
                            }
                        });
                    }
                }
            });

        ui.add_space(10.0);
        ui.label(RichText::new("Sohbet").strong().size(13.5).color(Color32::WHITE));
        ui.add_space(4.0);

        let input_height = 42.0;
        let scroll_height = (ui.available_height() - input_height - 8.0).max(80.0);

        egui::ScrollArea::vertical()
            .id_salt("drawer_chat_scroll")
            .max_height(scroll_height)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                for msg in &self.chat_messages {
                    if msg.is_system {
                        ui.label(
                            RichText::new(&msg.text)
                                .italics()
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    } else {
                        egui::Frame::NONE
                            .fill(BG_CARD)
                            .corner_radius(8.0)
                            .inner_margin(8.0)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new(&msg.sender_name)
                                        .strong()
                                        .size(12.0)
                                        .color(ACCENT),
                                );
                                ui.label(
                                    RichText::new(&msg.text)
                                        .size(13.0)
                                        .color(Color32::WHITE),
                                );
                            });
                    }
                    ui.add_space(4.0);
                }
            });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.chat_input)
                    .desired_width(ui.available_width() - 68.0)
                    .hint_text("Mesaj yaz..."),
            );
            let enter_pressed = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if enter_pressed || ui.button("Gönder").clicked() {
                let text = self.chat_input.trim().to_string();
                if !text.is_empty() && self.room_code.is_some() {
                    self.net.send(ClientMessage::SendChat { text });
                    self.chat_input.clear();
                }
                if enter_pressed {
                    resp.request_focus();
                }
            }
        });
    }

    /// Issue #4'ün kalbi: Oynatma Hızı, Ses Kanalları, Altyazı Kanalları, Harici Altyazı,
    /// Altyazı Boyutu/Gecikmesi ve Görüntü Renk Ayarları HEPSİ TEK GÜVENİLİR PANELDE!
    fn render_drawer_audio_sub(&mut self, ui: &mut egui::Ui) {
        let mut tuning_changed = false;

        egui::ScrollArea::vertical()
            .id_salt("drawer_audio_sub_scroll")
            .show(ui, |ui| {
                // 1. Oynatma Hızı
                section_title(ui, "Oynatma Hızı");
                ui.horizontal_wrapped(|ui| {
                    for spd in [0.5, 0.75, 1.0, 1.25, 1.5, 2.0] {
                        let sel = (self.speed_ui - spd).abs() < 0.01;
                        if ui
                            .add(pill_button(&format!("{spd:.2}x"), sel))
                            .clicked()
                        {
                            self.speed_ui = spd;
                            self.playback.speed = spd;
                            self.mpv.set_speed_local(spd);
                            self.emit_sync(
                                self.playback.is_playing,
                                self.mpv_state.position_secs,
                                spd,
                                false,
                            );
                        }
                    }
                });

                ui.add_space(12.0);

                // 2. Ses Kanalları
                section_title(ui, "Ses Kanalları");
                let audio_tracks = self.mpv_state.audio_tracks.clone();
                if audio_tracks.is_empty() {
                    ui.label(
                        RichText::new("Video açıldığında ses kanalları burada listelenir.")
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                } else {
                    for tr in &audio_tracks {
                        if ui
                            .add(
                                pill_button(&tr.display_label(), tr.selected)
                                    .min_size(egui::vec2(ui.available_width(), 28.0)),
                            )
                            .clicked()
                        {
                            self.mpv.set_audio_track(tr.id);
                        }
                    }
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Ses Gecikmesi:").size(12.0).color(TEXT_MUTED));
                    if ui.small_button("-50ms").clicked() {
                        self.tuning.audio_delay_secs -= 0.05;
                        tuning_changed = true;
                    }
                    ui.label(
                        RichText::new(format!("{:+.0}ms", self.tuning.audio_delay_secs * 1000.0))
                            .monospace()
                            .size(12.0),
                    );
                    if ui.small_button("+50ms").clicked() {
                        self.tuning.audio_delay_secs += 0.05;
                        tuning_changed = true;
                    }
                    if self.tuning.audio_delay_secs.abs() > 0.001 && ui.small_button("0").clicked()
                    {
                        self.tuning.audio_delay_secs = 0.0;
                        tuning_changed = true;
                    }
                });

                ui.add_space(14.0);

                // 3. Altyazı Kanalları + Harici Paylaşım
                section_title(ui, "Altyazılar (.ass / .srt)");
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("+ Harici Altyazı Yükle & Arkadaşına Gönder")
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(ACCENT)
                        .min_size(egui::vec2(ui.available_width(), 32.0)),
                    )
                    .clicked()
                {
                    self.pick_external_subtitle();
                }
                ui.add_space(6.0);

                let sub_tracks = self.mpv_state.sub_tracks.clone();
                let none_selected = sub_tracks.iter().all(|t| !t.selected);
                if ui
                    .add(
                        pill_button("Altyazı Kapalı", none_selected)
                            .min_size(egui::vec2(ui.available_width(), 26.0)),
                    )
                    .clicked()
                {
                    self.mpv.set_sub_track(0);
                }
                for tr in &sub_tracks {
                    if ui
                        .add(
                            pill_button(&tr.display_label(), tr.selected)
                                .min_size(egui::vec2(ui.available_width(), 26.0)),
                        )
                        .clicked()
                    {
                        self.mpv.set_sub_track(tr.id);
                    }
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Boyut:").size(12.0).color(TEXT_MUTED));
                    if ui
                        .add(egui::Slider::new(&mut self.tuning.sub_scale, 0.5..=2.5).suffix("x"))
                        .changed()
                    {
                        tuning_changed = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Konum:").size(12.0).color(TEXT_MUTED));
                    if ui
                        .add(egui::Slider::new(&mut self.tuning.sub_pos, 10..=100).suffix("%"))
                        .changed()
                    {
                        tuning_changed = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Gecikme:").size(12.0).color(TEXT_MUTED));
                    if ui.small_button("-500").clicked() {
                        self.tuning.sub_delay_secs -= 0.5;
                        tuning_changed = true;
                    }
                    if ui.small_button("-100").clicked() {
                        self.tuning.sub_delay_secs -= 0.1;
                        tuning_changed = true;
                    }
                    ui.label(
                        RichText::new(format!("{:+.0}ms", self.tuning.sub_delay_secs * 1000.0))
                            .monospace()
                            .size(11.5),
                    );
                    if ui.small_button("+100").clicked() {
                        self.tuning.sub_delay_secs += 0.1;
                        tuning_changed = true;
                    }
                    if ui.small_button("+500").clicked() {
                        self.tuning.sub_delay_secs += 0.5;
                        tuning_changed = true;
                    }
                });

                ui.add_space(14.0);

                // 4. Görüntü Renk Ayarları
                section_title(ui, "Görüntü Ayarları");
                for (lbl, val) in [
                    ("Parlaklık:", &mut self.tuning.brightness),
                    ("Kontrast:", &mut self.tuning.contrast),
                    ("Doygunluk:", &mut self.tuning.saturation),
                    ("Gama:", &mut self.tuning.gamma),
                ] {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(lbl).size(12.0).color(TEXT_MUTED));
                        if ui.add(egui::Slider::new(val, -50..=50)).changed() {
                            tuning_changed = true;
                        }
                    });
                }

                ui.add_space(8.0);
                if ui.button("Altyazı & Görüntü Ayarlarını Sıfırla").clicked() {
                    self.tuning = VideoSubTuning::default();
                    tuning_changed = true;
                }
            });

        if tuning_changed {
            self.mpv.apply_tuning(self.tuning.clone());
        }
    }

    fn render_drawer_playlist(&mut self, ui: &mut egui::Ui) {
        section_title(ui, "YouTube / Direkt Video Linki");
        ui.add(
            egui::TextEdit::singleline(&mut self.url_input)
                .desired_width(f32::INFINITY)
                .hint_text("https://www.youtube.com/watch?v=..."),
        );
        ui.horizontal(|ui| {
            if ui
                .add(
                    egui::Button::new(RichText::new("Hemen Aç").strong().color(Color32::WHITE))
                        .fill(ACCENT),
                )
                .clicked()
            {
                let url = self.url_input.trim().to_string();
                if !url.is_empty() {
                    self.playlist.push(QueueItem {
                        title: url.clone(),
                        kind: QueueItemKind::Url(url),
                    });
                    let idx = self.playlist.len() - 1;
                    self.play_playlist_index(idx, false);
                    self.url_input.clear();
                }
            }
            if ui.button("+ Sıraya Ekle").clicked() {
                let url = self.url_input.trim().to_string();
                if !url.is_empty() {
                    self.playlist.push(QueueItem {
                        title: url.clone(),
                        kind: QueueItemKind::Url(url),
                    });
                    self.url_input.clear();
                }
            }
        });

        ui.add_space(12.0);
        section_title(ui, "Anime Bölüm Sırası");
        ui.horizontal_wrapped(|ui| {
            if ui.small_button("+ Yerel Bölümler (0 Ping)").clicked() {
                self.add_files_to_playlist(false);
            }
            let host_ok = self.hosted_server.is_some() || self.room_code.is_none();
            if ui
                .add_enabled(host_ok, egui::Button::new("+ Tek PC Bölümler").small())
                .clicked()
            {
                self.add_files_to_playlist(true);
            }
            if !self.playlist.is_empty() && ui.small_button("Temizle").clicked() {
                self.playlist.clear();
                self.playlist_index = None;
            }
        });
        ui.checkbox(&mut self.auto_next, "Bölüm bitince sonrakine otomatik geç");
        ui.add_space(6.0);

        let mut play_req = None;
        let mut move_up = None;
        let mut move_down = None;
        let mut remove_idx = None;
        let total = self.playlist.len();

        egui::ScrollArea::vertical()
            .id_salt("drawer_playlist_scroll")
            .show(ui, |ui| {
                if self.playlist.is_empty() {
                    ui.label(
                        RichText::new("Liste boş. Bölüm ekleyebilir veya dosyaları pencereye sürükleyebilirsin.")
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                } else {
                    for (idx, item) in self.playlist.iter().enumerate() {
                        let is_cur = self.playlist_index == Some(idx);
                        let (b_lbl, b_col) = item.badge();
                        egui::Frame::NONE
                            .fill(if is_cur { ACCENT_SOFT } else { BG_CARD })
                            .corner_radius(7.0)
                            .stroke(if is_cur {
                                Stroke::new(1.0_f32, ACCENT)
                            } else {
                                Stroke::NONE
                            })
                            .inner_margin(8.0)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new(format!("{:02}. {}", idx + 1, item.title))
                                        .size(12.5)
                                        .color(Color32::WHITE),
                                );
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(b_lbl).size(11.0).color(b_col));
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui.small_button("✕").clicked() {
                                            remove_idx = Some(idx);
                                        }
                                        if idx + 1 < total && ui.small_button("↓").clicked() {
                                            move_down = Some(idx);
                                        }
                                        if idx > 0 && ui.small_button("↑").clicked() {
                                            move_up = Some(idx);
                                        }
                                        if ui.small_button("▶").clicked() {
                                            play_req = Some(idx);
                                        }
                                    });
                                });
                            });
                        ui.add_space(4.0);
                    }
                }
            });

        if let Some(i) = move_up {
            self.playlist.swap(i, i - 1);
            if self.playlist_index == Some(i) {
                self.playlist_index = Some(i - 1);
            } else if self.playlist_index == Some(i - 1) {
                self.playlist_index = Some(i);
            }
        }
        if let Some(i) = move_down {
            self.playlist.swap(i, i + 1);
            if self.playlist_index == Some(i) {
                self.playlist_index = Some(i + 1);
            } else if self.playlist_index == Some(i + 1) {
                self.playlist_index = Some(i);
            }
        }
        if let Some(i) = remove_idx {
            self.playlist.remove(i);
            if self.playlist_index == Some(i) {
                self.playlist_index = None;
            } else if let Some(cur) = self.playlist_index {
                if i < cur {
                    self.playlist_index = Some(cur - 1);
                }
            }
        }
        if let Some(i) = play_req {
            self.play_playlist_index(i, true);
        }
    }

    fn render_drawer_files(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        section_title(ui, "Tam Dosya Gönder / Al (Çift Yönlü)");
        ui.label(
            RichText::new(
                "İnternet yavaşsa videoyu stream etmek yerine arkadaşınla dosyayı tam olarak paylaş; indirdikten sonra 0 ping ile kendi diskinizden izleyin!",
            )
            .size(11.5)
            .color(TEXT_MUTED),
        );
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            let can_send = self.room_code.is_some();
            if ui
                .add_enabled(
                    can_send,
                    egui::Button::new(
                        RichText::new("+ Dosya Gönder (Video / Altyazı)")
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .fill(ACCENT),
                )
                .clicked()
            {
                self.pick_and_send_files(ctx);
            }
            if ui.button("Klasörü Aç").clicked() {
                open_folder_in_explorer(&default_download_dir());
            }
        });

        ui.add_space(10.0);

        let mut play_video_path: Option<PathBuf> = None;
        let mut load_sub_path: Option<PathBuf> = None;
        let mut clear_transfer_idx: Option<usize> = None;
        let mut start_dl: Option<(SharedFileTransfer, PathBuf)> = None;
        let mut remove_shared_id: Option<String> = None;

        egui::ScrollArea::vertical()
            .id_salt("drawer_files_scroll")
            .show(ui, |ui| {
                // 1) Aktif & Tamamlanan Yükleme/İndirmeler
                if !self.active_transfers.is_empty() {
                    section_title(ui, "Aktarımlar");
                    for (idx, tr) in self.active_transfers.iter().enumerate() {
                        let status = tr.current_status();
                        let dir_txt = match tr.direction {
                            TransferDirection::Upload => "↑ Gönderiliyor",
                            TransferDirection::Download => "↓ İndiriliyor",
                        };
                        egui::Frame::NONE
                            .fill(BG_CARD)
                            .corner_radius(8.0)
                            .inner_margin(8.0)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(&tr.file_name)
                                            .strong()
                                            .size(12.5)
                                            .color(Color32::WHITE),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if matches!(status, TransferStatus::Active) {
                                            if ui.small_button("İptal").clicked() {
                                                tr.cancel_now();
                                            }
                                        } else if ui.small_button("✕").clicked() {
                                            clear_transfer_idx = Some(idx);
                                        }
                                    });
                                });

                                let prog = tr.progress();
                                ui.add(
                                    egui::ProgressBar::new(prog)
                                        .desired_height(14.0)
                                        .show_percentage(),
                                );

                                match status {
                                    TransferStatus::Active => {
                                        let done = tr.done();
                                        let spd = tr.speed();
                                        let rem = tr.total_bytes.saturating_sub(done);
                                        ui.label(
                                            RichText::new(format!(
                                                "{dir_txt} • {} / {} • {}/s • Kalan: {}",
                                                format_bytes(done),
                                                format_bytes(tr.total_bytes),
                                                format_bytes(spd),
                                                format_eta(rem, spd)
                                            ))
                                            .size(11.0)
                                            .color(TEXT_MUTED),
                                        );
                                    }
                                    TransferStatus::Completed(saved) => {
                                        ui.label(
                                            RichText::new(format!(
                                                "✓ Tamamlandı ({})",
                                                format_bytes(tr.total_bytes)
                                            ))
                                            .size(11.5)
                                            .color(SUCCESS),
                                        );
                                        if tr.direction == TransferDirection::Download {
                                            ui.horizontal(|ui| {
                                                if is_video_file(&saved)
                                                    && ui
                                                        .add(
                                                            egui::Button::new(
                                                                RichText::new("▶ 0 Ping İzle")
                                                                    .strong()
                                                                    .color(Color32::WHITE),
                                                            )
                                                            .fill(Color32::from_rgb(32, 140, 96)),
                                                        )
                                                        .clicked()
                                                {
                                                    play_video_path = Some(saved.clone());
                                                }
                                                if is_subtitle_file(&saved)
                                                    && ui.small_button("+ Altyazıyı Yükle").clicked()
                                                {
                                                    load_sub_path = Some(saved.clone());
                                                }
                                            });
                                        }
                                    }
                                    TransferStatus::Cancelled => {
                                        ui.label(
                                            RichText::new("İptal edildi (İndir'e basarsan devam eder)")
                                                .size(11.0)
                                                .color(WARNING),
                                        );
                                    }
                                    TransferStatus::Failed(err) => {
                                        ui.label(RichText::new(err).size(11.0).color(DANGER));
                                    }
                                }
                            });
                        ui.add_space(6.0);
                    }
                    ui.add_space(6.0);
                }

                // 2) Odada Paylaşılan Dosyalar
                section_title(ui, "Odadaki Paylaşılan Dosyalar");
                if self.shared_files.is_empty() {
                    ui.label(
                        RichText::new(
                            "Henüz dosya paylaşılmadı. Yukarıdan '+ Dosya Gönder' ile arkadaşına istediğin büyüklükte video gönderebilirsin.",
                        )
                        .size(12.0)
                        .color(TEXT_MUTED),
                    );
                } else {
                    let dl_dir = default_download_dir();
                    for item in &self.shared_files {
                        let default_dest = dl_dir.join(&item.file_name);
                        let existing_len = std::fs::metadata(&default_dest)
                            .map(|m| m.len())
                            .unwrap_or(0);
                        let already_done =
                            item.size_bytes > 0 && existing_len == item.size_bytes;
                        let is_downloading = self.active_transfers.iter().any(|t| {
                            t.id == item.id && matches!(t.current_status(), TransferStatus::Active)
                        });

                        egui::Frame::NONE
                            .fill(BG_CARD)
                            .corner_radius(8.0)
                            .inner_margin(8.0)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new(&item.file_name)
                                        .strong()
                                        .size(12.5)
                                        .color(Color32::WHITE),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "{} • Gönderen: {}",
                                        format_bytes(item.size_bytes),
                                        item.sender_name
                                    ))
                                    .size(11.0)
                                    .color(TEXT_MUTED),
                                );
                                ui.add_space(4.0);
                                ui.horizontal_wrapped(|ui| {
                                    if already_done {
                                        ui.label(
                                            RichText::new("✓ İndirildi").size(11.5).color(SUCCESS),
                                        );
                                        if is_video_file(&default_dest)
                                            && ui
                                                .add(
                                                    egui::Button::new(
                                                        RichText::new("▶ 0 Ping İzle")
                                                            .strong()
                                                            .color(Color32::WHITE),
                                                    )
                                                    .fill(Color32::from_rgb(32, 140, 96)),
                                                )
                                                .clicked()
                                        {
                                            play_video_path = Some(default_dest.clone());
                                        }
                                    } else if !is_downloading {
                                        let dl_lbl = if existing_len > 0
                                            && existing_len < item.size_bytes
                                        {
                                            let pct = ((existing_len as f64
                                                / item.size_bytes as f64)
                                                * 100.0)
                                                as u64;
                                            format!("Devam Et (%{pct})")
                                        } else {
                                            "İndir".to_string()
                                        };
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new(dl_lbl)
                                                        .strong()
                                                        .color(Color32::WHITE),
                                                )
                                                .fill(ACCENT),
                                            )
                                            .clicked()
                                        {
                                            start_dl = Some((item.clone(), default_dest.clone()));
                                        }
                                        if ui.small_button("Farklı Kaydet").clicked() {
                                            if let Some(custom) = rfd::FileDialog::new()
                                                .set_file_name(&item.file_name)
                                                .save_file()
                                            {
                                                start_dl = Some((item.clone(), custom));
                                            }
                                        }
                                    } else {
                                        ui.label(
                                            RichText::new("İndiriliyor...").size(11.5).color(WARNING),
                                        );
                                    }

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui.small_button("✕").on_hover_text("Listeden kaldır").clicked() {
                                            remove_shared_id = Some(item.id.clone());
                                        }
                                    });
                                });
                            });
                        ui.add_space(6.0);
                    }
                }
            });

        if let Some(idx) = clear_transfer_idx {
            self.active_transfers.remove(idx);
        }
        if let Some((item, dest)) = start_dl {
            self.active_transfers.retain(|t| t.id != item.id);
            let tr = start_resumable_download(
                &self.server_url,
                item.id,
                item.file_name,
                &item.download_path,
                item.size_bytes,
                dest,
                ctx.clone(),
            );
            self.active_transfers.insert(0, tr);
        }
        if let Some(id) = remove_shared_id {
            self.net.send(ClientMessage::RemoveSharedFile { transfer_id: id });
        }
        if let Some(p) = play_video_path {
            self.open_downloaded_video_local_sync(p);
        }
        if let Some(p) = load_sub_path {
            self.load_and_share_subtitle(p);
        }
    }

    fn render_drawer_settings(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("drawer_settings_scroll")
            .show(ui, |ui| {
                section_title(ui, "Tek PC Yayın Kalitesi (Jellyfin Transcode)");
                ui.horizontal_wrapped(|ui| {
                    for prof in [
                        StreamProfile::P720_2500k,
                        StreamProfile::P1080_4500k,
                        StreamProfile::P480_1200k,
                        StreamProfile::Original,
                    ] {
                        let enabled = !prof.is_transcode() || self.ffmpeg_available;
                        if ui
                            .add_enabled(
                                enabled,
                                pill_button(prof.label(), self.stream_profile == prof),
                            )
                            .clicked()
                        {
                            self.stream_profile = prof;
                            if let Some(srv) = &self.hosted_server {
                                srv.set_stream_profile(prof);
                            }
                        }
                    }
                });
                let enc_lbl = match self.detected_encoder {
                    Some(enc) => format!("Kodlayıcı: {}", enc.label()),
                    None if self.encoder_probe_rx.is_some() => "GPU kodlayıcı algılanıyor...".into(),
                    None => "ffmpeg.exe yok (sadece Orijinal mod)".into(),
                };
                ui.label(RichText::new(enc_lbl).size(11.5).color(SUCCESS));

                ui.add_space(12.0);
                section_title(ui, "Orijinal Mod Upload Sınırı (16KB Pacing)");
                ui.horizontal_wrapped(|ui| {
                    for (mbps, lbl) in [(4, "4 Mbps"), (8, "8 Mbps"), (15, "15 Mbps"), (0, "Limitsiz")]
                    {
                        if ui
                            .add(pill_button(lbl, self.max_upload_mbps == mbps))
                            .clicked()
                        {
                            self.max_upload_mbps = mbps;
                            if let Some(srv) = &self.hosted_server {
                                srv.set_max_upload_mbps(mbps);
                            }
                        }
                    }
                });

                ui.add_space(12.0);
                section_title(ui, "GPU Video Hızlandırma");
                ui.horizontal_wrapped(|ui| {
                    for (val, lbl) in [
                        ("auto-safe", "Otomatik"),
                        ("d3d11va", "D3D11 GPU"),
                        ("no", "CPU"),
                    ] {
                        if ui
                            .add(pill_button(lbl, self.hwdec_mode == val))
                            .clicked()
                        {
                            self.hwdec_mode = val.to_string();
                        }
                    }
                });

                ui.add_space(12.0);
                section_title(ui, "Bildirimler & Oynatma");
                ui.checkbox(
                    &mut self.osd_chat_enabled,
                    "Tam ekranda gelen sohbeti videoda (OSD) göster",
                );
                ui.checkbox(&mut self.auto_next, "Bölüm bitince otomatik geç");

                ui.add_space(12.0);
                section_title(ui, "Klavye Kısayolları");
                for (k, d) in [
                    ("Space", "Oynat / Duraklat"),
                    ("← / →", "5sn geri / ileri sar"),
                    ("F / Çift Tık", "Tam Ekran"),
                    ("M / C", "Sessize al / Sohbet paneli"),
                    ("N / P", "Sonraki / Önceki bölüm"),
                ] {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(k).monospace().strong().size(12.0).color(ACCENT));
                        ui.label(RichText::new(d).size(12.0).color(TEXT_MUTED));
                    });
                }

                ui.add_space(12.0);
                self.render_tool_status_strip(ui, ui.available_width());
            });
    }

    fn render_tool_status_strip(&self, ui: &mut egui::Ui, max_w: f32) {
        egui::Frame::NONE
            .fill(BG_CARD)
            .corner_radius(8.0)
            .inner_margin(10.0)
            .show(ui, |ui| {
                ui.set_max_width(max_w);
                ui.horizontal_wrapped(|ui| {
                    status_pill(ui, "mpv.exe", self.mpv.mpv_available);
                    status_pill(ui, "yt-dlp", self.mpv.ytdlp_available);
                    status_pill(ui, "FFmpeg Transcode", self.ffmpeg_available);
                    status_pill(ui, "WebRTC UDP", self.local_share_ui.is_some());
                });
            });
    }
}

impl eframe::App for IzlemeApp {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        if !self.invite_or_ip_input.trim().is_empty() {
            storage.set_string(KEY_SERVER_URL, self.invite_or_ip_input.clone());
        }
        storage.set_string(KEY_USERNAME, self.username.clone());
        storage.set_string(KEY_HOST_PORT, self.host_port_input.clone());
        storage.set_string(KEY_HWDEC, self.hwdec_mode.clone());
        storage.set_string(KEY_UPLOAD_MBPS, self.max_upload_mbps.to_string());
        storage.set_string(KEY_STREAM_PROFILE, self.stream_profile.as_id().to_string());
        storage.set_string(
            KEY_OSD_CHAT,
            if self.osd_chat_enabled { "true" } else { "false" }.to_string(),
        );
        storage.set_string(
            KEY_AUTO_NEXT,
            if self.auto_next { "true" } else { "false" }.to_string(),
        );
        if let Ok(json) = serde_json::to_string(&self.recent_connections) {
            storage.set_string(KEY_RECENT_CONNS, json);
        }
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        // İlk karede ana pencere içine native Win32 child video barındırıcısını oluştur
        self.video_host.ensure_created(frame);

        // Tam ekranda gömülü mpv yüzeyi üzerindeki fare hareketini de algıla
        if let Some(cur) = global_cursor_pos() {
            if self.last_cursor_pos != Some(cur) {
                self.last_cursor_pos = Some(cur);
                self.last_mouse_activity = Instant::now();
            }
        }
        if ctx.input(|i| i.pointer.any_down() || i.raw_scroll_delta.length_sq() > 0.1) {
            self.last_mouse_activity = Instant::now();
        }

        self.poll_background_probes();
        self.process_network_events();
        self.process_mpv_events(ctx);
        self.poll_drift_and_eof();
        self.handle_shortcuts(ctx);

        let dragging = self.handle_drag_and_drop(ctx);

        match self.screen {
            AppScreen::Lobby => self.render_lobby(ctx),
            AppScreen::Cinema => self.render_cinema(ctx, dragging),
        }

        if self.screen == AppScreen::Cinema {
            let interval = if self.is_fullscreen { 150 } else { 350 };
            ctx.request_repaint_after(Duration::from_millis(interval));
        }
    }
}

fn section_title(ui: &mut egui::Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .strong()
            .size(13.0)
            .color(Color32::WHITE),
    );
    ui.add_space(4.0);
}

fn pill_button(label: &str, selected: bool) -> egui::Button<'static> {
    egui::Button::new(
        RichText::new(label.to_string())
            .size(12.0)
            .color(if selected { Color32::WHITE } else { TEXT_MUTED }),
    )
    .fill(if selected { ACCENT_SOFT } else { BG_CARD })
    .stroke(if selected {
        Stroke::new(1.0_f32, ACCENT)
    } else {
        Stroke::new(1.0_f32, BORDER)
    })
}

fn status_pill(ui: &mut egui::Ui, label: &str, ok: bool) {
    let (bg, fg, icon) = if ok {
        (Color32::from_rgb(20, 64, 46), SUCCESS, "✓")
    } else {
        (Color32::from_rgb(68, 34, 38), DANGER, "✕")
    };
    egui::Frame::NONE
        .fill(bg)
        .corner_radius(6.0)
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.label(RichText::new(format!("{icon} {label}")).size(11.5).color(fg));
        });
}

fn format_time(secs: f64) -> String {
    let total = secs.max(0.0) as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{b:02X}");
            }
        }
    }
    out
}

fn is_video_file(path: &std::path::Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("mkv" | "mp4" | "webm" | "avi" | "mov" | "m4v" | "ts" | "flv")
    )
}

fn is_subtitle_file(path: &std::path::Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("ass" | "ssa" | "srt" | "vtt" | "sub")
    )
}

fn open_folder_in_explorer(dir: &std::path::Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer.exe").arg(dir).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
    }
}

fn open_in_default_browser(url: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}
