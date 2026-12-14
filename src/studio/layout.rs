use super::geom::StudioUiState;
use ratatui::layout::Rect;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StudioLayout {
    pub top: Rect,
    pub left: Rect,
    pub canvas: Rect,
    pub notes: Rect,
    pub status: Rect,
    pub filmstrip_overlay: Option<Rect>,
    pub title_rows: u16,
    pub ribbon_rows: u16,
    pub rail_cols: u16,
    pub notes_divider_y: Option<u16>,
}

impl StudioLayout {
    pub fn compute(area: Rect, ui: &StudioUiState) -> Self {
        if ui.slideshow.is_some() {
            return Self {
                canvas: area,
                ..Self::default()
            };
        }

        let (w, h) = (area.width, area.height);
        let title_rows = h.min(1 + u16::from(h >= 28));
        let status_rows = (h - title_rows).min(1 + u16::from(h >= 30));
        let remaining = h - title_rows - status_rows;
        let ribbon_rows = if ui.ribbon_collapsed || remaining < 4 {
            0
        } else {
            2 + u16::from(ui.ribbon_full.unwrap_or(w >= 150 && h >= 40))
        };
        let top = Rect::new(area.x, area.y, w, title_rows + ribbon_rows);
        let rows = remaining - ribbon_rows;
        let rail_cols = w.min(4 + u16::from(w >= 100));
        let strip = if ui.filmstrip_open {
            ui.filmstrip_width
                .unwrap_or(match w {
                    200.. => 34,
                    160.. => 30,
                    120.. => 26,
                    _ => 24,
                })
                .min(w - rail_cols)
        } else {
            0
        };
        let dock = w >= 100 && h >= 26 && w - rail_cols - strip >= 64;
        let left = Rect::new(
            area.x,
            top.bottom(),
            rail_cols + if dock { strip } else { 0 },
            rows,
        );
        let width = w - left.width;
        let notes_rows = if ui.notes_open && width > 0 && rows.saturating_sub(4) >= ui.notes_rows {
            ui.notes_rows
        } else {
            0
        };
        let canvas = Rect::new(left.right(), left.y, width, rows - notes_rows);
        let notes = if notes_rows == 0 {
            Rect::ZERO
        } else {
            Rect::new(canvas.x, canvas.bottom(), width, notes_rows)
        };
        Self {
            top,
            left,
            canvas,
            notes,
            status: Rect::new(area.x, left.bottom(), w, status_rows),
            filmstrip_overlay: (!dock && strip > 0 && rows > 0)
                .then(|| Rect::new(canvas.x, canvas.y, strip, rows)),
            title_rows,
            ribbon_rows,
            rail_cols,
            notes_divider_y: (notes_rows > 0).then_some(notes.y),
        }
    }
}

#[test]
fn exact_partition_in_studio_and_show() {
    use super::geom::SlideshowState;
    for (w, h) in [
        (0, 0),
        (2, 1),
        (80, 24),
        (100, 30),
        (120, 36),
        (160, 45),
        (200, 60),
    ] {
        let area = Rect::new(3, 2, w, h);
        for filmstrip_open in [false, true] {
            for notes_open in [false, true] {
                let mut ui = StudioUiState {
                    filmstrip_open,
                    notes_open,
                    ..Default::default()
                };
                let l = StudioLayout::compute(area, &ui);
                let slots = [l.top, l.left, l.canvas, l.notes, l.status];
                assert_eq!(slots.iter().map(|r| r.area()).sum::<u32>(), area.area());
                for (i, r) in slots.iter().enumerate() {
                    assert!(r.is_empty() || r.intersection(area) == *r);
                    assert!(slots[..i].iter().all(|s| r.intersection(*s).is_empty()));
                }
                assert_eq!(l.filmstrip_overlay.is_some(), filmstrip_open && w == 80);
                assert_eq!(l.left.width > l.rail_cols, filmstrip_open && w >= 100);
                if notes_open && h >= 24 {
                    assert_eq!(
                        l.notes,
                        Rect::new(
                            l.left.right(),
                            l.canvas.bottom(),
                            l.canvas.width,
                            ui.notes_rows
                        )
                    );
                    assert_eq!(l.notes_divider_y, Some(l.notes.y));
                } else {
                    assert_eq!(l.notes, Rect::ZERO);
                    assert_eq!(l.notes_divider_y, None);
                }

                ui.slideshow = Some(SlideshowState::default());
                assert_eq!(
                    StudioLayout::compute(area, &ui),
                    StudioLayout {
                        canvas: area,
                        ..Default::default()
                    }
                );
            }
        }
    }
}
