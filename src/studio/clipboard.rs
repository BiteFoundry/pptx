//! Studio keeps native objects alongside the terminal's plain-text clipboard.
use super::{
    canvas_edit::{select, selection, transform},
    ActionId, StudioApp,
};
use anyhow::{ensure, Context, Result};
use bitefoundry_pptx::{
    shapes::next_shape_id, xml_util::scan, GraphicFrameKind, PptxDeck, PptxEdit, ShapeKind,
    ShapeNode, WorkingParts,
};
use std::{
    cell::RefCell,
    io::{self, IsTerminal, Write},
};

pub trait ClipboardIo {
    fn get_text(&mut self) -> Result<String>;
    fn set_text(&mut self, text: &str) -> Result<()>;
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

pub use bitefoundry_tui_mouse::encode_osc52 as osc52_sequence;

#[derive(Clone, Debug)]
pub enum InternalClip {
    Shapes(Vec<ShapeNode>),
    Slide(u32),
}

#[derive(Default)]
pub struct StudioClipboard<C = OsClipboard> {
    pub internal: Option<InternalClip>,
    io: C,
    text: String,
    moving_slide: bool,
}

thread_local! {
    // Outlive selections, deck edits and F6 on the Studio event loop.
    static CLIP: RefCell<StudioClipboard> = RefCell::default();
}

fn description(s: &ShapeNode) -> String {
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
    shapes: &[ShapeNode],
) -> Result<Vec<PptxEdit>> {
    fn add(
        deck: &PptxDeck,
        slide_id: u32,
        node: &ShapeNode,
        next: &mut u32,
        edits: &mut Vec<PptxEdit>,
    ) -> Result<u32> {
        if let ShapeKind::Group { children, .. } = &node.kind {
            let shape_ids = children
                .iter()
                .map(|s| add(deck, slide_id, s, next, edits))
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
                bytes: deck.package().read_part(part_path)?,
                xfrm: transform(node).context("Missing picture bounds")?,
                alt_desc: node.alt_desc.clone(),
            });
            if crop.is_some() {
                edits.push(PptxEdit::UpdatePicture {
                    slide_id,
                    shape_id: *next,
                    bytes: None,
                    crop: *crop,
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
    if shapes.iter().any(|s| {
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
    for s in shapes {
        let mut node = s.clone();
        node.raw_xfrm = transform(s).map(|mut x| {
            x.off_x += 18 * 12700;
            x.off_y += 18 * 12700;
            x
        });
        add(deck, slide_id, &node, &mut next, &mut edits)?;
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
        }
    }

    fn write(&mut self, text: String, clip: Option<InternalClip>) -> Result<()> {
        if self.io.set_text(&text).is_err() && io::stdout().is_terminal() {
            let mut out = io::stdout().lock();
            out.write_all(bitefoundry_tui_mouse::encode_osc52_auto(&text).as_bytes())?;
            out.flush()?;
        }
        self.text = text;
        self.internal = clip;
        self.moving_slide = false;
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
                self.write(text, Some(InternalClip::Slide(slide_id)))?;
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
                if action == Cut {
                    paste_shapes_edits(deck, slide_id, &shapes)?;
                }
                let text = shapes
                    .iter()
                    .map(description)
                    .collect::<Vec<_>>()
                    .join("\n");
                self.write(text, Some(InternalClip::Shapes(shapes)))?;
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
                    Some(InternalClip::Shapes(shapes)) => {
                        paste_shapes_edits(deck, slide_id, shapes)?
                    }
                    None => return paste_plain(app, &self.text),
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
}

pub(super) fn perform_action(app: &mut StudioApp, action: ActionId) -> Result<()> {
    CLIP.with_borrow_mut(|clip| clip.perform_action(app, action))
}

pub(super) fn paste_plain(app: &mut StudioApp, text: &str) -> Result<()> {
    ensure!(!text.is_empty(), "Clipboard is empty");
    let slide_id = app.current_slide_id().context("No slide selected")?;
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let edit = super::add_shape(
        slide_id,
        &app.session.deck().summary().slide_size,
        ActionId::InsertTextBox,
        Some(super::text_body(&text, false)),
    );
    app.apply_deck_edits(&[edit], None)?;
    let last = app.session.deck().shapes(slide_id)?.last().map(|s| s.id);
    select(app, last);
    Ok(())
}

pub(super) fn copy_text(text: String) -> Result<()> {
    CLIP.with_borrow_mut(|clip| clip.write(text, None))
}

pub(super) fn paste_text() -> String {
    CLIP.with_borrow_mut(|clip| clip.read().to_owned())
}
