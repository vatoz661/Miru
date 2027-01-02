mod room;
pub mod transcode;

use std::io::SeekFrom;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Body,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, Path, Query, State,
    },
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse},
    routing::{get, post},
    Router,
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use izleme_shared::{
    decode_header_utf8, now_unix_ms, ClientMessage, MediaSource, ServerMessage, SharedFileTransfer,
    SharedSubtitle,
};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};

use crate::room::{generate_user_id, AppState, StoredFileTransfer, StoredSubtitle};
pub use crate::transcode::{detect_best_encoder, find_ffmpeg_binary, StreamProfile, VideoEncoder};

const WEBRTC_SHARE_HTML: &str = include_str!("webrtc_page.html");

/// Masaüstü uygulamasının içinde arka planda çalışan yerleşik Radmin/LAN sunucusu.
pub struct EmbeddedServer {
    pub port: u16,
    state: Arc<AppState>,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl EmbeddedServer {
    pub fn start(port: u16) -> Result<Self, String> {
        let state = AppState::new();
        let state_bg = state.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("Sunucu runtime başlatılamadı: {e}")));
                    return;
                }
            };

            rt.block_on(async move {
                let addr = SocketAddr::from(([0, 0, 0, 0], port));
                let listener = match tokio::net::TcpListener::bind(addr).await {
                    Ok(l) => l,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!(
                            "Port {port} açılamadı (başka bir uygulama kullanıyor olabilir): {e}"
                        )));
                        return;
                    }
                };

                info!("Yerleşik Radmin/LAN sunucusu dinliyor: http://{addr}");
                let _ = ready_tx.send(Ok(()));

                let app = build_router(state_bg);
                let _ = axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        let _ = shutdown_rx.await;
                    })
                    .await;
                info!("Yerleşik sunucu kapatıldı.");
            });
        });

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                port,
                state,
                shutdown_tx: Some(shutdown_tx),
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("Yerleşik sunucu başlatılırken beklenmedik hata oluştu.".into()),
        }
    }

    pub fn set_hosted_file(&self, path: Option<PathBuf>) {
        let state = self.state.clone();
        let mut guard = state.hosted_file.blocking_write();
        *guard = path;
    }

    pub fn set_max_upload_mbps(&self, mbps: u64) {
        // Mbps -> bytes/sec (1 Mbps = 125_000 bytes/sec); 0 = sınırsız
        self.state.set_max_upload_bps(mbps.saturating_mul(125_000));
    }

    pub fn set_stream_profile(&self, profile: StreamProfile) {
        let mut guard = self.state.stream_profile.blocking_write();
        *guard = profile;
    }

    /// Ev sahibinin bilgisayarındaki bir dosyayı kopyalamadan doğrudan odaya indirilebilir olarak ekler.
    pub fn register_local_transfer(
        &self,
        room_code: &str,
        sender_name: &str,
        path: PathBuf,
    ) -> Result<SharedFileTransfer, String> {
        let meta = std::fs::metadata(&path)
            .map_err(|e| format!("Dosya bilgisi okunamadı: {e}"))?;
        let size_bytes = meta.len();
        let file_name = path
            .file_name()
            .map(|n| sanitize_filename(&n.to_string_lossy()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "dosya.bin".to_string());

        let code = room_code.trim().to_uppercase();
        let id = generate_user_id();
        let info = SharedFileTransfer {
            id: id.clone(),
            file_name: file_name.clone(),
            size_bytes,
            sender_name: sanitize_name(sender_name),
            download_path: format!("/transfer/{code}/{id}"),
            created_at_ms: now_unix_ms(),
        };

        let mut rooms = self.state.rooms.blocking_write();
        let room = rooms
            .get_mut(&code)
            .ok_or_else(|| "Oda bulunamadı.".to_string())?;
        room.transfers.push(StoredFileTransfer {
            info: info.clone(),
            path,
            is_temp_staged: false,
        });
        let size_mb = size_bytes as f64 / (1024.0 * 1024.0);
        let sys_msg = room.push_chat(
            "system".into(),
            "Sistem".into(),
            format!(
                "{} indirilebilir dosya paylaştı: {} ({:.1} MB) — 'Dosyalar' sekmesinden indirebilirsin.",
                info.sender_name, file_name, size_mb
            ),
            true,
        );
        room.broadcast(&ServerMessage::FileTransferAdded { file: info.clone() });
        room.broadcast(&ServerMessage::ChatBroadcast { message: sys_msg });
        Ok(info)
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for EmbeddedServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Her bilgisayarın (ev sahibi olmasa bile) Chrome/Edge'de Secure Context (`http://127.0.0.1`)
/// üzerinden sistem sesli WebRTC ekran paylaşımı açabilmesi için minik yerel HTML sunucusu.
pub struct LocalSharePageServer {
    pub port: u16,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl LocalSharePageServer {
    pub fn start() -> Result<Self, String> {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<u16, String>>();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                let _ = ready_tx.send(Err("Yerel paylaşım servisi başlatılamadı.".into()));
                return;
            };
            rt.block_on(async move {
                let Ok(listener) = tokio::net::TcpListener::bind("127.0.0.1:0").await else {
                    let _ = ready_tx.send(Err("Yerel loopback portu açılamadı.".into()));
                    return;
                };
                let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
                let _ = ready_tx.send(Ok(port));
                let app = Router::new().route("/share", get(|| async { Html(WEBRTC_SHARE_HTML) }));
                let _ = axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        let _ = shutdown_rx.await;
                    })
                    .await;
            });
        });

        match ready_rx.recv() {
            Ok(Ok(port)) => Ok(Self {
                port,
                shutdown_tx: Some(shutdown_tx),
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("Yerel paylaşım sayfası başlatılamadı.".into()),
        }
    }
}

