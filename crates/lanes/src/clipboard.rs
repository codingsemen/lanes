//! The system clipboard's text (through arboard) for sharing it during a session, with each
//! platform's cheap "something was copied" counter so it can be looked at often.
//!
//! Windows' line ends (CR LF) travel as LF and become CR LF again when text arrives there.

use anyhow::{Context, Result};
use lanes_engine::clipboard::{Clipboard, ClipboardSource};
use std::sync::Arc;

pub fn source() -> ClipboardSource {
    Arc::new(|| Ok(Box::new(System::open()?) as Box<dyn Clipboard>))
}

struct System {
    board: arboard::Clipboard,
}

impl System {
    fn open() -> Result<Self> {
        Ok(Self { board: arboard::Clipboard::new().context("can't open the clipboard")? })
    }
}

impl Clipboard for System {
    fn change_count(&mut self) -> u64 {
        #[cfg(windows)]
        {
            // SAFETY: no arguments; reads a counter.
            u64::from(unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() })
        }
        #[cfg(target_os = "macos")]
        {
            use objc2::runtime::AnyObject;
            use objc2::{class, msg_send};
            // SAFETY: NSPasteboard's shared clipboard and its change count (an NSInteger).
            unsafe {
                let board: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
                if board.is_null() {
                    return 0;
                }
                let count: isize = msg_send![board, changeCount];
                count as u64
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            // No counter here: the text itself, hashed.
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            self.board.get_text().ok().hash(&mut h);
            h.finish()
        }
    }

    fn text(&mut self) -> Option<String> {
        let text = self.board.get_text().ok()?;
        Some(if cfg!(windows) { text.replace("\r\n", "\n") } else { text })
    }

    fn set_text(&mut self, text: &str) -> Result<()> {
        let text = if cfg!(windows) { text.replace("\r\n", "\n").replace('\n', "\r\n") } else { text.to_string() };
        self.board.set_text(text).context("can't put the text on the clipboard")
    }
}
