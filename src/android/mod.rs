// language: Rust, file: src/android/mod.rs
//! Native Android mirroring backend via ADB + scrcpy-server v5.0.1.

pub mod adb;
pub mod protocol;
pub mod server_bin;

use crate::{
    audio::ring_buffer::PcmRing,
    codec::{
        decoder::{DecodedFrame, HardwareDecoder},
        format_desc::FormatDescription,
    },
    input::{clipboard::ClipboardContent, coordinate_mapper::DisplayRotation},
    protocol::display_client::StreamBitratePreset,
};
use anyhow::{bail, Context, Result};
use protocol::{
    encode_back_or_screen_on, encode_inject_keycode, encode_inject_touch, encode_set_clipboard,
    hid_usage_to_android_keycode, hid_usages_to_android_metastate, nals_to_avcc,
    parse_audio_header, parse_video_header, scale_normalized_point, split_annex_b_nals,
    ScrcpyVideoHeader, AKEYCODE_HOME, AKEYCODE_POWER, AKEYCODE_VOLUME_DOWN, AKEYCODE_VOLUME_MUTE,
    AKEYCODE_VOLUME_UP, AKEY_ACTION_DOWN, AKEY_ACTION_UP, AMOTION_ACTION_DOWN, AMOTION_ACTION_MOVE,
    AMOTION_ACTION_UP, AMOTION_BUTTON_PRIMARY, AUDIO_CODEC_RAW, DEVICE_MSG_TYPE_ACK_CLIPBOARD,
    DEVICE_MSG_TYPE_CLIPBOARD, DEVICE_MSG_TYPE_UHID_OUTPUT, DEVICE_NAME_FIELD_LEN,
    POINTER_ID_GENERIC_FINGER, VIDEO_CODEC_H264,
};
use rand::Rng;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{atomic::AtomicU64, Arc, RwLock},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
};
use tracing::{debug, info, warn};

const REMOTE_SERVER_PATH: &str = "/data/local/tmp/scrcpy-server.jar";

#[derive(Debug, Clone)]
pub enum AndroidInputCommand {
    Down(u16, u16),
    Move(u16, u16),
    Up(u16, u16),
    ScrollStart(u16, u16),
    ScrollMove(i32, i32),
    ScrollEnd,
    SetKeys(Vec<u16>),
    Back,
    Home,
    Lock,
    VolumeUp,
    VolumeDown,
    Mute,
    SetClipboard(String),
}

pub fn bitrate_for_preset(preset: StreamBitratePreset) -> u32 {
    match preset {
        StreamBitratePreset::Auto => 16_000_000,
        StreamBitratePreset::High => 25_000_000,
        StreamBitratePreset::Balanced => 12_000_000,
        StreamBitratePreset::Saver => 6_000_000,
    }
}

enum AdbTunnelCleanup {
    Reverse {
        adb: PathBuf,
        serial: String,
        abstract_name: String,
    },
    Forward {
        adb: PathBuf,
        serial: String,
        local_port: u16,
    },
}

