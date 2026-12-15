//! Precision geometry in both workspaces and quick formatting on the pixel canvas.
use super::{
    canvas_edit::{apply, selection, transform},
    chrome::{self, Chrome, Slot},
    ActionId, EditMode, StudioApp, StudioFrameView, StudioHit,
};
use anyhow::{ensure, Context, Result};
use bitefoundry_pptx::{FillSpec, PptxEdit, ShapeKind, ShapeNode, Transform2D};
use ratatui::crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind};

thread_local! {
    static SELECT_ALL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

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
    pub(super) fn fields(&self) -> [String; 5] {
        [self.x_pt, self.y_pt, self.w_pt, self.h_pt, self.rot_deg].map(|v| format!("{v:.1}"))
    }

    fn edited(x: Transform2D, draft: &str) -> Result<Transform2D> {
        let old = Self::from(&x).fields();
        let fields = draft
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|v| !v.is_empty())
            .collect::<Vec<_>>();
        ensure!(fields.len() == 5, "Enter X Y W H and rotation");
        let mut result = x;
        for (i, field) in fields.iter().enumerate() {
            if *field == old[i] {
                continue;
            }
            let n = field.parse::<f64>()?;
            ensure!(
                n.is_finite() && (!matches!(i, 2 | 3) || n > 0.),
                "Use finite coordinates and positive dimensions"
            );
            let emu = (n * 12700.).round() as i64;
            match i {
                0 => result.off_x = emu,
                1 => result.off_y = emu,
                2 => result.ext_cx = emu.max(1),
                3 => result.ext_cy = emu.max(1),
                _ => result.rot_60k = ((n % 360.) * 60000.).round() as i32,
            }
        }
        Ok(result)
    }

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
    let draft = d.fields().join(" ");
    SELECT_ALL.set(false);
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

/// Open a dialog the core does not build: HTML and SVG export, Markdown
/// import, template fill and slide background.
pub(super) fn open_dialog(_app: &mut StudioApp, action: super::ActionId) -> Result<()> {
    anyhow::bail!("{action:?} is not available yet")
}

/// Apply a dialog the core does not handle itself: the chart, picture and
/// hyperlink editors and custom forms.
pub(super) fn apply_dialog(
    _app: &mut StudioApp,
    state: super::dialogs::DialogState,
    _secondary: bool,
) -> Result<()> {
    anyhow::bail!("{} is not available yet", state.title)
}

pub(super) fn active(view: &StudioFrameView<'_>) -> bool {
    matches!(&view.ui.edit_mode,EditMode::InlineText{label,..} if label==LABEL)
}

fn submit(app: &mut StudioApp, style: Option<usize>) -> Result<()> {
    let slide_id = app.ui.selected_slide_id;
    let ids = selection(app);
    let mut shape = selected(app)?;
    let x = transform(&shape).context("Missing shape bounds")?;
    let xfrm = if style.is_none() {
        TransformDraft::edited(x, &app.draft)?
    } else {
        x
    };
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
    apply(app, &edits, ids)?;
    if style.is_none() {
        app.cancel_inline_edit();
    }
    Ok(())
}

fn replace_selection(app: &mut StudioApp) {
    if SELECT_ALL.replace(false) {
        app.draft.clear();
        app.editor.caret = 0;
    }
}

