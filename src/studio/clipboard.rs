//! Studio keeps native objects alongside the terminal's plain-text clipboard.
use super::{
    canvas_edit::{self, select, selection, transform},
    ActionId, StudioApp,
};
use anyhow::{ensure, Context, Result};
use bitefoundry_pptx::{
    package_transfer::{
        extract_shape_snapshot, extract_slide_snapshot, insert_shape_snapshot,
        insert_slide_snapshot,
    },
    shapes::next_shape_id,
    xml_util::scan,
    BulletSpec, EditReplay, GraphicFrameKind, HyperlinkAction, PackagePatch, PptxDeck, PptxEdit,
    PptxError, ShapeKind, ShapeNode, TextBody, TextParagraph, TextRun, TextStyle, WorkingParts,
};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    io::{self, IsTerminal, Write},
};

pub trait ClipboardIo {
    fn get_text(&mut self) -> Result<String>;
    fn set_text(&mut self, text: &str) -> Result<()>;
    /// The bitmap another app copied, if any.
    fn get_image(&mut self) -> Option<tiny_skia::Pixmap> {
        None
    }
    /// Rich text beside its plain text. Apps that read only text get `plain`.
    fn set_html(&mut self, html: &str, plain: &str) -> Result<()> {
        let _ = html;
        self.set_text(plain)
    }
    fn get_html(&mut self) -> Option<String> {
        None
    }
}

#[derive(Default)]
pub struct OsClipboard(Option<arboard::Clipboard>);

impl OsClipboard {
    pub fn new() -> Result<Self> {
        ensure!(
            std::env::var_os("SSH_CONNECTION").is_none(),
            "System clipboard unavailable over SSH"
        );
        Ok(Self(Some(arboard::Clipboard::new()?)))
    }
    fn handle(&mut self) -> Result<&mut arboard::Clipboard> {
        if self.0.is_none() {
            *self = Self::new()?
        }
        self.0.as_mut().context("System clipboard unavailable")
    }
}

impl ClipboardIo for OsClipboard {
    fn get_text(&mut self) -> Result<String> {
        Ok(self.handle()?.get_text()?)
    }

    fn set_text(&mut self, text: &str) -> Result<()> {
        Ok(self.handle()?.set_text(text)?)
    }

    fn get_image(&mut self) -> Option<tiny_skia::Pixmap> {
        let image = self.handle().ok()?.get_image().ok()?;
        bitefoundry_pixel_ui::rgba_to_premultiplied_pixmap(
            image.width.try_into().ok()?,
            image.height.try_into().ok()?,
            &image.bytes,
        )
    }

    fn set_html(&mut self, html: &str, plain: &str) -> Result<()> {
        Ok(self.handle()?.set_html(html, Some(plain))?)
    }

    fn get_html(&mut self) -> Option<String> {
        self.handle().ok()?.get().html().ok()
    }
}

#[derive(Default)]
pub struct MemoryClipboard {
    text: String,
    pub image: Option<tiny_skia::Pixmap>,
    pub html: Option<String>,
}

impl ClipboardIo for MemoryClipboard {
    fn get_text(&mut self) -> Result<String> {
        Ok(self.text.clone())
    }

    fn set_text(&mut self, text: &str) -> Result<()> {
        text.clone_into(&mut self.text);
        Ok(())
    }

    fn get_image(&mut self) -> Option<tiny_skia::Pixmap> {
        self.image.clone()
    }

    fn set_html(&mut self, html: &str, plain: &str) -> Result<()> {
        self.html = Some(html.to_owned());
        self.set_text(plain)
    }

    fn get_html(&mut self) -> Option<String> {
        self.html.clone()
    }
}

pub use bitefoundry_tui_mouse::encode_osc52 as osc52_sequence;

#[derive(Clone, Debug)]
pub enum InternalClip {
    Shapes(ShapeClip),
    Slide(u32),
}

#[derive(Clone, Debug)]
pub struct ShapeClip {
    nodes: Vec<ShapeNode>,
    media: std::collections::BTreeMap<String, Vec<u8>>,
}

impl ShapeClip {
    /// `with_media`: keep picture bytes, which a paste without a snapshot needs.
    fn capture(deck: &PptxDeck, nodes: Vec<ShapeNode>, with_media: bool) -> Result<Self> {
        let mut media = std::collections::BTreeMap::new();
        let mut stack: Vec<_> = nodes.iter().collect();
        while let Some(node) = stack.pop() {
            match &node.kind {
                ShapeKind::Group { children, .. } => stack.extend(children),
                ShapeKind::Picture { part_path, .. }
                    if with_media && !media.contains_key(part_path) =>
                {
                    media.insert(part_path.clone(), deck.package().read_part(part_path)?);
                }
                _ => {}
            }
        }
        Ok(Self { nodes, media })
    }
}

