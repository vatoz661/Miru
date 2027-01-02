use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use izleme_shared::{
    now_unix_ms, ChatMessage, MediaSource, PlaybackState, RoomSnapshot, RoomUser, ServerMessage,
    SharedFileTransfer, SharedSubtitle,
};
use rand::Rng;
use tokio::sync::{mpsc, RwLock};

use crate::transcode::StreamProfile;

const MAX_CHAT_HISTORY: usize = 100;
/// Varsayılan upload sınırı: 8 Mbps (1 MB/sn) — Radmin VPN ping şişmesini (bufferbloat) engeller.
pub const DEFAULT_MAX_UPLOAD_BYTES_PER_SEC: u64 = 1_000_000;

pub type UserTx = mpsc::UnboundedSender<ServerMessage>;

pub struct ConnectedMember {
    pub info: RoomUser,
    pub tx: UserTx,
}

pub struct StoredSubtitle {
    pub info: SharedSubtitle,
    pub bytes: Bytes,
}

pub struct StoredFileTransfer {
    pub info: SharedFileTransfer,
    pub path: PathBuf,
    /// true ise geçici staging dosyasıdır (oda kapanınca diskten temizlenir).
    pub is_temp_staged: bool,
}

pub struct Room {
    pub code: String,
    pub password: Option<String>,
    pub members: HashMap<String, ConnectedMember>,
    /// Tarayıcı WebRTC ekran paylaşımı sekmeleri (peer_id -> tx).
    pub share_peers: HashMap<String, UserTx>,
    pub playback: PlaybackState,
    pub chat_history: VecDeque<ChatMessage>,
    pub next_chat_id: u64,
    pub subtitle: Option<StoredSubtitle>,
    pub next_sub_version: u64,
    pub transfers: Vec<StoredFileTransfer>,
}

impl Room {
    pub fn new(code: String, password: Option<String>) -> Self {
        Self {
            code,
            password,
            members: HashMap::new(),
            share_peers: HashMap::new(),
            playback: PlaybackState::default(),
            chat_history: VecDeque::new(),
            next_chat_id: 1,
            subtitle: None,
            next_sub_version: 1,
            transfers: Vec::new(),
        }
    }

    pub fn cleanup_temp_transfers(&mut self) {
        for tr in self.transfers.drain(..) {
            if tr.is_temp_staged {
                let _ = std::fs::remove_file(&tr.path);
            }
        }
    }

    pub fn users_list(&self) -> Vec<RoomUser> {
        let mut users: Vec<RoomUser> = self.members.values().map(|m| m.info.clone()).collect();
        users.sort_by(|a, b| b.is_host.cmp(&a.is_host).then(a.name.cmp(&b.name)));
        users
    }

    pub fn snapshot(&self) -> RoomSnapshot {
        RoomSnapshot {
            room_code: self.code.clone(),
            users: self.users_list(),
            playback: self.playback.clone(),
            chat_history: self.chat_history.iter().cloned().collect(),
            active_subtitle: self.subtitle.as_ref().map(|s| s.info.clone()),
            shared_files: self.transfers.iter().map(|t| t.info.clone()).collect(),
        }
    }

    pub fn broadcast(&self, msg: &ServerMessage) {
        for member in self.members.values() {
            let _ = member.tx.send(msg.clone());
        }
    }

    /// Komutu gönderen kişi HARİÇ odadaki diğer herkese gönderir (senkronizasyon yankısını önler).
    pub fn broadcast_except(&self, exclude_user_id: &str, msg: &ServerMessage) {
        for (id, member) in &self.members {
            if id != exclude_user_id {
                let _ = member.tx.send(msg.clone());
            }
        }
    }

    pub fn push_chat(
        &mut self,
        sender_id: String,
        sender_name: String,
        text: String,
        is_system: bool,
    ) -> ChatMessage {
        let msg = ChatMessage {
            id: self.next_chat_id,
            sender_id,
            sender_name,
            text,
            timestamp_ms: now_unix_ms(),
            is_system,
        };
        self.next_chat_id += 1;
        if self.chat_history.len() >= MAX_CHAT_HISTORY {
            self.chat_history.pop_front();
        }
        self.chat_history.push_back(msg.clone());
        msg
    }
}

pub struct AppState {
    pub rooms: RwLock<HashMap<String, Room>>,
    pub hosted_file: RwLock<Option<PathBuf>>,
    pub stream_profile: RwLock<StreamProfile>,
    /// Tek PC dosya yayınında upload hız sınırı (byte/sn). 0 = sınırsız.
    pub max_upload_bps: AtomicU64,
}

