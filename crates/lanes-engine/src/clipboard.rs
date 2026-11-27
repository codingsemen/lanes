//! The clipboard's text, shared both ways during a session: what's copied on one PC can be
//! pasted on the other. Each side runs [`run`] on its own thread; text arrives and leaves through
//! channels (the session sends it as control messages).

use anyhow::Result;
use lanes_core::logging;
use lanes_proto::msg::MAX_CLIPBOARD;
use std::sync::Arc;
use std::sync::mpsc as std_mpsc;
use std::time::Duration;
use tokio::sync::mpsc;

/// The system clipboard, as a platform offers it.
pub trait Clipboard {
    /// A number that changes whenever something is copied (cheap: it's asked a few times a
    /// second).
    fn change_count(&mut self) -> u64;
    /// The clipboard's text, if it holds text.
    fn text(&mut self) -> Option<String>;
    fn set_text(&mut self, text: &str) -> Result<()>;
}

/// Opens the clipboard (on the thread that uses it).
pub type ClipboardSource = Arc<dyn Fn() -> Result<Box<dyn Clipboard>> + Send + Sync>;

/// How often the clipboard is looked at.
const POLL: Duration = Duration::from_millis(250);

/// Tells local copies from text that came from the other side.
pub struct Shared {
    clipboard: Box<dyn Clipboard>,
    count: u64,
    /// The text seen last (copied here or arrived): not sent (again).
    last: Option<String>,
}

impl Shared {
    /// What's on the clipboard now isn't sent: only what's copied from now on.
    pub fn new(mut clipboard: Box<dyn Clipboard>) -> Self {
        let count = clipboard.change_count();
        Self { clipboard, count, last: None }
    }

    /// Text copied here since the last call (None: nothing new, not text, too long, or what
    /// came from the other side).
    pub fn poll(&mut self) -> Option<String> {
        let count = self.clipboard.change_count();
        if count == self.count {
            return None;
        }
        self.count = count;
        let text = self.clipboard.text().filter(|t| !t.is_empty())?;
        if self.last.as_ref() == Some(&text) {
            return None;
        }
        if text.len() > MAX_CLIPBOARD {
            logging::info(format!(
                "clipboard: {} KB copied, more than the {} KB shared",
                text.len() / 1024,
                MAX_CLIPBOARD / 1024
            ));
            return None;
        }
        self.last = Some(text.clone());
        Some(text)
    }

    /// Puts text from the other side on the clipboard.
    pub fn apply(&mut self, text: String) {
        match self.clipboard.set_text(&text) {
            Ok(()) => {
                self.count = self.clipboard.change_count();
                self.last = Some(text);
            }
            Err(e) => logging::warn(format!("clipboard: {e:#}")),
        }
    }
}

/// Shares the clipboard until `incoming` closes (the session ended): copies here go to
/// `outgoing`, text from `incoming` onto the clipboard.
pub fn run(open: ClipboardSource, outgoing: mpsc::UnboundedSender<String>, incoming: std_mpsc::Receiver<String>) {
    let mut sync = match open() {
        Ok(c) => Shared::new(c),
        Err(e) => return logging::warn(format!("clipboard: {e:#}")),
    };
    logging::info("clipboard: shared");
    loop {
        match incoming.recv_timeout(POLL) {
            Ok(text) => sync.apply(text),
            Err(std_mpsc::RecvTimeoutError::Timeout) => {}
            Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if let Some(text) = sync.poll()
            && outgoing.send(text).is_err()
        {
            break;
        }
    }
}

/// A clipboard in memory (tests; platforms without one).
#[derive(Clone, Default)]
pub struct MemoryClipboard(pub Arc<std::sync::Mutex<(u64, Option<String>)>>);

impl MemoryClipboard {
    /// "Copies" text (as an app on this PC would).
    pub fn copy(&self, text: &str) {
        let mut c = self.0.lock().expect("lock");
        *c = (c.0 + 1, Some(text.to_string()));
    }

    pub fn get(&self) -> Option<String> {
        self.0.lock().expect("lock").1.clone()
    }
}

impl Clipboard for MemoryClipboard {
    fn change_count(&mut self) -> u64 {
        self.0.lock().expect("lock").0
    }
    fn text(&mut self) -> Option<String> {
        self.get()
    }
    fn set_text(&mut self, text: &str) -> Result<()> {
        self.copy(text);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_new_copies_but_not_what_arrived() {
        let clip = MemoryClipboard::default();
        clip.copy("before the session");
        let mut sync = Shared::new(Box::new(clip.clone()));
        assert_eq!(sync.poll(), None, "what was there before isn't sent");
        clip.copy("hello");
        assert_eq!(sync.poll().as_deref(), Some("hello"));
        assert_eq!(sync.poll(), None, "sent once");
        sync.apply("from the Mac".into());
        assert_eq!(clip.get().as_deref(), Some("from the Mac"));
        assert_eq!(sync.poll(), None, "not sent back");
        clip.copy("from the Mac"); // copied again here: the other side already has it
        assert_eq!(sync.poll(), None);
        clip.copy("again");
        assert_eq!(sync.poll().as_deref(), Some("again"));
    }

    #[test]
    fn skips_empty_and_too_long_text() {
        let clip = MemoryClipboard::default();
        let mut sync = Shared::new(Box::new(clip.clone()));
        clip.copy("");
        assert_eq!(sync.poll(), None);
        clip.copy(&"x".repeat(MAX_CLIPBOARD + 1));
        assert_eq!(sync.poll(), None);
    }
}
