//! Precision geometry in both workspaces and quick formatting on the pixel canvas.
use super::{
    canvas_edit::{select, selection, transform},
    chrome::{self, Chrome, Slot},
    ActionId, EditMode, StudioApp, StudioFrameView, StudioHit,
};
use anyhow::{ensure, Context, Result};
use bitefoundry_pptx::{FillSpec, PptxEdit, ShapeKind, ShapeNode, Transform2D};
use ratatui::crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind};

const LABEL: &str = "X Y W H (pt) °";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransformDraft {
    pub x_pt: f64,
    pub y_pt: f64,
    pub w_pt: f64,
    pub h_pt: f64,
    pub rot_deg: f64,
}

impl From<&Transform2D> for TransformDraft {
    fn from(x: &Transform2D) -> Self {
        Self {
            x_pt: x.off_x as f64 / 12700.,
            y_pt: x.off_y as f64 / 12700.,
            w_pt: x.ext_cx as f64 / 12700.,
            h_pt: x.ext_cy as f64 / 12700.,
            rot_deg: x.rot_60k as f64 / 60000.,
        }
    }
}

impl std::str::FromStr for TransformDraft {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        let values = s
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|v| !v.is_empty())
            .map(str::parse::<f64>)
            .collect::<Result<Vec<_>, _>>()?;
        let [x_pt, y_pt, w_pt, h_pt, rot_deg] = values[..] else {
            anyhow::bail!("Enter X Y W H and rotation")
        };
        ensure!(
            values.iter().all(|x| x.is_finite()) && w_pt > 0. && h_pt > 0.,
            "Use finite coordinates and positive dimensions"
        );
        Ok(Self {
            x_pt,
            y_pt,
            w_pt,
            h_pt,
            rot_deg,
        })
    }
}

impl TransformDraft {
    pub fn apply(self, mut x: Transform2D) -> Transform2D {
        x.off_x = (self.x_pt * 12700.).round() as i64;
        x.off_y = (self.y_pt * 12700.).round() as i64;
        x.ext_cx = (self.w_pt * 12700.).round().max(1.) as i64;
        x.ext_cy = (self.h_pt * 12700.).round().max(1.) as i64;
        x.rot_60k = ((self.rot_deg % 360.) * 60000.).round() as i32;
        x
    }
}

fn selected(app: &StudioApp) -> Result<ShapeNode> {
    let id = app.ui.selected_shape_id.context("Select a shape")?;
    super::selected_shape(app.session.deck().shapes(app.ui.selected_slide_id)?, id)
        .context("Missing shape")
}

pub(super) fn open(app: &mut StudioApp) -> Result<()> {
    let s = selected(app)?;
    let d = TransformDraft::from(&transform(&s).context("Missing shape bounds")?);
    let draft = format!("{} {} {} {} {}", d.x_pt, d.y_pt, d.w_pt, d.h_pt, d.rot_deg);
    app.begin_input(
        EditMode::InlineText {
            shape_id: Some(s.id),
            is_notes: false,
            label: LABEL.into(),
        },
        draft,
    );
    app.editor.hangul = false;
    Ok(())
}

pub(super) fn active(view: &StudioFrameView<'_>) -> bool {
    matches!(&view.ui.edit_mode,EditMode::InlineText{label,..} if label==LABEL)
}

fn submit(app: &mut StudioApp, style: Option<usize>) -> Result<()> {
    let slide_id = app.ui.selected_slide_id;
    let ids = selection(app);
    let mut shape = selected(app)?;
    let x = transform(&shape).context("Missing shape bounds")?;
    let xfrm = app.draft.parse::<TransformDraft>()?.apply(x);
    let mut edits = vec![];
    if let (Some(i), ShapeKind::Shape { fill, line, .. }) = (style, &mut shape.kind) {
        if i == 0 {
            *fill = if *fill == FillSpec::None {
                super::accent()
            } else {
                FillSpec::None
            };
        } else {
            let line = line.get_or_insert_with(Default::default);
            line.fill = if matches!(line.fill, FillSpec::None | FillSpec::Inherit) {
                super::accent()
            } else {
                FillSpec::None
            };
        }
        edits.push(PptxEdit::UpdateShape {
            slide_id,
            shape: Box::new(shape.clone()),
        });
    }
    if x != xfrm {
        edits.push(PptxEdit::MoveResizeRotateShape {
            slide_id,
            shape_id: shape.id,
            xfrm,
        });
    }
    if !edits.is_empty() {
        app.apply_deck_edits(&edits, None)?;
    }
    app.cancel_inline_edit();
    app.ui.selected_shape_id = Some(shape.id);
    select(app, ids);
    Ok(())
}

pub(super) fn handle(app: &mut StudioApp, event: &Event) -> Result<bool> {
    match event {
        Event::Key(k) => match k.code {
            KeyCode::Esc => app.cancel_inline_edit(),
            KeyCode::Enter => submit(app, None)?,
            KeyCode::Char('a' | 'A') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                app.draft.clear();
                app.editor.caret = 0;
            }
            _ => {
                app.editor.edit(&mut app.draft, *k, false);
            }
        },
        Event::Paste(text) => app.editor.paste(&mut app.draft, text, false),
        Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
            match app.hits.hit(m.column, m.row) {
                Some(StudioHit::ModalItem(i)) => submit(app, Some(i))?,
                Some(StudioHit::Action(a @ (ActionId::BringToFront | ActionId::SendToBack))) => {
                    submit(app, None)?;
                    app.perform_action(a);
                }
                _ => app.cancel_inline_edit(),
            }
        }
        _ => {}
    }
    Ok(true)
}

struct StyleMenu {
    fill: bool,
    line: bool,
}

impl StyleMenu {
    fn paint(&self, bar: &mut Chrome<'_, '_>, ko: bool) {
        let p = bar.ctx.palette;
        bar.ctx.surf.clear(p.surface_elevated);
        let mut row = bar.area;
        let w = row.width / 4;
        for (i, (en, kr, on)) in [("Fill", "채우기", self.fill), ("Line", "윤곽선", self.line)]
            .into_iter()
            .enumerate()
        {
            bar.button(
                chrome::columns(&mut row, w),
                StudioHit::ModalItem(i),
                if ko { kr } else { en },
                on,
            );
        }
        for a in [ActionId::BringToFront, ActionId::SendToBack] {
            bar.button(
                chrome::columns(&mut row, w),
                StudioHit::Action(a),
                a.label(ko),
                false,
            );
        }
    }
}

pub(super) fn paint(view: &StudioFrameView<'_>, slot: &mut Slot<'_, '_>) {
    let mut area = slot.area;
    chrome::rows(&mut area, 2);
    let row = chrome::rows(&mut area, 2);
    let Some(id) = view.ui.selected_shape_id else {
        return;
    };
    let Ok(shapes) = view.deck.shapes(view.ui.selected_slide_id) else {
        return;
    };
    if let Some(ShapeNode {
        kind: ShapeKind::Shape { fill, line, .. },
        ..
    }) = super::selected_shape(shapes, id)
    {
        let menu = StyleMenu {
            fill: !matches!(fill, FillSpec::None | FillSpec::Inherit),
            line: line.is_some_and(|l| !matches!(l.fill, FillSpec::None | FillSpec::Inherit)),
        };
        slot.tile(view, row, |bar| menu.paint(bar, view.ui.ko));
    }
}