#[derive(Default)]
pub struct StudioClipboard<C = OsClipboard> {
    pub internal: Option<InternalClip>,
    io: C,
    text: String,
    moving_slide: bool,
    /// A package holding the copied slide or shapes with every part they use,
    /// so a paste into another deck keeps charts, media and layouts.
    snapshot: Option<Vec<u8>>,
    /// The copied slide's XML and relationships, to tell its own deck from another.
    slide_key: Option<Vec<u8>>,
}

type Repeat = (BTreeSet<u32>, (i64, i64));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteMode {
    KeepSource,
    PlainText,
    Picture,
}

thread_local! {
    // Outlive selections, deck edits and F6 on the Studio event loop.
    static CLIP: RefCell<StudioClipboard> = RefCell::default();
    // The copies Ctrl+D made last and where the shape they copy sat.
    static REPEAT: RefCell<Option<Repeat>> = const { RefCell::new(None) };
}

fn slide_key(deck: &PptxDeck, slide_id: u32) -> Option<Vec<u8>> {
    let part = &deck
        .slides()
        .iter()
        .find(|s| s.slide_id == slide_id)?
        .part_path;
    let (dir, name) = part.rsplit_once('/')?;
    let mut key = deck.package().read_part(part).ok()?;
    key.extend(
        deck.package()
            .read_part(&format!("{dir}/_rels/{name}.rels"))
            .unwrap_or_default(),
    );
    Some(key)
}

/// A cut slide of `deck` waits for its paste. Always false while a clipboard command runs.
pub(super) fn has_pending_slide_move(deck: &PptxDeck) -> bool {
    CLIP.with(|clip| {
        clip.try_borrow().is_ok_and(|clip| match clip.internal {
            Some(InternalClip::Slide(id)) if clip.moving_slide => {
                clip.slide_key.is_some() && slide_key(deck, id) == clip.slide_key
            }
            _ => false,
        })
    })
}

/// Forget that the copied slide was cut; a paste then duplicates it.
pub(super) fn cancel_slide_move() {
    CLIP.with_borrow_mut(|clip| clip.moving_slide = false);
}

fn text_of(s: &ShapeNode) -> Vec<&TextBody> {
    match &s.kind {
        ShapeKind::Shape {
            text: Some(body), ..
        } => vec![body],
        ShapeKind::Group { children, .. } => children.iter().flat_map(text_of).collect(),
        _ => vec![],
    }
}

pub(super) fn description(s: &ShapeNode) -> String {
    match &s.kind {
        ShapeKind::Shape {
            text: Some(body), ..
        } => super::plain(body),
        ShapeKind::Group { children, .. } => children
            .iter()
            .map(description)
            .collect::<Vec<_>>()
            .join("\n"),
        _ => s.name.clone(),
    }
}

fn add_edit(slide_id: u32, mut node: ShapeNode) -> PptxEdit {
    node.id = 0;
    node.xml_span = Default::default();
    node.effective_xfrm = None;
    let shape = Box::new(node);
    match &shape.kind {
        ShapeKind::Connector { .. } => PptxEdit::AddConnector { slide_id, shape },
        ShapeKind::GraphicFrame(GraphicFrameKind::Table(table)) => PptxEdit::SetTable {
            slide_id,
            shape_id: None,
            xfrm: shape.raw_xfrm,
            table: table.clone(),
        },
        _ => PptxEdit::AddShape { slide_id, shape },
    }
}

