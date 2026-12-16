use super::geom::{RightDrawerState, StudioUiState, ViewMode};
use ratatui::layout::Rect;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StudioLayout {
    pub top: Rect,
    pub left: Rect,
    pub canvas: Rect,
    pub notes: Rect,
    pub status: Rect,
    pub right_drawer: Rect,
    pub right_drawer_overlay: Option<Rect>,
    pub filmstrip_overlay: Option<Rect>,
    pub title_rows: u16,
    pub ribbon_rows: u16,
    pub rail_cols: u16,
    pub notes_divider_y: Option<u16>,
    /// Find and replace rows taken from the top of the canvas.
    pub find_bar: Rect,
    /// Column of the docked filmstrip's right edge.
    pub filmstrip_divider_x: Option<u16>,
    /// Column of the docked right drawer's left edge.
    pub right_drawer_divider_x: Option<u16>,
}

impl StudioLayout {
    pub fn compute(area: Rect, ui: &StudioUiState) -> Self {
        Self::with_drawer(area, ui, None)
    }

    pub fn with_drawer(area: Rect, ui: &StudioUiState, drawer: Option<&RightDrawerState>) -> Self {
        // Focus shows the slide alone, as the slideshow does.
        if ui.slideshow.is_some() || ui.view_mode == ViewMode::Focus {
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
        // The sorter grid replaces the filmstrip; only the rail stays.
        let sorter = ui.view_mode == ViewMode::SlideSorter;
        let open = (w < 90 && ui.compact_filmstrip_open) || (w >= 90 && ui.filmstrip_open);
        let strip = if open && !sorter {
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
        let available = w - left.width;
        let drawer_cols = drawer
            .map_or(0, |d| d.width.unwrap_or(if w < 140 { 30 } else { 36 }))
            .min(available);
        let mut right_drawer = Rect::ZERO;
        let mut right_drawer_overlay = None;
        if drawer_cols > 0 && rows > 0 {
            let rect = Rect::new(area.right() - drawer_cols, left.y, drawer_cols, rows);
            if available - drawer_cols >= 44 && h >= 24 {
                right_drawer = rect;
            } else {
                right_drawer_overlay = Some(rect);
            }
        }
        let width = available - right_drawer.width;
        let notes = ui.notes_open && ui.view_mode == ViewMode::Normal;
        let notes_rows = if notes && width > 0 && rows.saturating_sub(4) >= ui.notes_rows {
            ui.notes_rows
        } else {
            0
        };
        let mut canvas = Rect::new(left.right(), left.y, width, rows - notes_rows);
        let notes = if notes_rows == 0 {
            Rect::ZERO
        } else {
            Rect::new(canvas.x, canvas.bottom(), width, notes_rows)
        };
        let find_rows = if canvas.height >= 4 && width > 0 {
            ui.find.rows()
        } else {
            0
        };
        let find_bar = if find_rows == 0 {
            Rect::ZERO
        } else {
            Rect::new(canvas.x, canvas.y, width, find_rows)
        };
        canvas.y += find_rows;
        canvas.height -= find_rows;
        Self {
            top,
            left,
            canvas,
            notes,
            status: Rect::new(area.x, left.bottom(), w, status_rows),
            right_drawer,
            right_drawer_overlay,
            filmstrip_overlay: (!dock && strip > 0 && rows > 0 && right_drawer_overlay.is_none())
                .then(|| Rect::new(canvas.x, canvas.y, strip.min(width), canvas.height)),
            title_rows,
            ribbon_rows,
            rail_cols,
            notes_divider_y: (notes_rows > 0).then_some(notes.y),
            find_bar,
            filmstrip_divider_x: (dock && strip > 0 && rows > 0)
                .then(|| left.right().saturating_sub(1)),
            right_drawer_divider_x: (!right_drawer.is_empty()).then_some(right_drawer.x),
        }
    }
}

#[test]
fn compact_filmstrip_needs_a_toggle_and_stops_at_notes() {
    let area = Rect::new(0, 0, 60, 20);
    let mut ui = StudioUiState::default();
    let layout = StudioLayout::compute(area, &ui);
    assert!(layout.filmstrip_overlay.is_none());
    assert!(!layout.notes.is_empty());
    ui.compact_filmstrip_open = true;
    let overlay = StudioLayout::compute(area, &ui).filmstrip_overlay.unwrap();
    assert_eq!(overlay.bottom(), layout.notes.y);
}

#[test]
fn exact_partition_in_studio_and_show() {
    use super::geom::SlideshowState;
    for (w, h) in [
        (0, 0),
        (2, 1),
        (72, 24),
        (80, 24),
        (92, 25),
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
                for (open, find) in [(false, 0), (true, 0), (false, 1), (true, 2)] {
                    ui.find.open = find > 0;
                    ui.find.replace_open = find > 1;
                    let drawer = open.then(RightDrawerState::default);
                    let l = StudioLayout::with_drawer(area, &ui, drawer.as_ref());
                    let slots = [
                        l.top,
                        l.left,
                        l.find_bar,
                        l.canvas,
                        l.notes,
                        l.status,
                        l.right_drawer,
                    ];
                    assert_eq!(slots.iter().map(|r| r.area()).sum::<u32>(), area.area());
                    for (i, r) in slots.iter().enumerate() {
                        assert!(r.is_empty() || r.intersection(area) == *r);
                        assert!(slots[..i].iter().all(|s| r.intersection(*s).is_empty()));
                    }
                    assert_eq!(l.filmstrip_overlay.is_some(), filmstrip_open && w == 92);
                    assert_eq!(l.left.width > l.rail_cols, filmstrip_open && w >= 100);
                    assert_eq!(
                        l.filmstrip_divider_x,
                        (filmstrip_open && w >= 100).then(|| l.left.right() - 1)
                    );
                    assert_eq!(
                        l.right_drawer_divider_x,
                        (!l.right_drawer.is_empty()).then_some(l.right_drawer.x)
                    );
                    let bar = l.find_bar;
                    if find > 0 && bar.height > 0 {
                        assert_eq!(bar.height, find);
                        assert_eq!(
                            (bar.x, bar.width, bar.bottom()),
                            (l.canvas.x, l.canvas.width, l.canvas.y)
                        );
                    } else {
                        assert_eq!(bar, Rect::ZERO);
                    }
                    if find > 0 && (l.canvas.height + bar.height) >= 4 && l.canvas.width > 0 {
                        assert_eq!(bar.height, find);
                    }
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

                    if open && h >= 24 {
                        let cols = if w < 140 { 30 } else { 36 };
                        let docked = w - l.left.width >= cols + 44 && h >= 24;
                        assert_eq!(l.right_drawer_overlay.is_none(), docked);
                        let r = l.right_drawer_overlay.unwrap_or(l.right_drawer);
                        assert_eq!(
                            r,
                            Rect::new(area.right() - cols, l.left.y, cols, l.left.height)
                        );
                        if docked {
                            assert_eq!(l.canvas.right(), r.x);
                        }
                    } else {
                        assert_eq!(l.right_drawer, Rect::ZERO);
                        assert_eq!(l.right_drawer_overlay, None);
                    }
                }
                ui.slideshow = Some(SlideshowState::default());
                assert_eq!(
                    StudioLayout::with_drawer(area, &ui, Some(&RightDrawerState::default())),
                    StudioLayout {
                        canvas: area,
                        ..Default::default()
                    }
                );
            }
        }
    }
}

