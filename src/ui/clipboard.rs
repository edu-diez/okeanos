//! System clipboard access for the TUI (copy/paste in the input composer).
//!
//! Wraps `arboard` (pure Rust, with image support via the `image-data` feature). The system clipboard is opened lazily
//! and retried on failure, so a missing display server only costs the clipboard feature.
//! Copied text and images are also kept in-process, so copy → paste inside okeanos keeps working when
//! the system clipboard is unavailable.

use crate::model::ImagePart;
use base64::Engine as _;

/// Keys that mean "paste from the clipboard" rather than type a character.
///
/// Includes the ASCII SYN (`\\x16`) form some terminals emit for Ctrl+V, and
/// matches on press *or* release: Windows Terminal often swallows the Ctrl+V
/// press when the clipboard is image-only and only leaks the release.
pub fn is_paste_key(key: crossterm::event::KeyEvent) -> bool {
    is_ctrl_v(key) || is_shift_insert(key)
}

/// `Ctrl+V` (including the raw SYN byte some consoles emit).
pub fn is_ctrl_v(key: crossterm::event::KeyEvent) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    match key.code {
        KeyCode::Char('v' | 'V') if key.modifiers.contains(KeyModifiers::CONTROL) => true,
        KeyCode::Char('\u{16}') => true,
        _ => false,
    }
}

/// `Shift+Insert`.
pub fn is_shift_insert(key: crossterm::event::KeyEvent) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    key.code == KeyCode::Insert && key.modifiers == KeyModifiers::SHIFT
}

/// Clipboard with an in-process fallback.
pub struct Clipboard {
    system: Option<arboard::Clipboard>,
    /// When false, never touch the system clipboard (tests).
    use_system: bool,
    local: String,
    /// In-process image fallback.
    local_image: Option<ImagePart>,
}

impl std::fmt::Debug for Clipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Clipboard")
            .field("system_open", &self.system.is_some())
            .field("local_len", &self.local.len())
            .field("local_image", &self.local_image.is_some())
            .finish()
    }
}

impl Default for Clipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Clipboard {
    /// A clipboard backed by the system clipboard (opened on first use).
    pub fn new() -> Self {
        Self {
            system: None,
            use_system: true,
            local: String::new(),
            local_image: None,
        }
    }

    /// A clipboard that never touches the system clipboard.
    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self {
            system: None,
            use_system: false,
            local: String::new(),
            local_image: None,
        }
    }

    fn system(&mut self) -> Result<&mut arboard::Clipboard, String> {
        if !self.use_system {
            return Err("system clipboard disabled".to_string());
        }
        if self.system.is_none() {
            self.system = Some(arboard::Clipboard::new().map_err(|e| e.to_string())?);
        }
        Ok(self.system.as_mut().expect("opened above"))
    }

    /// Copy `text`. The text stays available to [`Clipboard::get_text`] even when the
    /// system clipboard rejects it; the error then says so.
    pub fn set_text(&mut self, text: &str) -> Result<(), String> {
        self.local = text.to_string();
        if !self.use_system {
            return Ok(());
        }
        match self
            .system()
            .and_then(|c| c.set_text(text).map_err(|e| e.to_string()))
        {
            Ok(()) => Ok(()),
            Err(e) => {
                // Drop a possibly broken handle so the next call reopens it.
                self.system = None;
                Err(format!(
                    "system clipboard unavailable ({e}); copied within okeanos only"
                ))
            }
        }
    }

    /// Current clipboard text, or `None` if there is nothing pasteable. Falls back to the
    /// last text copied inside okeanos only when the system clipboard is unreachable.
    pub fn get_text(&mut self) -> Option<String> {
        if self.use_system {
            if self.system.is_none() {
                self.system = arboard::Clipboard::new().ok();
            }
            if let Some(clipboard) = self.system.as_mut() {
                match clipboard.get_text() {
                    Ok(text) if !text.is_empty() => return Some(text),
                    Ok(_) | Err(arboard::Error::ContentNotAvailable) => return None,
                    Err(_) => self.system = None,
                }
            }
        }
        (!self.local.is_empty()).then(|| self.local.clone())
    }
}

/// Maximum encoded PNG size accepted from the clipboard (5 MiB, matching vision provider caps).
const MAX_CLIPBOARD_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// Standard IEEE 802.3 CRC32 for PNG chunks.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(chunk_type);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

/// Encode raw RGBA8888 pixels (`width * height * 4` bytes) into RFC 2083 PNG bytes.
fn encode_rgba_to_png(width: usize, height: usize, rgba: &[u8]) -> Result<Vec<u8>, String> {
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    if width == 0 || height == 0 {
        return Err("image has zero dimensions".to_string());
    }
    let width_u32 = u32::try_from(width).map_err(|_| "image width overflow".to_string())?;
    let height_u32 = u32::try_from(height).map_err(|_| "image height overflow".to_string())?;
    let row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| "image row overflow".to_string())?;
    let expected = row_bytes
        .checked_mul(height)
        .ok_or_else(|| "image dimensions overflow".to_string())?;
    if rgba.len() != expected {
        return Err(format!(
            "RGBA buffer length {} does not match {}x{}x4",
            rgba.len(),
            width,
            height
        ));
    }

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    for row in rgba.chunks_exact(row_bytes) {
        // Filter type 0 (None) precedes each RGBA scanline.
        encoder
            .write_all(&[0u8])
            .and_then(|()| encoder.write_all(row))
            .map_err(|e| format!("failed to compress PNG scanlines: {e}"))?;
    }
    let compressed = encoder
        .finish()
        .map_err(|e| format!("failed to finish PNG compression: {e}"))?;

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width_u32.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height_u32.to_be_bytes());
    ihdr[8] = 8; // 8-bit depth
    ihdr[9] = 6; // RGBA color type

    let mut out = Vec::with_capacity(8 + 25 + 12 + compressed.len() + 12);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    push_png_chunk(&mut out, b"IHDR", &ihdr);
    push_png_chunk(&mut out, b"IDAT", &compressed);
    push_png_chunk(&mut out, b"IEND", &[]);

    if out.len() > MAX_CLIPBOARD_IMAGE_BYTES {
        return Err(format!(
            "encoded PNG ({} bytes) exceeds {} byte limit",
            out.len(),
            MAX_CLIPBOARD_IMAGE_BYTES
        ));
    }
    Ok(out)
}