// Groups are created from newly allocated sibling IDs by the package engine.
pub fn paste_shapes_edits(
    deck: &PptxDeck,
    slide_id: u32,
    shapes: &ShapeClip,
) -> Result<Vec<PptxEdit>> {
    fn add(
        clip: &ShapeClip,
        slide_id: u32,
        node: &ShapeNode,
        next: &mut u32,
        edits: &mut Vec<PptxEdit>,
    ) -> Result<u32> {
        if let ShapeKind::Group { children, .. } = &node.kind {
            let shape_ids = children
                .iter()
                .map(|s| add(clip, slide_id, s, next, edits))
                .collect::<Result<_>>()?;
            edits.push(PptxEdit::GroupShapes {
                slide_id,
                shape_ids,
            });
            if let Some(xfrm) = transform(node) {
                edits.push(PptxEdit::MoveResizeRotateShape {
                    slide_id,
                    shape_id: *next,
                    xfrm,
                });
            }
        } else if let ShapeKind::Picture {
            part_path, crop, ..
        } = &node.kind
        {
            edits.push(PptxEdit::AddPicture {
                slide_id,
                bytes: clip
                    .media
                    .get(part_path)
                    .context("Missing copied picture")?
                    .clone(),
                xfrm: transform(node).context("Missing picture bounds")?,
                alt_desc: node.alt_desc.clone(),
                svg_bytes: None,
                alt_title: node.alt_title.clone(),
                crop: None,
                effects: Default::default(),
            });
            if crop.is_some() {
                edits.push(PptxEdit::UpdatePicture {
                    slide_id,
                    shape_id: *next,
                    bytes: None,
                    crop: *crop,
                    svg_bytes: None,
                    alt_title: None,
                    alt_desc: None,
                    effects: None,
                });
            }
        } else {
            ensure!(
                matches!(
                    node.kind,
                    ShapeKind::Shape { .. }
                        | ShapeKind::Connector { .. }
                        | ShapeKind::GraphicFrame(GraphicFrameKind::Table(_))
                ),
                "Cannot paste {} as an editable shape",
                node.name
            );
            edits.push(add_edit(slide_id, node.clone()));
        }
        let id = *next;
        *next += 1;
        Ok(id)
    }

    let mut edits = vec![];
    let mut next = 0;
    if shapes.nodes.iter().any(|s| {
        matches!(
            s.kind,
            ShapeKind::Group { .. } | ShapeKind::Picture { crop: Some(_), .. }
        )
    }) {
        let slide = deck
            .slides()
            .iter()
            .find(|s| s.slide_id == slide_id)
            .context("Missing slide")?;
        let xml = WorkingParts::new(deck.package()).read_utf8(&slide.part_path)?;
        next = next_shape_id(&scan(&xml, None)?);
    }
    for s in &shapes.nodes {
        let mut node = s.clone();
        node.raw_xfrm = transform(s).map(|mut x| {
            x.off_x += 18 * 12700;
            x.off_y += 18 * 12700;
            x
        });
        add(shapes, slide_id, &node, &mut next, &mut edits)?;
    }
    Ok(edits)
}

impl<C: ClipboardIo> StudioClipboard<C> {
    pub fn new(io: C) -> Self {
        Self {
            io,
            internal: None,
            text: String::new(),
            moving_slide: false,
            snapshot: None,
            slide_key: None,
        }
    }

    fn write(
        &mut self,
        text: String,
        clip: Option<InternalClip>,
        html: Option<&str>,
    ) -> Result<()> {
        let sent = match html {
            Some(html) => self.io.set_html(html, &text),
            None => self.io.set_text(&text),
        };
        if sent.is_err() && io::stdout().is_terminal() {
            let mut out = io::stdout().lock();
            out.write_all(bitefoundry_tui_mouse::encode_osc52_auto(&text).as_bytes())?;
            out.flush()?;
        }
        self.text = text;
        self.internal = clip;
        self.moving_slide = false;
        self.snapshot = None;
        self.slide_key = None;
        Ok(())
    }

    fn read(&mut self) -> &str {
        if let Ok(value) = self.io.get_text() {
            if value != self.text {
                self.internal = None;
                self.text = value;
            }
        }
        &self.text
    }