impl AppState {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            rooms: RwLock::new(HashMap::new()),
            hosted_file: RwLock::new(None),
            stream_profile: RwLock::new(StreamProfile::P720_2500k),
            max_upload_bps: AtomicU64::new(DEFAULT_MAX_UPLOAD_BYTES_PER_SEC),
        })
    }

    pub async fn get_hosted_file(&self) -> Option<PathBuf> {
        self.hosted_file.read().await.clone()
    }

    pub async fn get_stream_profile(&self) -> StreamProfile {
        *self.stream_profile.read().await
    }

    pub fn set_max_upload_bps(&self, bytes_per_sec: u64) {
        self.max_upload_bps.store(bytes_per_sec, Ordering::Relaxed);
    }

    pub fn get_max_upload_bps(&self) -> u64 {
        self.max_upload_bps.load(Ordering::Relaxed)
    }

    pub async fn create_room(
        &self,
        user_id: String,
        username: String,
        password: Option<String>,
        tx: UserTx,
    ) -> RoomSnapshot {
        let mut rooms = self.rooms.write().await;
        let code = loop {
            let candidate = generate_room_code();
            if !rooms.contains_key(&candidate) {
                break candidate;
            }
        };

        let clean_pass = password.and_then(|p| {
            let trimmed = p.trim().to_string();
            if trimmed.is_empty() { None } else { Some(trimmed) }
        });

        let mut room = Room::new(code.clone(), clean_pass);
        let member = ConnectedMember {
            info: RoomUser {
                id: user_id.clone(),
                name: username.clone(),
                is_host: true,
                is_buffering: false,
                local_file_ready: false,
                rtt_ms: None,
            },
            tx,
        };
        room.members.insert(user_id, member);
        room.push_chat(
            "system".into(),
            "Sistem".into(),
            format!("{username} odayı oluşturdu. Oda kodu: {code}"),
            true,
        );

        let snapshot = room.snapshot();
        rooms.insert(code, room);
        snapshot
    }

    pub async fn join_room(
        &self,
        room_code: &str,
        user_id: String,
        username: String,
        password: Option<String>,
        tx: UserTx,
    ) -> Result<RoomSnapshot, String> {
        let code = room_code.trim().to_uppercase();
        let mut rooms = self.rooms.write().await;
        let room = rooms
            .get_mut(&code)
            .ok_or_else(|| format!("'{code}' kodlu oda bulunamadı."))?;

        if let Some(expected) = &room.password {
            let provided = password.unwrap_or_default();
            if expected != provided.trim() {
                return Err("Oda şifresi hatalı.".into());
            }
        }

        let member = ConnectedMember {
            info: RoomUser {
                id: user_id.clone(),
                name: username.clone(),
                is_host: room.members.is_empty(),
                is_buffering: false,
                local_file_ready: false,
                rtt_ms: None,
            },
            tx,
        };
        room.members.insert(user_id, member);

        let sys_msg = room.push_chat(
            "system".into(),
            "Sistem".into(),
            format!("{username} odaya katıldı."),
            true,
        );
        let users = room.users_list();
        let snapshot = room.snapshot();

        room.broadcast(&ServerMessage::UsersUpdated { users });
        room.broadcast(&ServerMessage::ChatBroadcast { message: sys_msg });

        Ok(snapshot)
    }

    pub async fn leave_room(&self, room_code: &str, user_id: &str) {
        let mut rooms = self.rooms.write().await;
        let Some(room) = rooms.get_mut(room_code) else {
            return;
        };

        if let Some(removed) = room.members.remove(user_id) {
            if room.members.is_empty() && room.share_peers.is_empty() {
                room.cleanup_temp_transfers();
                rooms.remove(room_code);
                return;
            }

            if removed.info.is_host {
                if let Some(next_host) = room.members.values_mut().next() {
                    next_host.info.is_host = true;
                }
            }

            if let MediaSource::WebRtcShare { host_id, .. } = &room.playback.media {
                if host_id == user_id {
                    room.playback.media = MediaSource::None;
                    room.playback.is_playing = false;
                    room.playback.seq += 1;
                    room.playback.updated_at_ms = now_unix_ms();
                    room.broadcast(&ServerMessage::PlaybackUpdated {
                        playback: room.playback.clone(),
                        actor_id: user_id.to_string(),
                        actor_name: removed.info.name.clone(),
                        server_time_ms: now_unix_ms(),
                        is_seek: false,
                        is_heartbeat: false,
                    });
                }
            }

            let sys_msg = room.push_chat(
                "system".into(),
                "Sistem".into(),
                format!("{} odadan ayrıldı.", removed.info.name),
                true,
            );
            let users = room.users_list();
            room.broadcast(&ServerMessage::UsersUpdated { users });
            room.broadcast(&ServerMessage::ChatBroadcast { message: sys_msg });
        }
    }
}

fn generate_room_code() -> String {
    const CHARSET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::thread_rng();
    (0..6)
        .map(|_| {
            let idx = rng.gen_range(0..CHARSET.len());
            CHARSET[idx] as char
        })
        .collect()
}

pub fn generate_user_id() -> String {
    let mut rng = rand::thread_rng();
    format!("u{:08x}", rng.gen::<u32>())
}
