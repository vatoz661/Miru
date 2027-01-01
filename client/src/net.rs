use std::path::PathBuf;
use std::time::Duration;

use eframe::egui;
use futures_util::{SinkExt, StreamExt};
use izleme_shared::{encode_header_utf8, now_unix_ms, ClientMessage, ServerMessage};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

#[derive(Debug)]
pub enum NetCommand {
    Connect {
        ws_url: String,
        initial_message: Option<ClientMessage>,
    },
    Disconnect,
    Send(ClientMessage),
    UploadSubtitle {
        upload_url: String,
        file_name: String,
        sender_name: String,
        bytes: Vec<u8>,
    },
    DownloadSubtitle {
        download_url: String,
        version: u64,
        file_name: String,
        sender_name: String,
    },
}

#[derive(Debug)]
pub enum NetEvent {
    Connecting,
    Connected,
    Disconnected(String),
    Message(ServerMessage),
    SubtitleUploaded {
        file_name: String,
    },
    SubtitleDownloaded {
        path: PathBuf,
        file_name: String,
        sender_name: String,
    },
    SubtitleError(String),
}

pub struct NetClient {
    cmd_tx: mpsc::UnboundedSender<NetCommand>,
    evt_rx: mpsc::UnboundedReceiver<NetEvent>,
}

impl NetClient {
    pub fn spawn(egui_ctx: egui::Context) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (evt_tx, evt_rx) = mpsc::unbounded_channel();

        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("Tokio runtime başlatılamadı");
            rt.block_on(network_loop(cmd_rx, evt_tx, egui_ctx));
        });

        Self { cmd_tx, evt_rx }
    }

    pub fn connect(&self, server_base_url: &str, initial_message: Option<ClientMessage>) {
        let ws_url = to_ws_url(server_base_url);
        let _ = self.cmd_tx.send(NetCommand::Connect {
            ws_url,
            initial_message,
        });
    }

    pub fn disconnect(&self) {
        let _ = self.cmd_tx.send(NetCommand::Disconnect);
    }

    pub fn send(&self, msg: ClientMessage) {
        let _ = self.cmd_tx.send(NetCommand::Send(msg));
    }

    pub fn upload_subtitle(
        &self,
        server_base_url: &str,
        room_code: &str,
        file_name: String,
        sender_name: String,
        bytes: Vec<u8>,
    ) {
        let upload_url = format!(
            "{}/subtitle/{}",
            to_http_base_url(server_base_url),
            room_code.trim().to_uppercase()
        );
        let _ = self.cmd_tx.send(NetCommand::UploadSubtitle {
            upload_url,
            file_name,
            sender_name,
            bytes,
        });
    }

    pub fn download_subtitle(
        &self,
        server_base_url: &str,
        download_path: &str,
        version: u64,
        file_name: String,
        sender_name: String,
    ) {
        let download_url = format!("{}{}", to_http_base_url(server_base_url), download_path);
        let _ = self.cmd_tx.send(NetCommand::DownloadSubtitle {
            download_url,
            version,
            file_name,
            sender_name,
        });
    }

    pub fn poll_events(&mut self) -> Vec<NetEvent> {
        let mut out = Vec::new();
        while let Ok(evt) = self.evt_rx.try_recv() {
            out.push(evt);
        }
        out
    }
}

pub fn to_http_base_url(input: &str) -> String {
    let trimmed = input.trim().trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if let Some(rest) = trimmed.strip_prefix("ws://") {
        format!("http://{rest}").trim_end_matches("/ws").to_string()
    } else if let Some(rest) = trimmed.strip_prefix("wss://") {
        format!("https://{rest}").trim_end_matches("/ws").to_string()
    } else {
        format!("http://{trimmed}")
    }
}

pub fn to_ws_url(input: &str) -> String {
    let base = to_http_base_url(input);
    if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}/ws")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}/ws")
    } else {
        format!("ws://{base}/ws")
    }
}

fn spawn_subtitle_upload(
    http: reqwest::Client,
    upload_url: String,
    file_name: String,
    sender_name: String,
    bytes: Vec<u8>,
    evt_tx: mpsc::UnboundedSender<NetEvent>,
    egui_ctx: egui::Context,
) {
    tokio::spawn(async move {
        let name_hex = encode_header_utf8(&file_name);
        let sender_hex = encode_header_utf8(&sender_name);
        let res = http
            .post(&upload_url)
            .header("x-subtitle-name-hex", name_hex)
            .header("x-sender-name-hex", sender_hex)
            .body(bytes)
            .send()
            .await;

        match res {
            Ok(resp) if resp.status().is_success() => {
                let _ = evt_tx.send(NetEvent::SubtitleUploaded { file_name });
            }
            Ok(resp) => {
                let _ = evt_tx.send(NetEvent::SubtitleError(format!(
                    "Altyazı paylaşılamadı (HTTP {}).",
                    resp.status()
                )));
            }
            Err(e) => {
                let _ = evt_tx.send(NetEvent::SubtitleError(format!(
                    "Altyazı yükleme hatası: {e}"
                )));
            }
        }
        egui_ctx.request_repaint();
    });
}