    pub fn perform_action(&mut self, app: &mut StudioApp, action: ActionId) -> Result<()> {
        use ActionId::*;
        let slide_id = app.current_slide_id().context("No slide selected")?;
        let deck = app.session.deck();
        let idx = app.current_slide_index();
        let ids = selection(app);
        match action {
            Copy | Cut if ids.is_empty() => {
                let text = deck
                    .shapes(slide_id)?
                    .iter()
                    .map(description)
                    .collect::<Vec<_>>()
                    .join("\n");
                self.write(text, Some(InternalClip::Slide(slide_id)), None)?;
                self.snapshot = extract_slide_snapshot(deck, slide_id).ok();
                self.slide_key = slide_key(deck, slide_id);
                // Keep the original slide's relationships alive until the move.
                self.moving_slide = action == Cut;
                if self.moving_slide {
                    app.toasts.info("Paste to move slide");
                }
            }
            Copy | Cut => {
                let shapes: Vec<_> = deck
                    .shapes(slide_id)?
                    .into_iter()
                    .filter(|s| ids.contains(&s.id))
                    .collect();
                ensure!(!shapes.is_empty(), "Select a shape");
                let text = shapes
                    .iter()
                    .map(description)
                    .collect::<Vec<_>>()
                    .join("\n");
                let html: String = shapes.iter().flat_map(text_of).map(body_to_html).collect();
                let top: Vec<u32> = shapes.iter().map(|s| s.id).collect();
                let snapshot = extract_shape_snapshot(deck, slide_id, &top).ok();
                let shapes = ShapeClip::capture(deck, shapes, snapshot.is_none())?;
                if action == Cut && snapshot.is_none() {
                    paste_shapes_edits(deck, slide_id, &shapes)?;
                }
                let html = (!html.is_empty()).then_some(html.as_str());
                self.write(text, Some(InternalClip::Shapes(shapes)), html)?;
                self.snapshot = snapshot;
                if action == Cut {
                    let edits = ids
                        .into_iter()
                        .map(|shape_id| PptxEdit::DeleteShape { slide_id, shape_id })
                        .collect::<Vec<_>>();
                    app.apply_deck_edits(&edits, None)?;
                }
            }
            Paste => {
                self.read();
                let edits = match &self.internal {
                    Some(InternalClip::Slide(source)) => {
                        let slide_id = *source;
                        let here =
                            self.slide_key.is_some() && slide_key(deck, slide_id) == self.slide_key;
                        if let (false, Some(snapshot)) = (here, &self.snapshot) {
                            // Another deck: bring the slide with its layout, media and charts.
                            let (patch, replay) = insert_slide_snapshot(
                                deck,
                                snapshot,
                                Some(idx + 1),
                                &Default::default(),
                            )?;
                            let new = replay
                                .notes
                                .iter()
                                .find_map(|n| n.strip_prefix("slide ")?.parse().ok());
                            app.apply_session_patch(patch, replay, Some("Paste"))?;
                            match new {
                                Some(id) => app.select_slide(id),
                                None => app.select_slide_by_index(idx + 1),
                            }
                            self.moving_slide = false;
                            return Ok(());
                        }
                        let from = deck
                            .slides()
                            .iter()
                            .position(|s| s.slide_id == slide_id)
                            .context("Copied slide is no longer available")?;
                        let (index, edit) = if self.moving_slide {
                            let index = idx + usize::from(from > idx);
                            (index, PptxEdit::ReorderSlide { slide_id, index })
                        } else {
                            (
                                idx + 1,
                                PptxEdit::DuplicateSlide {
                                    slide_id,
                                    index: idx + 1,
                                },
                            )
                        };
                        app.apply_deck_edits(&[edit], None)?;
                        self.moving_slide = false;
                        app.select_slide_by_index(index);
                        return Ok(());
                    }
                    Some(InternalClip::Shapes(shapes)) => match &self.snapshot {
                        Some(snapshot) => {
                            return paste_snapshot(app, slide_id, snapshot, (STEP, STEP))
                        }
                        None => paste_shapes_edits(deck, slide_id, shapes)?,
                    },
                    None => {
                        if let Some(html) = self.io.get_html().filter(|h| !h.trim().is_empty()) {
                            return paste_body(app, html_to_body(&html));
                        }
                        // Text wins over the bitmap an app may copy beside it.
                        if self.io.get_text().map_or(true, |t| t.is_empty()) {
                            if let Some(image) = self.io.get_image() {
                                return paste_image(app, &image);
                            }
                        }
                        return paste_text_box(app, &self.text);
                    }
                };
                let before = deck.shapes(slide_id)?.len();
                app.apply_deck_edits(&edits, None)?;
                let pasted = app.session.deck().shapes(slide_id)?;
                select(app, pasted.iter().skip(before).map(|s| s.id));
            }
            _ => anyhow::bail!("Unsupported clipboard command"),
        }
        Ok(())
    }

    /// Keep source formatting, paste only the text, or only a copied bitmap.
    pub fn paste_special(&mut self, app: &mut StudioApp, mode: PasteMode) -> Result<()> {
        let pasted = match mode {
            PasteMode::KeepSource => self.perform_action(app, ActionId::Paste),
            PasteMode::PlainText => {
                let text = self.read().to_owned();
                if app.manip.text_draft.is_some() {
                    ensure!(!text.is_empty(), "Clipboard is empty");
                    canvas_edit::paste_into_draft(app, &text)
                } else {
                    paste_text_box(app, &text)
                }
            }
            PasteMode::Picture => {
                let image = self
                    .io
                    .get_image()
                    .context("The clipboard holds no picture")?;
                paste_image(app, &image)
            }
        };
        if pasted.is_ok() {
            self.moving_slide = false;
        }
        pasted
    }
}

const STEP: i64 = 18 * 12700;

/// Insert a shape snapshot moved by `offset` EMU and select the new shapes.
fn paste_snapshot(
    app: &mut StudioApp,
    slide_id: u32,
    snapshot: &[u8],
    (dx, dy): (i64, i64),
) -> Result<()> {
    let source = PptxDeck::from_bytes(snapshot.to_vec(), Default::default())?;
    let from = source.slides().first().context("Empty clipboard")?.slide_id;
    let edits = moved_by(from, &source.shapes(from)?, |_| true, (dx, dy));
    let (patch, _) = source.apply_edits(&edits, &Default::default())?;
    let moved = source.save_patched_to_bytes(&patch)?;
    let (patch, replay) =
        insert_shape_snapshot(app.session.deck(), slide_id, &moved, &Default::default())?;
    let ids: Vec<u32> = replay
        .notes
        .iter()
        .filter_map(|n| n.strip_prefix("shape ")?.parse().ok())
        .collect();
    app.apply_session_patch(patch, replay, Some("Paste"))?;
    select(app, ids);
    Ok(())
}

