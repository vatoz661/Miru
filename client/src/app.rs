use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, Key, Layout, RichText, Stroke};
use izleme_server::{EmbeddedServer, LocalSharePageServer};
use izleme_shared::{
    now_unix_ms, ChatMessage, ClientMessage, MediaSource, PlaybackState, RoomUser, ServerMessage,
    SharedSubtitle,
};
use serde::{Deserialize, Serialize};

use crate::lan::{detect_local_ips, parse_invite, DetectedIp};
use crate::mpv_ipc::{MpvController, MpvEvent, MpvSnapshot, VideoSubTuning};
use crate::net::{to_http_base_url, to_ws_url, NetClient, NetEvent};
use crate::theme::{
    self, ACCENT, ACCENT_SOFT, BG_CARD, BG_MAIN, BG_PANEL, BG_RAIL, BORDER, DANGER, SUCCESS,
    TEXT_MUTED, WARNING,
};

const KEY_SERVER_URL: &str = "izleme_server_url";
const KEY_USERNAME: &str = "izleme_username";
const KEY_HOST_PORT: &str = "izleme_host_port";
const KEY_RECENT_CONNS: &str = "izleme_recent_connections";
const KEY_HWDEC: &str = "izleme_hwdec";
const KEY_AUTO_NEXT: &str = "izleme_auto_next";
const KEY_UPLOAD_MBPS: &str = "izleme_upload_mbps";
const KEY_OSD_CHAT: &str = "izleme_osd_chat";

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavPage {
    Home,
    Room,
    Playlist,
    SubVideo,
    Settings,
    Shortcuts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HomeCardTab {
    Host,
    Join,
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
            QueueItemKind::HostStream(_) => ("Tek PC Yayın", ACCENT),
            QueueItemKind::LocalSync(_) => ("Yerel Eşleştir (0 Ping)", SUCCESS),
            QueueItemKind::Url(_) => ("YouTube / Link", Color32::from_rgb(56, 165, 245)),
        }
    }
}

pub struct IzlemeApp {
    active_page: NavPage,
    home_tab: HomeCardTab,
    nav_collapsed: bool,

    // Kalıcı kullanıcı ayarları
    server_url: String,
    host_port_input: String,
    username: String,
    invite_or_ip_input: String,
    room_code_input: String,
    room_password_input: String,
    hwdec_mode: String,
    max_upload_mbps: u64,
    osd_chat_enabled: bool,
    recent_connections: Vec<RecentConnection>,

    // Radmin VPN / Yerel Ağ & sunucular
    detected_ips: Vec<DetectedIp>,
    selected_ip_idx: usize,
    hosted_server: Option<EmbeddedServer>,
    local_share_ui: Option<LocalSharePageServer>,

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

    // Gerçek mpv.exe IPC kontrolcüsü (0 OpenGL bug'ı!)
    mpv: MpvController,
    mpv_state: MpvSnapshot,
    tuning: VideoSubTuning,
    loaded_local_path: Option<PathBuf>,
    loaded_media_key: String,
    last_drift_check: Instant,
    speed_nudged: bool,
    last_buffering_reported: bool,
    eof_handled_for_key: String,
    last_sub_version: u64,
    pending_self_sub_name: Option<String>,

    // Çalma listesi
    playlist: Vec<QueueItem>,
    playlist_index: Option<usize>,
    auto_next: bool,
    playlist_url_input: String,

    // UI kontrol durumları
    show_chat: bool,
    show_url_modal: bool,
    url_input: String,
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

        let net = NetClient::spawn(cc.egui_ctx.clone());
        let mpv = MpvController::spawn(cc.egui_ctx.clone());
        let local_share_ui = LocalSharePageServer::start().ok();
        let detected_ips = detect_local_ips();

        Self {
            active_page: NavPage::Home,
            home_tab: HomeCardTab::Host,
            nav_collapsed: false,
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
            osd_chat_enabled,
            recent_connections,
            detected_ips,
            selected_ip_idx: 0,
            hosted_server: None,
            local_share_ui,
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
            mpv,
            mpv_state: MpvSnapshot::default(),
            tuning: VideoSubTuning::default(),
            loaded_local_path: None,
            loaded_media_key: String::new(),
            last_drift_check: Instant::now(),
            speed_nudged: false,
            last_buffering_reported: false,
            eof_handled_for_key: String::new(),
            last_sub_version: 0,
            pending_self_sub_name: None,
            playlist: Vec::new(),
            playlist_index: None,
            auto_next,
            playlist_url_input: String::new(),
            show_chat: true,
            show_url_modal: false,
            url_input: String::new(),
            is_scrubbing: false,
            scrub_value: 0.0,
            volume_ui: 100.0,
            volume_before_mute: 100.0,
            speed_ui: 1.0,
        }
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
                self.detected_ips = detect_local_ips();
                if self.selected_ip_idx >= self.detected_ips.len() {
                    self.selected_ip_idx = 0;
                }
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

