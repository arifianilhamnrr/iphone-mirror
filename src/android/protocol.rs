// language: Rust, file: src/android/protocol.rs
//! Wire protocol framing, H.264 Annex-B helpers, and input translation for scrcpy v5.0.1.

pub const DEVICE_NAME_FIELD_LEN: usize = 64;
pub const VIDEO_CODEC_H264: u32 = 0x6832_3634; // "h264"
pub const AUDIO_CODEC_RAW: u32 = 0x0072_6177; // "raw"

pub const PACKET_FLAG_SESSION: u64 = 1u64 << 63;
pub const PACKET_FLAG_CONFIG: u64 = 1u64 << 62;
pub const PACKET_FLAG_KEY_FRAME: u64 = 1u64 << 61;

pub const CONTROL_TYPE_INJECT_KEYCODE: u8 = 0;
pub const CONTROL_TYPE_INJECT_TOUCH_EVENT: u8 = 2;
pub const CONTROL_TYPE_BACK_OR_SCREEN_ON: u8 = 4;
pub const CONTROL_TYPE_SET_CLIPBOARD: u8 = 9;

pub const DEVICE_MSG_TYPE_CLIPBOARD: u8 = 0;
pub const DEVICE_MSG_TYPE_ACK_CLIPBOARD: u8 = 1;
pub const DEVICE_MSG_TYPE_UHID_OUTPUT: u8 = 2;

pub const AMOTION_ACTION_DOWN: u8 = 0;
pub const AMOTION_ACTION_UP: u8 = 1;
pub const AMOTION_ACTION_MOVE: u8 = 2;
pub const AMOTION_BUTTON_PRIMARY: i32 = 1;
pub const POINTER_ID_GENERIC_FINGER: i64 = 0;

pub const AKEY_ACTION_DOWN: u8 = 0;
pub const AKEY_ACTION_UP: u8 = 1;

pub const AKEYCODE_HOME: i32 = 3;
pub const AKEYCODE_VOLUME_UP: i32 = 24;
pub const AKEYCODE_VOLUME_DOWN: i32 = 25;
pub const AKEYCODE_POWER: i32 = 26;
pub const AKEYCODE_VOLUME_MUTE: i32 = 164;

pub const CLIPBOARD_TEXT_MAX_LEN: usize = (1 << 18) - 14;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrcpyVideoHeader {
    Session {
        width: u16,
        height: u16,
        client_resized: bool,
    },
    Media {
        is_config: bool,
        is_key_frame: bool,
        pts: u64,
        packet_size: usize,
    },
}

pub fn parse_video_header(buf: &[u8; 12]) -> ScrcpyVideoHeader {
    let pts_and_flags = u64::from_be_bytes([
        buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
    ]);
    if (pts_and_flags & PACKET_FLAG_SESSION) != 0 {
        let flags = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let width = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as u16;
        let height = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]) as u16;
        ScrcpyVideoHeader::Session {
            width,
            height,
            client_resized: (flags & 1) != 0,
        }
    } else {
        let packet_size = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]) as usize;
        let is_config = (pts_and_flags & PACKET_FLAG_CONFIG) != 0;
        let is_key_frame = (pts_and_flags & PACKET_FLAG_KEY_FRAME) != 0;
        let pts =
            pts_and_flags & !(PACKET_FLAG_SESSION | PACKET_FLAG_CONFIG | PACKET_FLAG_KEY_FRAME);
        ScrcpyVideoHeader::Media {
            is_config,
            is_key_frame,
            pts,
            packet_size,
        }
    }
}

pub fn parse_audio_header(buf: &[u8; 12]) -> (bool, usize) {
    let pts_and_flags = u64::from_be_bytes([
        buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
    ]);
    let packet_size = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]) as usize;
    let is_config = (pts_and_flags & PACKET_FLAG_CONFIG) != 0;
    (is_config, packet_size)
}

/// Splits an Annex-B byte stream (`00 00 01` or `00 00 00 01` start codes) into raw NAL slices.
pub fn split_annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut i = 0;
    let mut nal_start: Option<usize> = None;

    while i + 2 < data.len() {
        let start_code_len = if i + 3 < data.len() && data[i..i + 4] == [0, 0, 0, 1] {
            Some(4)
        } else if data[i..i + 3] == [0, 0, 1] {
            Some(3)
        } else {
            None
        };

        if let Some(sc_len) = start_code_len {
            if let Some(prev) = nal_start {
                if i > prev {
                    nals.push(&data[prev..i]);
                }
            }
            nal_start = Some(i + sc_len);
            i += sc_len;
        } else {
            i += 1;
        }
    }

    if let Some(prev) = nal_start {
        if data.len() > prev {
            nals.push(&data[prev..]);
        }
    } else if !data.is_empty() {
        nals.push(data);
    }

    nals
}