/// Moves of the `shapes` `pick` accepts by `(dx, dy)` EMU.
fn moved_by(
    slide_id: u32,
    shapes: &[ShapeNode],
    pick: impl Fn(u32) -> bool,
    (dx, dy): (i64, i64),
) -> Vec<PptxEdit> {
    shapes
        .iter()
        .filter(|s| pick(s.id))
        .filter_map(|s| {
            let mut xfrm = transform(s)?;
            xfrm.off_x += dx;
            xfrm.off_y += dy;
            Some(PptxEdit::MoveResizeRotateShape {
                slide_id,
                shape_id: s.id,
                xfrm,
            })
        })
        .collect()
}

/// `next`, made on the deck `first` leaves, folded into `first` as one step.
fn merge(first: &mut (PackagePatch, EditReplay), (patch, replay): (PackagePatch, EditReplay)) {
    for (part, bytes) in patch.modified {
        match first.0.added.get_mut(&part) {
            Some(added) => *added = bytes,
            None => drop(first.0.modified.insert(part, bytes)),
        }
    }
    for delta in replay.deltas {
        match first.1.deltas.iter_mut().find(|d| d.part == delta.part) {
            Some(d) => d.after = delta.after,
            None => first.1.deltas.push(delta),
        }
    }
    first.1.deltas.retain(|d| d.before != d.after);
}

/// Copy the selected top-level shapes `offset` EMU away as one undo step.
pub(super) fn duplicate_by(
    app: &mut StudioApp,
    ids: &BTreeSet<u32>,
    offset: (i64, i64),
) -> Result<()> {
    let slide = app.ui.selected_slide_id;
    let deck = app.session.deck();
    let top: Vec<u32> = deck
        .shapes(slide)?
        .iter()
        .map(|s| s.id)
        .filter(|id| ids.contains(id))
        .collect();
    ensure!(!top.is_empty(), "Select a shape");
    let mut done = match deck.duplicate_shapes(slide, &top, &Default::default()) {
        Ok(done) => done,
        // Markup the in-place copy does not know travels through a snapshot.
        Err(PptxError::Unsupported(_)) => {
            let snapshot = extract_shape_snapshot(deck, slide, &top)?;
            return paste_snapshot(app, slide, &snapshot, offset);
        }
        Err(e) => return Err(e.into()),
    };
    let new: Vec<u32> = (done.1.notes.iter())
        .filter_map(|n| n.strip_prefix("shape ")?.parse().ok())
        .collect();
    if offset != (0, 0) {
        let copy = deck.apply_patch_in_memory(&done.0)?;
        let edits = moved_by(slide, &copy.shapes(slide)?, |id| new.contains(&id), offset);
        merge(&mut done, copy.apply_edits(&edits, &Default::default())?);
    }
    app.apply_session_patch(done.0, done.1, Some("Paste"))?;
    select(app, new);
    Ok(())
}

/// Ctrl+D. Repeating it right after moving the copy repeats that displacement.
pub fn duplicate(app: &mut StudioApp) -> Result<()> {
    let ids = selection(app);
    let at = app
        .session
        .deck()
        .shapes(app.ui.selected_slide_id)?
        .iter()
        .filter(|s| ids.contains(&s.id))
        .find_map(transform)
        .map(|x| (x.off_x, x.off_y))
        .context("Select a shape")?;
    let step = REPEAT.with_borrow(|r| match r {
        Some((copies, from)) if *copies == ids => (at.0 - from.0, at.1 - from.1),
        _ => (190_500, 190_500),
    });
    duplicate_by(app, &ids, step)?;
    let copies = selection(app);
    REPEAT.set(Some((copies, at)));
    Ok(())
}

/// Duplicate the selected shapes, or the slide when nothing is selected.
pub fn duplicate_slide_or_shapes(app: &mut StudioApp) -> Result<()> {
    if !selection(app).is_empty() {
        return duplicate(app);
    }
    let slide_id = app.current_slide_id().context("No slide selected")?;
    let index = app.current_slide_index() + 1;
    app.apply_deck_edits(&[PptxEdit::DuplicateSlide { slide_id, index }], None)?;
    app.select_slide_by_index(index);
    Ok(())
}

pub(super) fn perform_action(app: &mut StudioApp, action: ActionId) -> Result<()> {
    CLIP.with_borrow_mut(|clip| clip.perform_action(app, action))
}