impl Drop for LocalSharePageServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

pub async fn run_standalone() {
    let state = AppState::new();
    let app = build_router(state);

    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8080);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    info!("Izleme senkronizasyon sunucusu dinliyor: http://{addr}");

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Sunucu portu açılamadı");
    axum::serve(listener, app).await.expect("Sunucu hatası");
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/share", get(|| async { Html(WEBRTC_SHARE_HTML) }))
        .route("/ws", get(ws_handler))
        .route("/media/current", get(hosted_media_handler))
        .route("/media/transcode", get(transcoded_media_handler))
        .route(
            "/subtitle/{room_code}",
            post(subtitle_upload_handler)
                .get(subtitle_download_handler)
                .layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route(
            "/transfer/{room_code}/upload",
            post(transfer_upload_handler).layer(DefaultBodyLimit::disable()),
        )
        .route("/transfer/{room_code}/{transfer_id}", get(transfer_download_handler))
        .with_state(state)
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<Arc<AppState>>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(socket: WebSocket, state: Arc<AppState>) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<ServerMessage>();

    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            match serde_json::to_string(&msg) {
                Ok(text) => {
                    if ws_tx.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                Err(e) => warn!("Mesaj serileştirilemedi: {e}"),
            }
        }
    });

    let user_id = generate_user_id();
    let mut current_room: Option<String> = None;
    let mut share_room: Option<String> = None;

    while let Some(Ok(raw)) = ws_rx.next().await {
        let text = match raw {
            Message::Text(t) => t,
            Message::Close(_) => break,
            _ => continue,
        };

        let parsed: ClientMessage = match serde_json::from_str(&text) {
            Ok(m) => m,
            Err(e) => {
                let _ = tx.send(ServerMessage::Error {
                    message: format!("Geçersiz mesaj formatı: {e}"),
                });
                continue;
            }
        };

        match parsed {
            ClientMessage::Ping { client_time_ms } => {
                let _ = tx.send(ServerMessage::Pong {
                    client_time_ms,
                    server_time_ms: now_unix_ms(),
                });
            }
            ClientMessage::CreateRoom { username, password } => {
                if let Some(prev) = current_room.take() {
                    state.leave_room(&prev, &user_id).await;
                }
                let clean_name = sanitize_name(&username);
                let snapshot = state
                    .create_room(user_id.clone(), clean_name, password, tx.clone())
                    .await;
                current_room = Some(snapshot.room_code.clone());
                let _ = tx.send(ServerMessage::RoomJoined {
                    your_user_id: user_id.clone(),
                    snapshot,
                    server_time_ms: now_unix_ms(),
                });
            }
            ClientMessage::JoinRoom {
                room_code,
                username,
                password,
            } => {
                if let Some(prev) = current_room.take() {
                    state.leave_room(&prev, &user_id).await;
                }
                let clean_name = sanitize_name(&username);
                match state
                    .join_room(&room_code, user_id.clone(), clean_name, password, tx.clone())
                    .await
                {
                    Ok(snapshot) => {
                        current_room = Some(snapshot.room_code.clone());
                        let _ = tx.send(ServerMessage::RoomJoined {
                            your_user_id: user_id.clone(),
                            snapshot,
                            server_time_ms: now_unix_ms(),
                        });
                    }
                    Err(err) => {
                        let _ = tx.send(ServerMessage::Error { message: err });
                    }
                }
            }
            ClientMessage::LeaveRoom => {
                if let Some(prev) = current_room.take() {
                    state.leave_room(&prev, &user_id).await;
                }
            }
            ClientMessage::SendChat { text } => {
                let clean = text.trim();
                if clean.is_empty() {
                    continue;
                }
                if let Some(code) = &current_room {
                    let mut rooms = state.rooms.write().await;
                    if let Some(room) = rooms.get_mut(code) {
                        if let Some(member) = room.members.get(&user_id) {
                            let sender_name = member.info.name.clone();
                            let truncated: String = clean.chars().take(500).collect();
                            let msg = room.push_chat(user_id.clone(), sender_name, truncated, false);
                            room.broadcast(&ServerMessage::ChatBroadcast { message: msg });
                        }
                    }
                }
            }
            ClientMessage::SyncAction {
                is_playing,
                position_secs,
                speed,
                is_seek,
            } => {
                if let Some(code) = &current_room {
                    let mut rooms = state.rooms.write().await;
                    if let Some(room) = rooms.get_mut(code) {
                        let actor_name = room
                            .members
                            .get(&user_id)
                            .map(|m| m.info.name.clone())
                            .unwrap_or_else(|| "Bilinmeyen".into());
                        let now = now_unix_ms();
                        room.playback.is_playing = is_playing;
                        room.playback.position_secs = position_secs.max(0.0);
                        room.playback.speed = speed.clamp(0.25, 4.0);
                        room.playback.updated_at_ms = now;
                        room.playback.seq += 1;

                        // YANKI ÖNLEME: Komutu gönderen kullanıcıya geri yayınlama!
                        room.broadcast_except(
                            &user_id,
                            &ServerMessage::PlaybackUpdated {
                                playback: room.playback.clone(),
                                actor_id: user_id.clone(),
                                actor_name,
                                server_time_ms: now,
                                is_seek,
                                is_heartbeat: false,
                            },
                        );
                    }
                }
            }
            ClientMessage::Heartbeat {
                is_playing,
                position_secs,
                speed,
            } => {
                if let Some(code) = &current_room {
                    let mut rooms = state.rooms.write().await;
                    if let Some(room) = rooms.get_mut(code) {
                        let is_host = room
                            .members
                            .get(&user_id)
                            .map(|m| m.info.is_host)
                            .unwrap_or(false);
                        if !is_host {
                            continue;
                        }
                        let actor_name = room
                            .members
                            .get(&user_id)
                            .map(|m| m.info.name.clone())
                            .unwrap_or_else(|| "Ev Sahibi".into());
                        let now = now_unix_ms();
                        room.playback.is_playing = is_playing;
                        room.playback.position_secs = position_secs.max(0.0);
                        room.playback.speed = speed.clamp(0.25, 4.0);
                        room.playback.updated_at_ms = now;
                        room.playback.seq += 1;

                        room.broadcast_except(
                            &user_id,
                            &ServerMessage::PlaybackUpdated {
                                playback: room.playback.clone(),
                                actor_id: user_id.clone(),
                                actor_name,
                                server_time_ms: now,
                                is_seek: false,
                                is_heartbeat: true,
                            },
                        );
                    }
                }
            }
            ClientMessage::SetMedia { media } => {
                if let Some(code) = &current_room {
                    let mut rooms = state.rooms.write().await;
                    if let Some(room) = rooms.get_mut(code) {
                        let actor_name = room
                            .members
                            .get(&user_id)
                            .map(|m| m.info.name.clone())
                            .unwrap_or_else(|| "Bilinmeyen".into());
                        let now = now_unix_ms();

                        let summary = match &media {
                            MediaSource::None => format!("{actor_name} medyayı kapattı."),
                            MediaSource::LocalFile { file_name, .. } => {
                                format!("{actor_name} yerel dosya eşleştirmesi açtı: {file_name}")
                            }
                            MediaSource::HostStream { file_name, .. } => {
                                format!("{actor_name} tek-PC dosya yayını başlattı: {file_name}")
                            }
                            MediaSource::Url { url, title } => {
                                let label = title.as_deref().unwrap_or(url.as_str());
                                format!("{actor_name} video linki açtı: {label}")
                            }
                            MediaSource::WebRtcShare { host_name, .. } => {
                                format!("{host_name} WebRTC (UDP, sesli) ekran paylaşımı başlattı!")
                            }
                        };

                        room.playback.media = media;
                        room.playback.position_secs = 0.0;
                        room.playback.speed = 1.0;
                        room.playback.is_playing = false;
                        room.playback.updated_at_ms = now;
                        room.playback.seq += 1;
                        room.subtitle = None;

                        for m in room.members.values_mut() {
                            m.info.local_file_ready = m.info.id == user_id;
                        }

                        let sys_msg =
                            room.push_chat("system".into(), "Sistem".into(), summary, true);
                        let users = room.users_list();
                        room.broadcast(&ServerMessage::UsersUpdated { users });
                        room.broadcast(&ServerMessage::PlaybackUpdated {
                            playback: room.playback.clone(),
                            actor_id: user_id.clone(),
                            actor_name,
                            server_time_ms: now,
                            is_seek: false,
                            is_heartbeat: false,
                        });
                        room.broadcast(&ServerMessage::ChatBroadcast { message: sys_msg });
                    }
                }
            }
            ClientMessage::UpdateStatus {
                is_buffering,
                local_file_ready,
            } => {
                if let Some(code) = &current_room {
                    let mut rooms = state.rooms.write().await;
                    if let Some(room) = rooms.get_mut(code) {
                        if let Some(member) = room.members.get_mut(&user_id) {
                            member.info.is_buffering = is_buffering;
                            member.info.local_file_ready = local_file_ready;
                        }
                        let users = room.users_list();
                        room.broadcast(&ServerMessage::UsersUpdated { users });
                    }
                }
            }
            ClientMessage::RemoveSharedFile { transfer_id } => {
                if let Some(code) = &current_room {
                    let mut rooms = state.rooms.write().await;
                    if let Some(room) = rooms.get_mut(code) {
                        if let Some(pos) = room.transfers.iter().position(|t| t.info.id == transfer_id) {
                            let removed = room.transfers.remove(pos);
                            if removed.is_temp_staged {
                                let _ = tokio::fs::remove_file(&removed.path).await;
                            }
                            room.broadcast(&ServerMessage::FileTransferRemoved { transfer_id });
                        }
                    }
                }
            }
            ClientMessage::JoinShareChannel { room_code, .. } => {
                let code = room_code.trim().to_uppercase();
                let mut rooms = state.rooms.write().await;
                if let Some(room) = rooms.get_mut(&code) {
                    room.share_peers.insert(user_id.clone(), tx.clone());
                    share_room = Some(code);
                }
            }
            ClientMessage::WebRtcSignal { room_code, payload } => {
                let code = room_code.trim().to_uppercase();
                let rooms = state.rooms.read().await;
                if let Some(room) = rooms.get(&code) {
                    let msg = ServerMessage::WebRtcSignal {
                        from_id: user_id.clone(),
                        payload,
                    };
                    for (peer_id, peer_tx) in &room.share_peers {
                        if peer_id != &user_id {
                            let _ = peer_tx.send(msg.clone());
                        }
                    }
                }
            }
        }
    }

    if let Some(code) = current_room {
        state.leave_room(&code, &user_id).await;
    }
    if let Some(code) = share_room {
        let mut rooms = state.rooms.write().await;
        if let Some(room) = rooms.get_mut(&code) {
            room.share_peers.remove(&user_id);
        }
    }
    writer.abort();
}

