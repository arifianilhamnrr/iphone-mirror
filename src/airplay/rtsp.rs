//! AirPlay / RAOP RTSP control server (handles `/info`, `/pair-setup`,
//! `/pair-verify`, `/fp-setup`, `SETUP`, `RECORD`, `GET_PARAMETER`, `SET_PARAMETER`,
//! `POST /feedback`, `FLUSH`, `OPTIONS`, `TEARDOWN`).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use plist::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::airplay::audio_stream::AudioStreamListener;
use crate::airplay::crypto::{
    derive_session_aes_key, derive_video_key_iv, PairVerifyState, ServerIdentity,
};
use crate::airplay::playfair::FairPlayState;
use crate::airplay::video_stream::VideoStreamListener;
use crate::audio::ring_buffer::PcmRing;
use crate::codec::decoder::DecodedFrame;
use crate::input::coordinate_mapper::DisplayRotation;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AirPlayResolution {
    R720p,
    #[default]
    R1080p,
    R1440p,
    R2160p,
}

impl AirPlayResolution {
    pub fn from_str_id(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "720p" | "hd" | "r720p" => Self::R720p,
            "1440p" | "qhd" | "r1440p" => Self::R1440p,
            "2160p" | "4k" | "uhd" | "r2160p" => Self::R2160p,
            _ => Self::R1080p,
        }
    }

    pub fn from_env() -> Self {
        std::env::var("IPHONE_MIRROR_AIRPLAY_RESOLUTION")
            .ok()
            .as_deref()
            .map(Self::from_str_id)
            .unwrap_or_default()
    }

    pub fn dimensions(self) -> (u64, u64) {
        match self {
            Self::R720p => (1280, 720),
            Self::R1080p => (1920, 1080),
            Self::R1440p => (2560, 1440),
            Self::R2160p => (3840, 2160),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::R720p => "720p",
            Self::R1080p => "1080p",
            Self::R1440p => "1440p",
            Self::R2160p => "4K",
        }
    }
}

pub fn airplay_fps_from_env() -> u64 {
    match std::env::var("IPHONE_MIRROR_AIRPLAY_FPS").ok().as_deref() {
        Some("30") => 30,
        _ => 60,
    }
}

pub struct AirPlayCallbacks {
    pub frame_tx: mpsc::Sender<DecodedFrame>,
    pub frame_count: Arc<AtomicU64>,
    pub audio_ring: Arc<PcmRing>,
    pub orientation_cb: Arc<dyn Fn(DisplayRotation) + Send + Sync>,
    pub receiver_name: String,
    pub device_id: String,
    pub resolution: AirPlayResolution,
    pub max_fps: u64,
}

pub struct RtspServer {
    pub port: u16,
    listener: TcpListener,
    identity: Arc<ServerIdentity>,
}

impl RtspServer {
    /// Binds TCP port 7000 (dual-stack `[::]` then `0.0.0.0`) if available,
    /// otherwise falls back to an ephemeral port.
    pub async fn bind() -> Result<Self> {
        let listener = match TcpListener::bind("[::]:7000").await {
            Ok(l) => l,
            Err(_) => match TcpListener::bind("0.0.0.0:7000").await {
                Ok(l) => l,
                Err(err) => {
                    warn!("Port 7000 unavailable ({err}); binding ephemeral AirPlay RTSP port");
                    match TcpListener::bind("[::]:0").await {
                        Ok(l) => l,
                        Err(_) => TcpListener::bind("0.0.0.0:0")
                            .await
                            .context("Failed to bind fallback AirPlay RTSP listener")?,
                    }
                }
            },
        };
        let port = listener.local_addr()?.port();
        Ok(Self {
            port,
            listener,
            identity: Arc::new(ServerIdentity::generate()),
        })
    }

    pub fn device_id(&self) -> String {
        self.identity.device_id()
    }

    pub fn public_key_hex(&self) -> String {
        self.identity.public_key_hex()
    }