    fn leave_current_room(&mut self) {
        if let Some(srv) = &self.hosted_server {
            srv.set_hosted_file(None);
        }
        self.net.send(ClientMessage::LeaveRoom);
        self.net.disconnect();
        self.room_code = None;
        self.my_user_id = None;
        self.users.clear();
        self.hosted_server = None;
        self.mpv.stop();
        self.loaded_media_key.clear();
        self.loaded_local_path = None;
        self.eof_handled_for_key.clear();
        self.last_sub_version = 0;
        self.pending_self_sub_name = None;
        self.last_applied_seq = 0;
        self.active_page = NavPage::Home;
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

        // Her zaman yerel 127.0.0.1 üzerinden aç -> Chrome/Edge Secure Context (sistem sesi + 60fps GPU!)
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
                "WebRTC (UDP + Sistem Sesi) paylaşım penceresi tarayıcıda açıldı!".into()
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
                    self.loaded_media_key.clear();
                    self.last_sub_version = 0;
                    self.last_applied_seq = 0;
                    self.status_banner = Some((reason, DANGER));
                    self.active_page = NavPage::Home;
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

    fn process_mpv_events(&mut self) {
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
                } => {
                    // Kullanıcı doğrudan mpv.exe penceresinde Space/ok/seek yaptı -> odaya senkronize et!
                    if !matches!(
                        self.playback.media,
                        MediaSource::None | MediaSource::WebRtcShare { .. }
                    ) {
                        self.playback.is_playing = is_playing;
                        self.playback.position_secs = position_secs;
                        self.playback.speed = speed;
                        self.playback.updated_at_ms = self.estimated_server_now_ms();
                        self.speed_ui = speed;
                        self.speed_nudged = false;
                        self.emit_sync(is_playing, position_secs, speed);
                    }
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
                self.clock_offset_ms = server_time_ms as i64 - now_unix_ms() as i64;
                self.status_banner = None;
                self.last_sub_version = 0;
                self.last_applied_seq = 0;
                self.active_page = NavPage::Room;
                self.apply_remote_playback(snapshot.playback, None, true);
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
            } => {
                let _ = server_time_ms;
                // Kendi gönderdiğimiz aksiyon (SetMedia hariç) veya eski seq paketi ise yoksay
                let media_changed = self.playback.media != playback.media;
                if playback.seq > 0 && playback.seq < self.last_applied_seq {
                    return;
                }
                if !media_changed && self.my_user_id.as_deref() == Some(actor_id.as_str()) {
                    return;
                }
                self.last_applied_seq = playback.seq;

                let action_text = if media_changed {
                    format!("{actor_name} medyayı değiştirdi")
                } else if playback.is_playing {
                    format!("{actor_name} oynattı ({})", format_time(playback.position_secs))
                } else {
                    format!(
                        "{actor_name} duraklattı ({})",
                        format_time(playback.position_secs)
                    )
                };
                if self.osd_chat_enabled && self.mpv_state.running {
                    self.mpv.show_osd(&action_text, 2500);
                }
                self.status_banner = Some((action_text, TEXT_MUTED));
                self.apply_remote_playback(playback, Some(&actor_id), false);
            }
            ServerMessage::ChatBroadcast { message } => {
                // Tam ekran mpv.exe izlerken gelen sohbet mesajlarını native OSD'de göster!
                if self.osd_chat_enabled
                    && self.mpv_state.running
                    && !message.is_system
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
    ) {
        let media_changed = force_load || self.playback.media != new_state.media;
        self.playback = new_state.clone();
        self.speed_ui = new_state.speed;
        self.speed_nudged = false;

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
                        self.mpv.load_media(url, !new_state.is_playing, &self.hwdec_mode);
                        self.loaded_media_key = url.clone();
                        self.loaded_local_path = None;
                    }
                }
                MediaSource::HostStream {
                    file_name,
                    media_path,
                } => {
                    if self.hosted_server.is_none() {
                        let stream_url =
                            format!("{}{}", to_http_base_url(&self.server_url), media_path);
                        let key = format!("host_stream:{file_name}:{stream_url}");
                        if self.loaded_media_key != key {
                            self.mpv
                                .load_media(&stream_url, !new_state.is_playing, &self.hwdec_mode);
                            self.loaded_media_key = key;
                            self.loaded_local_path = None;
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
                            "Arkadaşın sesli WebRTC ekran yayını başlattı — 'Canlı Yayını İzle' butonuna tıkla!"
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
        // Kendi SetMedia çağrımız geri döndüyse fazladan seek gönderme
        if media_changed && actor_id.is_some() && actor_id == self.my_user_id.as_deref() {
            return;
        }

        let target_pos = new_state.estimated_position(self.estimated_server_now_ms());
        let diff = (self.mpv_state.position_secs - target_pos).abs();
        let seek_to = if diff > 0.75 || media_changed {
            Some(target_pos)
        } else {
            None
        };
        self.mpv
            .apply_remote_sync(new_state.is_playing, seek_to, new_state.speed);
    }

    fn poll_drift_and_eof(&mut self) {
        // Bölüm bittiğinde otomatik sıradaki bölüme geç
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

            // Akıllı Yumuşak Kayma (Soft Drift) Telafisi:
            // 0.45s - 1.8s arası -> sert seek ATMAZ, %4 hız dokunuşuyla sessizce eşitler!
            // > 1.8s -> tek temiz seek atar.
            let is_syncable = matches!(
                self.playback.media,
                MediaSource::Url { .. }
                    | MediaSource::LocalFile { .. }
                    | MediaSource::HostStream { .. }
            );
            let local_ok = !matches!(self.playback.media, MediaSource::LocalFile { .. })
                || self.loaded_local_path.is_some();

            if is_syncable
                && local_ok
                && self.mpv_state.running
                && self.playback.is_playing
                && !self.is_scrubbing
                && !self.mpv_state.buffering
                && !self.mpv_state.eof_reached
                && self.last_drift_check.elapsed() >= Duration::from_secs(2)
            {
                self.last_drift_check = Instant::now();
                let expected = self.playback.estimated_position(self.estimated_server_now_ms());
                let delta = expected - self.mpv_state.position_secs; // pozitif = gerideyiz
                let abs_delta = delta.abs();

                if abs_delta > 1.8 {
                    self.speed_nudged = false;
                    self.mpv
                        .apply_remote_sync(true, Some(expected), self.playback.speed);
                } else if abs_delta > 0.45 {
                    let nudge = if delta > 0.0 { 1.04 } else { 0.96 };
                    self.speed_nudged = true;
                    self.mpv.set_speed_silent(self.playback.speed * nudge);
                } else if self.speed_nudged {
                    self.speed_nudged = false;
                    self.mpv.set_speed_silent(self.playback.speed);
                }
            }
        }
    }

    fn emit_sync(&self, is_playing: bool, position_secs: f64, speed: f64) {
        if self.room_code.is_some() {
            self.net.send(ClientMessage::SyncAction {
                is_playing,
                position_secs: position_secs.max(0.0),
                speed,
            });
        }
    }

    fn play_playlist_index(&mut self, index: usize, auto_start: bool) {
        let Some(item) = self.playlist.get(index).cloned() else {
            return;
        };
        self.playlist_index = Some(index);
        self.eof_handled_for_key.clear();

        match item.kind {
            QueueItemKind::HostStream(path) => {
                if let Some(srv) = &self.hosted_server {
                    srv.set_hosted_file(Some(path.clone()));
                }
                let path_str = path.to_string_lossy().to_string();
                self.mpv.load_media(&path_str, !auto_start, &self.hwdec_mode);
                self.mpv.apply_tuning(self.tuning.clone());
                self.loaded_media_key = format!("host_local:{path_str}");
                self.loaded_local_path = Some(path);

                if self.room_code.is_some() {
                    if self.hosted_server.is_some() {
                        self.net.send(ClientMessage::SetMedia {
                            media: MediaSource::HostStream {
                                file_name: item.title.clone(),
                                media_path: "/media/current".into(),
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
                        self.emit_sync(true, 0.0, self.speed_ui);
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
                self.mpv.load_media(&path_str, !auto_start, &self.hwdec_mode);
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
                        self.emit_sync(true, 0.0, self.speed_ui);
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
                        self.emit_sync(true, 0.0, self.speed_ui);
                    }
                } else {
                    self.mpv.load_media(&url, !auto_start, &self.hwdec_mode);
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

        self.status_banner = Some((format!("mpv.exe'de açıldı: {}", item.title), SUCCESS));
        self.active_page = NavPage::Room;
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
            let path_str = path.to_string_lossy().to_string();
            self.mpv
                .load_media(&path_str, !self.playback.is_playing, &self.hwdec_mode);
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
                        format!("Altyazı sadece yerel yüklendi (dosya boyutu sınırı): {file_name}"),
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

    fn handle_drag_and_drop(&mut self, ctx: &egui::Context) {
        let (is_hovering, dropped) =
            ctx.input(|i| (!i.raw.hovered_files.is_empty(), i.raw.dropped_files.clone()));

        if is_hovering {
            let screen = ctx.screen_rect();
            egui::Area::new(egui::Id::new("drag_drop_overlay"))
                .order(egui::Order::Foreground)
                .fixed_pos(screen.min)
                .interactable(false)
                .show(ctx, |ui| {
                    let painter = ui.painter();
                    painter.rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(11, 13, 24, 210));
                    painter.rect_stroke(
                        screen.shrink(18.0),
                        16.0,
                        Stroke::new(3.0_f32, ACCENT),
                        egui::StrokeKind::Inside,
                    );
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(screen), |ui| {
                        ui.centered_and_justified(|ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(screen.height() * 0.36);
                                ui.label(
                                    RichText::new("Dosyayı Buraya Bırak")
                                        .size(26.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new(
                                        "Video (.mkv / .mp4) → mpv.exe'de Aç / Çalma Listesine Ekle  •  Altyazı (.ass / .srt) → Yükle & Arkadaşına Gönder",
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
            return;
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
                let path = video_files.remove(0);
                let path_str = path.to_string_lossy().to_string();
                self.mpv
                    .load_media(&path_str, !self.playback.is_playing, &self.hwdec_mode);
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
                self.active_page = NavPage::Room;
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
        self.speed_nudged = false;
        self.mpv.set_paused_local(!next_playing);
        self.emit_sync(next_playing, pos, self.speed_ui);
    }

    fn seek_relative(&mut self, delta_secs: f64) {
        if matches!(
            self.playback.media,
            MediaSource::None | MediaSource::WebRtcShare { .. }
        ) {
            return;
        }
        let target = (self.mpv_state.position_secs + delta_secs).max(0.0);
        self.playback.position_secs = target;
        self.playback.updated_at_ms = self.estimated_server_now_ms();
        self.speed_nudged = false;
        self.mpv.seek_local(target);
        self.emit_sync(self.playback.is_playing, target, self.speed_ui);
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() {
            return;
        }
        if ctx.input(|i| i.key_pressed(Key::Space)) && self.active_page == NavPage::Room {
            self.toggle_play_pause();
        }
        if ctx.input(|i| i.key_pressed(Key::ArrowRight)) && self.active_page == NavPage::Room {
            self.seek_relative(5.0);
        }
        if ctx.input(|i| i.key_pressed(Key::ArrowLeft)) && self.active_page == NavPage::Room {
            self.seek_relative(-5.0);
        }
        if ctx.input(|i| i.key_pressed(Key::M)) && self.active_page == NavPage::Room {
            self.toggle_mute();
        }
        if ctx.input(|i| i.key_pressed(Key::C)) && self.active_page == NavPage::Room {
            self.show_chat = !self.show_chat;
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

    fn render_sidebar_nav(&mut self, ctx: &egui::Context) {
        let width = if self.nav_collapsed { 62.0 } else { 205.0 };
        egui::SidePanel::left("left_nav_rail")
            .resizable(false)
            .exact_width(width)
            .frame(
                egui::Frame::NONE
                    .fill(BG_RAIL)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .inner_margin(egui::Margin::symmetric(10, 14)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if !self.nav_collapsed {
                        ui.label(
                            RichText::new("IZLEME")
                                .size(20.0)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("◀").on_hover_text("Menüyü daralt").clicked() {
                                self.nav_collapsed = true;
                            }
                        });
                    } else if ui.button("▶").on_hover_text("Menüyü genişlet").clicked() {
                        self.nav_collapsed = false;
                    }
                });

                if !self.nav_collapsed {
                    ui.label(
                        RichText::new("V2 • mpv IPC + WebRTC UDP")
                            .size(11.0)
                            .color(SUCCESS),
                    );
                }

                ui.add_space(16.0);

                let nav_items: &[(NavPage, &str, &str)] = &[
                    (NavPage::Home, "⌂", "Ana Sayfa"),
                    (NavPage::Room, "▶", "İzleme Odası"),
                    (NavPage::Playlist, "☰", "Çalma Listesi"),
                    (NavPage::SubVideo, "✦", "Altyazı & Görüntü"),
                    (NavPage::Settings, "⚙", "Ayarlar"),
                    (NavPage::Shortcuts, "⌨", "Kısayollar"),
                ];

                for (page, icon, label) in nav_items {
                    let selected = self.active_page == *page;
                    let text = if self.nav_collapsed {
                        icon.to_string()
                    } else if *page == NavPage::Playlist && !self.playlist.is_empty() {
                        format!("{icon}  {label} ({})", self.playlist.len())
                    } else {
                        format!("{icon}  {label}")
                    };

                    let btn = egui::Button::new(
                        RichText::new(text)
                            .size(13.5)
                            .color(if selected { Color32::WHITE } else { TEXT_MUTED }),
                    )
                    .fill(if selected { ACCENT_SOFT } else { Color32::TRANSPARENT })
                    .stroke(if selected {
                        Stroke::new(1.0_f32, ACCENT)
                    } else {
                        Stroke::NONE
                    })
                    .min_size(egui::vec2(ui.available_width(), 38.0));

                    let resp = ui.add(btn);
                    if self.nav_collapsed {
                        resp.clone().on_hover_text(*label);
                    }
                    if resp.clicked() {
                        self.active_page = *page;
                    }
                    ui.add_space(4.0);
                }

                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    if !self.nav_collapsed {
                        egui::Frame::NONE
                            .fill(BG_CARD)
                            .corner_radius(8.0)
                            .stroke(Stroke::new(1.0_f32, BORDER))
                            .inner_margin(10.0)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                if let Some(code) = &self.room_code {
                                    let role = if self.hosted_server.is_some() {
                                        "Ev Sahibi"
                                    } else {
                                        "Bağlı"
                                    };
                                    ui.label(
                                        RichText::new(format!("● {role} • {code}"))
                                            .strong()
                                            .size(12.0)
                                            .color(SUCCESS),
                                    );
                                    if let Some(rtt) = self.rtt_ms {
                                        ui.label(
                                            RichText::new(format!(
                                                "{} kişi • {rtt} ms",
                                                self.users.len()
                                            ))
                                            .size(11.0)
                                            .color(TEXT_MUTED),
                                        );
                                    }
                                } else {
                                    ui.label(
                                        RichText::new("○ Oda Aktif Değil")
                                            .size(12.0)
                                            .color(TEXT_MUTED),
                                    );
                                }
                                let mpv_txt = if self.mpv_state.running {
                                    "mpv.exe: Açık"
                                } else {
                                    "mpv.exe: Hazır"
                                };
                                ui.label(
                                    RichText::new(mpv_txt)
                                        .size(11.0)
                                        .color(if self.mpv_state.running {
                                            SUCCESS
                                        } else {
                                            TEXT_MUTED
                                        }),
                                );
                            });
                    }
                });
            });
    }

    fn render_home_page(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG_MAIN).inner_margin(28.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.label(
                        RichText::new("Birlikte İzlemeye Başla (V2 Hibrit)")
                            .size(25.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.label(
                        RichText::new(
                            "Gerçek mpv.exe (0 video bug'ı) + WebRTC UDP sesli ekran paylaşımı + Radmin VPN",
                        )
                        .size(13.5)
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(18.0);

                    egui::Frame::NONE
                        .fill(BG_PANEL)
                        .corner_radius(12.0)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .inner_margin(22.0)
                        .show(ui, |ui| {
                            ui.set_max_width(720.0);

                            ui.horizontal(|ui| {
                                let host_btn = egui::Button::new(
                                    RichText::new("Oda Kur (Ev Sahibi)")
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(if self.home_tab == HomeCardTab::Host {
                                    ACCENT
                                } else {
                                    BG_CARD
                                })
                                .min_size(egui::vec2(190.0, 36.0));
                                if ui.add(host_btn).clicked() {
                                    self.home_tab = HomeCardTab::Host;
                                }

                                let join_btn = egui::Button::new(
                                    RichText::new("Arkadaşına Bağlan")
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(if self.home_tab == HomeCardTab::Join {
                                    ACCENT
                                } else {
                                    BG_CARD
                                })
                                .min_size(egui::vec2(190.0, 36.0));
                                if ui.add(join_btn).clicked() {
                                    self.home_tab = HomeCardTab::Join;
                                }

                                if self.room_code.is_some() {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new("Aktif Odaya Dön →")
                                                        .strong()
                                                        .color(Color32::WHITE),
                                                )
                                                .fill(SUCCESS),
                                            )
                                            .clicked()
                                        {
                                            self.active_page = NavPage::Room;
                                        }
                                    });
                                }
                            });

                            ui.add_space(16.0);
                            ui.label(RichText::new("Kullanıcı Adın").color(TEXT_MUTED).size(12.0));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.username)
                                    .desired_width(320.0)
                                    .hint_text("Örn: İzleyici"),
                            );
                            ui.add_space(12.0);

                            let busy = self.conn_state == ConnectionState::Connecting;

                            match self.home_tab {
                                HomeCardTab::Host => {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Algılanan Radmin VPN / Ağ IP Adresleri")
                                                .color(TEXT_MUTED)
                                                .size(12.0),
                                        );
                                        if ui.small_button("Yenile").clicked() {
                                            self.detected_ips = detect_local_ips();
                                            if self.selected_ip_idx >= self.detected_ips.len() {
                                                self.selected_ip_idx = 0;
                                            }
                                        }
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
                                                    let lbl = format!("{}  —  {}", item.ip, item.label);
                                                    let text = if is_radmin {
                                                        RichText::new(lbl).strong().color(SUCCESS)
                                                    } else {
                                                        RichText::new(lbl).color(Color32::WHITE)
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
                                                RichText::new("Port").color(TEXT_MUTED).size(12.0),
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
                                                .desired_width(260.0)
                                                .hint_text("Boş bırakılabilir"),
                                            );
                                        });
                                    });

                                    ui.add_space(16.0);
                                    let btn = egui::Button::new(
                                        RichText::new("Odayı Başlat (Bu Bilgisayar Sunucu Olur)")
                                            .size(14.5)
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(ACCENT)
                                    .min_size(egui::vec2(340.0, 42.0));

                                    if ui.add_enabled(!busy, btn).clicked() {
                                        self.start_host_room();
                                    }
                                }
                                HomeCardTab::Join => {
                                    ui.label(
                                        RichText::new(
                                            "Arkadaşının Davet Kodu veya Radmin VPN IP Adresi",
                                        )
                                        .color(TEXT_MUTED)
                                        .size(12.0),
                                    );
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.invite_or_ip_input)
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
                                                .desired_width(180.0)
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
                                                .desired_width(220.0)
                                                .hint_text("Boş bırakılabilir"),
                                            );
                                        });
                                    });

                                    ui.add_space(16.0);
                                    let btn = egui::Button::new(
                                        RichText::new("Radmin / LAN Üzerinden Odaya Katıl")
                                            .size(14.5)
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(Color32::from_rgb(46, 134, 222))
                                    .min_size(egui::vec2(340.0, 42.0));

                                    if ui
                                        .add_enabled(
                                            !busy && !self.invite_or_ip_input.trim().is_empty(),
                                            btn,
                                        )
                                        .clicked()
                                    {
                                        self.join_friend_room();
                                    }
                                }
                            }

                            if let Some((text, color)) = &self.status_banner {
                                ui.add_space(12.0);
                                ui.label(RichText::new(text).color(*color).size(13.0));
                            }
                        });

                    ui.add_space(18.0);
                    egui::Frame::NONE
                        .fill(BG_PANEL)
                        .corner_radius(12.0)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .inner_margin(20.0)
                        .show(ui, |ui| {
                            ui.set_max_width(720.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Son Bağlanılan Radmin IP Geçmişi")
                                        .strong()
                                        .size(15.0)
                                        .color(Color32::WHITE),
                                );
                                if !self.recent_connections.is_empty() {
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui.small_button("Geçmişi Temizle").clicked() {
                                            self.recent_connections.clear();
                                        }
                                    });
                                }
                            });
                            ui.add_space(8.0);

                            if self.recent_connections.is_empty() {
                                ui.label(
                                    RichText::new(
                                        "Henüz kayıtlı bir bağlantı yok. Arkadaşına bağlandığında burada otomatik saklanır.",
                                    )
                                    .size(12.5)
                                    .color(TEXT_MUTED),
                                );
                            } else {
                                let mut connect_invite: Option<String> = None;
                                let mut remove_idx: Option<usize> = None;

                                for (idx, rec) in self.recent_connections.iter().enumerate() {
                                    egui::Frame::NONE
                                        .fill(BG_CARD)
                                        .corner_radius(8.0)
                                        .inner_margin(10.0)
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(&rec.invite)
                                                        .strong()
                                                        .color(Color32::WHITE),
                                                );
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        if ui.small_button("Sil").clicked() {
                                                            remove_idx = Some(idx);
                                                        }
                                                        if ui
                                                            .add(
                                                                egui::Button::new(
                                                                    RichText::new("Bağlan")
                                                                        .color(Color32::WHITE),
                                                                )
                                                                .fill(ACCENT),
                                                            )
                                                            .clicked()
                                                        {
                                                            connect_invite =
                                                                Some(rec.invite.clone());
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                    ui.add_space(4.0);
                                }

                                if let Some(idx) = remove_idx {
                                    self.recent_connections.remove(idx);
                                }
                                if let Some(inv) = connect_invite {
                                    self.invite_or_ip_input = inv;
                                    self.home_tab = HomeCardTab::Join;
                                    self.join_friend_room();
                                }
                            }
                        });

                    ui.add_space(18.0);
                    self.render_tool_status_strip(ui, 720.0);
                });
            });
    }

    fn render_room_page(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("room_top_bar")
            .frame(
                egui::Frame::NONE
                    .fill(BG_PANEL)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .inner_margin(10.0),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if let Some(invite) = self.current_invite_string() {
                        if self.hosted_server.is_some() {
                            ui.label(
                                RichText::new("EV SAHİBİ:").strong().color(SUCCESS).size(12.0),
                            );
                        } else {
                            ui.label(RichText::new("ODA:").color(TEXT_MUTED).size(12.0));
                        }
                        ui.label(
                            RichText::new(&invite)
                                .strong()
                                .size(13.0)
                                .color(Color32::WHITE),
                        );
                        if ui.button("Daveti Kopyala").clicked() {
                            ctx.copy_text(invite);
                            self.status_banner = Some((
                                "Radmin davet adresi kopyalandı! Arkadaşına yapıştırıp gönderebilirsin.".into(),
                                SUCCESS,
                            ));
                        }
                        if let Some(rtt) = self.rtt_ms {
                            ui.label(
                                RichText::new(format!("• {rtt} ms"))
                                    .size(12.0)
                                    .color(if rtt < 80 { SUCCESS } else { WARNING }),
                            );
                        }
                    } else {
                        ui.label(
                            RichText::new("Çevrimdışı Önizleme")
                                .strong()
                                .color(WARNING)
                                .size(12.5),
                        );
                        if ui.button("Oda Kur / Bağlan").clicked() {
                            self.active_page = NavPage::Home;
                        }
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if self.room_code.is_some()
                            && ui
                                .add(
                                    egui::Button::new(RichText::new("Ayrıl").color(Color32::WHITE))
                                        .fill(Color32::from_rgb(90, 35, 45)),
                                )
                                .clicked()
                        {
                            self.leave_current_room();
                        }
                        if self.room_code.is_some() {
                            let chat_label = if self.show_chat {
                                "Sohbeti Gizle"
                            } else {
                                "Sohbet"
                            };
                            if ui.button(chat_label).clicked() {
                                self.show_chat = !self.show_chat;
                            }
                        }
                    });
                });
            });

        if self.show_chat && self.room_code.is_some() {
            egui::SidePanel::right("chat_panel")
                .default_width(300.0)
                .min_width(240.0)
                .max_width(420.0)
                .frame(
                    egui::Frame::NONE
                        .fill(BG_PANEL)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .inner_margin(12.0),
                )
                .show(ctx, |ui| {
                    self.render_chat_sidebar(ui);
                });
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG_MAIN).inner_margin(20.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    // 1) Medya Kaynak Butonları
                    egui::Frame::NONE
                        .fill(BG_PANEL)
                        .corner_radius(12.0)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .inner_margin(16.0)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new("Medya Kaynağı Seç")
                                    .strong()
                                    .size(14.0)
                                    .color(Color32::WHITE),
                            );
                            ui.add_space(8.0);
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Yerel Eşleştir (0 Ping — Önerilen)")
                                                .strong()
                                                .color(Color32::WHITE),
                                        )
                                        .fill(Color32::from_rgb(32, 140, 96)),
                                    )
                                    .on_hover_text(
                                        "Aynı MKV/MP4 ikinizde de varsa sıfır internet tüketimiyle birebir senkronize izle",
                                    )
                                    .clicked()
                                {
                                    self.pick_local_video(true);
                                }

                                if self.hosted_server.is_some() || self.room_code.is_none() {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Dosya Yayınla (Tek PC)")
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            )
                                            .fill(ACCENT),
                                        )
                                        .on_hover_text(
                                            "Dosya sadece sendeyse: Hız sınırlı Radmin akışıyla orijinal MKV'yi arkadaşına izlet",
                                        )
                                        .clicked()
                                    {
                                        self.pick_and_stream_hosted_video();
                                    }
                                }

                                if ui.button("YouTube / Link").clicked() {
                                    self.show_url_modal = true;
                                }

                                if self.room_code.is_some() {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Sesli Ekran Paylaş (WebRTC UDP)")
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            )
                                            .fill(Color32::from_rgb(46, 134, 222)),
                                        )
                                        .on_hover_text(
                                            "Chrome/Edge GPU hızlandırmalı 1080p 60fps + sistem sesi (en düşük gecikme!)",
                                        )
                                        .clicked()
                                    {
                                        self.open_webrtc_share(true);
                                    }
                                }
                            });
                        });

                    ui.add_space(14.0);

                    // 2) Özel Durum Kartı (WebRTC İzleyici veya Yerel Dosya Eşleştirme Bekleme)
                    if let MediaSource::WebRtcShare { host_id, host_name } =
                        self.playback.media.clone()
                    {
                        let i_am_host = self.my_user_id.as_deref() == Some(host_id.as_str());
                        egui::Frame::NONE
                            .fill(Color32::from_rgb(22, 40, 68))
                            .corner_radius(12.0)
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(56, 165, 245)))
                            .inner_margin(18.0)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new(if i_am_host {
                                        "WebRTC UDP Ekran Paylaşımı Açık".to_string()
                                    } else {
                                        format!("{host_name} Sesli Ekran Paylaşımı Başlattı!")
                                    })
                                    .size(16.0)
                                    .strong()
                                    .color(Color32::WHITE),
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(
                                        "UDP P2P üzerinden doğrudan Radmin VPN ile sistem sesli ve 60fps aktarılır.",
                                    )
                                    .color(TEXT_MUTED),
                                );
                                ui.add_space(10.0);
                                let btn_lbl = if i_am_host {
                                    "Yayın Sekmesini Tekrar Aç"
                                } else {
                                    "Canlı Yayını Tarayıcıda İzle (UDP, Sesli)"
                                };
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(btn_lbl).strong().color(Color32::WHITE),
                                        )
                                        .fill(SUCCESS),
                                    )
                                    .clicked()
                                {
                                    self.open_webrtc_share(i_am_host);
                                }
                            });
                        ui.add_space(14.0);
                    } else if let MediaSource::LocalFile { file_name, .. } =
                        self.playback.media.clone()
                    {
                        if self.loaded_local_path.is_none() {
                            egui::Frame::NONE
                                .fill(ACCENT_SOFT)
                                .corner_radius(12.0)
                                .stroke(Stroke::new(1.0_f32, ACCENT))
                                .inner_margin(18.0)
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new("Yerel Dosya Eşleştirme Bekleniyor")
                                            .size(16.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new(format!(
                                            "Odada seçilen dosya: {file_name}\nBilgisayarındaki aynı dosyayı seç veya bu pencereye sürükleyip bırak."
                                        ))
                                        .color(Color32::WHITE),
                                    );
                                    ui.add_space(10.0);
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Bilgisayarımdan Dosyayı Seç")
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            )
                                            .fill(ACCENT),
                                        )
                                        .clicked()
                                    {
                                        self.pick_local_video(false);
                                    }
                                });
                            ui.add_space(14.0);
                        }
                    }

                    // 3) Gerçek mpv.exe Oynatıcı Kumanda Paneli
                    egui::Frame::NONE
                        .fill(BG_PANEL)
                        .corner_radius(12.0)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .inner_margin(18.0)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let title = if !self.mpv_state.media_title.is_empty() {
                                    self.mpv_state.media_title.clone()
                                } else {
                                    "mpv.exe Oynatıcı Kumandası".to_string()
                                };
                                ui.label(
                                    RichText::new(title)
                                        .size(16.5)
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if self.mpv_state.running {
                                        if ui.small_button("mpv Penceresini Kapat").clicked() {
                                            self.mpv.close_window();
                                        }
                                        ui.label(
                                            RichText::new("● mpv.exe Bağlı")
                                                .strong()
                                                .size(12.0)
                                                .color(SUCCESS),
                                        );
                                    } else if ui
                                        .small_button("mpv Penceresini Aç")
                                        .clicked()
                                    {
                                        self.mpv.ensure_started(&self.hwdec_mode);
                                    }
                                });
                            });

                            ui.label(
                                RichText::new(
                                    "İpucu: Videoyu doğrudan mpv.exe penceresinde tam ekran (F) yapıp Space / ok tuşlarıyla da kontrol edebilirsin — tüm hareketlerin anında arkadaşına eşitlenir!",
                                )
                                .size(11.5)
                                .color(TEXT_MUTED),
                            );

                            ui.add_space(12.0);

                            // Süre çubuğu
                            let duration = self.mpv_state.duration_secs.max(1.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format_time(self.scrub_value))
                                        .monospace()
                                        .size(13.0)
                                        .color(Color32::WHITE),
                                );
                                let slider_w = (ui.available_width() - 68.0).max(100.0);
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
                                    self.playback.position_secs = target;
                                    self.playback.updated_at_ms = self.estimated_server_now_ms();
                                    self.mpv.seek_local(target);
                                    self.emit_sync(self.playback.is_playing, target, self.speed_ui);
                                }
                                ui.label(
                                    RichText::new(format_time(self.mpv_state.duration_secs))
                                        .monospace()
                                        .size(13.0)
                                        .color(TEXT_MUTED),
                                );
                            });

                            ui.add_space(10.0);

                            // Oynatma & Anime Kontrolleri
                            ui.horizontal_wrapped(|ui| {
                                let play_label = if self.playback.is_playing {
                                    "⏸ Duraklat"
                                } else {
                                    "▶ Oynat"
                                };
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(play_label)
                                                .strong()
                                                .color(Color32::WHITE),
                                        )
                                        .fill(ACCENT)
                                        .min_size(egui::vec2(105.0, 34.0)),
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
                                    .button("OP Atla (+85sn)")
                                    .on_hover_text("Anime açılış/kapanış jeneriğini tek tıkla atla")
                                    .clicked()
                                {
                                    self.seek_relative(85.0);
                                }

                                if let Some(idx) = self.playlist_index {
                                    if idx > 0 && ui.button("⏮ Önceki").clicked() {
                                        self.play_playlist_index(idx - 1, true);
                                    }
                                    if idx + 1 < self.playlist.len()
                                        && ui.button("Sonraki ⏭").clicked()
                                    {
                                        self.play_playlist_index(idx + 1, true);
                                    }
                                }
                            });

                            ui.add_space(10.0);
                            ui.separator();
                            ui.add_space(8.0);

                            // Ses, Hız, Ses Kanalı & Ortak Altyazı Satırı
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .button(if self.volume_ui <= 0.0 { "🔇" } else { "🔊" })
                                    .clicked()
                                {
                                    self.toggle_mute();
                                }
                                ui.style_mut().spacing.slider_width = 95.0;
                                if ui
                                    .add(egui::Slider::new(&mut self.volume_ui, 0.0..=150.0).suffix("%"))
                                    .changed()
                                {
                                    self.mpv.set_volume(self.volume_ui);
                                }

                                egui::ComboBox::from_id_salt("speed_combo")
                                    .width(68.0)
                                    .selected_text(format!("{:.2}x", self.speed_ui))
                                    .show_ui(ui, |ui| {
                                        for spd in [0.5, 0.75, 1.0, 1.25, 1.5, 2.0] {
                                            if ui
                                                .selectable_value(
                                                    &mut self.speed_ui,
                                                    spd,
                                                    format!("{spd:.2}x"),
                                                )
                                                .clicked()
                                            {
                                                self.playback.speed = spd;
                                                self.mpv.set_speed_local(spd);
                                                self.emit_sync(
                                                    self.playback.is_playing,
                                                    self.mpv_state.position_secs,
                                                    spd,
                                                );
                                            }
                                        }
                                    });

                                let audio_tracks = self.mpv_state.audio_tracks.clone();
                                if !audio_tracks.is_empty() {
                                    let current_audio = audio_tracks
                                        .iter()
                                        .find(|t| t.selected)
                                        .map(|t| t.display_label())
                                        .unwrap_or_else(|| "Ses Kanalı".into());
                                    egui::ComboBox::from_id_salt("audio_track_combo")
                                        .width(135.0)
                                        .selected_text(current_audio)
                                        .show_ui(ui, |ui| {
                                            for tr in &audio_tracks {
                                                if ui
                                                    .selectable_label(tr.selected, tr.display_label())
                                                    .clicked()
                                                {
                                                    self.mpv.set_audio_track(tr.id);
                                                }
                                            }
                                        });
                                }

                                let sub_tracks = self.mpv_state.sub_tracks.clone();
                                let current_sub = sub_tracks
                                    .iter()
                                    .find(|t| t.selected)
                                    .map(|t| t.display_label())
                                    .unwrap_or_else(|| "Altyazı: Kapalı".into());
                                egui::ComboBox::from_id_salt("sub_track_combo")
                                    .width(145.0)
                                    .selected_text(current_sub)
                                    .show_ui(ui, |ui| {
                                        if ui.selectable_label(false, "Altyazıyı Kapat").clicked() {
                                            self.mpv.set_sub_track(0);
                                        }
                                        for tr in &sub_tracks {
                                            if ui
                                                .selectable_label(tr.selected, tr.display_label())
                                                .clicked()
                                            {
                                                self.mpv.set_sub_track(tr.id);
                                            }
                                        }
                                    });

                                if ui
                                    .button("+ Altyazı (Paylaş)")
                                    .on_hover_text(
                                        "Seçtiğin .ass / .srt dosyası hem sende açılır hem arkadaşına otomatik gönderilir",
                                    )
                                    .clicked()
                                {
                                    self.pick_external_subtitle();
                                }
                            });
                        });

                    if let Some((msg, color)) = &self.status_banner {
                        ui.add_space(12.0);
                        egui::Frame::NONE
                            .fill(BG_CARD)
                            .corner_radius(8.0)
                            .inner_margin(10.0)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(msg).color(*color).size(13.0));
                            });
                    }
                });
            });
    }

    fn render_playlist_page(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG_MAIN).inner_margin(28.0))
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("Çalma Listesi & Anime Bölüm Sırası")
                        .size(24.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.label(
                    RichText::new(
                        "Bir anime sezonunun tüm bölümlerini sıraya diz; bölüm bitince arkadaşınla birlikte otomatik sonrakine geç.",
                    )
                    .size(13.0)
                    .color(TEXT_MUTED),
                );
                ui.add_space(14.0);

                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("+ Yerel Eşleştirme Bölümleri (0 Ping)")
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(Color32::from_rgb(32, 140, 96)),
                        )
                        .clicked()
                    {
                        self.add_files_to_playlist(false);
                    }

                    let host_ok = self.hosted_server.is_some() || self.room_code.is_none();
                    if ui
                        .add_enabled(
                            host_ok,
                            egui::Button::new(
                                RichText::new("+ Tek PC Yayın Bölümleri")
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(ACCENT),
                        )
                        .clicked()
                    {
                        self.add_files_to_playlist(true);
                    }

                    ui.checkbox(&mut self.auto_next, "Bölüm bitince sonrakine otomatik geç");

                    if !self.playlist.is_empty() && ui.button("Listeyi Temizle").clicked() {
                        self.playlist.clear();
                        self.playlist_index = None;
                    }
                });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.playlist_url_input)
                            .desired_width(420.0)
                            .hint_text("YouTube veya video linki yapıştırıp sıraya ekle..."),
                    );
                    if ui.button("+ Linki Sıraya Ekle").clicked() {
                        let url = self.playlist_url_input.trim().to_string();
                        if !url.is_empty() {
                            self.playlist.push(QueueItem {
                                title: url.clone(),
                                kind: QueueItemKind::Url(url),
                            });
                            self.playlist_url_input.clear();
                        }
                    }
                });

                ui.add_space(16.0);

                egui::Frame::NONE
                    .fill(BG_PANEL)
                    .corner_radius(12.0)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .inner_margin(16.0)
                    .show(ui, |ui| {
                        if self.playlist.is_empty() {
                            ui.label(
                                RichText::new(
                                    "Çalma listesi boş. Yukarıdan bölümler ekleyebilir veya dosyaları doğrudan bu pencereye sürükleyip bırakabilirsin.",
                                )
                                .color(TEXT_MUTED),
                            );
                        } else {
                            let mut play_req: Option<usize> = None;
                            let mut move_up: Option<usize> = None;
                            let mut move_down: Option<usize> = None;
                            let mut remove_idx: Option<usize> = None;
                            let total = self.playlist.len();

                            egui::ScrollArea::vertical().show(ui, |ui| {
                                for (idx, item) in self.playlist.iter().enumerate() {
                                    let is_current = self.playlist_index == Some(idx);
                                    let (badge_lbl, badge_col) = item.badge();
                                    egui::Frame::NONE
                                        .fill(if is_current { ACCENT_SOFT } else { BG_CARD })
                                        .corner_radius(8.0)
                                        .stroke(if is_current {
                                            Stroke::new(1.0_f32, ACCENT)
                                        } else {
                                            Stroke::NONE
                                        })
                                        .inner_margin(10.0)
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(format!("{:02}", idx + 1))
                                                        .monospace()
                                                        .strong()
                                                        .color(TEXT_MUTED),
                                                );
                                                ui.label(
                                                    RichText::new(&item.title)
                                                        .strong()
                                                        .color(Color32::WHITE),
                                                );
                                                ui.label(
                                                    RichText::new(format!("[{badge_lbl}]"))
                                                        .size(11.5)
                                                        .color(badge_col),
                                                );

                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        if ui.small_button("✕").clicked() {
                                                            remove_idx = Some(idx);
                                                        }
                                                        if idx + 1 < total
                                                            && ui.small_button("↓").clicked()
                                                        {
                                                            move_down = Some(idx);
                                                        }
                                                        if idx > 0 && ui.small_button("↑").clicked()
                                                        {
                                                            move_up = Some(idx);
                                                        }
                                                        let lbl = if is_current {
                                                            "Tekrar Aç"
                                                        } else {
                                                            "Oynat"
                                                        };
                                                        if ui
                                                            .add(
                                                                egui::Button::new(
                                                                    RichText::new(lbl)
                                                                        .color(Color32::WHITE),
                                                                )
                                                                .fill(ACCENT),
                                                            )
                                                            .clicked()
                                                        {
                                                            play_req = Some(idx);
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                    ui.add_space(6.0);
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
                    });
            });
    }

    fn render_sub_video_page(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG_MAIN).inner_margin(28.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.label(
                        RichText::new("Altyazı & Görüntü Ayarları")
                            .size(24.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.label(
                        RichText::new("Tüm değişiklikler açık `mpv.exe` penceresine anlık uygulanır.")
                            .size(13.0)
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(16.0);

                    let mut changed = false;

                    egui::Frame::NONE
                        .fill(BG_PANEL)
                        .corner_radius(12.0)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .inner_margin(20.0)
                        .show(ui, |ui| {
                            ui.set_max_width(680.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Altyazı Ayarları (.ass / .srt)")
                                        .strong()
                                        .size(15.5)
                                        .color(Color32::WHITE),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("+ Harici Altyazı Yükle & Paylaş")
                                                    .color(Color32::WHITE),
                                            )
                                            .fill(ACCENT),
                                        )
                                        .clicked()
                                    {
                                        self.pick_external_subtitle();
                                    }
                                });
                            });
                            ui.add_space(12.0);

                            ui.horizontal(|ui| {
                                ui.label("Altyazı Boyutu:");
                                if ui
                                    .add(
                                        egui::Slider::new(&mut self.tuning.sub_scale, 0.5..=2.5)
                                            .suffix("x"),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label("Dikey Konum:");
                                if ui
                                    .add(
                                        egui::Slider::new(&mut self.tuning.sub_pos, 10..=100)
                                            .suffix("%"),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label("Altyazı Gecikmesi (sn):");
                                if ui
                                    .add(
                                        egui::Slider::new(
                                            &mut self.tuning.sub_delay_secs,
                                            -5.0..=5.0,
                                        )
                                        .step_by(0.05)
                                        .suffix(" sn"),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            });
                            ui.horizontal(|ui| {
                                for (lbl, delta) in [
                                    ("-500ms", -0.5),
                                    ("-100ms", -0.1),
                                    ("+100ms", 0.1),
                                    ("+500ms", 0.5),
                                ] {
                                    if ui.small_button(lbl).clicked() {
                                        self.tuning.sub_delay_secs =
                                            (self.tuning.sub_delay_secs + delta).clamp(-10.0, 10.0);
                                        changed = true;
                                    }
                                }
                                if ui.small_button("Gecikmeyi Sıfırla").clicked() {
                                    self.tuning.sub_delay_secs = 0.0;
                                    changed = true;
                                }
                            });
                        });

                    ui.add_space(16.0);

                    egui::Frame::NONE
                        .fill(BG_PANEL)
                        .corner_radius(12.0)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .inner_margin(20.0)
                        .show(ui, |ui| {
                            ui.set_max_width(680.0);
                            ui.label(
                                RichText::new("Ses Gecikmesi & Görüntü Renk Ayarları")
                                    .strong()
                                    .size(15.5)
                                    .color(Color32::WHITE),
                            );
                            ui.add_space(12.0);

                            ui.horizontal(|ui| {
                                ui.label("Ses Gecikmesi (sn):");
                                if ui
                                    .add(
                                        egui::Slider::new(
                                            &mut self.tuning.audio_delay_secs,
                                            -2.0..=2.0,
                                        )
                                        .step_by(0.05)
                                        .suffix(" sn"),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label("Parlaklık:");
                                if ui
                                    .add(egui::Slider::new(&mut self.tuning.brightness, -50..=50))
                                    .changed()
                                {
                                    changed = true;
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label("Kontrast:");
                                if ui
                                    .add(egui::Slider::new(&mut self.tuning.contrast, -50..=50))
                                    .changed()
                                {
                                    changed = true;
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label("Doygunluk:");
                                if ui
                                    .add(egui::Slider::new(&mut self.tuning.saturation, -50..=50))
                                    .changed()
                                {
                                    changed = true;
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label("Gama:");
                                if ui
                                    .add(egui::Slider::new(&mut self.tuning.gamma, -50..=50))
                                    .changed()
                                {
                                    changed = true;
                                }
                            });
                            ui.add_space(12.0);
                            if ui.button("Tümünü Varsayılana Sıfırla").clicked() {
                                self.tuning = VideoSubTuning::default();
                                changed = true;
                            }
                        });

                    if changed {
                        self.mpv.apply_tuning(self.tuning.clone());
                    }
                });
            });
    }

    fn render_settings_page(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG_MAIN).inner_margin(28.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.label(
                        RichText::new("Ayarlar")
                            .size(24.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.add_space(16.0);

                    egui::Frame::NONE
                        .fill(BG_PANEL)
                        .corner_radius(12.0)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .inner_margin(20.0)
                        .show(ui, |ui| {
                            ui.set_max_width(680.0);

                            ui.label(RichText::new("Kullanıcı Adı").color(TEXT_MUTED).size(12.0));
                            ui.add(egui::TextEdit::singleline(&mut self.username).desired_width(280.0));
                            ui.add_space(10.0);

                            ui.label(RichText::new("Ev Sahibi Portu").color(TEXT_MUTED).size(12.0));
                            ui.add(egui::TextEdit::singleline(&mut self.host_port_input).desired_width(120.0));
                            ui.add_space(10.0);

                            ui.label(
                                RichText::new("Tek PC Dosya Yayını Upload Hız Sınırı (Ping Koruması)")
                                    .color(TEXT_MUTED)
                                    .size(12.0),
                            );
                            let mut limit_changed = false;
                            let limit_label = if self.max_upload_mbps == 0 {
                                "Limitsiz (Sadece LAN / Yüksek Fiber)".to_string()
                            } else {
                                format!("{} Mbps", self.max_upload_mbps)
                            };
                            egui::ComboBox::from_id_salt("upload_limit_combo")
                                .width(280.0)
                                .selected_text(limit_label)
                                .show_ui(ui, |ui| {
                                    for (val, lbl) in [
                                        (4, "4 Mbps (Düşük Upload — 0 Ping Artışı)"),
                                        (8, "8 Mbps (Önerilen Dengeli)"),
                                        (15, "15 Mbps (Yüksek Upload / VDSL-Fiber)"),
                                        (0, "Limitsiz (Ev İçi LAN / Yüksek Fiber)"),
                                    ] {
                                        if ui
                                            .selectable_value(&mut self.max_upload_mbps, val, lbl)
                                            .clicked()
                                        {
                                            limit_changed = true;
                                        }
                                    }
                                });
                            if limit_changed {
                                if let Some(srv) = &self.hosted_server {
                                    srv.set_max_upload_mbps(self.max_upload_mbps);
                                }
                            }
                            ui.add_space(10.0);

                            ui.label(RichText::new("GPU Video Hızlandırma (mpv.exe)").color(TEXT_MUTED).size(12.0));
                            egui::ComboBox::from_id_salt("hwdec_combo")
                                .width(240.0)
                                .selected_text(&self.hwdec_mode)
                                .show_ui(ui, |ui| {
                                    for (val, desc) in [
                                        ("auto-safe", "auto-safe (Önerilen)"),
                                        ("d3d11va", "d3d11va (Windows GPU)"),
                                        ("no", "no (Sadece CPU)"),
                                    ] {
                                        ui.selectable_value(
                                            &mut self.hwdec_mode,
                                            val.to_string(),
                                            desc,
                                        );
                                    }
                                });

                            ui.add_space(10.0);
                            ui.checkbox(
                                &mut self.osd_chat_enabled,
                                "Gelen sohbet & senkronizasyon bildirimlerini mpv.exe tam ekranında (OSD) göster",
                            );
                            ui.checkbox(
                                &mut self.auto_next,
                                "Çalma listesinde bölüm bitince sonrakine otomatik geç",
                            );
                        });

                    ui.add_space(16.0);
                    self.render_tool_status_strip(ui, 680.0);
                });
            });
    }

    fn render_shortcuts_page(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG_MAIN).inner_margin(28.0))
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("Klavye Kısayolları")
                        .size(24.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.label(
                    RichText::new("Hem doğrudan mpv.exe penceresinde hem de Izleme kumandasında çalışır.")
                        .size(13.0)
                        .color(TEXT_MUTED),
                );
                ui.add_space(16.0);

                egui::Frame::NONE
                    .fill(BG_PANEL)
                    .corner_radius(12.0)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .inner_margin(20.0)
                    .show(ui, |ui| {
                        ui.set_max_width(600.0);
                        let rows = [
                            ("Space", "Oynat / Duraklat (mpv.exe içinde de senkronize!)"),
                            ("← / →", "5 saniye geri / ileri sar (mpv.exe içinde de senkronize!)"),
                            ("F (mpv içinde)", "Gerçek donanım hızlandırmalı Tam Ekran"),
                            ("M", "Sesi kapat / aç (Sessize al)"),
                            ("C", "Sağ sohbet panelini gizle / göster"),
                            ("N / P", "Çalma listesinde sonraki / önceki bölüm"),
                            ("Sürükle-Bırak", "Video (.mkv/.mp4) veya Altyazı (.ass/.srt) pencereye bırak"),
                        ];
                        for (key, desc) in rows {
                            egui::Frame::NONE
                                .fill(BG_CARD)
                                .corner_radius(8.0)
                                .inner_margin(10.0)
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(key)
                                                .monospace()
                                                .strong()
                                                .color(ACCENT),
                                        );
                                        ui.add_space(14.0);
                                        ui.label(RichText::new(desc).color(Color32::WHITE));
                                    });
                                });
                            ui.add_space(6.0);
                        }
                    });
            });
    }

    fn render_chat_sidebar(&mut self, ui: &mut egui::Ui) {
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
                for u in &self.users {
                    ui.horizontal(|ui| {
                        let role = if u.is_host { "★ " } else { "• " };
                        ui.label(RichText::new(format!("{role}{}", u.name)).color(Color32::WHITE));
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
            });

        ui.add_space(10.0);
        ui.label(RichText::new("Sohbet").strong().size(13.5).color(Color32::WHITE));
        ui.add_space(4.0);

        let input_height = 42.0;
        let scroll_height = (ui.available_height() - input_height - 8.0).max(80.0);

        egui::ScrollArea::vertical()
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
                if !text.is_empty() {
                    self.net.send(ClientMessage::SendChat { text });
                    self.chat_input.clear();
                }
                if enter_pressed {
                    resp.request_focus();
                }
            }
        });
    }

    fn render_tool_status_strip(&self, ui: &mut egui::Ui, max_w: f32) {
        egui::Frame::NONE
            .fill(BG_PANEL)
            .corner_radius(10.0)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.set_max_width(max_w);
                ui.label(
                    RichText::new("Medya Motorları (V2 Hibrit)")
                        .strong()
                        .size(13.0)
                        .color(Color32::WHITE),
                );
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    status_pill(ui, "mpv.exe (Gerçek GPU Oynatıcı)", self.mpv.mpv_available);
                    status_pill(ui, "yt-dlp (YouTube/Link)", self.mpv.ytdlp_available);
                    status_pill(
                        ui,
                        "WebRTC UDP (Sesli Ekran Paylaşımı)",
                        self.local_share_ui.is_some(),
                    );
                });
            });
    }

    fn render_modals(&mut self, ctx: &egui::Context) {
        if self.show_url_modal {
            egui::Window::new("YouTube / Video Linki Aç")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    ui.set_width(420.0);
                    ui.label("YouTube, direkt MP4/MKV veya HLS (.m3u8) linkini yapıştır:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.url_input)
                            .desired_width(f32::INFINITY)
                            .hint_text("https://www.youtube.com/watch?v=..."),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Odada Aç").strong().color(Color32::WHITE),
                                )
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
                                self.show_url_modal = false;
                            }
                        }
                        if ui.button("İptal").clicked() {
                            self.show_url_modal = false;
                        }
                    });
                });
        }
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

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.process_network_events();
        self.process_mpv_events();
        self.poll_drift_and_eof();
        self.handle_shortcuts(ctx);

        self.render_sidebar_nav(ctx);

        match self.active_page {
            NavPage::Home => self.render_home_page(ctx),
            NavPage::Room => self.render_room_page(ctx),
            NavPage::Playlist => self.render_playlist_page(ctx),
            NavPage::SubVideo => self.render_sub_video_page(ctx),
            NavPage::Settings => self.render_settings_page(ctx),
            NavPage::Shortcuts => self.render_shortcuts_page(ctx),
        }

        self.render_modals(ctx);
        self.handle_drag_and_drop(ctx);

        // Sadece drift kontrolü için düşük frekanslı (saniyede 2 kez) uyanma -> CPU kullanımı ~%0!
        if self.room_code.is_some() && self.mpv_state.running {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }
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