/// Ev sahibinin bilgisayarındaki tekil MKV/MP4 dosyasını HTTP Range (206 Partial Content) +
/// upload hız sınırlayıcıyla (bufferbloat önleyici) Radmin VPN üzerinden akıtır.
async fn hosted_media_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(path) = state.get_hosted_file().await else {
        return (StatusCode::NOT_FOUND, "Yayınlanan yerel video yok.").into_response();
    };
    serve_ranged_file(path, headers, state).await
}

/// Arkadaşın (veya herhangi bir katılımcının) tam video/dosya yüklediği streaming endpoint.
/// Bellek şişmeden (< 2 MB RAM) doğrudan diske yazar, bitince odaya duyurur.
async fn transfer_upload_handler(
    Path(room_code): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> impl IntoResponse {
    let code = room_code.trim().to_uppercase();
    {
        let rooms = state.rooms.read().await;
        if !rooms.contains_key(&code) {
            return (StatusCode::NOT_FOUND, "Oda bulunamadı").into_response();
        }
    }

    let file_name = headers
        .get("x-file-name-hex")
        .and_then(|v| v.to_str().ok())
        .and_then(decode_header_utf8)
        .map(|s| sanitize_filename(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "video.mkv".to_string());

    let sender_name = headers
        .get("x-sender-name-hex")
        .and_then(|v| v.to_str().ok())
        .and_then(decode_header_utf8)
        .map(|s| sanitize_name(&s))
        .unwrap_or_else(|| "Arkadaş".to_string());

    let id = generate_user_id();
    let stage_dir = std::env::temp_dir().join("izleme_transfers");
    let _ = tokio::fs::create_dir_all(&stage_dir).await;
    let stage_path = stage_dir.join(format!("{code}_{id}_{file_name}"));

    let mut file = match tokio::fs::File::create(&stage_path).await {
        Ok(f) => f,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Geçici dosya oluşturulamadı: {e}"),
            )
                .into_response();
        }
    };

    let mut stream = body.into_data_stream();
    let mut total_bytes: u64 = 0;

    while let Some(chunk_res) = stream.next().await {
        match chunk_res {
            Ok(bytes) if !bytes.is_empty() => {
                if let Err(e) = file.write_all(&bytes).await {
                    let _ = tokio::fs::remove_file(&stage_path).await;
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("Disk yazma hatası: {e}"),
                    )
                        .into_response();
                }
                total_bytes += bytes.len() as u64;
            }
            Ok(_) => {}
            Err(_) => {
                let _ = tokio::fs::remove_file(&stage_path).await;
                return (StatusCode::BAD_REQUEST, "Yükleme yarıda kesildi").into_response();
            }
        }
    }

    if total_bytes == 0 {
        let _ = tokio::fs::remove_file(&stage_path).await;
        return (StatusCode::BAD_REQUEST, "Boş dosya").into_response();
    }
    let _ = file.flush().await;
    drop(file);

    let info = SharedFileTransfer {
        id: id.clone(),
        file_name: file_name.clone(),
        size_bytes: total_bytes,
        sender_name: sender_name.clone(),
        download_path: format!("/transfer/{code}/{id}"),
        created_at_ms: now_unix_ms(),
    };

    let mut rooms = state.rooms.write().await;
    let Some(room) = rooms.get_mut(&code) else {
        let _ = tokio::fs::remove_file(&stage_path).await;
        return (StatusCode::NOT_FOUND, "Oda kapatıldı").into_response();
    };

    room.transfers.push(StoredFileTransfer {
        info: info.clone(),
        path: stage_path,
        is_temp_staged: true,
    });
    let size_mb = total_bytes as f64 / (1024.0 * 1024.0);
    let sys_msg = room.push_chat(
        "system".into(),
        "Sistem".into(),
        format!(
            "{sender_name} dosya gönderdi: {file_name} ({size_mb:.1} MB) — 'Dosyalar' sekmesinden indirebilirsin."
        ),
        true,
    );
    room.broadcast(&ServerMessage::FileTransferAdded { file: info });
    room.broadcast(&ServerMessage::ChatBroadcast { message: sys_msg });
    (StatusCode::OK, "ok").into_response()
}