pub fn paste_special(app: &mut StudioApp, mode: PasteMode) -> Result<()> {
    CLIP.with_borrow_mut(|clip| clip.paste_special(app, mode))
}

pub(super) fn paste_text_box(app: &mut StudioApp, text: &str) -> Result<()> {
    ensure!(!text.is_empty(), "Clipboard is empty");
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    paste_body(app, super::text_body(&text, false))
}

/// A new text box holding `body`, placed where it covers the fewest shapes.
fn paste_body(app: &mut StudioApp, body: TextBody) -> Result<()> {
    let slide_id = app.current_slide_id().context("No slide selected")?;
    let linked = body
        .paragraphs
        .iter()
        .flat_map(|p| &p.runs)
        .any(|r| r.hyperlink.is_some());
    let mut plain = body.clone();
    for r in plain.paragraphs.iter_mut().flat_map(|p| &mut p.runs) {
        r.hyperlink = None;
    }
    let mut edit = super::add_shape(
        slide_id,
        super::placement(
            &app.session.deck().summary().slide_size,
            ActionId::InsertTextBox,
        ),
        ActionId::InsertTextBox,
        plain,
    );
    let deck = app.session.deck();
    if let PptxEdit::AddShape { shape, .. } = &mut edit {
        let x = transform(shape).context("Missing textbox bounds")?;
        shape.raw_xfrm = Some(super::canvas_edit::free_placement(
            &deck.shapes(slide_id)?,
            &deck.summary().slide_size,
            x.ext_cx,
            x.ext_cy,
        ));
    }
    let mut edits = vec![edit];
    if linked {
        // Links need a relationship, which only SetText creates.
        edits.push(PptxEdit::SetText {
            slide_id,
            shape_id: next_id(deck, slide_id)?,
            text: body,
        });
    }
    app.apply_deck_edits(&edits, None)?;
    let last = app.session.deck().shapes(slide_id)?.last().map(|s| s.id);
    select(app, last);
    Ok(())
}

fn next_id(deck: &PptxDeck, slide_id: u32) -> Result<u32> {
    let slide = deck
        .slides()
        .iter()
        .find(|s| s.slide_id == slide_id)
        .context("Missing slide")?;
    let xml = WorkingParts::new(deck.package()).read_utf8(&slide.part_path)?;
    Ok(next_shape_id(&scan(&xml, None)?))
}

/// A copied bitmap as a picture at its 96 DPI size, scaled down to fit the slide.
fn paste_image(app: &mut StudioApp, image: &tiny_skia::Pixmap) -> Result<()> {
    let slide_id = app.current_slide_id().context("No slide selected")?;
    let deck = app.session.deck();
    let size = &deck.summary().slide_size;
    let (w, h) = (image.width() as f64 * 9525., image.height() as f64 * 9525.);
    let fit = (size.cx_emu as f64 / w).min(size.cy_emu as f64 / h).min(1.);
    let xfrm = super::canvas_edit::free_placement(
        &deck.shapes(slide_id)?,
        size,
        (w * fit) as i64,
        (h * fit) as i64,
    );
    let edit = PptxEdit::AddPicture {
        slide_id,
        bytes: image.encode_png()?,
        xfrm,
        alt_desc: None,
        svg_bytes: None,
        alt_title: None,
        crop: None,
        effects: Default::default(),
    };
    app.apply_deck_edits(&[edit], None)?;
    let last = app.session.deck().shapes(slide_id)?.last().map(|s| s.id);
    select(app, last);
    Ok(())
}

pub(super) fn copy_text(text: String) -> Result<()> {
    CLIP.with_borrow_mut(|clip| clip.write(text, None, None))
}

/// The clipboard's text.
pub(super) fn text() -> String {
    CLIP.with_borrow_mut(|clip| clip.read().to_owned())
}

/// The text to paste into an open editor of several lines.
pub(super) fn paste_text() -> String {
    let text = text();
    text_pasted(&text, true);
    text
}