impl Clipboard {
    /// Store `image` in the in-process fallback buffer after validating its base64 payload.
    pub fn set_image(&mut self, image: ImagePart) -> Result<(), String> {
        let _ = base64::engine::general_purpose::STANDARD
            .decode(&image.data)
            .map_err(|e| e.to_string())?;
        self.local_image = Some(image);
        Ok(())
    }

    /// Current clipboard image encoded as PNG (`image/png`), or `None` if there is nothing
    /// pasteable (or the encoded image exceeds [`MAX_CLIPBOARD_IMAGE_BYTES`]). Falls back to
    /// the last image stored in-process only when the system clipboard is unreachable.
    pub fn get_image(&mut self) -> Option<ImagePart> {
        if self.use_system {
            if self.system.is_none() {
                self.system = arboard::Clipboard::new().ok();
            }
            if let Some(clipboard) = self.system.as_mut() {
                match clipboard.get_image() {
                    Ok(image_data) => {
                        let png_bytes = encode_rgba_to_png(
                            image_data.width,
                            image_data.height,
                            image_data.bytes.as_ref(),
                        )
                        .ok()?;
                        let data = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
                        return Some(ImagePart {
                            media_type: "image/png".to_string(),
                            data,
                        });
                    }
                    Err(arboard::Error::ContentNotAvailable) => return None,
                    Err(_) => self.system = None,
                }
            }
        }
        self.local_image.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    #[test]
    fn in_memory_roundtrip() {
        let mut clipboard = Clipboard::in_memory();
        assert_eq!(clipboard.get_text(), None);
        clipboard.set_text("hello\nworld").unwrap();
        assert_eq!(clipboard.get_text().as_deref(), Some("hello\nworld"));
    }

    #[test]
    fn paste_key_matches_ctrl_v_and_shift_insert() {
        let ctrl_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
        assert!(is_paste_key(ctrl_v));
        assert!(is_ctrl_v(ctrl_v));
        assert!(!is_shift_insert(ctrl_v));
        assert!(is_paste_key(KeyEvent::new(
            KeyCode::Char('V'),
            KeyModifiers::CONTROL
        )));
        let shift_ins = KeyEvent::new(KeyCode::Insert, KeyModifiers::SHIFT);
        assert!(is_paste_key(shift_ins));
        assert!(is_shift_insert(shift_ins));
        assert!(!is_ctrl_v(shift_ins));
        // Raw SYN byte some consoles emit for Ctrl+V.
        assert!(is_ctrl_v(KeyEvent::new(
            KeyCode::Char('\u{16}'),
            KeyModifiers::NONE
        )));
        // Release still counts: Windows Terminal may only leak the key-up.
        let release = KeyEvent::new_with_kind(
            KeyCode::Char('v'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        );
        assert!(is_paste_key(release));
        assert!(!is_paste_key(KeyEvent::new(
            KeyCode::Char('v'),
            KeyModifiers::NONE
        )));
        assert!(!is_paste_key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL
        )));
    }

    #[test]
    fn rgba_encodes_to_valid_png() {
        use flate2::read::ZlibDecoder;
        use std::io::Read;

        // 2x2 RGBA pixels
        let rgba = vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ];
        let encoded = encode_rgba_to_png(2, 2, &rgba).expect("encode 2x2 RGBA");
        assert!(encoded.starts_with(b"\x89PNG\r\n\x1a\n"));
        // Verify IHDR chunk
        assert_eq!(&encoded[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(encoded[16..20].try_into().unwrap()), 2);
        assert_eq!(u32::from_be_bytes(encoded[20..24].try_into().unwrap()), 2);
        assert_eq!(encoded[24], 8); // bit depth
        assert_eq!(encoded[25], 6); // RGBA
        // Verify IDAT decompresses to the exact filtered scanlines
        let idat_offset = 8 + 4 + 4 + 13 + 4;
        let idat_len =
            u32::from_be_bytes(encoded[idat_offset..idat_offset + 4].try_into().unwrap()) as usize;
        assert_eq!(&encoded[idat_offset + 4..idat_offset + 8], b"IDAT");
        let idat_data = &encoded[idat_offset + 8..idat_offset + 8 + idat_len];
        let mut raw = Vec::new();
        ZlibDecoder::new(idat_data)
            .read_to_end(&mut raw)
            .expect("valid zlib stream");
        // 2 rows x (1 filter byte + 2*4 RGBA bytes) = 18 bytes
        assert_eq!(raw.len(), 18);
        assert_eq!(raw[0], 0);
        assert_eq!(&raw[1..9], &rgba[0..8]);
        assert_eq!(raw[9], 0);
        assert_eq!(&raw[10..18], &rgba[8..16]);
        // Verify IEND trailer
        let iend_offset = idat_offset + 8 + idat_len + 4;
        assert_eq!(&encoded[iend_offset + 4..iend_offset + 8], b"IEND");
    }

    #[test]
    fn rgba_encoder_rejects_mismatched_buffer() {
        assert!(encode_rgba_to_png(0, 2, &[]).is_err());
        assert!(encode_rgba_to_png(2, 2, &[0u8; 4]).is_err());
    }
}