/// Paylaşılan dosyayı HTTP Range (yarıda kalırsa devam etme!) + 16 KB pacing ile indirir.
async fn transfer_download_handler(
    Path((room_code, transfer_id)): Path<(String, String)>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let code = room_code.trim().to_uppercase();
    let path_opt = {
        let rooms = state.rooms.read().await;
        rooms.get(&code).and_then(|r| {
            r.transfers
                .iter()
                .find(|t| t.info.id == transfer_id)
                .map(|t| t.path.clone())
        })
    };

    let Some(path) = path_opt else {
        return (StatusCode::NOT_FOUND, "Paylaşılan dosya bulunamadı.").into_response();
    };
    serve_ranged_file(path, headers, state).await
}

async fn serve_ranged_file(
    path: PathBuf,
    headers: HeaderMap,
    state: Arc<AppState>,
) -> axum::response::Response {
    let mut file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(_) => {
            return (StatusCode::NOT_FOUND, "Dosya açılamadı.").into_response();
        }
    };

    let total_len = match file.metadata().await {
        Ok(m) => m.len(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    let content_type = guess_mime_type(&path);

    if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        let Some((start, end)) = parse_http_range(range_val, total_len) else {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{total_len}"))],
            )
                .into_response();
        };

        if file.seek(SeekFrom::Start(start)).await.is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }

        let chunk_len = end - start + 1;
        let stream = throttled_file_stream(file, chunk_len, state);

        return (
            StatusCode::PARTIAL_CONTENT,
            [
                (header::CONTENT_TYPE, content_type.to_string()),
                (header::ACCEPT_RANGES, "bytes".to_string()),
                (header::CONTENT_LENGTH, chunk_len.to_string()),
                (
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{end}/{total_len}"),
                ),
            ],
            Body::from_stream(stream),
        )
            .into_response();
    }

    let stream = throttled_file_stream(file, total_len, state);
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type.to_string()),
            (header::ACCEPT_RANGES, "bytes".to_string()),
            (header::CONTENT_LENGTH, total_len.to_string()),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