    pub async fn serve(
        self,
        callbacks: Arc<AirPlayCallbacks>,
        mut shutdown: watch::Receiver<bool>,
    ) {
        info!(port = self.port, "AirPlay RTSP server listening");
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    // A send error means the sender was dropped; treat that as a
                    // shutdown too so the loop cannot spin on a closed channel.
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                res = self.listener.accept() => {
                    match res {
                        Ok((stream, addr)) => {
                            let id = Arc::clone(&self.identity);
                            let cb = Arc::clone(&callbacks);
                            let sd = shutdown.clone();
                            tokio::spawn(async move {
                                if let Err(err) = handle_rtsp_connection(stream, addr, id, cb, sd).await {
                                    debug!(%addr, "AirPlay RTSP session ended: {err}");
                                }
                            });
                        }
                        Err(err) => {
                            warn!("AirPlay RTSP accept error: {err}");
                            break;
                        }
                    }
                }
            }
        }
    }
}

struct SessionState {
    pair_verify: PairVerifyState,
    fairplay: FairPlayState,
    aes_key: Option<[u8; 16]>,
    aes_iv: Option<[u8; 16]>,
    ntp_port: Option<u16>,
    stream_shutdown: watch::Sender<bool>,
    audio_shutdown: Option<watch::Sender<bool>>,
}

impl SessionState {
    fn new() -> Self {
        let (stream_shutdown, _) = watch::channel(false);
        Self {
            pair_verify: PairVerifyState::new(),
            fairplay: FairPlayState::new(),
            aes_key: None,
            aes_iv: None,
            ntp_port: None,
            stream_shutdown,
            audio_shutdown: None,
        }
    }

