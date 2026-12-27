use crate::audit::resolve_part;
use crate::ops::{OpsError, Result};
use bitefoundry_pptx::{
    xml_util, AddedPart, EditOptions, EditReplay, PackagePatch, PptxDeck, PptxEdit, PptxError,
    WorkingParts,
};
use bitefoundry_runtime::{write_atomic_no_follow, FileStamp};
use same_file::Handle;
use std::{
    collections::VecDeque,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

const CONTENT_TYPES: &str = "[Content_Types].xml";
const MAX_HISTORY_STEPS: usize = 200;
/// Undo and redo together keep at most this many before and after bytes.
const MAX_HISTORY_BYTES: usize = 128 * 1024 * 1024;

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
}

/// One undo or redo step and the label shown for it.
type HistoryEntry = (EditReplay, Option<String>);

pub struct DeckSession {
    deck: PptxDeck,
    source: Option<Source>,
    undo: VecDeque<HistoryEntry>,
    redo: VecDeque<HistoryEntry>,
    /// Before and after bytes held by `undo` and `redo` together.
    history_bytes: usize,
    /// Parts the latest edit, undo or redo touched; `None` after a load or a
    /// save that changed content.
    last_delta_parts: Option<Vec<String>>,
    /// Parts that edits added since the last load or save that changed content, and whether as
    /// macro parts.
    added: Vec<(String, bool)>,
}

fn load(bytes: Vec<u8>) -> Result<PptxDeck> {
    Ok(PptxDeck::from_bytes(bytes, Default::default())?)
}

fn replay_bytes(replay: &EditReplay) -> usize {
    let len = |b: &Option<Vec<u8>>| b.as_ref().map_or(0, Vec::len);
    replay.deltas.iter().fold(0, |sum: usize, d| {
        sum.saturating_add(len(&d.before))
            .saturating_add(len(&d.after))
    })
}

fn delta_parts(replay: &EditReplay) -> Vec<String> {
    replay.deltas.iter().map(|d| d.part.clone()).collect()
}

/// Whether `reader` yields exactly `expected`, compared in 64 KiB chunks.
fn stream_matches(mut reader: impl Read, expected: &[u8]) -> io::Result<bool> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut offset = 0;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if n == 0 {
            return Ok(offset == expected.len());
        }
        if expected.get(offset..offset + n) != Some(&buf[..n]) {
            return Ok(false);
        }
        offset += n;
    }
}

fn is_vba(kind: &str) -> bool {
    kind.to_ascii_lowercase().contains("vba")
}

fn is_vba_rel(rel_type: &str) -> bool {
    is_vba(rel_type.rsplit('/').next().unwrap_or_default())
}

/// `deck` without its macro parts, every relationship to them and their content types; `None` when
/// it has none of these. Edits may have unlinked or retyped a macro part, or the engine may have
/// removed it already and left links to it, so `base`, the deck before the edits, and `added`, the
/// parts edits added and whether as macro parts, name them too.
fn strip_macros(
    base: &PptxDeck,
    deck: &PptxDeck,
    added: &[(String, bool)],
    strip_signatures: bool,
) -> Result<Option<PptxDeck>> {
    let strip = EditOptions {
        strip_signatures: true,
        strip_macros: true,
        force_unprotect: true,
    };
    let mut macros = base.apply_edits(&[], &strip)?.0.removed;
    let mut w = WorkingParts::new(deck.package());
    let gone = added.iter().filter(|(p, vba)| *vba || !w.has_part(p));
    macros.extend(gone.map(|(p, _)| p.clone()));
    let names = w.part_names();
    let mut links = Vec::new();
    for source in names.iter().map(String::as_str).chain([""]) {
        for rel in w.read_rels(source)? {
            let vba = is_vba_rel(&rel.rel_type);
            let part = (!rel.is_external()).then(|| resolve_part(source, &rel.target));
            links.push((source, rel.id, part.unwrap_or_default(), vba));
        }
    }
    let typed = is_vba(&w.read_utf8(CONTENT_TYPES)?);
    for name in names.iter().filter(|n| !n.ends_with(".rels")) {
        if links.iter().any(|l| l.3 && l.2.eq_ignore_ascii_case(name))
            || (typed && w.content_type(name)?.is_some_and(|(kind, _)| is_vba(&kind)))
        {
            macros.insert(name.clone());
        }
    }
    for (source, id, part, vba) in &links {
        if *vba || macros.iter().any(|m| m.eq_ignore_ascii_case(part)) {
            w.remove_rel(source, id)?;
        }
    }
    for part in &macros {
        let (dir, file) = part.rsplit_once('/').unwrap_or(("", part));
        w.remove(part);
        w.remove(format!("{dir}/_rels/{file}.rels").trim_start_matches('/'));
        w.remove_ct_override(part)?;
    }
    let mut types = w.read_utf8(CONTENT_TYPES)?;
    for node in xml_util::parse(&types)?.children.iter().rev() {
        if node.attr("ContentType").is_some_and(is_vba) {
            types.replace_range(node.range(), "");
        }
    }
    w.stage(CONTENT_TYPES, types);
    let (patch, replay) = w.into_patch_and_replay(strip_signatures)?;
    if replay.deltas.is_empty() {
        return Ok(None);
    }
    Ok(Some(deck.apply_patch_in_memory(&patch)?))
}