#[derive(Deserialize)]
struct TranscodeQuery {
    #[serde(default)]
    start: f64,
}

/// Jellyfin tarzı canlı GPU/CPU transcode endpoint'i (`/media/transcode?start=120.5`).
async fn transcoded_media_handler(
    State(state): State<Arc<AppState>>,
    Query(q): Query<TranscodeQuery>,
) -> impl IntoResponse {
    let Some(path) = state.get_hosted_file().await else {
        return (StatusCode::NOT_FOUND, "Yayınlanan yerel video yok.").into_response();
    };
    let profile = state.get_stream_profile().await;
    match transcode::spawn_transcode_stream(path, q.start.max(0.0), profile) {
        Ok(stream) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "video/x-matroska"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            Body::from_stream(stream),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

/// Dosyayı küçük 16 KB paketlerle pürüzsüz token-bucket zamanlamasıyla gönderir
/// (router bufferbloat ve Radmin/Discord ping şişmesini engeller).
fn throttled_file_stream(
    mut file: tokio::fs::File,
    mut remaining: u64,
    state: Arc<AppState>,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(4);

    tokio::spawn(async move {
        let mut buf = vec![0u8; 16 * 1024];
        let mut next_send = tokio::time::Instant::now();

        while remaining > 0 {
            let to_read = (buf.len() as u64).min(remaining) as usize;
            match file.read(&mut buf[..to_read]).await {
                Ok(0) => break,
                Ok(n) => {
                    remaining -= n as u64;
                    let limit_bps = state.get_max_upload_bps();
                    if limit_bps > 0 {
                        let now = tokio::time::Instant::now();
                        if next_send > now {
                            tokio::time::sleep_until(next_send).await;
                        } else {
                            next_send = now;
                        }
                        let micros = (n as u64).saturating_mul(1_000_000) / limit_bps;
                        next_send += Duration::from_micros(micros.max(200));
                    }
                    let chunk = Bytes::copy_from_slice(&buf[..n]);
                    if tx.send(Ok(chunk)).await.is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    break;
                }
            }
        }
    });

    tokio_stream::wrappers::ReceiverStream::new(rx)
}

fn parse_http_range(header_val: &str, total_len: u64) -> Option<(u64, u64)> {
    if total_len == 0 {
        return None;
    }
    let range = header_val.trim().strip_prefix("bytes=")?;
    let first = range.split(',').next()?.trim();
    let (start_str, end_str) = first.split_once('-')?;

    if start_str.is_empty() {
        let suffix: u64 = end_str.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix);
        return Some((start, total_len - 1));
    }

    let start: u64 = start_str.parse().ok()?;
    if start >= total_len {
        return None;
    }
    let end = if end_str.is_empty() {
        total_len - 1
    } else {
        end_str.parse::<u64>().ok()?.min(total_len - 1)
    };
    if start > end {
        return None;
    }
    Some((start, end))
}

fn guess_mime_type(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("mp4") | Some("m4v") => "video/mp4",
        Some("mkv") => "video/x-matroska",
        Some("webm") => "video/webm",
        Some("avi") => "video/x-msvideo",
        Some("mov") => "video/quicktime",
        Some("ts") => "video/mp2t",
        _ => "application/octet-stream",
    }
}