impl AdbTunnelCleanup {
    async fn remove(&self) {
        let mut cmd = match self {
            Self::Reverse {
                adb,
                serial,
                abstract_name,
            } => {
                let mut c = tokio::process::Command::new(adb);
                c.args(["-s", serial, "reverse", "--remove", abstract_name]);
                c
            }
            Self::Forward {
                adb,
                serial,
                local_port,
            } => {
                let mut c = tokio::process::Command::new(adb);
                c.args([
                    "-s",
                    serial,
                    "forward",
                    "--remove",
                    &format!("tcp:{local_port}"),
                ]);
                c
            }
        };
        let _ = cmd
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
}

async fn run_adb_checked(adb: &Path, args: &[&str]) -> Result<String> {
    let out = tokio::process::Command::new(adb)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| format!("Failed to run `adb {}`", args.join(" ")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let std_out = String::from_utf8_lossy(&out.stdout);
        bail!(
            "adb {} failed: {}",
            args.join(" "),
            if err.trim().is_empty() {
                std_out.trim()
            } else {
                err.trim()
            }
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn connect_forward_with_retry(port: u16) -> Result<TcpStream> {
    let addr = format!("127.0.0.1:{port}");
    for _ in 0..40 {
        if let Ok(stream) = TcpStream::connect(&addr).await {
            let _ = stream.set_nodelay(true);
            return Ok(stream);
        }
        tokio::time::sleep(Duration::from_millis(75)).await;
    }
    bail!("Timed out connecting to forwarded ADB scrcpy socket on {addr}")
}

#[allow(clippy::too_many_arguments)]
pub async fn run_android_session(
    serial: Option<String>,
    prefer_wifi: bool,
    video_bit_rate: u32,
    frame_tx: mpsc::Sender<DecodedFrame>,
    decoded_frames: Arc<AtomicU64>,
    audio_ring: Arc<PcmRing>,
    input_rx: mpsc::UnboundedReceiver<AndroidInputCommand>,
    clipboard_cb: Arc<dyn Fn(ClipboardContent) + Send + Sync>,
    orientation_cb: Arc<dyn Fn(DisplayRotation) + Send + Sync>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let adb = adb::find_adb_binary()
        .context("ADB (`adb`) not found. Install android-tools / platform-tools first.")?;
    let device = adb::select_device(serial.as_deref(), prefer_wifi).await?;
    let server_path = server_bin::resolve_scrcpy_server().await?;
    let server_str = server_path
        .to_str()
        .context("scrcpy-server path is not valid UTF-8")?;

    info!(
        serial = %device.serial,
        name = %device.friendly_name(),
        network = device.is_network(),
        bitrate_mbps = video_bit_rate / 1_000_000,
        "Starting Android mirroring session"
    );

    run_adb_checked(
        &adb,
        &["-s", &device.serial, "push", server_str, REMOTE_SERVER_PATH],
    )
    .await?;

    let scid: u32 = rand::thread_rng().gen::<u32>() & 0x7FFF_FFFF;
    let socket_name = format!("scrcpy_{scid:08x}");
    let abstract_name = format!("localabstract:{socket_name}");

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("Failed to bind local TCP listener for scrcpy")?;
    let local_port = listener.local_addr()?.port();
    let tcp_target = format!("tcp:{local_port}");

    let (tunnel_forward, listener_opt, cleanup) = if run_adb_checked(
        &adb,
        &["-s", &device.serial, "reverse", &abstract_name, &tcp_target],
    )
    .await
    .is_ok()
    {
        (
            false,
            Some(listener),
            AdbTunnelCleanup::Reverse {
                adb: adb.clone(),
                serial: device.serial.clone(),
                abstract_name: abstract_name.clone(),
            },
        )
    } else {
        drop(listener);
        let probe = TcpListener::bind("127.0.0.1:0").await?;
        let fwd_port = probe.local_addr()?.port();
        drop(probe);
        run_adb_checked(
            &adb,
            &[
                "-s",
                &device.serial,
                "forward",
                &format!("tcp:{fwd_port}"),
                &abstract_name,
            ],
        )
        .await?;
        (
            true,
            None,
            AdbTunnelCleanup::Forward {
                adb: adb.clone(),
                serial: device.serial.clone(),
                local_port: fwd_port,
            },
        )
    };

    let scrcpy_shell_cmd = format!(
        "CLASSPATH={REMOTE_SERVER_PATH} app_process / com.genymobile.scrcpy.Server {} \
         scid={scid:08x} log_level=info video=true audio=true control=true \
         video_codec=h264 audio_codec=raw video_bit_rate={video_bit_rate} max_fps=60 \
         tunnel_forward={tunnel_forward} send_device_meta=true send_stream_meta=true \
         send_frame_meta=true clipboard_autosync=true power_on=true cleanup=true",
        server_bin::SCRCPY_SERVER_VERSION
    );

    let mut server_child = tokio::process::Command::new(&adb)
        .args(["-s", &device.serial, "shell", &scrcpy_shell_cmd])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("Failed to launch scrcpy-server on Android device")?;

    let (mut video_stream, audio_stream, control_stream) = if let Some(listener) = listener_opt {
        tokio::select! {
            res = async {
                let (v, _) = listener.accept().await?;
                let _ = v.set_nodelay(true);
                let (a, _) = listener.accept().await?;
                let _ = a.set_nodelay(true);
                let (c, _) = listener.accept().await?;
                let _ = c.set_nodelay(true);
                Ok::<_, anyhow::Error>((v, a, c))
            } => {
                match res {
                    Ok(streams) => streams,
                    Err(e) => {
                        cleanup.remove().await;
                        let _ = server_child.kill().await;
                        return Err(e).context("Failed accepting reverse scrcpy sockets");
                    }
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(10)) => {
                cleanup.remove().await;
                let _ = server_child.kill().await;
                bail!("Timed out waiting for scrcpy-server connection on Android");
            }
            changed = shutdown_rx.changed() => {
                let _ = changed;
                cleanup.remove().await;
                let _ = server_child.kill().await;
                return Ok(());
            }
        }
    } else {
        let port = match &cleanup {
            AdbTunnelCleanup::Forward { local_port, .. } => *local_port,
            _ => unreachable!(),
        };
        let mut dummy = [0u8; 1];
        let mut v = connect_forward_with_retry(port).await?;
        v.read_exact(&mut dummy)
            .await
            .context("scrcpy-server closed before sending dummy byte")?;
        let a = connect_forward_with_retry(port).await?;
        let c = connect_forward_with_retry(port).await?;
        (v, a, c)
    };

    let mut name_buf = [0u8; DEVICE_NAME_FIELD_LEN];
    video_stream
        .read_exact(&mut name_buf)
        .await
        .context("Failed reading scrcpy device name header")?;
    let dev_name =
        String::from_utf8_lossy(name_buf.split(|&b| b == 0).next().unwrap_or(&[])).into_owned();
    info!(device_name = %dev_name, "Android scrcpy sockets connected");

    let screen_size: Arc<RwLock<(u16, u16)>> = Arc::new(RwLock::new((1080, 1920)));
    let (internal_err_tx, mut internal_err_rx) = mpsc::unbounded_channel::<String>();

    let video_screen = screen_size.clone();
    let video_err_tx = internal_err_tx.clone();
    let video_task = tokio::spawn(async move {
        if let Err(err) = run_video_loop(
            video_stream,
            frame_tx,
            decoded_frames,
            video_screen,
            orientation_cb,
        )
        .await
        {
            let _ = video_err_tx.send(err.to_string());
        }
    });

    let audio_task = tokio::spawn(async move {
        if let Err(err) = run_audio_loop(audio_stream, audio_ring).await {
            debug!(%err, "Android audio loop ended");
        }
    });

    let control_task = tokio::spawn(async move {
        if let Err(err) =
            run_control_loop(control_stream, screen_size, input_rx, clipboard_cb).await
        {
            debug!(%err, "Android control loop ended");
        }
    });

    let session_result: Result<()> = tokio::select! {
        status = server_child.wait() => {
            match status {
                Ok(s) if s.success() => Ok(()),
                Ok(s) => Err(anyhow::anyhow!("scrcpy-server exited with {s}")),
                Err(e) => Err(e.into()),
            }
        }
        Some(err) = internal_err_rx.recv() => {
            Err(anyhow::anyhow!(err))
        }
        changed = shutdown_rx.changed() => {
            let _ = changed;
            Ok(())
        }
    };

    video_task.abort();
    audio_task.abort();
    control_task.abort();
    let _ = server_child.kill().await;
    cleanup.remove().await;
    session_result
}

async fn run_video_loop(
    mut stream: TcpStream,
    frame_tx: mpsc::Sender<DecodedFrame>,
    decoded_frames: Arc<AtomicU64>,
    screen_size: Arc<RwLock<(u16, u16)>>,
    orientation_cb: Arc<dyn Fn(DisplayRotation) + Send + Sync>,
) -> Result<()> {
    let mut codec_buf = [0u8; 4];
    stream.read_exact(&mut codec_buf).await?;
    let codec_id = u32::from_be_bytes(codec_buf);
    if codec_id == 0 || codec_id == 1 {
        bail!("Android device rejected H.264 video capture (code {codec_id})");
    }
    if codec_id != VIDEO_CODEC_H264 {
        bail!("Unexpected Android video codec ID: 0x{codec_id:08x}");
    }

    let mut hdr = [0u8; 12];
    let mut sps: Option<Vec<u8>> = None;
    let mut pps: Option<Vec<u8>> = None;
    let mut active_params: Option<(Vec<u8>, Vec<u8>)> = None;
    let mut decoder: Option<HardwareDecoder> = None;
    let mut last_landscape: Option<bool> = None;

    loop {
        if let Err(err) = stream.read_exact(&mut hdr).await {
            if err.kind() == std::io::ErrorKind::UnexpectedEof {
                return Ok(());
            }
            return Err(err).context("Failed reading scrcpy video header");
        }

        match parse_video_header(&hdr) {
            ScrcpyVideoHeader::Session { width, height, .. } => {
                if width > 0 && height > 0 {
                    if let Ok(mut guard) = screen_size.write() {
                        *guard = (width, height);
                    }
                    let landscape = width > height;
                    if last_landscape != Some(landscape) {
                        last_landscape = Some(landscape);
                        orientation_cb(DisplayRotation::Portrait);
                    }
                    info!(width, height, "Android display session updated");
                }
            }
            ScrcpyVideoHeader::Media {
                is_config,
                packet_size,
                ..
            } => {
                if packet_size > 32 * 1024 * 1024 {
                    bail!("Android video packet too large: {packet_size} bytes");
                }
                let mut payload = vec![0u8; packet_size];
                if packet_size > 0 {
                    stream.read_exact(&mut payload).await?;
                }
                if payload.is_empty() {
                    continue;
                }

                let nals = split_annex_b_nals(&payload);
                let mut frame_nals: Vec<&[u8]> = Vec::with_capacity(nals.len());
                for nal in nals {
                    let nal_type = nal[0] & 0x1F;
                    if nal_type == 7 {
                        sps = Some(nal.to_vec());
                    } else if nal_type == 8 {
                        pps = Some(nal.to_vec());
                    } else if !is_config {
                        frame_nals.push(nal);
                    }
                }

                if let (Some(s), Some(p)) = (sps.as_ref(), pps.as_ref()) {
                    let need_recreate = active_params
                        .as_ref()
                        .is_none_or(|(cs, cp)| cs != s || cp != p);
                    if need_recreate {
                        let fmt = FormatDescription::from_h264_parameter_sets(s, p, 4)?;
                        decoder = Some(HardwareDecoder::new(
                            fmt,
                            frame_tx.clone(),
                            decoded_frames.clone(),
                        )?);
                        active_params = Some((s.clone(), p.clone()));
                    }
                }

                if !frame_nals.is_empty() {
                    if let Some(dec) = decoder.as_mut() {
                        let avcc = nals_to_avcc(&frame_nals);
                        if let Err(err) = dec.decode_avcc(&avcc) {
                            debug!(%err, "Android H.264 decode warning");
                        }
                    }
                }
            }
        }
    }
}

async fn run_audio_loop(mut stream: TcpStream, audio_ring: Arc<PcmRing>) -> Result<()> {
    let mut codec_buf = [0u8; 4];
    stream.read_exact(&mut codec_buf).await?;
    let codec_id = u32::from_be_bytes(codec_buf);
    if codec_id == 0 {
        info!("Android audio stream disabled by device (Android < 11 or app restriction)");
        return Ok(());
    }
    if codec_id == 1 {
        warn!("Android audio capture configuration error; continuing video-only");
        return Ok(());
    }
    if codec_id != AUDIO_CODEC_RAW {
        warn!(
            codec = codec_id,
            "Unsupported Android audio codec; ignoring audio"
        );
        return Ok(());
    }

    let mut hdr = [0u8; 12];
    loop {
        if let Err(err) = stream.read_exact(&mut hdr).await {
            if err.kind() == std::io::ErrorKind::UnexpectedEof {
                return Ok(());
            }
            return Err(err.into());
        }
        let (is_config, packet_size) = parse_audio_header(&hdr);
        if packet_size > 1024 * 1024 {
            bail!("Android audio packet too large: {packet_size}");
        }
        let mut payload = vec![0u8; packet_size];
        if packet_size > 0 {
            stream.read_exact(&mut payload).await?;
        }
        if is_config || payload.len() < 2 {
            continue;
        }
        let samples: Vec<i16> = payload
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        audio_ring.write(&samples);
    }
}

async fn run_control_loop(
    stream: TcpStream,
    screen_size: Arc<RwLock<(u16, u16)>>,
    mut input_rx: mpsc::UnboundedReceiver<AndroidInputCommand>,
    clipboard_cb: Arc<dyn Fn(ClipboardContent) + Send + Sync>,
) -> Result<()> {
    let (mut reader, mut writer) = stream.into_split();

    let read_task = tokio::spawn(async move {
        let mut msg_type = [0u8; 1];
        loop {
            if reader.read_exact(&mut msg_type).await.is_err() {
                break;
            }
            match msg_type[0] {
                DEVICE_MSG_TYPE_CLIPBOARD => {
                    let mut len_buf = [0u8; 4];
                    if reader.read_exact(&mut len_buf).await.is_err() {
                        break;
                    }
                    let len = u32::from_be_bytes(len_buf) as usize;
                    if len > 512 * 1024 {
                        break;
                    }
                    let mut text_buf = vec![0u8; len];
                    if len > 0 && reader.read_exact(&mut text_buf).await.is_err() {
                        break;
                    }
                    if let Ok(text) = String::from_utf8(text_buf) {
                        clipboard_cb(ClipboardContent::Text(text));
                    }
                }
                DEVICE_MSG_TYPE_ACK_CLIPBOARD => {
                    let mut seq = [0u8; 8];
                    if reader.read_exact(&mut seq).await.is_err() {
                        break;
                    }
                }
                DEVICE_MSG_TYPE_UHID_OUTPUT => {
                    let mut hdr = [0u8; 4];
                    if reader.read_exact(&mut hdr).await.is_err() {
                        break;
                    }
                    let len = u16::from_be_bytes([hdr[2], hdr[3]]) as usize;
                    let mut skip = vec![0u8; len];
                    if len > 0 && reader.read_exact(&mut skip).await.is_err() {
                        break;
                    }
                }
                other => {
                    debug!(msg_type = other, "Unknown Android DeviceMessage type");
                    break;
                }
            }
        }
    });

    let mut held_usages: BTreeSet<u16> = BTreeSet::new();
    let mut scroll_pos: Option<(u16, u16)> = None;
    let mut clip_seq: u64 = 1;

    while let Some(cmd) = input_rx.recv().await {
        let (sw, sh) = screen_size.read().map(|g| *g).unwrap_or((1080, 1920));

        match cmd {
            AndroidInputCommand::Down(nx, ny) => {
                let (x, y) = scale_normalized_point(nx, ny, sw, sh);
                let pkt = encode_inject_touch(
                    AMOTION_ACTION_DOWN,
                    POINTER_ID_GENERIC_FINGER,
                    x,
                    y,
                    sw,
                    sh,
                    0xFFFF,
                    AMOTION_BUTTON_PRIMARY,
                    AMOTION_BUTTON_PRIMARY,
                );
                writer.write_all(&pkt).await?;
            }
            AndroidInputCommand::Move(nx, ny) => {
                let (x, y) = scale_normalized_point(nx, ny, sw, sh);
                let pkt = encode_inject_touch(
                    AMOTION_ACTION_MOVE,
                    POINTER_ID_GENERIC_FINGER,
                    x,
                    y,
                    sw,
                    sh,
                    0xFFFF,
                    0,
                    AMOTION_BUTTON_PRIMARY,
                );
                writer.write_all(&pkt).await?;
            }
            AndroidInputCommand::Up(nx, ny) => {
                let (x, y) = scale_normalized_point(nx, ny, sw, sh);
                let pkt = encode_inject_touch(
                    AMOTION_ACTION_UP,
                    POINTER_ID_GENERIC_FINGER,
                    x,
                    y,
                    sw,
                    sh,
                    0,
                    AMOTION_BUTTON_PRIMARY,
                    0,
                );
                writer.write_all(&pkt).await?;
            }
            AndroidInputCommand::ScrollStart(nx, ny) => {
                scroll_pos = Some((nx, ny));
                let (x, y) = scale_normalized_point(nx, ny, sw, sh);
                let pkt = encode_inject_touch(
                    AMOTION_ACTION_DOWN,
                    POINTER_ID_GENERIC_FINGER,
                    x,
                    y,
                    sw,
                    sh,
                    0xFFFF,
                    AMOTION_BUTTON_PRIMARY,
                    AMOTION_BUTTON_PRIMARY,
                );
                writer.write_all(&pkt).await?;
            }
            AndroidInputCommand::ScrollMove(dx, dy) => {
                if let Some((ox, oy)) = scroll_pos {
                    let nx = (ox as i32 + dx).clamp(0, u16::MAX as i32) as u16;
                    let ny = (oy as i32 + dy).clamp(0, u16::MAX as i32) as u16;
                    scroll_pos = Some((nx, ny));
                    let (x, y) = scale_normalized_point(nx, ny, sw, sh);
                    let pkt = encode_inject_touch(
                        AMOTION_ACTION_MOVE,
                        POINTER_ID_GENERIC_FINGER,
                        x,
                        y,
                        sw,
                        sh,
                        0xFFFF,
                        0,
                        AMOTION_BUTTON_PRIMARY,
                    );
                    writer.write_all(&pkt).await?;
                }
            }
            AndroidInputCommand::ScrollEnd => {
                if let Some((nx, ny)) = scroll_pos.take() {
                    let (x, y) = scale_normalized_point(nx, ny, sw, sh);
                    let pkt = encode_inject_touch(
                        AMOTION_ACTION_UP,
                        POINTER_ID_GENERIC_FINGER,
                        x,
                        y,
                        sw,
                        sh,
                        0,
                        AMOTION_BUTTON_PRIMARY,
                        0,
                    );
                    writer.write_all(&pkt).await?;
                }
            }
            AndroidInputCommand::Back => {
                writer
                    .write_all(&encode_back_or_screen_on(AKEY_ACTION_DOWN))
                    .await?;
                writer
                    .write_all(&encode_back_or_screen_on(AKEY_ACTION_UP))
                    .await?;
            }
            AndroidInputCommand::Home => {
                send_keycode_tap(&mut writer, AKEYCODE_HOME).await?;
            }
            AndroidInputCommand::Lock => {
                send_keycode_tap(&mut writer, AKEYCODE_POWER).await?;
            }
            AndroidInputCommand::VolumeUp => {
                send_keycode_tap(&mut writer, AKEYCODE_VOLUME_UP).await?;
            }
            AndroidInputCommand::VolumeDown => {
                send_keycode_tap(&mut writer, AKEYCODE_VOLUME_DOWN).await?;
            }
            AndroidInputCommand::Mute => {
                send_keycode_tap(&mut writer, AKEYCODE_VOLUME_MUTE).await?;
            }
            AndroidInputCommand::SetKeys(next_list) => {
                let next_set: BTreeSet<u16> = next_list.into_iter().collect();
                let released: Vec<u16> = held_usages.difference(&next_set).copied().collect();
                let pressed: Vec<u16> = next_set.difference(&held_usages).copied().collect();
                let meta = hid_usages_to_android_metastate(&next_set);

                for usage in released {
                    if let Some(keycode) = hid_usage_to_android_keycode(usage) {
                        writer
                            .write_all(&encode_inject_keycode(AKEY_ACTION_UP, keycode, 0, meta))
                            .await?;
                    }
                }
                for usage in pressed {
                    if let Some(keycode) = hid_usage_to_android_keycode(usage) {
                        writer
                            .write_all(&encode_inject_keycode(AKEY_ACTION_DOWN, keycode, 0, meta))
                            .await?;
                    }
                }
                held_usages = next_set;
            }
            AndroidInputCommand::SetClipboard(text) => {
                let seq = clip_seq;
                clip_seq += 1;
                let pkt = encode_set_clipboard(seq, false, &text);
                writer.write_all(&pkt).await?;
            }
        }
        writer.flush().await?;
    }

    read_task.abort();
    Ok(())
}

async fn send_keycode_tap<W: AsyncWriteExt + Unpin>(writer: &mut W, keycode: i32) -> Result<()> {
    writer
        .write_all(&encode_inject_keycode(AKEY_ACTION_DOWN, keycode, 0, 0))
        .await?;
    writer
        .write_all(&encode_inject_keycode(AKEY_ACTION_UP, keycode, 0, 0))
        .await?;
    Ok(())
}