/// A field took `text`. Like every paste, that ends a pending slide move, unless nothing went in:
/// a field of one line drops the line breaks.
pub(super) fn text_pasted(text: &str, multiline: bool) {
    if text.contains(|c| multiline || !matches!(c, '\r' | '\n')) {
        cancel_slide_move();
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Bold, italic, underline, strikethrough, links and line breaks as HTML.
pub fn body_to_html(body: &TextBody) -> String {
    let mut html = String::new();
    for p in &body.paragraphs {
        html += "<p>";
        for r in &p.runs {
            if r.line_break {
                html += "<br>";
                continue;
            }
            let (st, mut s) = (&r.style, escape(&r.text));
            if st.bold == Some(true) {
                s = format!("<b>{s}</b>");
            }
            if st.italic == Some(true) {
                s = format!("<i>{s}</i>");
            }
            if st.underline.as_deref().is_some_and(|u| u != "none") {
                s = format!("<u>{s}</u>");
            }
            if st.strike.as_deref().is_some_and(|u| u != "noStrike") {
                s = format!("<s>{s}</s>");
            }
            if let Some(HyperlinkAction::External(url)) = &r.hyperlink {
                s = format!(r#"<a href="{}">{s}</a>"#, escape(url));
            }
            html += &s;
        }
        html += "</p>";
    }
    html
}

fn decode(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out += &rest[..i];
        rest = &rest[i..];
        let end = rest.find(';').filter(|&e| e <= 10);
        let ch = end.and_then(|e| match &rest[1..e] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            n => {
                let n = n.strip_prefix('#')?;
                match n.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => n.parse().ok(),
                }
                .and_then(char::from_u32)
            }
        });
        match (ch, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

fn href(tag: &str) -> Option<String> {
    let at = tag.to_ascii_lowercase().find("href=")? + 5;
    let value = &tag[at..];
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''));
    let value = match quote {
        Some(q) => value[1..].split(q).next()?,
        None => value
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()?,
    };
    let url = decode(value.trim());
    let lower = url.to_ascii_lowercase();
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|p| lower.starts_with(p))
        .then_some(url)
}

/// Runs from another app's HTML. Scripts, styles and other non-text elements are
/// dropped; only web and mail links survive.
pub fn html_to_body(html: &str) -> TextBody {
    #[derive(Default)]
    struct Depth {
        bold: u32,
        italic: u32,
        underline: u32,
        strike: u32,
        skip: u32,
    }
    let html = html
        .split_once("<!--StartFragment-->")
        .map_or(html, |(_, f)| {
            f.split("<!--EndFragment-->").next().unwrap_or(f)
        });
    let mut rest = &html[html.find('<').unwrap_or(0)..];
    let mut d = Depth::default();
    let mut links: Vec<Option<String>> = vec![];
    let mut paragraphs = vec![TextParagraph::default()];
    let mut space = false;
    while !rest.is_empty() {
        if let Some(comment) = rest.strip_prefix("<!--") {
            rest = comment.find("-->").map_or("", |i| &comment[i + 3..]);
            continue;
        }
        if let Some(open) = rest.strip_prefix('<') {
            let end = open.find('>').unwrap_or(open.len());
            let tag = &open[..end];
            rest = open.get(end + 1..).unwrap_or("");
            let close = tag.starts_with('/');
            let name = tag
                .trim_start_matches('/')
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            let count = |n: &mut u32| {
                if close {
                    *n = n.saturating_sub(1)
                } else {
                    *n += 1
                }
            };
            let p = paragraphs.last_mut().unwrap();
            match name.as_str() {
                "script" | "style" | "head" | "title" | "noscript" | "template" | "iframe"
                | "object" | "svg" => {
                    if !tag.ends_with('/') {
                        count(&mut d.skip)
                    }
                }
                _ if d.skip > 0 => {}
                "b" | "strong" => count(&mut d.bold),
                "i" | "em" => count(&mut d.italic),
                "u" | "ins" => count(&mut d.underline),
                "s" | "strike" | "del" => count(&mut d.strike),
                "a" if close => drop(links.pop()),
                "a" => links.push(href(tag)),
                "br" => {
                    p.runs.push(TextRun {
                        line_break: true,
                        ..Default::default()
                    });
                    space = false;
                }
                "p" | "div" | "li" | "tr" | "ul" | "ol" | "table" | "blockquote" | "h1" | "h2"
                | "h3" | "h4" | "h5" | "h6" => {
                    if !p.runs.is_empty() {
                        paragraphs.push(TextParagraph::default());
                    }
                    space = false;
                    if name == "li" && !close {
                        paragraphs.last_mut().unwrap().style.bullet =
                            Some(BulletSpec::Char("•".into()));
                    }
                }
                _ => {}
            }
            continue;
        }
        let end = rest.find('<').unwrap_or(rest.len());
        let text = &rest[..end];
        rest = &rest[end..];
        if d.skip > 0 {
            continue;
        }
        let p = paragraphs.last_mut().unwrap();
        let mut out = String::new();
        for ch in decode(text).chars() {
            if ch.is_whitespace() && ch != '\u{a0}' {
                space = true;
                continue;
            }
            if space && (!out.is_empty() || p.runs.last().is_some_and(|r| !r.line_break)) {
                out.push(' ');
            }
            space = false;
            out.push(if ch == '\u{a0}' { ' ' } else { ch });
        }
        if out.is_empty() {
            // Whitespace between two inline elements is a run of its own.
            if !(space && p.runs.last().is_some_and(|r| !r.line_break)) {
                continue;
            }
            out.push(' ');
            space = false;
        }
        p.runs.push(TextRun {
            text: out,
            style: TextStyle {
                bold: (d.bold > 0).then_some(true),
                italic: (d.italic > 0).then_some(true),
                underline: (d.underline > 0).then(|| "sng".into()),
                strike: (d.strike > 0).then(|| "sngStrike".into()),
                ..Default::default()
            },
            hyperlink: links
                .iter()
                .rev()
                .flatten()
                .next()
                .cloned()
                .map(HyperlinkAction::External),
            ..Default::default()
        });
    }
    while paragraphs.len() > 1 && paragraphs.last().is_some_and(|p| p.runs.is_empty()) {
        paragraphs.pop();
    }
    TextBody {
        paragraphs,
        ..Default::default()
    }
}