#[test]
fn exact_partition_in_every_view_mode() {
    use ViewMode::*;
    for (w, h) in [
        (0, 0),
        (2, 1),
        (60, 20),
        (80, 24),
        (92, 25),
        (120, 36),
        (200, 60),
    ] {
        let area = Rect::new(3, 2, w, h);
        for mode in [Normal, SlideSorter, SlideMaster, Focus] {
            for (filmstrip_open, compact) in [(false, false), (true, true)] {
                for (drawer, find) in [(false, 0), (true, 1), (true, 2)] {
                    let mut ui = StudioUiState {
                        view_mode: mode,
                        filmstrip_open,
                        compact_filmstrip_open: compact,
                        notes_open: true,
                        ..Default::default()
                    };
                    ui.find.open = find > 0;
                    ui.find.replace_open = find > 1;
                    let drawer = drawer.then(RightDrawerState::default);
                    let l = StudioLayout::with_drawer(area, &ui, drawer.as_ref());
                    let normal = StudioLayout::with_drawer(
                        area,
                        &StudioUiState {
                            view_mode: Normal,
                            ..ui.clone()
                        },
                        drawer.as_ref(),
                    );
                    let slots = [
                        l.top,
                        l.left,
                        l.find_bar,
                        l.canvas,
                        l.notes,
                        l.status,
                        l.right_drawer,
                    ];
                    assert_eq!(slots.iter().map(|r| r.area()).sum::<u32>(), area.area());
                    for (i, r) in slots.iter().enumerate() {
                        assert!(r.is_empty() || r.intersection(area) == *r);
                        assert!(slots[..i].iter().all(|s| r.intersection(*s).is_empty()));
                    }
                    match mode {
                        Normal => {}
                        Focus => assert_eq!(
                            l,
                            StudioLayout {
                                canvas: area,
                                ..Default::default()
                            }
                        ),
                        SlideSorter => {
                            assert_eq!((l.top, l.status), (normal.top, normal.status));
                            assert_eq!(l.left.width, l.rail_cols);
                            assert_eq!((l.filmstrip_overlay, l.filmstrip_divider_x), (None, None));
                            assert_eq!((l.notes, l.notes_divider_y), (Rect::ZERO, None));
                            assert_eq!(l.find_bar.height, normal.find_bar.height);
                        }
                        SlideMaster => {
                            assert_eq!(
                                (l.top, l.left, l.status),
                                (normal.top, normal.left, normal.status)
                            );
                            assert_eq!(l.right_drawer, normal.right_drawer);
                            assert_eq!((l.notes, l.notes_divider_y), (Rect::ZERO, None));
                        }
                    }
                }
            }
        }
    }
}
