use crate::ops::{OpsError, Result};
use bitefoundry_pptx::{EditOptions, EditReplay, PackagePatch, PptxDeck, PptxEdit, PptxError};
use bitefoundry_runtime::{write_atomic_no_follow, FileStamp};
use same_file::Handle;
use std::{
    collections::VecDeque,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Debug, Default, Clone)]
pub struct SaveOptions {
    pub strip_signatures: bool,
    pub strip_macros: bool,
    pub allow_macro_loss: bool,
    /// Explicit consent to replace this one existing Save As target. It never
    /// unlocks the signed open source or another link to it.
    pub allow_overwrite_target: Option<PathBuf>,
}

struct Source {
    path: PathBuf,
    handle: Handle,
    stamp: FileStamp,
    signed: bool,
    disk_source_bytes: Vec<u8>,
}

/// One undo or redo step and the label shown for it.
type HistoryEntry = (EditReplay, Option<String>);

pub struct DeckSession {
    deck: PptxDeck,
    source: Option<Source>,
    undo: VecDeque<HistoryEntry>,
    redo: VecDeque<HistoryEntry>,
}

fn load(bytes: Vec<u8>) -> Result<PptxDeck> {
    Ok(PptxDeck::from_bytes(bytes, Default::default())?)
}

impl DeckSession {
    pub fn blank() -> Result<Self> {
        Ok(Self {
            deck: PptxDeck::blank()?,
            source: None,
            undo: VecDeque::new(),
            redo: VecDeque::new(),
        })
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().canonicalize()?;
        let mut file = fs::File::open(&path)?;
        let stamp = FileStamp::capture(&path)
            .ok_or_else(|| OpsError::Conflict("source unavailable".into()))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let deck = load(bytes.clone())?;
        let source = Source {
            path,
            handle: Handle::from_file(file)?,
            stamp,
            signed: deck.is_digitally_signed(),
            disk_source_bytes: bytes,
        };
        Ok(Self {
            deck,
            source: Some(source),
            undo: VecDeque::new(),
            redo: VecDeque::new(),
        })
    }

    pub fn deck(&self) -> &PptxDeck {
        &self.deck
    }

    pub fn path(&self) -> Option<&Path> {
        self.source.as_ref().map(|s| s.path.as_path())
    }

    pub(crate) fn check_export_path(&self, output: &Path) -> Result<()> {
        if let Some(source) = self.path() {
            if output.try_exists()? && same_file::is_same_file(source, output)? {
                return Err(OpsError::BadRequest(
                    "Choose a different output path from the open deck".into(),
                ));
            }
        }
        Ok(())
    }

    pub fn reload(&mut self) -> Result<()> {
        *self = Self::open(
            self.path()
                .ok_or_else(|| OpsError::BadRequest("no source to reload".into()))?,
        )?;
        Ok(())
    }

    pub fn has_external_change(&self) -> Result<bool> {
        let Some(src) = &self.source else {
            return Ok(false);
        };
        let mut file = match fs::File::open(&src.path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            other => other?,
        };
        if FileStamp::capture(&src.path).as_ref() != Some(&src.stamp)
            || Handle::from_file(file.try_clone()?)? != src.handle
        {
            return Ok(true);
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes != src.disk_source_bytes)
    }

    pub fn is_signed(&self) -> bool {
        self.source.as_ref().is_some_and(|s| s.signed) || self.deck.is_digitally_signed()
    }

    pub fn is_protected(&self) -> bool {
        self.deck.summary().protection.is_some()
    }

    pub fn has_macros(&self) -> bool {
        self.deck.has_vba_macros()
    }

    pub fn apply_edits(&mut self, edits: &[PptxEdit], opts: &EditOptions) -> Result<bool> {
        self.apply_edits_labeled(edits, opts, None)
    }

    pub fn apply_edits_labeled(
        &mut self,
        edits: &[PptxEdit],
        opts: &EditOptions,
        label: Option<&str>,
    ) -> Result<bool> {
        let (patch, replay) = self.deck.apply_edits(edits, opts)?;
        self.apply_patch(patch, replay, label)
    }

    /// Applies a package patch built elsewhere (for example a cross-deck
    /// snapshot insert) as one undoable step.
    pub fn apply_patch(
        &mut self,
        patch: PackagePatch,
        replay: EditReplay,
        label: Option<&str>,
    ) -> Result<bool> {
        if replay.deltas.is_empty() {
            return Ok(false);
        }
        self.deck = load(self.deck.save_patched_to_bytes(&patch)?)?;
        if self.undo.len() == 200 {
            self.undo.pop_front();
        }
        self.undo.push_back((replay, label.map(str::to_owned)));
        self.redo.clear();
        Ok(true)
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.back().and_then(|(_, label)| label.as_deref())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.back().and_then(|(_, label)| label.as_deref())
    }