#[test]
fn copied_picture_keeps_its_bytes_when_pasted_into_another_deck() -> Result<()> {
    let mut source = StudioApp::blank(false, false)?;
    let slide_id = source.ui.selected_slide_id;
    let bytes = tiny_skia::Pixmap::new(3, 4).unwrap().encode_png()?;
    source.apply_deck_edits(
        &[PptxEdit::AddPicture {
            slide_id,
            bytes: bytes.clone(),
            xfrm: bitefoundry_pptx::Transform2D {
                ext_cx: 127000,
                ext_cy: 127000,
                ..Default::default()
            },
            alt_desc: Some("image".into()),
            svg_bytes: None,
            alt_title: None,
            crop: None,
            effects: Default::default(),
        }],
        None,
    )?;
    let id = source.session.deck().shapes(slide_id)?[0].id;
    select(&mut source, [id]);
    let mut clip = StudioClipboard::new(MemoryClipboard::default());
    clip.perform_action(&mut source, ActionId::Copy)?;
    drop(source);
    let mut target = StudioApp::blank(false, false)?;
    clip.perform_action(&mut target, ActionId::Paste)?;
    let deck = target.session.deck();
    let shapes = deck.shapes(target.ui.selected_slide_id)?;
    let ShapeKind::Picture { part_path, .. } = &shapes[0].kind else {
        panic!()
    };
    assert_eq!(deck.package().read_part(part_path)?, bytes);
    Ok(())
}

#[test]
fn pasting_a_copied_bitmap_adds_a_picture() -> Result<()> {
    let mut app = StudioApp::blank(false, false)?;
    let mut clip = StudioClipboard::new(MemoryClipboard {
        image: tiny_skia::Pixmap::new(40, 20),
        ..Default::default()
    });
    clip.perform_action(&mut app, ActionId::Paste)?;
    let deck = app.session.deck();
    let shapes = deck.shapes(app.ui.selected_slide_id)?;
    let ShapeKind::Picture { part_path, .. } = &shapes[0].kind else {
        panic!()
    };
    let x = shapes[0].raw_xfrm.unwrap();
    assert_eq!((x.ext_cx, x.ext_cy), (40 * 9525, 20 * 9525));
    assert!(deck.package().read_part(part_path)?.starts_with(b"\x89PNG"));
    Ok(())
}

#[cfg(test)]
mod duplicate_tests {
    use super::*;

    #[test]
    fn duplicate_is_one_in_memory_step_at_the_offset() -> Result<()> {
        for offset in [(91440, 45720), (0, 0)] {
            let mut app = StudioApp::blank(false, false)?;
            let slide = app.ui.selected_slide_id;
            app.perform_action(ActionId::InsertRect);
            let shape = app.session.deck().shapes(slide)?.remove(0);
            let before = transform(&shape).unwrap();
            duplicate_by(&mut app, &BTreeSet::from([shape.id]), offset)?;
            let shapes = app.session.deck().shapes(slide)?;
            let [_, copy] = &shapes[..] else {
                panic!("{shapes:?}")
            };
            assert_ne!(copy.id, shape.id);
            assert_eq!(selection(&app), BTreeSet::from([copy.id]));
            let after = transform(copy).unwrap();
            assert_eq!(
                (after.off_x, after.off_y, after.ext_cx),
                (
                    before.off_x + offset.0,
                    before.off_y + offset.1,
                    before.ext_cx
                )
            );
            assert_eq!(app.session.undo_label(), Some("Paste"));
            assert!(app.session.undo()?);
            assert_ne!(app.session.undo_label(), Some("Paste"));
            let ids: Vec<u32> = app
                .session
                .deck()
                .shapes(slide)?
                .iter()
                .map(|s| s.id)
                .collect();
            assert_eq!(ids, [shape.id]);
        }
        Ok(())
    }
}