pub fn nals_to_avcc(nals: &[&[u8]]) -> Vec<u8> {
    let total: usize = nals.iter().map(|n| 4 + n.len()).sum();
    let mut out = Vec::with_capacity(total);
    for nal in nals {
        if nal.is_empty() {
            continue;
        }
        let len = nal.len() as u32;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

pub fn scale_normalized_point(nx: u16, ny: u16, screen_w: u16, screen_h: u16) -> (i32, i32) {
    let sw = screen_w.max(1) as u32;
    let sh = screen_h.max(1) as u32;
    let px = ((nx as u32 * (sw - 1)) + 32_767) / u16::MAX as u32;
    let py = ((ny as u32 * (sh - 1)) + 32_767) / u16::MAX as u32;
    (px as i32, py as i32)
}

#[allow(clippy::too_many_arguments)]
pub fn encode_inject_touch(
    action: u8,
    pointer_id: i64,
    x: i32,
    y: i32,
    screen_w: u16,
    screen_h: u16,
    pressure_u16: u16,
    action_button: i32,
    buttons: i32,
) -> [u8; 32] {
    let mut buf = [0u8; 32];
    buf[0] = CONTROL_TYPE_INJECT_TOUCH_EVENT;
    buf[1] = action;
    buf[2..10].copy_from_slice(&pointer_id.to_be_bytes());
    buf[10..14].copy_from_slice(&x.to_be_bytes());
    buf[14..18].copy_from_slice(&y.to_be_bytes());
    buf[18..20].copy_from_slice(&screen_w.to_be_bytes());
    buf[20..22].copy_from_slice(&screen_h.to_be_bytes());
    buf[22..24].copy_from_slice(&pressure_u16.to_be_bytes());
    buf[24..28].copy_from_slice(&action_button.to_be_bytes());
    buf[28..32].copy_from_slice(&buttons.to_be_bytes());
    buf
}

pub fn encode_inject_keycode(action: u8, keycode: i32, repeat: i32, metastate: i32) -> [u8; 14] {
    let mut buf = [0u8; 14];
    buf[0] = CONTROL_TYPE_INJECT_KEYCODE;
    buf[1] = action;
    buf[2..6].copy_from_slice(&keycode.to_be_bytes());
    buf[6..10].copy_from_slice(&repeat.to_be_bytes());
    buf[10..14].copy_from_slice(&metastate.to_be_bytes());
    buf
}

pub fn encode_back_or_screen_on(action: u8) -> [u8; 2] {
    [CONTROL_TYPE_BACK_OR_SCREEN_ON, action]
}

pub fn encode_set_clipboard(sequence: u64, paste: bool, text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let max_len = bytes.len().min(CLIPBOARD_TEXT_MAX_LEN);
    let mut end = max_len;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let slice = &bytes[..end];
    let mut out = Vec::with_capacity(14 + slice.len());
    out.push(CONTROL_TYPE_SET_CLIPBOARD);
    out.extend_from_slice(&sequence.to_be_bytes());
    out.push(u8::from(paste));
    out.extend_from_slice(&(slice.len() as u32).to_be_bytes());
    out.extend_from_slice(slice);
    out
}

pub fn hid_usage_to_android_keycode(usage: u16) -> Option<i32> {
    Some(match usage {
        0x04..=0x1D => 29 + (usage as i32 - 0x04),  // A..Z
        0x1E..=0x26 => 8 + (usage as i32 - 0x1E),   // 1..9
        0x27 => 7,                                  // 0
        0x28 => 66,                                 // Enter
        0x29 => 111,                                // Escape
        0x2A => 67,                                 // Backspace (DEL)
        0x2B => 61,                                 // Tab
        0x2C => 62,                                 // Space
        0x2D => 69,                                 // Minus
        0x2E => 70,                                 // Equals
        0x2F => 71,                                 // Left Bracket
        0x30 => 72,                                 // Right Bracket
        0x31 => 73,                                 // Backslash
        0x33 => 74,                                 // Semicolon
        0x34 => 75,                                 // Apostrophe
        0x35 => 68,                                 // Grave (`)
        0x36 => 55,                                 // Comma
        0x37 => 56,                                 // Period
        0x38 => 76,                                 // Slash
        0x39 => 115,                                // Caps Lock
        0x3A..=0x45 => 131 + (usage as i32 - 0x3A), // F1..F12
        0x49 => 124,                                // Insert
        0x4A => 122,                                // Move Home
        0x4B => 92,                                 // Page Up
        0x4C => 112,                                // Forward Delete
        0x4D => 123,                                // Move End
        0x4E => 93,                                 // Page Down
        0x4F => 22,                                 // DPAD Right
        0x50 => 21,                                 // DPAD Left
        0x51 => 20,                                 // DPAD Down
        0x52 => 19,                                 // DPAD Up
        0xE0 => 113,                                // Ctrl Left
        0xE1 => 59,                                 // Shift Left
        0xE2 => 57,                                 // Alt Left
        0xE3 => 117,                                // Meta Left
        0xE4 => 114,                                // Ctrl Right
        0xE5 => 60,                                 // Shift Right
        0xE6 => 58,                                 // Alt Right
        0xE7 => 118,                                // Meta Right
        _ => return None,
    })
}

pub fn hid_usages_to_android_metastate<'a>(usages: impl IntoIterator<Item = &'a u16>) -> i32 {
    let mut meta = 0_i32;
    for &u in usages {
        match u {
            0xE1 => meta |= 0x01 | 0x40,     // AMETA_SHIFT_ON | AMETA_SHIFT_LEFT_ON
            0xE5 => meta |= 0x01 | 0x80,     // AMETA_SHIFT_ON | AMETA_SHIFT_RIGHT_ON
            0xE2 => meta |= 0x02 | 0x10,     // AMETA_ALT_ON | AMETA_ALT_LEFT_ON
            0xE6 => meta |= 0x02 | 0x20,     // AMETA_ALT_ON | AMETA_ALT_RIGHT_ON
            0xE0 => meta |= 0x1000 | 0x2000, // AMETA_CTRL_ON | AMETA_CTRL_LEFT_ON
            0xE4 => meta |= 0x1000 | 0x4000, // AMETA_CTRL_ON | AMETA_CTRL_RIGHT_ON
            0xE3 => meta |= 0x1_0000 | 0x2_0000, // AMETA_META_ON | AMETA_META_LEFT_ON
            0xE7 => meta |= 0x1_0000 | 0x4_0000, // AMETA_META_ON | AMETA_META_RIGHT_ON
            _ => {}
        }
    }
    meta
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_v5_session_and_media_video_headers() {
        // Session packet: bit 63 set, resize bit 0 set, width 1080, height 2400
        let mut sess = [0u8; 12];
        sess[0..4].copy_from_slice(&0x8000_0001u32.to_be_bytes());
        sess[4..8].copy_from_slice(&1080u32.to_be_bytes());
        sess[8..12].copy_from_slice(&2400u32.to_be_bytes());
        assert_eq!(
            parse_video_header(&sess),
            ScrcpyVideoHeader::Session {
                width: 1080,
                height: 2400,
                client_resized: true,
            }
        );

        // Media keyframe packet: bit 61 set, pts 12345, size 4096
        let mut media = [0u8; 12];
        media[0..8].copy_from_slice(&(PACKET_FLAG_KEY_FRAME | 12_345).to_be_bytes());
        media[8..12].copy_from_slice(&4096u32.to_be_bytes());
        assert_eq!(
            parse_video_header(&media),
            ScrcpyVideoHeader::Media {
                is_config: false,
                is_key_frame: true,
                pts: 12_345,
                packet_size: 4096,
            }
        );
    }

    #[test]
    fn splits_annex_b_config_and_packs_avcc() {
        let stream = [
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1E, // SPS
            0, 0, 1, 0x68, 0xCE, 0x3C, 0x80, // PPS
        ];
        let nals = split_annex_b_nals(&stream);
        assert_eq!(nals.len(), 2);
        assert_eq!(nals[0][0] & 0x1F, 7);
        assert_eq!(nals[1][0] & 0x1F, 8);

        let avcc = nals_to_avcc(&[nals[0]]);
        assert_eq!(&avcc[0..4], &4u32.to_be_bytes());
        assert_eq!(&avcc[4..], nals[0]);
    }

    #[test]
    fn control_message_encodings_match_scrcpy_test_vectors() {
        let touch = encode_inject_touch(
            AMOTION_ACTION_DOWN,
            0x1234_5678_8765_4321,
            100,
            200,
            1080,
            1920,
            0xFFFF,
            AMOTION_BUTTON_PRIMARY,
            AMOTION_BUTTON_PRIMARY,
        );
        assert_eq!(
            touch,
            [
                0x02, 0x00, 0x12, 0x34, 0x56, 0x78, 0x87, 0x65, 0x43, 0x21, 0x00, 0x00, 0x00, 0x64,
                0x00, 0x00, 0x00, 0xc8, 0x04, 0x38, 0x07, 0x80, 0xff, 0xff, 0x00, 0x00, 0x00, 0x01,
                0x00, 0x00, 0x00, 0x01,
            ]
        );

        let key = encode_inject_keycode(AKEY_ACTION_UP, 66, 5, 0x41);
        assert_eq!(
            key,
            [0x00, 0x01, 0x00, 0x00, 0x00, 0x42, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x41]
        );

        let clip = encode_set_clipboard(0x0102_0304_0506_0708, true, "hello, world!");
        assert_eq!(
            clip,
            [
                0x09, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 1, 0, 0, 0, 13, b'h', b'e',
                b'l', b'l', b'o', b',', b' ', b'w', b'o', b'r', b'l', b'd', b'!',
            ]
        );
    }

    #[test]
    fn hid_keycodes_and_metastate_map_accurately() {
        assert_eq!(hid_usage_to_android_keycode(0x04), Some(29));
        assert_eq!(hid_usage_to_android_keycode(0x28), Some(66));
        assert_eq!(hid_usages_to_android_metastate(&[0xE1]), 0x41);
        assert_eq!(scale_normalized_point(0, 65_535, 1080, 2400), (0, 2399));
    }
}
