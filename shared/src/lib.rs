use serde::{Deserialize, Serialize};

/// Bir odada oynatılan medya kaynağının türü.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MediaSource {
    /// Henüz medya seçilmedi.
    None,
    /// İki tarafta da bulunan yerel dosya (sadece dosya adı paylaşılır, 0 bant genişliği).
    LocalFile {
        file_name: String,
        duration_secs: Option<f64>,
    },
    /// Dosya sadece ev sahibinde (host) bulunur; doğrudan veya Jellyfin tarzı canlı transcode ile akıtılır.
    HostStream {
        file_name: String,
        media_path: String,
        /// true ise sunucu canlı GPU/CPU transcode yapıyor (ileri/geri sarma `?start=` ile yapılır).
        #[serde(default)]
        transcode: bool,
    },
    /// YouTube, direkt video URL'si veya HLS (.m3u8) linki.
    Url {
        url: String,
        title: Option<String>,
    },
    /// WebRTC (UDP, sistem sesli) canlı ekran paylaşımı aktif.
    WebRtcShare {
        host_id: String,
        host_name: String,
    },
}

/// Bir kullanıcının oda içi durumu.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoomUser {
    pub id: String,
    pub name: String,
    pub is_host: bool,
    pub is_buffering: bool,
    pub local_file_ready: bool,
    pub rtt_ms: Option<u64>,
}

/// Gerçek zamanlı oynatma senkronizasyon durumu.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlaybackState {
    pub media: MediaSource,
    pub is_playing: bool,
    /// Referans oynatma konumu (saniye).
    pub position_secs: f64,
    /// Oynatma hızı (ör. 1.0, 1.25, 1.5).
    pub speed: f64,
    /// Bu durumun sunucu tarafından kaydedildiği Unix milisaniye zaman damgası.
    pub updated_at_ms: u64,
    /// Her senkronizasyon eyleminde artan sıra numarası (eski/yankı paketleri engeller).
    #[serde(default)]
    pub seq: u64,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            media: MediaSource::None,
            is_playing: false,
            position_secs: 0.0,
            speed: 1.0,
            updated_at_ms: 0,
            seq: 0,
        }
    }
}

impl PlaybackState {
    /// Sunucu zamanına göre şu anki beklenen video pozisyonunu hesaplar (gecikme telafili).
    pub fn estimated_position(&self, now_server_ms: u64) -> f64 {
        if !self.is_playing || self.updated_at_ms == 0 {
            return self.position_secs.max(0.0);
        }
        let elapsed_secs = now_server_ms.saturating_sub(self.updated_at_ms) as f64 / 1000.0;
        (self.position_secs + elapsed_secs * self.speed).max(0.0)
    }
}

/// Oda sohbet mesajı.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatMessage {
    pub id: u64,
    pub sender_id: String,
    pub sender_name: String,
    pub text: String,
    pub timestamp_ms: u64,
    pub is_system: bool,
}

/// Odada paylaşılan harici altyazı bilgisi.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SharedSubtitle {
    pub version: u64,
    pub file_name: String,
    pub sender_name: String,
    pub download_path: String,
}

/// Odada paylaşılan indirilebilir dosya bilgisi (çift yönlü: Ev Sahibi <-> Arkadaş).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SharedFileTransfer {
    pub id: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub sender_name: String,
    pub download_path: String,
    pub created_at_ms: u64,
}

/// Odanın tüm anlık özeti.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoomSnapshot {
    pub room_code: String,
    pub users: Vec<RoomUser>,
    pub playback: PlaybackState,
    pub chat_history: Vec<ChatMessage>,
    #[serde(default)]
    pub active_subtitle: Option<SharedSubtitle>,
    #[serde(default)]
    pub shared_files: Vec<SharedFileTransfer>,
}

/// WebRTC UDP ekran paylaşımı sinyal verisi (SDP Offer/Answer veya ICE Candidate).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "signal_kind", rename_all = "snake_case")]
pub enum WebRtcPayload {
    /// İzleyici yayına bağlanmaya hazır olduğunu bildirir.
    ViewerReady,
    /// Yayıncı SDP teklifi gönderir.
    Offer { sdp: String },
    /// İzleyici SDP cevabı gönderir.
    Answer { sdp: String },
    /// ICE adayı (Radmin VPN 26.x.x.x UDP doğrudan bağlantısı için).
    IceCandidate { candidate: String },
    /// Yayın durduruldu.
    Ended,
}