fn spawn_subtitle_download(
    http: reqwest::Client,
    download_url: String,
    version: u64,
    file_name: String,
    sender_name: String,
    evt_tx: mpsc::UnboundedSender<NetEvent>,
    egui_ctx: egui::Context,
) {
    tokio::spawn(async move {
        let res = http.get(&download_url).send().await;
        match res {
            Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                Ok(data) => {
                    let temp_dir = std::env::temp_dir().join("izleme_subs");
                    let _ = std::fs::create_dir_all(&temp_dir);
                    let safe_name: String = file_name
                        .chars()
                        .filter(|c| !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
                        .collect();
                    let dest = temp_dir.join(format!("v{version}_{safe_name}"));
                    match std::fs::write(&dest, &data) {
                        Ok(()) => {
                            let _ = evt_tx.send(NetEvent::SubtitleDownloaded {
                                path: dest,
                                file_name,
                                sender_name,
                            });
                        }
                        Err(e) => {
                            let _ = evt_tx.send(NetEvent::SubtitleError(format!(
                                "Altyazı kaydedilemedi: {e}"
                            )));
                        }
                    }
                }
                Err(e) => {
                    let _ = evt_tx.send(NetEvent::SubtitleError(format!(
                        "Altyazı okunamadı: {e}"
                    )));
                }
            },
            Ok(resp) => {
                let _ = evt_tx.send(NetEvent::SubtitleError(format!(
                    "Altyazı indirilemedi (HTTP {}).",
                    resp.status()
                )));
            }
            Err(e) => {
                let _ = evt_tx.send(NetEvent::SubtitleError(format!(
                    "Altyazı indirme hatası: {e}"
                )));
            }
        }
        egui_ctx.request_repaint();
    });
}

async fn network_loop(
    mut cmd_rx: mpsc::UnboundedReceiver<NetCommand>,
    evt_tx: mpsc::UnboundedSender<NetEvent>,
    egui_ctx: egui::Context,
) {
    let http = reqwest::Client::new();
    let notify = |tx: &mpsc::UnboundedSender<NetEvent>, evt: NetEvent| {
        let _ = tx.send(evt);
        egui_ctx.request_repaint();
    };

    while let Some(cmd) = cmd_rx.recv().await {
        let NetCommand::Connect {
            ws_url,
            initial_message,
        } = cmd
        else {
            continue;
        };

        notify(&evt_tx, NetEvent::Connecting);

        let conn_res = tokio_tungstenite::connect_async(&ws_url).await;
        let (ws_stream, _) = match conn_res {
            Ok(pair) => pair,
            Err(e) => {
                notify(
                    &evt_tx,
                    NetEvent::Disconnected(format!("Sunucuya bağlanılamadı: {e}")),
                );
                continue;
            }
        };

        notify(&evt_tx, NetEvent::Connected);
        let (mut ws_tx, mut ws_rx) = ws_stream.split();

        if let Ok(ping_json) = serde_json::to_string(&ClientMessage::Ping {
            client_time_ms: now_unix_ms(),
        }) {
            let _ = ws_tx.send(Message::Text(ping_json.into())).await;
        }
        if let Some(init_msg) = initial_message {
            if let Ok(json) = serde_json::to_string(&init_msg) {
                let _ = ws_tx.send(Message::Text(json.into())).await;
            }
        }

        let mut ping_interval = tokio::time::interval(Duration::from_secs(5));
        ping_interval.tick().await;

        let disconnect_reason: String;

        loop {
            tokio::select! {
                _ = ping_interval.tick() => {
                    if let Ok(json) = serde_json::to_string(&ClientMessage::Ping {
                        client_time_ms: now_unix_ms(),
                    }) {
                        if ws_tx.send(Message::Text(json.into())).await.is_err() {
                            disconnect_reason = "Sunucu bağlantısı koptu.".into();
                            break;
                        }
                    }
                }
                maybe_cmd = cmd_rx.recv() => {
                    match maybe_cmd {
                        Some(NetCommand::Send(msg)) => {
                            if let Ok(json) = serde_json::to_string(&msg) {
                                if ws_tx.send(Message::Text(json.into())).await.is_err() {
                                    disconnect_reason = "Mesaj gönderilemedi, bağlantı koptu.".into();
                                    break;
                                }
                            }
                        }
                        Some(NetCommand::UploadSubtitle {
                            upload_url,
                            file_name,
                            sender_name,
                            bytes,
                        }) => {
                            spawn_subtitle_upload(
                                http.clone(),
                                upload_url,
                                file_name,
                                sender_name,
                                bytes,
                                evt_tx.clone(),
                                egui_ctx.clone(),
                            );
                        }
                        Some(NetCommand::DownloadSubtitle {
                            download_url,
                            version,
                            file_name,
                            sender_name,
                        }) => {
                            spawn_subtitle_download(
                                http.clone(),
                                download_url,
                                version,
                                file_name,
                                sender_name,
                                evt_tx.clone(),
                                egui_ctx.clone(),
                            );
                        }
                        Some(NetCommand::Disconnect) | None => {
                            let _ = ws_tx.close().await;
                            disconnect_reason = "Bağlantı sonlandırıldı.".into();
                            break;
                        }
                        Some(NetCommand::Connect { .. }) => {
                            let _ = ws_tx.close().await;
                            disconnect_reason = "Yeniden bağlanılıyor...".into();
                            break;
                        }
                    }
                }
                maybe_ws = ws_rx.next() => {
                    match maybe_ws {
                        Some(Ok(Message::Text(text))) => {
                            if let Ok(server_msg) = serde_json::from_str::<ServerMessage>(&text) {
                                notify(&evt_tx, NetEvent::Message(server_msg));
                            }
                        }
                        Some(Ok(Message::Close(_))) | None => {
                            disconnect_reason = "Sunucu bağlantıyı kapattı.".into();
                            break;
                        }
                        Some(Err(e)) => {
                            disconnect_reason = format!("Bağlantı hatası: {e}");
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }

        notify(&evt_tx, NetEvent::Disconnected(disconnect_reason));
    }
}
