use anyhow::Result;

pub trait ClipboardIo {
    fn get_text(&mut self) -> Result<String>;
    fn set_text(&mut self, text: &str) -> Result<()>;
}

pub struct OsClipboard(arboard::Clipboard);

impl OsClipboard {
    pub fn new() -> Result<Self> {
        Ok(Self(arboard::Clipboard::new()?))
    }
}

impl ClipboardIo for OsClipboard {
    fn get_text(&mut self) -> Result<String> {
        Ok(self.0.get_text()?)
    }

    fn set_text(&mut self, text: &str) -> Result<()> {
        Ok(self.0.set_text(text)?)
    }
}

#[derive(Default)]
pub struct MemoryClipboard(String);

impl ClipboardIo for MemoryClipboard {
    fn get_text(&mut self) -> Result<String> {
        Ok(self.0.clone())
    }

    fn set_text(&mut self, text: &str) -> Result<()> {
        text.clone_into(&mut self.0);
        Ok(())
    }
}