impl DeckSession {
    pub fn blank() -> Result<Self> {
        Ok(Self {
            deck: PptxDeck::blank()?,
            source: None,
            undo: VecDeque::new(),
            redo: VecDeque::new(),
            history_bytes: 0,
            last_delta_parts: None,
            added: Vec::new(),
        })
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().canonicalize()?;
        let mut file = fs::File::open(&path)?;
        let stamp = FileStamp::capture(&path)
            .ok_or_else(|| OpsError::Conflict("source unavailable".into()))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let deck = load(bytes)?;
        let source = Source {
            path,
            handle: Handle::from_file(file)?,
            stamp,
            signed: deck.is_digitally_signed(),
        };
        Ok(Self {
            deck,
            source: Some(source),
            undo: VecDeque::new(),
            redo: VecDeque::new(),
            history_bytes: 0,
            last_delta_parts: None,
            added: Vec::new(),
        })
    }

    pub fn deck(&self) -> &PptxDeck {
        &self.deck
    }

    #[cfg(test)]
    pub(crate) fn history_bytes(&self) -> usize {
        self.history_bytes
    }

    pub(crate) fn last_delta_parts(&self) -> Option<&[String]> {
        self.last_delta_parts.as_deref()
    }

    /// What the `AddPart` edits of the latest undo step created and it did not delete again.
    pub(crate) fn last_added_parts(&self) -> &[AddedPart] {
        self.undo.back().map_or(&[], |(r, _)| &r.added_parts)
    }

