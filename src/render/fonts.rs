//! The fonts every renderer starts from, and the characters none of them can draw.
use super::text_layout::script;
use cosmic_text::{fontdb, Family, FontSystem, LayoutGlyph};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::OnceLock,
};

static FONT_DIR: OnceLock<PathBuf> = OnceLock::new();

pub(crate) const NO_FONTS: &str = "rendering text with no usable fonts. Install a font (fonts-noto-cjk covers Korean, Japanese and Chinese), or start pptx with --font-dir DIR or BITEFOUNDRY_FONT_DIR";

/// Load the fonts under `dir` besides the installed ones. Set once, before the first render.
pub fn set_font_dir(dir: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(
        dir.is_dir(),
        "font directory not found: {}. Check --font-dir or BITEFOUNDRY_FONT_DIR",
        dir.display()
    );
    let _ = FONT_DIR.set(dir.to_owned());
    Ok(())
}

pub(super) fn load_font_dir(db: &mut fontdb::Database) {
    if let Some(dir) = FONT_DIR.get() {
        db.load_fonts_dir(dir);
    }
}

/// The installed fonts and those of the startup font directory.
pub fn font_system() -> FontSystem {
    let mut fonts = FontSystem::new();
    load_font_dir(fonts.db_mut());
    fonts
}

/// One entry of a result's root `warnings`.
#[derive(Clone, Debug, Serialize)]
pub struct RenderWarning {
    pub code: &'static str,
    /// Text clusters drawn as an empty box.
    pub count: usize,
    /// ISO 15924 codes; `Zyyy` for symbols and characters without a script.
    pub scripts: Vec<&'static str>,
    pub requested_fonts: Vec<String>,
    pub sample_chars: String,
    pub hint: &'static str,
}

/// Text clusters of the final layout that no loaded font has a glyph for.
#[derive(Clone, Debug, Default)]
pub struct MissingGlyphs {
    count: usize,
    scripts: BTreeSet<&'static str>,
    requested_fonts: BTreeSet<String>,
    sample: String,
    /// Text was left out because there is no font at all.
    pub(super) no_fonts: bool,
}

impl MissingGlyphs {
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Count the clusters of `glyphs` that shaped to `.notdef`. Their offsets address a line
    /// whose bytes from `base` on are `text`.
    pub(crate) fn add<'g>(
        &mut self,
        (text, base): (&str, usize),
        glyphs: impl IntoIterator<Item = &'g LayoutGlyph>,
        family: Family,
        lang: Option<&str>,
    ) {
        let mut last = None;
        for g in glyphs.into_iter().filter(|g| g.glyph_id == 0) {
            let cluster = text.get(g.start - base..g.end - base).unwrap_or_default();
            let blank = |c: char| c.is_whitespace() || c.is_control();
            if last.replace(g.start) == Some(g.start) || cluster.chars().all(blank) {
                continue;
            }
            self.count += 1;
            for c in cluster.chars().filter(|c| !blank(*c)) {
                self.scripts.insert(script(c, lang).unwrap_or("Zyyy"));
                self.sample_char(c);
            }
            if let Family::Name(name) = family {
                if !self.requested_fonts.contains(name) {
                    self.requested_fonts.insert(name.to_owned());
                }
            }
        }
    }

    fn sample_char(&mut self, c: char) {
        if self.sample.chars().count() < 12 && !self.sample.contains(c) {
            self.sample.push(c);
        }
    }

    pub(crate) fn merge(&mut self, other: &Self) {
        self.count += other.count;
        self.scripts.extend(&other.scripts);
        self.requested_fonts
            .extend(other.requested_fonts.iter().cloned());
        other.sample.chars().for_each(|c| self.sample_char(c));
        self.no_fonts |= other.no_fonts;
    }

    /// The one `missing_glyphs` warning, or nothing.
    pub fn warnings(&self) -> Vec<RenderWarning> {
        if self.is_empty() {
            return vec![];
        }
        vec![RenderWarning {
            code: "missing_glyphs",
            count: self.count,
            scripts: self.scripts.iter().copied().collect(),
            requested_fonts: self.requested_fonts.iter().cloned().collect(),
            sample_chars: self.sample.clone(),
            hint: "No loaded font has these characters: PDF and PNG show empty boxes, and text widths are off. Install a font that covers them (fonts-noto-cjk for Korean, Japanese and Chinese), or start pptx with --font-dir DIR or BITEFOUNDRY_FONT_DIR.",
        }]
    }
}