    fn shutdown_streams(&mut self) {
        let _ = self.stream_shutdown.send(true);
        if let Some(audio_sd) = self.audio_shutdown.take() {
            let _ = audio_sd.send(true);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct RtspRequest {
    method: String,
    path: String,
    proto: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

/// Largest request/header line accepted before the peer is dropped. RTSP lines
/// are short; without this cap a client that never sends a newline can grow the
/// read buffer until the receiver runs out of memory.
const MAX_LINE_BYTES: usize = 8 * 1024;
/// Upper bound on header lines per request.
const MAX_HEADERS: usize = 64;

/// Read one `\n`-terminated line into `out`, bailing if it exceeds
/// `MAX_LINE_BYTES` without a terminator. Returns the number of bytes read.
async fn read_line_limited(
    reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    out: &mut Vec<u8>,
) -> Result<usize> {
    let start = out.len();
    let n = reader
        .take(MAX_LINE_BYTES as u64)
        .read_until(b'\n', out)
        .await?;
    if n == MAX_LINE_BYTES && !out.ends_with(b"\n") {
        anyhow::bail!("RTSP line exceeds {MAX_LINE_BYTES} bytes");
    }
    debug_assert_eq!(out.len() - start, n);
    Ok(n)
}

fn trim_crlf(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && (bytes[end - 1] == b'\r' || bytes[end - 1] == b'\n') {
        end -= 1;
    }
    &bytes[..end]
}

async fn read_rtsp_request(
    reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
) -> Result<Option<RtspRequest>> {
    let mut request_line = Vec::new();
    let n = read_line_limited(reader, &mut request_line).await?;
    if n == 0 {
        return Ok(None);
    }
    let line = String::from_utf8_lossy(trim_crlf(&request_line));
    if line.is_empty() {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    let proto = parts.next().unwrap_or("RTSP/1.0").to_string();

    let mut headers = HashMap::new();
    loop {
        if headers.len() >= MAX_HEADERS {
            anyhow::bail!("RTSP request carries more than {MAX_HEADERS} headers");
        }
        let mut hline = Vec::new();
        let hn = read_line_limited(reader, &mut hline).await?;
        if hn == 0 {
            break;
        }
        let trimmed = String::from_utf8_lossy(trim_crlf(&hline)).into_owned();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if content_len > 16 * 1024 * 1024 {
        anyhow::bail!("RTSP Content-Length too large: {content_len}");
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body).await?;
    }

    Ok(Some(RtspRequest {
        method,
        path,
        proto,
        headers,
        body,
    }))
}

async fn handle_rtsp_connection(
    stream: TcpStream,
    addr: SocketAddr,
    identity: Arc<ServerIdentity>,
    callbacks: Arc<AirPlayCallbacks>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let _ = stream.set_nodelay(true);
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut state = SessionState::new();
    info!(%addr, "AirPlay RTSP client connected");

    // Drive the request loop to completion, then always tear down the media
    // streams. Returning early on an I/O error used to leak the NTP timing task
    // (its shutdown sender stayed un-signalled), which then spun at 100% CPU.
    let outcome: Result<()> = loop {
        let req = tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break Ok(());
                }
                continue;
            }
            res = read_rtsp_request(&mut reader) => match res {
                Ok(Some(r)) => r,
                Ok(None) => break Ok(()),
                Err(err) => break Err(err),
            }
        };

        let cseq = req.headers.get("cseq").cloned();
        let response = dispatch_request(&req, addr, &mut state, &identity, &callbacks).await;
        let proto = if req.proto.starts_with("HTTP/") {
            "RTSP/1.0"
        } else {
            &req.proto
        };

        let mut header_bytes = format!(
            "{proto} {} {}\r\nServer: AirTunes/220.68\r\n",
            response.status, response.reason
        );
        if let Some(cs) = cseq {
            header_bytes.push_str(&format!("CSeq: {cs}\r\n"));
        }
        if !response.body.is_empty() {
            header_bytes.push_str(&format!("Content-Length: {}\r\n", response.body.len()));
        }
        for (k, v) in response.headers {
            header_bytes.push_str(&format!("{k}: {v}\r\n"));
        }
        header_bytes.push_str("\r\n");

        if let Err(err) = write_half.write_all(header_bytes.as_bytes()).await {
            break Err(err.into());
        }
        if !response.body.is_empty() {
            if let Err(err) = write_half.write_all(&response.body).await {
                break Err(err.into());
            }
        }
        if let Err(err) = write_half.flush().await {
            break Err(err.into());
        }
    };

    state.shutdown_streams();
    outcome
}

struct RtspResponse {
    status: u16,
    reason: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl RtspResponse {
    fn ok() -> Self {
        Self {
            status: 200,
            reason: "OK",
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn bad_request() -> Self {
        Self {
            status: 400,
            reason: "Bad Request",
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn with_body(mut self, content_type: &'static str, body: Vec<u8>) -> Self {
        self.headers
            .push(("Content-Type", content_type.to_string()));
        self.body = body;
        self
    }
}

async fn dispatch_request(
    req: &RtspRequest,
    peer_addr: SocketAddr,
    state: &mut SessionState,
    identity: &ServerIdentity,
    callbacks: &Arc<AirPlayCallbacks>,
) -> RtspResponse {
    let path_base = req.path.split('?').next().unwrap_or(&req.path);
    info!(method = %req.method, path = %req.path, len = req.body.len(), "AirPlay RTSP request");

    match (req.method.as_str(), path_base) {
        ("OPTIONS", _) => {
            let mut resp = RtspResponse::ok();
            resp.headers.push((
                "Public",
                "SETUP, RECORD, FLUSH, TEARDOWN, OPTIONS, GET_PARAMETER, SET_PARAMETER".to_string(),
            ));
            resp
        }
        ("GET", "/info") => {
            let bplist = build_info_plist_with_display(
                &callbacks.receiver_name,
                &callbacks.device_id,
                &identity.public_key_bytes(),
                callbacks.resolution,
                callbacks.max_fps,
            );
            RtspResponse::ok().with_body("application/x-apple-binary-plist", bplist)
        }
        ("POST", "/pair-setup") => RtspResponse::ok().with_body(
            "application/octet-stream",
            identity.public_key_bytes().to_vec(),
        ),
        ("POST", "/pair-verify") => {
            if req.body.len() < 4 {
                return RtspResponse::bad_request();
            }
            match req.body[0] {
                1 => match state.pair_verify.step1(&req.body, &identity.signing_key) {
                    Ok(reply) => {
                        RtspResponse::ok().with_body("application/octet-stream", reply.to_vec())
                    }
                    Err(err) => {
                        warn!("pair-verify stage 1 failed: {err}");
                        RtspResponse::bad_request()
                    }
                },
                0 => match state.pair_verify.step2(&req.body) {
                    Ok(()) => RtspResponse::ok().with_body("application/octet-stream", Vec::new()),
                    Err(err) => {
                        warn!("pair-verify stage 2 failed: {err}");
                        RtspResponse::bad_request()
                    }
                },
                _ => RtspResponse::bad_request(),
            }
        }
        ("POST", "/fp-setup") => match req.body.len() {
            16 => match state.fairplay.setup(&req.body) {
                Ok(reply) => {
                    RtspResponse::ok().with_body("application/octet-stream", reply.to_vec())
                }
                Err(err) => {
                    warn!("fp-setup stage 1 failed: {err}");
                    RtspResponse::bad_request()
                }
            },
            164 => match state.fairplay.handshake(&req.body) {
                Ok(reply) => {
                    RtspResponse::ok().with_body("application/octet-stream", reply.to_vec())
                }
                Err(err) => {
                    warn!("fp-setup stage 2 failed: {err}");
                    RtspResponse::bad_request()
                }
            },
            len => {
                warn!("Invalid /fp-setup body length: {len}");
                RtspResponse::bad_request()
            }
        },
        ("SETUP", _) => handle_setup(&req.body, peer_addr, state, callbacks).await,
        ("RECORD", _) => {
            let mut resp = RtspResponse::ok();
            resp.headers.push(("Audio-Latency", "11025".to_string()));
            resp.headers
                .push(("Audio-Jack-Status", "connected; type=analog".to_string()));
            resp
        }
        ("GET_PARAMETER", _) => {
            if let Ok(text) = std::str::from_utf8(&req.body) {
                if text.starts_with("volume") {
                    return RtspResponse::ok()
                        .with_body("text/parameters", b"volume: 0.000000\r\n".to_vec());
                }
            }
            RtspResponse::ok()
        }
        ("SET_PARAMETER", _) | ("FLUSH", _) | ("POST", "/feedback") => RtspResponse::ok(),
        ("TEARDOWN", _) => {
            state.shutdown_streams();
            RtspResponse::ok()
        }
        _ => RtspResponse::ok(),
    }
}

fn plist_as_u64(value: &Value) -> Option<u64> {
    value
        .as_unsigned_integer()
        .or_else(|| value.as_signed_integer().map(|signed| signed as u64))
}

async fn handle_setup(
    body: &[u8],
    peer_addr: SocketAddr,
    state: &mut SessionState,
    callbacks: &Arc<AirPlayCallbacks>,
) -> RtspResponse {
    let root = match Value::from_reader(Cursor::new(body)) {
        Ok(Value::Dictionary(dict)) => dict,
        Ok(_) => {
            warn!("SETUP payload is not a plist dictionary");
            return RtspResponse::bad_request();
        }
        Err(err) => {
            warn!("Failed to parse SETUP binary plist: {err}");
            return RtspResponse::bad_request();
        }
    };

    let mut res_dict = plist::Dictionary::new();

    if let (Some(Value::Data(ekey)), Some(Value::Data(eiv))) = (root.get("ekey"), root.get("eiv")) {
        if eiv.len() != 16 || ekey.len() != 72 {
            warn!(
                eiv = eiv.len(),
                ekey = ekey.len(),
                "Invalid SETUP ekey/eiv size"
            );
            return RtspResponse::bad_request();
        }
        let fp_key = match state.fairplay.decrypt_key(ekey) {
            Ok(k) => k,
            Err(err) => {
                warn!("FairPlay key decryption failed: {err}");
                return RtspResponse::bad_request();
            }
        };
        let session_key = derive_session_aes_key(fp_key, state.pair_verify.ecdh_secret());
        let mut iv = [0u8; 16];
        iv.copy_from_slice(eiv);
        state.aes_key = Some(session_key);
        state.aes_iv = Some(iv);

        let timing_rport = root.get("timingPort").and_then(plist_as_u64).unwrap_or(0) as u16;
        let ntp_port = match state.ntp_port {
            Some(p) => p,
            None => {
                match spawn_ntp_client(peer_addr, timing_rport, state.stream_shutdown.subscribe())
                    .await
                {
                    Ok(p) => {
                        state.ntp_port = Some(p);
                        p
                    }
                    Err(err) => {
                        warn!("Failed to bind AirPlay NTP timing socket: {err}");
                        0
                    }
                }
            }
        };
        res_dict.insert(
            "timingPort".into(),
            Value::Integer((ntp_port as u64).into()),
        );
        res_dict.insert("eventPort".into(), Value::Integer(0u64.into()));
    }

    if let Some(Value::Array(streams)) = root.get("streams") {
        let Some(aes_key) = state.aes_key else {
            warn!("SETUP streams received before ekey/eiv key setup");
            return RtspResponse::bad_request();
        };
        let mut res_streams = Vec::new();
        for item in streams {
            let Some(dict) = item.as_dictionary() else {
                continue;
            };
            let stype = dict.get("type").and_then(plist_as_u64).unwrap_or(0);
            match stype {
                110 => {
                    let conn_id = dict
                        .get("streamConnectionID")
                        .and_then(plist_as_u64)
                        .unwrap_or(0);
                    match VideoStreamListener::bind().await {
                        Ok(listener) => {
                            let port = listener.port;
                            let (vkey, viv) = derive_video_key_iv(&aes_key, conn_id);
                            let frame_tx = callbacks.frame_tx.clone();
                            let frame_count = Arc::clone(&callbacks.frame_count);
                            let orient = Arc::clone(&callbacks.orientation_cb);
                            tokio::spawn(async move {
                                listener.run(vkey, viv, frame_tx, frame_count, orient).await;
                            });
                            let mut entry = plist::Dictionary::new();
                            entry.insert("type".into(), Value::Integer(110u64.into()));
                            entry.insert("dataPort".into(), Value::Integer((port as u64).into()));
                            res_streams.push(Value::Dictionary(entry));
                            info!(port, conn_id, "AirPlay video stream listening");
                        }
                        Err(err) => {
                            warn!("Failed to bind AirPlay video listener: {err}");
                        }
                    }
                }
                96 => {
                    let ct = dict.get("ct").and_then(plist_as_u64).unwrap_or(8) as u8;
                    if let Some(prev_audio_sd) = state.audio_shutdown.take() {
                        let _ = prev_audio_sd.send(true);
                    }
                    match AudioStreamListener::bind().await {
                        Ok(listener) => {
                            let data_port = listener.data_port;
                            let control_port = listener.control_port;
                            let iv = state.aes_iv.unwrap_or([0u8; 16]);
                            let ring = Arc::clone(&callbacks.audio_ring);
                            let (audio_tx, audio_rx) = watch::channel(false);
                            state.audio_shutdown = Some(audio_tx);
                            tokio::spawn(async move {
                                listener.run(aes_key, iv, ct, ring, audio_rx).await;
                            });
                            let mut entry = plist::Dictionary::new();
                            entry.insert("type".into(), Value::Integer(96u64.into()));
                            entry.insert(
                                "dataPort".into(),
                                Value::Integer((data_port as u64).into()),
                            );
                            entry.insert(
                                "controlPort".into(),
                                Value::Integer((control_port as u64).into()),
                            );
                            res_streams.push(Value::Dictionary(entry));
                            info!(
                                data_port,
                                control_port, ct, "AirPlay audio stream listening"
                            );
                        }
                        Err(err) => {
                            warn!("Failed to bind AirPlay audio listener: {err}");
                        }
                    }
                }
                other => {
                    debug!(
                        stream_type = other,
                        "Ignoring unsupported AirPlay stream type"
                    );
                }
            }
        }
        res_dict.insert("streams".into(), Value::Array(res_streams));
    }

    let mut out = Vec::new();
    if let Err(err) = Value::Dictionary(res_dict).to_writer_binary(&mut out) {
        warn!("Failed to serialize SETUP response plist: {err}");
        return RtspResponse::bad_request();
    }
    RtspResponse::ok().with_body("application/x-apple-binary-plist", out)
}

fn current_ntp_timestamp_be() -> [u8; 8] {
    const NTP_EPOCH_OFFSET: u64 = 2_208_988_800;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() + NTP_EPOCH_OFFSET;
    let frac = ((now.subsec_nanos() as u64) << 32) / 1_000_000_000;
    ((secs << 32) | frac).to_be_bytes()
}

async fn spawn_ntp_client(
    peer_addr: SocketAddr,
    timing_rport: u16,
    mut shutdown: watch::Receiver<bool>,
) -> Result<u16> {
    let target_addr = match peer_addr {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(ipv4) => SocketAddr::V4(std::net::SocketAddrV4::new(ipv4, timing_rport)),
            None => SocketAddr::V6(std::net::SocketAddrV6::new(
                *v6.ip(),
                timing_rport,
                v6.flowinfo(),
                v6.scope_id(),
            )),
        },
        SocketAddr::V4(v4) => SocketAddr::V4(std::net::SocketAddrV4::new(*v4.ip(), timing_rport)),
    };
    let sock = match UdpSocket::bind("[::]:7011").await {
        Ok(s) => s,
        Err(_) => match UdpSocket::bind("0.0.0.0:7011").await {
            Ok(s) => s,
            Err(_) => {
                let bind_addr = if target_addr.is_ipv6() {
                    "[::]:0"
                } else {
                    "0.0.0.0:0"
                };
                UdpSocket::bind(bind_addr).await?
            }
        },
    };
    let port = sock.local_addr()?.port();
    let local_is_v6 = sock.local_addr().map(|a| a.is_ipv6()).unwrap_or(false);
    let remote = if timing_rport > 0 {
        let adjusted = match (local_is_v6, target_addr) {
            (true, SocketAddr::V4(v4)) => SocketAddr::V6(std::net::SocketAddrV6::new(
                v4.ip().to_ipv6_mapped(),
                v4.port(),
                0,
                0,
            )),
            _ => target_addr,
        };
        Some(adjusted)
    } else {
        None
    };

    tokio::spawn(async move {
        let mut last_t3_raw = [0u8; 8];
        let mut last_recv_ntp = [0u8; 8];
        let mut buf = [0u8; 64];
        let mut tick = tokio::time::interval(Duration::from_secs(3));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = tick.tick() => {
                    if let Some(target) = remote {
                        let mut req = [0u8; 32];
                        req[..4].copy_from_slice(&[0x80, 0xd2, 0x00, 0x07]);
                        req[8..16].copy_from_slice(&last_t3_raw);
                        req[16..24].copy_from_slice(&last_recv_ntp);
                        req[24..32].copy_from_slice(&current_ntp_timestamp_be());
                        let _ = sock.send_to(&req, target).await;
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                res = sock.recv_from(&mut buf) => {
                    if let Ok((len, peer)) = res {
                        if len == 32 {
                            let ptype = buf[1] & 0x7f;
                            if ptype == 0x53 {
                                last_t3_raw.copy_from_slice(&buf[24..32]);
                                last_recv_ntp = current_ntp_timestamp_be();
                            } else if ptype == 0x52 {
                                let now = current_ntp_timestamp_be();
                                let mut reply = buf;
                                reply[1] = 0xd3;
                                reply[8..16].copy_from_slice(&buf[24..32]);
                                reply[16..24].copy_from_slice(&now);
                                reply[24..32].copy_from_slice(&now);
                                let _ = sock.send_to(&reply[..32], peer).await;
                            }
                        }
                    }
                }
            }
        }
    });
    Ok(port)
}

/// Builds the binary plist returned by `GET /info` with default 1080p60 display geometry.
pub fn build_info_plist(name: &str, device_id: &str, pk: &[u8; 32]) -> Vec<u8> {
    build_info_plist_with_display(name, device_id, pk, AirPlayResolution::R1080p, 60)
}

/// Builds the binary plist returned by `GET /info` with configurable resolution & FPS.
pub fn build_info_plist_with_display(
    name: &str,
    device_id: &str,
    pk: &[u8; 32],
    resolution: AirPlayResolution,
    max_fps: u64,
) -> Vec<u8> {
    let mut dict = plist::Dictionary::new();
    dict.insert("deviceID".into(), Value::String(device_id.to_string()));
    dict.insert("macAddress".into(), Value::String(device_id.to_string()));
    dict.insert("pk".into(), Value::Data(pk.to_vec()));
    dict.insert(
        "features".into(),
        Value::Integer(((0x1Eu64 << 32) | 0x5A7FFFF7u64).into()),
    );
    dict.insert("name".into(), Value::String(name.to_string()));
    dict.insert(
        "pi".into(),
        Value::String("b08f5a79-db29-4384-b456-a4784d9e6055".to_string()),
    );
    dict.insert("vv".into(), Value::Integer(2u64.into()));
    dict.insert("statusFlags".into(), Value::Integer(68u64.into()));
    dict.insert("keepAliveLowPower".into(), Value::Boolean(true));
    dict.insert("sourceVersion".into(), Value::String("220.68".to_string()));
    dict.insert("keepAliveSendStatsAsBody".into(), Value::Boolean(true));
    dict.insert("model".into(), Value::String("AppleTV3,2".to_string()));
    dict.insert("initialVolume".into(), Value::Real(0.0));

    let mut lat0 = plist::Dictionary::new();
    lat0.insert("type".into(), Value::Integer(100u64.into()));
    lat0.insert("audioType".into(), Value::String("default".to_string()));
    lat0.insert("inputLatencyMicros".into(), Value::Integer(0u64.into()));
    lat0.insert("outputLatencyMicros".into(), Value::Boolean(false));
    let mut lat1 = lat0.clone();
    lat1.insert("type".into(), Value::Integer(101u64.into()));
    dict.insert(
        "audioLatencies".into(),
        Value::Array(vec![Value::Dictionary(lat0), Value::Dictionary(lat1)]),
    );

    let mut fmt0 = plist::Dictionary::new();
    fmt0.insert("type".into(), Value::Integer(100u64.into()));
    fmt0.insert(
        "audioInputFormats".into(),
        Value::Integer(0x3fffffcu64.into()),
    );
    fmt0.insert(
        "audioOutputFormats".into(),
        Value::Integer(0x3fffffcu64.into()),
    );
    let mut fmt1 = fmt0.clone();
    fmt1.insert("type".into(), Value::Integer(101u64.into()));
    dict.insert(
        "audioFormats".into(),
        Value::Array(vec![Value::Dictionary(fmt0), Value::Dictionary(fmt1)]),
    );

    let (disp_w, disp_h) = resolution.dimensions();
    let fps = max_fps.clamp(15, 60);
    let mut disp = plist::Dictionary::new();
    disp.insert(
        "uuid".into(),
        Value::String("e0ff8a27-6738-3d56-8a16-cc53aacee925".to_string()),
    );
    disp.insert("widthPhysical".into(), Value::Integer(0u64.into()));
    disp.insert("heightPhysical".into(), Value::Integer(0u64.into()));
    disp.insert("width".into(), Value::Integer(disp_w.into()));
    disp.insert("height".into(), Value::Integer(disp_h.into()));
    disp.insert("widthPixels".into(), Value::Integer(disp_w.into()));
    disp.insert("heightPixels".into(), Value::Integer(disp_h.into()));
    disp.insert("rotation".into(), Value::Boolean(false));
    disp.insert("refreshRate".into(), Value::Real(1.0 / (fps as f64)));
    disp.insert("maxFPS".into(), Value::Integer(fps.into()));
    disp.insert("overscanned".into(), Value::Boolean(false));
    disp.insert("features".into(), Value::Integer(14u64.into()));
    dict.insert(
        "displays".into(),
        Value::Array(vec![Value::Dictionary(disp)]),
    );

    let mut out = Vec::new();
    Value::Dictionary(dict)
        .to_writer_binary(&mut out)
        .expect("binary plist serialization");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn connected_reader(raw: Vec<u8>) -> BufReader<tokio::net::tcp::OwnedReadHalf> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut client = TcpStream::connect(addr).await.unwrap();
            client.write_all(&raw).await.unwrap();
            // Hold the connection open so EOF does not race the parse.
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _ = client;
        });
        let (server, _) = listener.accept().await.unwrap();
        let (read_half, write_half) = server.into_split();
        // Reads work regardless of our send half; closing it is fine.
        drop(write_half);
        BufReader::new(read_half)
    }

    #[tokio::test]
    async fn parses_rtsp_request_with_binary_body() {
        let raw = b"POST /fp-setup RTSP/1.0\r\nCSeq: 3\r\nContent-Length: 4\r\n\r\nFPLY";
        let mut reader = connected_reader(raw.to_vec()).await;
        let req = read_rtsp_request(&mut reader)
            .await
            .unwrap()
            .expect("a complete request");
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/fp-setup");
        assert_eq!(req.headers.get("cseq").map(String::as_str), Some("3"));
        assert_eq!(req.body, b"FPLY");

        let info = build_info_plist("iPhone Mirror", "4A:11:22:33:44:55", &[0x55u8; 32]);
        let parsed = Value::from_reader(Cursor::new(info)).unwrap();
        let dict = parsed.as_dictionary().unwrap();
        assert_eq!(
            dict.get("model").and_then(|v| v.as_string()),
            Some("AppleTV3,2")
        );
        assert_eq!(
            dict.get("name").and_then(|v| v.as_string()),
            Some("iPhone Mirror")
        );

        let uhd_info = build_info_plist_with_display(
            "iPhone Mirror",
            "4A:11:22:33:44:55",
            &[0x55u8; 32],
            AirPlayResolution::R1440p,
            30,
        );
        let parsed_uhd = Value::from_reader(Cursor::new(uhd_info)).unwrap();
        let disp = parsed_uhd
            .as_dictionary()
            .unwrap()
            .get("displays")
            .and_then(|v| v.as_array())
            .unwrap()[0]
            .as_dictionary()
            .unwrap();
        assert_eq!(
            disp.get("width").and_then(|v| v.as_unsigned_integer()),
            Some(2560)
        );
        assert_eq!(
            disp.get("height").and_then(|v| v.as_unsigned_integer()),
            Some(1440)
        );
        assert_eq!(
            disp.get("maxFPS").and_then(|v| v.as_unsigned_integer()),
            Some(30)
        );
    }

    #[tokio::test]
    async fn rejects_request_line_without_a_newline() {
        // A client that never sends a line terminator must not be able to grow
        // the receive buffer without bound; the parser bails past the cap.
        let raw = vec![b'A'; MAX_LINE_BYTES + 16];
        let mut reader = connected_reader(raw).await;
        assert!(read_rtsp_request(&mut reader).await.is_err());
    }

    #[test]
    fn plist_as_u64_preserves_signed_64bit_stream_ids() {
        let large_id: u64 = 0x8F12_3456_789A_BCDE;
        let val = Value::Integer((large_id as i64).into());
        assert_eq!(plist_as_u64(&val), Some(large_id));
    }

    #[test]
    fn playfair_setup_and_handshake_formats_valid_headers() {
        let mut fp = FairPlayState::new();
        let req1 = [
            0x46, 0x50, 0x4c, 0x59, 0x03, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00,
            0x02, 0x00,
        ];
        let res1 = fp.setup(&req1).unwrap();
        assert_eq!(&res1[..4], b"FPLY");
        assert_eq!(res1.len(), 142);

        let mut req2 = [0u8; 164];
        req2[..5].copy_from_slice(&[0x46, 0x50, 0x4c, 0x59, 0x03]);
        req2[12] = 2;
        for (i, b) in req2[144..164].iter_mut().enumerate() {
            *b = i as u8;
        }
        let res2 = fp.handshake(&req2).unwrap();
        assert_eq!(&res2[..4], b"FPLY");
        assert_eq!(&res2[12..32], &req2[144..164]);
    }
}
