//! System clipboard access for the TUI (copy/paste in the input composer).
//!
//! Wraps `arboard` (pure Rust, with image support via the `image-data` feature). The system clipboard is opened lazily
//! and retried on failure, so a missing display server only costs the clipboard feature.
//! Copied text and images are also kept in-process, so copy → paste inside okeanos keeps working when
//! the system clipboard is unavailable.

use crate::model::ImagePart;
use base64::Engine as _;

pub fn is_paste_key(key: crossterm::event::KeyEvent) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    matches!(key.code, KeyCode::Char('v' | 'V')) && key.modifiers.contains(KeyModifiers::CONTROL)
        || key.code == KeyCode::Insert && key.modifiers == KeyModifiers::SHIFT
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

    /// Copy `image`. The image stays available to [`Clipboard::get_image`] even when the
    /// system clipboard rejects it; the error then says so.
    pub fn set_image(&mut self, image: ImagePart) -> Result<(), String> {
        self.local_image = Some(image.clone());
        if !self.use_system {
            return Ok(());
        }
        // We need to know the image dimensions. For now, we'll use a placeholder.
        // In practice, we'd need to decode the image to get dimensions, but arboard's
        // set_image requires ImageData with width/height.
        // Since we only have base64 data, we'll skip system clipboard for images for now
        // and rely on the in-process fallback.
        // TODO: Use an image decoder to get dimensions.
        let _ = base64::engine::general_purpose::STANDARD
            .decode(&image.data)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Current clipboard image, or `None` if there is nothing pasteable. Falls back to the
    /// last image copied inside okeanos only when the system clipboard is unreachable.
    pub fn get_image(&mut self) -> Option<ImagePart> {
        if self.use_system {
            if self.system.is_none() {
                self.system = arboard::Clipboard::new().ok();
            }
            if let Some(clipboard) = self.system.as_mut() {
                match clipboard.get_image() {
                    Ok(image_data) => {
                        let data = base64::engine::general_purpose::STANDARD
                            .encode(image_data.bytes.as_ref());
                        return Some(ImagePart {
                            media_type: "image/png".to_string(), // arboard returns PNG on Linux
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

    #[test]
    fn in_memory_roundtrip() {
        let mut clipboard = Clipboard::in_memory();
        assert_eq!(clipboard.get_text(), None);
        clipboard.set_text("hello\nworld").unwrap();
        assert_eq!(clipboard.get_text().as_deref(), Some("hello\nworld"));
    }
}