/// Harici altyazı (.ass/.srt/.vtt) dosyasını odada saklar ve odadaki herkese otomatik duyurur.
async fn subtitle_upload_handler(
    Path(room_code): Path<String>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    if body.is_empty() {
        return StatusCode::BAD_REQUEST;
    }

    let code = room_code.trim().to_uppercase();
    let file_name = headers
        .get("x-subtitle-name-hex")
        .and_then(|v| v.to_str().ok())
        .and_then(decode_header_utf8)
        .or_else(|| {
            headers
                .get("x-subtitle-name")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
        })
        .map(|s| sanitize_filename(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "altyazi.srt".to_string());

    let sender_name = headers
        .get("x-sender-name-hex")
        .and_then(|v| v.to_str().ok())
        .and_then(decode_header_utf8)
        .or_else(|| {
            headers
                .get("x-sender-name")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
        })
        .map(|s| sanitize_name(&s))
        .unwrap_or_else(|| "İzleyici".to_string());

    let mut rooms = state.rooms.write().await;
    let Some(room) = rooms.get_mut(&code) else {
        return StatusCode::NOT_FOUND;
    };

    let version = room.next_sub_version;
    room.next_sub_version += 1;

    let info = SharedSubtitle {
        version,
        file_name: file_name.clone(),
        sender_name: sender_name.clone(),
        download_path: format!("/subtitle/{code}?v={version}"),
    };

    room.subtitle = Some(StoredSubtitle {
        info: info.clone(),
        bytes: body,
    });

    let sys_msg = room.push_chat(
        "system".into(),
        "Sistem".into(),
        format!("{sender_name} ortak altyazı paylaştı: {file_name}"),
        true,
    );
    room.broadcast(&ServerMessage::SubtitleShared { subtitle: info });
    room.broadcast(&ServerMessage::ChatBroadcast { message: sys_msg });
    StatusCode::OK
}

async fn subtitle_download_handler(
    Path(room_code): Path<String>,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    let code = room_code.trim().to_uppercase();
    let rooms = state.rooms.read().await;
    let Some(room) = rooms.get(&code) else {
        return (StatusCode::NOT_FOUND, "Oda bulunamadı").into_response();
    };
    let Some(sub) = &room.subtitle else {
        return (StatusCode::NOT_FOUND, "Paylaşılan altyazı yok").into_response();
    };

    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        sub.bytes.clone(),
    )
        .into_response()
}

fn sanitize_filename(raw: &str) -> String {
    raw.chars()
        .filter(|c| !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .take(120)
        .collect::<String>()
        .trim()
        .to_string()
}

fn sanitize_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "İzleyici".to_string()
    } else {
        trimmed.chars().take(24).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_range_parsing() {
        assert_eq!(parse_http_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_http_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(parse_http_range("bytes=-200", 1000), Some((800, 999)));
        assert_eq!(parse_http_range("bytes=1000-1200", 1000), None);
        assert_eq!(parse_http_range("bytes=500-200", 1000), None);
    }
}