    /// Drops the oldest undo steps past either budget, always keeping the latest one.
    fn evict_history(&mut self, max_steps: usize, max_bytes: usize) {
        let undo = &mut self.undo;
        while undo.len() > max_steps || (undo.len() > 1 && self.history_bytes > max_bytes) {
            if let Some((old, _)) = undo.pop_front() {
                self.history_bytes = self.history_bytes.saturating_sub(replay_bytes(&old));
            }
        }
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
        let file = match fs::File::open(&src.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
            other => other?,
        };
        if FileStamp::capture(&src.path).as_ref() != Some(&src.stamp)
            || Handle::from_file(file.try_clone()?)? != src.handle
        {
            return Ok(true);
        }
        // Open and save keep the deck's base archive identical to the file.
        Ok(!stream_matches(file, self.deck.package().source_bytes())?)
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
        let changed = self.apply_patch(patch, replay, label)?;
        self.added.extend(edits.iter().filter_map(|e| match e {
            PptxEdit::AddPart(a) => Some((
                a.part_path.trim_start_matches('/').to_owned(),
                is_vba(&a.content_type) || is_vba_rel(&a.rel_type),
            )),
            _ => None,
        }));
        Ok(changed)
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
        self.deck = self.deck.apply_patch_in_memory(&patch)?;
        self.last_delta_parts = Some(delta_parts(&replay));
        for (old, _) in self.redo.drain(..) {
            self.history_bytes = self.history_bytes.saturating_sub(replay_bytes(&old));
        }
        self.history_bytes = self.history_bytes.saturating_add(replay_bytes(&replay));
        self.undo.push_back((replay, label.map(str::to_owned)));
        self.evict_history(MAX_HISTORY_STEPS, MAX_HISTORY_BYTES);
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
        // A failed replay leaves the deck, both queues and their byte total as they were.
        self.deck = self.deck.apply_patch_in_memory(&patch)?;
        let moved = from.pop_back().unwrap();
        self.last_delta_parts = Some(delta_parts(&moved.0));
        to.push_back(moved);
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
        let stripped = if options.strip_macros {
            let package = self.deck.package();
            let base = PptxDeck::from_bytes(package.source_bytes().to_vec(), package.config())?;
            strip_macros(&base, &self.deck, &self.added, options.strip_signatures)?
        } else {
            None
        };
        let deck = stripped.as_ref().unwrap_or(&self.deck);
        let (patch, replay) = deck.apply_edits(&[], &options)?;
        let content_changed = stripped.is_some() || !replay.deltas.is_empty();
        // In-memory edits are written as a compact archive the deck then reopens,
        // so its base bytes match the file again and the overlay is released.
        let package = deck.package();
        let rebased = if content_changed {
            Some(deck.save_patched_to_bytes(&patch)?)
        } else if package.has_overlay() {
            Some(package.to_zip_bytes().map_err(PptxError::from)?)
        } else {
            None
        };
        let cfg = package.config();
        let updated = rebased.map(|b| PptxDeck::from_bytes(b, cfg)).transpose()?;
        let current = updated.as_ref().unwrap_or(&self.deck);
        let out_bytes = current.package().source_bytes();
        // Serialize the compare-and-replace step across concurrent HTTP and MCP requests.
        static COMMIT: Mutex<()> = Mutex::new(());
        let _guard = COMMIT.lock().unwrap_or_else(|e| e.into_inner());
        if in_place {
            if self.has_external_change()? {
                return Err(OpsError::Conflict(
                    "source changed on disk, reload before saving".into(),
                ));
            }
            write_atomic_no_follow(&self.source.as_ref().unwrap().path, out_bytes)?;
        } else if overwrite {
            write_atomic_no_follow(dst, out_bytes)?;
        } else {
            let mut temp = tempfile::NamedTempFile::new_in(dst.parent().unwrap_or(Path::new(".")))?;
            temp.write_all(out_bytes)?;
            temp.as_file().sync_all()?;
            drop(temp.persist_noclobber(dst).map_err(|e| e.error)?);
        }
        let file = fs::File::open(dst)?;
        let source = Source {
            path: dst.canonicalize()?,
            stamp: FileStamp::capture(dst)
                .ok_or_else(|| OpsError::Conflict("output unavailable".into()))?,
            handle: Handle::from_file(file)?,
            signed: current.is_digitally_signed(),
        };
        if let Some(deck) = updated {
            self.deck = deck;
        }
        // A save that only rebases keeps the history; one that changed content clears it.
        if content_changed {
            self.undo.clear();
            self.redo.clear();
            self.history_bytes = 0;
            self.last_delta_parts = None;
            self.added.clear();
        }
        self.source = Some(source);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitefoundry_pptx::PartDelta;
    use std::io::Cursor;

    /// Reads at most `step` bytes per call and is interrupted once first.
    struct Short<R> {
        inner: R,
        step: usize,
        interrupted: bool,
    }

    impl<R: Read> Read for Short<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if !std::mem::replace(&mut self.interrupted, true) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = buf.len().min(self.step);
            self.inner.read(&mut buf[..n])
        }
    }

    fn short(bytes: &[u8]) -> Short<Cursor<Vec<u8>>> {
        Short {
            inner: Cursor::new(bytes.to_vec()),
            step: 1000,
            interrupted: false,
        }
    }

    #[test]
    fn streamed_compare_finds_flips_truncation_and_trailing_bytes() -> io::Result<()> {
        let expected: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        assert!(stream_matches(short(&expected), &expected)?);
        assert!(stream_matches(Cursor::new(&expected), &expected)?);
        let mut flipped = expected.clone();
        flipped[64 * 1024 + 7] ^= 1;
        assert!(!stream_matches(short(&flipped), &expected)?);
        assert!(!stream_matches(Cursor::new(&flipped), &expected)?);
        assert!(!stream_matches(
            short(&expected[..expected.len() - 1]),
            &expected
        )?);
        let mut longer = expected.clone();
        longer.push(0);
        assert!(!stream_matches(short(&longer), &expected)?);
        assert!(stream_matches(Cursor::new(b""), b"")?);
        Ok(())
    }

    fn step(before: usize, after: usize) -> HistoryEntry {
        let replay = EditReplay {
            deltas: vec![PartDelta {
                part: "ppt/slides/slide1.xml".into(),
                before: Some(vec![0; before]),
                after: (after > 0).then(|| vec![0; after]),
            }],
            ..Default::default()
        };
        (replay, None)
    }

    #[test]
    fn history_budget_evicts_oldest_but_keeps_the_latest_step() {
        let mut s = DeckSession::blank().unwrap();
        s.undo = (0..5).map(|_| step(10, 10)).collect();
        s.history_bytes = 100;
        s.evict_history(3, usize::MAX);
        assert_eq!((s.undo.len(), s.history_bytes), (3, 60));
        s.evict_history(200, 45);
        assert_eq!((s.undo.len(), s.history_bytes), (2, 40));
        s.undo.push_back(step(500, 0));
        s.history_bytes += 500;
        s.evict_history(200, 45);
        let one = (s.undo.len(), s.history_bytes);
        assert_eq!(one, (1, 500), "one oversized step stays");
        s.undo.push_back(step(1, 1));
        s.history_bytes += 2;
        s.evict_history(200, 45);
        assert_eq!((s.undo.len(), s.history_bytes), (1, 2));
    }

    fn hide(hidden: bool) -> [PptxEdit; 1] {
        [PptxEdit::SetSlideHidden {
            slide_id: 256,
            hidden,
        }]
    }

    #[test]
    fn history_bytes_follow_undo_redo_and_discarded_redo() -> Result<()> {
        let mut s = DeckSession::blank()?;
        s.apply_edits(&hide(true), &Default::default())?;
        assert_eq!(
            s.last_delta_parts(),
            Some(&["ppt/slides/slide1.xml".to_string()][..])
        );
        let one = s.history_bytes();
        assert!(one > 0);
        s.apply_edits(&hide(false), &Default::default())?;
        let two = s.history_bytes();
        assert!(two > one);
        assert!(s.undo()?);
        assert_eq!(s.history_bytes(), two);
        assert!(s.undo()?);
        assert!(s.redo()?);
        assert_eq!(s.history_bytes(), two);
        assert_eq!(s.undo.len() + s.redo.len(), 2);
        // A new edit discards the redo step and its bytes.
        s.apply_edits(&hide(false), &Default::default())?;
        assert!(!s.can_redo());
        assert_eq!(s.history_bytes(), two);
        Ok(())
    }

    fn signed_bytes() -> Result<Vec<u8>> {
        let deck = PptxDeck::blank()?;
        let mut w = WorkingParts::new(deck.package());
        let origin = "_xmlsignatures/origin.sigs";
        w.ensure_rel(
            "",
            "http://schemas.openxmlformats.org/package/2006/relationships/digital-signature/origin",
            origin,
            false,
        )?;
        w.stage(origin, vec![]);
        w.ensure_ct_override(
            origin,
            "application/vnd.openxmlformats-package.digital-signature-origin",
        )?;
        Ok(deck.save_patched_to_bytes(&w.into_patch_and_replay(false)?.0)?)
    }

    #[test]
    fn normal_save_rebases_and_keeps_history() -> Result<()> {
        let d = tempfile::tempdir()?;
        let a = d.path().join("a.pptx");
        let mut s = DeckSession::blank()?;
        s.apply_edits_labeled(&hide(true), &Default::default(), Some("Hide slide"))?;
        s.apply_edits(&hide(false), &Default::default())?;
        assert!(s.undo()?);
        assert!(s.deck().package().has_overlay());
        let bytes = s.history_bytes();
        s.save_as(&a, SaveOptions::default())?;
        assert!(!s.deck().package().has_overlay());
        assert_eq!(s.deck().package().source_bytes(), fs::read(&a)?.as_slice());
        assert!(!s.has_external_change()?);
        assert!(!s.is_signed());
        assert_eq!(
            (s.undo_label(), s.redo_label(), s.history_bytes()),
            (Some("Hide slide"), None, bytes)
        );
        assert!(s.can_redo());
        assert!(s.deck().slides()[0].hidden);
        // The kept history still applies to the rebased deck.
        assert!(s.undo()?);
        assert!(!s.deck().slides()[0].hidden);
        s.save(SaveOptions::default())?;
        assert!(!s.has_external_change()?);
        Ok(())
    }

    #[test]
    fn signed_restore_needs_consent_and_a_content_change_clears_history() -> Result<()> {
        let d = tempfile::tempdir()?;
        let signed = d.path().join("signed.pptx");
        fs::write(&signed, signed_bytes()?)?;
        let mut s = DeckSession::open(&signed)?;
        assert!(s.is_signed());
        let strip = EditOptions {
            strip_signatures: true,
            ..Default::default()
        };
        s.apply_edits(&hide(true), &strip)?;
        assert!(!s.deck().is_digitally_signed());
        assert!(s.undo()?);
        assert!(s.deck().is_digitally_signed() && s.deck().package().has_overlay());
        let copy = d.path().join("copy.pptx");
        assert!(s.save_as(&copy, SaveOptions::default()).is_err());
        assert!(!copy.exists());
        assert!(s.can_redo() && s.history_bytes() > 0);
        assert_eq!(s.path(), Some(signed.canonicalize()?.as_path()));
        assert!(s.deck().is_digitally_signed());
        s.save_as(
            &copy,
            SaveOptions {
                strip_signatures: true,
                ..Default::default()
            },
        )?;
        assert!(!s.deck().is_digitally_signed());
        assert!(!s.can_undo() && !s.can_redo());
        assert_eq!((s.history_bytes(), s.last_delta_parts()), (0, None));
        assert!(!s.has_external_change()? && !s.is_signed());
        Ok(())
    }
}