pub(super) fn handle(app: &mut StudioApp, event: &Event) -> Result<bool> {
    match event {
        Event::Key(k) => match k.code {
            KeyCode::Esc => app.cancel_inline_edit(),
            KeyCode::Enter => submit(app, None)?,
            KeyCode::Char('a' | 'A') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                SELECT_ALL.set(true);
            }
            _ => {
                if matches!(
                    k.code,
                    KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete
                ) && !k
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                {
                    replace_selection(app);
                } else {
                    SELECT_ALL.set(false);
                }
                app.editor.edit(&mut app.draft, *k, false);
            }
        },
        Event::Paste(text) => {
            replace_selection(app);
            app.editor.paste(&mut app.draft, text, false);
        }
        Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
            match app.hits.hit(m.column, m.row) {
                Some(StudioHit::ModalItem(i)) => submit(app, Some(i))?,
                Some(StudioHit::Action(a @ (ActionId::BringToFront | ActionId::SendToBack))) => {
                    super::canvas_edit::perform_action(app, a)?;
                }
                _ => {
                    app.cancel_inline_edit();
                    return Ok(false);
                }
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

pub(super) fn paint(view: &StudioFrameView<'_>, slot: &mut Slot<'_, '_>) -> Option<(u16, u16)> {
    let mut area = slot.area;
    let mut strip = chrome::rows(&mut area, 2);
    let mut cursor = None;
    slot.tile(view, strip, |bar| {
        let p = bar.ctx.palette;
        bar.ctx.surf.clear(p.surface_elevated);
        let width = 18.min(strip.width / 3);
        bar.center(
            chrome::columns(&mut strip, width),
            LABEL,
            p.accent,
            bitefoundry_pixel_ui::UiFontRole::Secondary,
        );
        bar.ctx
            .surf
            .fill_rounded_rect(bar.px(strip), 5., p.chrome_bg);
        let field = strip.inner(ratatui::layout::Margin::new(1, 0));
        let mut editor = bitefoundry_tui_chrome::Editor::new(false);
        editor.caret = view.editor.caret;
        cursor = bar
            .ctx
            .input_strip(&mut editor, view.draft, field, bar.area, view.cell_px, true);
        if let Some((x, y)) = cursor {
            let [l, t, _, h] = bar.px(ratatui::layout::Rect::new(x, y, 1, strip.height));
            bar.ctx.surf.fill_rect([l, t + 3., 2., h - 6.], p.accent);
        }
        if SELECT_ALL.get() {
            bar.ctx.surf.fill_rect(bar.px(field), [54, 140, 255, 72]);
        }
    });
    let row = chrome::rows(&mut area, 2);
    let id = view.ui.selected_shape_id?;
    let shapes = view.deck.shapes(view.ui.selected_slide_id).ok()?;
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
    cursor
}

#[test]
fn style_clicks_leave_geometry_open_and_only_changed_coordinates_round_trip() -> Result<()> {
    use ratatui::crossterm::event::KeyEvent;
    let mut app = StudioApp::blank(false, false)?;
    app.perform_action(ActionId::InsertRect);
    let slide_id = app.ui.selected_slide_id;
    let shape_id = app.ui.selected_shape_id.unwrap();
    let x = Transform2D {
        off_x: 456789,
        off_y: 234567,
        ext_cx: 1876543,
        ext_cy: 2345689,
        rot_60k: 123456,
        ..Default::default()
    };
    apply(
        &mut app,
        &[PptxEdit::MoveResizeRotateShape {
            slide_id,
            shape_id,
            xfrm: x,
        }],
        [shape_id].into(),
    )?;
    open(&mut app)?;
    let draft = app.draft.clone();
    handle(
        &mut app,
        &Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
    )?;
    assert_eq!(app.draft, draft);
    submit(&mut app, Some(0))?;
    submit(&mut app, Some(1))?;
    assert!(active(&app.frame_view()));
    assert_eq!(transform(&selected(&app)?), Some(x));
    let area = ratatui::layout::Rect::new(0, 0, 140, 40);
    let mut compositor = super::StudioCompositor::default();
    let cursor = app
        .paint_pixel_regions(
            &mut compositor,
            bitefoundry_media::TerminalImageProtocol::Kitty,
            (8, 16),
            area,
        )
        .unwrap();
    assert!(cursor.is_some());
    let mut fields = TransformDraft::from(&x).fields();
    fields[0] = "2.5".into();
    handle(&mut app, &Event::Paste(fields.join(" ")))?;
    submit(&mut app, None)?;
    assert_eq!(
        transform(&selected(&app)?),
        Some(Transform2D { off_x: 31750, ..x })
    );
    Ok(())
}