    pub fn undo(&mut self) -> Result<bool> {
        self.replay(false)
    }

    pub fn redo(&mut self) -> Result<bool> {
        self.replay(true)
    }

    fn replay(&mut self, forward: bool) -> Result<bool> {
        let (from, to) = if forward {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        let Some((entry, _)) = from.back() else {
            return Ok(false);
        };
        let mut patch = PackagePatch {
            strip_signatures: self.deck.is_digitally_signed(),
            ..Default::default()
        };
        for d in &entry.deltas {
            match if forward { &d.after } else { &d.before } {
                Some(bytes) if self.deck.package().has_part(&d.part) => {
                    patch.replace(&d.part, bytes.clone())
                }
                Some(bytes) => patch.add(&d.part, bytes.clone()),
                None => patch.remove(&d.part),
            };
        }
        self.deck = load(self.deck.save_patched_to_bytes(&patch)?)?;
        to.push_back(from.pop_back().unwrap());
        Ok(true)
    }

    pub fn save(&mut self, opts: SaveOptions) -> Result<()> {
        let path = self
            .path()
            .ok_or_else(|| OpsError::BadRequest("choose an output path".into()))?
            .to_owned();
        self.save_as(path, opts)
    }

    pub fn save_as(&mut self, dst: impl AsRef<Path>, opts: SaveOptions) -> Result<()> {
        let dst = dst.as_ref();
        let existing = dst.try_exists()?;
        let mut in_place = false;
        if let Some(s) = &self.source {
            in_place = dst == s.path || (existing && dst.canonicalize()? == s.path);
            if (s.signed || self.deck.is_digitally_signed())
                && (in_place
                    || (existing
                        && (s.handle == Handle::from_path(dst)?
                            || same_file::is_same_file(&s.path, dst)?)))
            {
                return Err(OpsError::Forbidden(
                    PptxError::SignedOriginalOverwrite.to_string(),
                ));
            }
        }
        let overwrite = existing && !in_place;
        if overwrite {
            let consented = match &opts.allow_overwrite_target {
                Some(target) => {
                    target == dst || (target.try_exists()? && same_file::is_same_file(target, dst)?)
                }
                None => false,
            };
            if !consented {
                return Err(OpsError::Conflict("output already exists".into()));
            }
        }
        let pptx = dst
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("pptx"));
        let macro_source = self.deck.has_vba_macros()
            || self
                .path()
                .and_then(Path::extension)
                .is_some_and(|e| e.eq_ignore_ascii_case("pptm"));
        if pptx && macro_source && !(opts.strip_macros || opts.allow_macro_loss) {
            return Err(OpsError::Forbidden(
                PptxError::MacroLossRequiresConsent.to_string(),
            ));
        }
        let options = EditOptions {
            strip_signatures: opts.strip_signatures,
            strip_macros: opts.strip_macros || (pptx && macro_source),
            ..Default::default()
        };
        let (patch, replay) = self.deck.apply_edits(&[], &options)?;
        let bytes = if replay.deltas.is_empty() {
            self.deck.package().source_bytes().to_vec()
        } else {
            self.deck.save_patched_to_bytes(&patch)?
        };
        let updated = if replay.deltas.is_empty() {
            None
        } else {
            Some(load(bytes.clone())?)
        };
        // Serialize the compare-and-replace step across concurrent HTTP and MCP requests.
        static COMMIT: Mutex<()> = Mutex::new(());
        let _guard = COMMIT.lock().unwrap_or_else(|e| e.into_inner());
        if in_place {
            if self.has_external_change()? {
                return Err(OpsError::Conflict(
                    "source changed on disk, reload before saving".into(),
                ));
            }
            write_atomic_no_follow(&self.source.as_ref().unwrap().path, &bytes)?;
        } else if overwrite {
            write_atomic_no_follow(dst, &bytes)?;
        } else {
            let mut temp = tempfile::NamedTempFile::new_in(dst.parent().unwrap_or(Path::new(".")))?;
            temp.write_all(&bytes)?;
            temp.as_file().sync_all()?;
            drop(temp.persist_noclobber(dst).map_err(|e| e.error)?);
        }
        let file = fs::File::open(dst)?;
        let source = Source {
            path: dst.canonicalize()?,
            stamp: FileStamp::capture(dst)
                .ok_or_else(|| OpsError::Conflict("output unavailable".into()))?,
            handle: Handle::from_file(file)?,
            signed: false,
            disk_source_bytes: bytes,
        };
        if let Some(deck) = updated {
            self.deck = deck;
            self.undo.clear();
            self.redo.clear();
        }
        self.source = Some(source);
        Ok(())
    }
}