/// İstemciden sunucuya giden WebSocket mesajları.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    CreateRoom {
        username: String,
        password: Option<String>,
    },
    JoinRoom {
        room_code: String,
        username: String,
        password: Option<String>,
    },
    LeaveRoom,
    SendChat {
        text: String,
    },
    SyncAction {
        is_playing: bool,
        position_secs: f64,
        speed: f64,
        /// Kullanıcı açıkça ileri/geri sardıysa true (karşı tarafta eşiksiz kesin seek uygular).
        #[serde(default)]
        is_seek: bool,
    },
    /// Ev sahibinin her 5 saniyede bir gönderdiği hafif referans zamanı (tek taraflı kaymayı kendi onarır).
    Heartbeat {
        is_playing: bool,
        position_secs: f64,
        speed: f64,
    },
    SetMedia {
        media: MediaSource,
    },
    UpdateStatus {
        is_buffering: bool,
        local_file_ready: bool,
    },
    Ping {
        client_time_ms: u64,
    },
    /// Paylaşılan bir dosyayı listeden kaldırır.
    RemoveSharedFile {
        transfer_id: String,
    },
    /// Tarayıcı WebRTC ekran paylaşımı sinyal odasına katılır.
    JoinShareChannel {
        room_code: String,
        role: String,
    },
    /// WebRTC SDP/ICE sinyali iletir.
    WebRtcSignal {
        room_code: String,
        payload: WebRtcPayload,
    },
}

/// Sunucudan istemciye giden WebSocket mesajları.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    RoomJoined {
        your_user_id: String,
        snapshot: RoomSnapshot,
        server_time_ms: u64,
    },
    UsersUpdated {
        users: Vec<RoomUser>,
    },
    PlaybackUpdated {
        playback: PlaybackState,
        actor_id: String,
        actor_name: String,
        server_time_ms: u64,
        /// true ise alıcı beklemeden kesin seek uygular; false ise sadece büyük kaymada düzeltir.
        #[serde(default)]
        is_seek: bool,
        /// true ise periyodik nabız güncellemesidir (OSD bildirimi basmaz).
        #[serde(default)]
        is_heartbeat: bool,
    },
    ChatBroadcast {
        message: ChatMessage,
    },
    SubtitleShared {
        subtitle: SharedSubtitle,
    },
    FileTransferAdded {
        file: SharedFileTransfer,
    },
    FileTransferRemoved {
        transfer_id: String,
    },
    Pong {
        client_time_ms: u64,
        server_time_ms: u64,
    },
    WebRtcSignal {
        from_id: String,
        payload: WebRtcPayload,
    },
    Error {
        message: String,
    },
}

/// Geçerli Unix zaman damgasını milisaniye cinsinden döndürür.
pub fn now_unix_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Türkçe / Japonca / boşluk içeren dosya ve kullanıcı adlarını HTTP header güvenli ASCII hex'e çevirir.
pub fn encode_header_utf8(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.as_bytes() {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// `encode_header_utf8` ile kodlanmış ASCII hex metnini tekrar UTF-8'e çözer.
pub fn decode_header_utf8(hex: &str) -> Option<String> {
    let bytes = hex.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimated_position_advances_only_when_playing() {
        let paused = PlaybackState {
            media: MediaSource::Url {
                url: "https://example.com/a.mp4".into(),
                title: None,
            },
            is_playing: false,
            position_secs: 42.5,
            speed: 1.0,
            updated_at_ms: 10_000,
            seq: 1,
        };
        assert!((paused.estimated_position(15_000) - 42.5).abs() < 1e-6);

        let playing = PlaybackState {
            is_playing: true,
            speed: 1.5,
            ..paused
        };
        assert!((playing.estimated_position(14_000) - 48.5).abs() < 1e-6);
    }

    #[test]
    fn protocol_roundtrip_json() {
        let msg = ClientMessage::CreateRoom {
            username: "Alice".into(),
            password: Some("1234".into()),
        };
        let encoded = serde_json::to_string(&msg).unwrap();
        let decoded: ClientMessage = serde_json::from_str(&encoded).unwrap();
        match decoded {
            ClientMessage::CreateRoom { username, password } => {
                assert_eq!(username, "Alice");
                assert_eq!(password.as_deref(), Some("1234"));
            }
            _ => panic!("Beklenmeyen mesaj tipi"),
        }
    }

    #[test]
    fn header_utf8_roundtrip_turkish_and_japanese() {
        let original = "Bölüm 01 — Türkçe [進撃の巨人].ass";
        let enc = encode_header_utf8(original);
        assert!(enc.is_ascii());
        assert_eq!(decode_header_utf8(&enc).as_deref(), Some(original));
    }
}
