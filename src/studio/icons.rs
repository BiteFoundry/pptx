use super::ActionId;
use bitefoundry_pixel_ui::{PixelSurface, PxRect, Rgba};

/// Center a 12-unit drawing in either a compact ribbon button or a tall rail slot.
pub fn paint_action_icon(surf: &mut PixelSurface<'_>, rect: PxRect, id: ActionId, color: Rgba) {
    use ActionId::*;
    let [x, y, w, h] = rect;
    let u = ((w.min(h) - 4.).min(21.) / 12.).max(0.);
    let point = |[a, b]: [u8; 2]| {
        [
            x + w / 2. + (a as f32 - 6.) * u,
            y + h / 2. + (b as f32 - 6.) * u,
        ]
    };
    let mut path = |points: &[[u8; 2]]| {
        for pair in points.windows(2) {
            surf.draw_line(point(pair[0]), point(pair[1]), 1.2 * u, color);
        }
    };
    match id {
        Save | SaveAs => {
            path(&[[1, 1], [9, 1], [11, 3], [11, 11], [1, 11], [1, 1]]);
            path(&[[3, 11], [3, 7], [9, 7], [9, 11]]);
            path(&[[4, 1], [4, 4], [8, 4], [8, 1]]);
        }
        Undo | Redo => {
            let turn = |[x, y]: [u8; 2]| [if id == Redo { 12 - x } else { x }, y];
            path(&[[4, 1], [1, 4], [4, 7]].map(turn));
            path(&[[1, 4], [8, 4], [10, 5], [11, 7], [10, 10], [8, 11], [5, 11]].map(turn));
        }
        OpenDeck | ToggleFilesDrawer => {
            path(&[[1, 10], [1, 2], [5, 2], [7, 4], [11, 4], [11, 10], [1, 10]]);
            path(&[[1, 6], [11, 6]]);
        }
        NewSlide | NewDeck => {
            path(&[[5, 2], [1, 2], [1, 10], [11, 10], [11, 6]]);
            path(&[[7, 3], [11, 3]]);
            path(&[[9, 1], [9, 5]]);
        }
        ToggleFilmstrip | LayoutGallery | InsertTable | InsertRect | ToggleTextUi => {
            path(&[[1, 2], [11, 2], [11, 10], [1, 10], [1, 2]]);
            match id {
                ToggleFilmstrip => {
                    path(&[[4, 2], [4, 10]]);
                    path(&[[1, 6], [4, 6]]);
                }
                LayoutGallery => {
                    path(&[[1, 5], [11, 5]]);
                    path(&[[6, 5], [6, 10]]);
                }
                InsertTable => {
                    path(&[[1, 5], [11, 5]]);
                    path(&[[1, 8], [11, 8]]);
                    path(&[[5, 2], [5, 10]]);
                }
                ToggleTextUi => {
                    path(&[[3, 4], [5, 6], [3, 8]]);
                    path(&[[6, 8], [9, 8]]);
                }
                _ => {}
            }
        }
        ToggleNotesPane | EditNotes => {
            path(&[[1, 1], [11, 1], [11, 8], [8, 11], [1, 11], [1, 1]]);
            path(&[[3, 4], [9, 4]]);
            path(&[[3, 7], [7, 7]]);
        }
        ToggleFormatDrawer => {
            for (a, b) in [(3, 3), (6, 9), (9, 5)] {
                path(&[[1, a], [11, a]]);
                path(&[[b, a - 2], [b, a + 2]]);
            }
        }
        ToggleReviewDrawer => path(&[
            [1, 1],
            [11, 1],
            [11, 8],
            [6, 8],
            [3, 11],
            [3, 8],
            [1, 8],
            [1, 1],
        ]),
        ToggleAuditDrawer | QuickAuditToast => {
            path(&[[6, 11], [2, 8], [1, 2], [6, 1], [11, 2], [10, 8], [6, 11]]);
            path(&[[3, 5], [5, 7], [9, 4]]);
        }
        PlayFromStart | PlayFromCurrent | TogglePresenterHud => {
            path(&[[1, 1], [11, 1], [11, 9], [1, 9], [1, 1]]);
            path(&[[5, 3], [8, 5], [5, 7], [5, 3]]);
            path(&[[6, 9], [6, 11]]);
        }
        OpenHelp => {
            path(&[
                [3, 4],
                [3, 3],
                [5, 1],
                [7, 1],
                [9, 3],
                [9, 5],
                [6, 7],
                [6, 8],
            ]);
            path(&[[6, 10], [6, 11]]);
        }
        ToggleBold => {
            path(&[[3, 11], [3, 1], [8, 1], [10, 3], [10, 4], [8, 6], [3, 6]]);
            path(&[[8, 6], [10, 8], [10, 9], [8, 11], [3, 11]]);
            path(&[[4, 1], [4, 11]]);
        }
        ToggleItalic => {
            path(&[[5, 1], [11, 1]]);
            path(&[[8, 1], [4, 11]]);
            path(&[[1, 11], [7, 11]]);
        }
        ToggleUnderline => {
            path(&[[2, 1], [2, 6], [4, 8], [8, 8], [10, 6], [10, 1]]);
            path(&[[1, 11], [11, 11]]);
        }
        FontFamily | TextColor | FontSize => {
            let end = if id == TextColor { 9 } else { 11 };
            path(&[[1, end], [5, 1], [9, end]]);
            path(&[[3, 7], [7, 7]]);
            if id == TextColor {
                path(&[[1, 11], [11, 11]]);
            }
            if id == FontSize {
                path(&[[9, 3], [10, 1], [11, 3]]);
                path(&[[10, 1], [10, 7]]);
            }
        }
        ToggleBullets | CycleAlign => {
            for y in [2, 6, 10] {
                if id == ToggleBullets {
                    path(&[[1, y], [2, y]]);
                    path(&[[4, y], [11, y]]);
                } else {
                    path(&[[1, y], [if y == 6 { 8 } else { 11 }, y]]);
                }
            }
        }
        InsertTextBox => {
            path(&[[1, 4], [1, 2], [11, 2], [11, 4]]);
            path(&[[6, 2], [6, 10]]);
            path(&[[4, 10], [8, 10]]);
        }
        ShapeGallery | ArrangeMenu | GroupShapes | UngroupShapes => {
            path(&[[4, 8], [1, 8], [1, 1], [8, 1], [8, 4]]);
            surf.stroke_rounded_rect(
                [x + w / 2. - u, y + h / 2. - u, 6. * u, 6. * u],
                if id == ShapeGallery { 3. * u } else { 0. },
                1.2 * u,
                color,
            );
        }
        InsertRoundRect | InsertEllipse => {
            surf.stroke_rounded_rect(
                [x + w / 2. - 5. * u, y + h / 2. - 4. * u, 10. * u, 8. * u],
                if id == InsertEllipse { 4. * u } else { 1.6 * u },
                1.2 * u,
                color,
            );
        }
        InsertArrow => {
            path(&[[1, 10], [10, 1], [10, 7]]);
            path(&[[10, 1], [4, 1]]);
        }
        ShapeFill => {
            path(&[[1, 6], [6, 1], [10, 5], [5, 10], [1, 6]]);
            path(&[[2, 6], [9, 6]]);
            path(&[[2, 1], [5, 4]]);
            path(&[[10, 8], [10, 11]]);
        }
        ShapeOutline => {
            path(&[[1, 9], [2, 6], [8, 1], [11, 4], [5, 9], [1, 9]]);
            path(&[[1, 11], [11, 11]]);
        }
        InsertPicture => {
            path(&[[1, 2], [11, 2], [11, 10], [1, 10], [1, 2]]);
            path(&[[1, 9], [4, 6], [6, 8], [9, 5], [11, 7]]);
            path(&[[3, 4], [4, 4]]);
        }
        InsertChart => {
            path(&[[1, 1], [1, 11], [11, 11]]);
            for (x, y) in [(4, 6), (7, 2), (10, 4)] {
                path(&[[x, y], [x, 10]]);
            }
        }
        InsertConnector => {
            path(&[[1, 2], [6, 2], [6, 10], [11, 10]]);
            path(&[[9, 8], [11, 10], [9, 12]]);
        }
        InsertHyperlink => {
            path(&[[3, 5], [1, 7], [1, 9], [3, 11], [5, 11], [7, 9]]);
            path(&[[5, 3], [7, 1], [9, 1], [11, 3], [11, 5], [9, 7]]);
            path(&[[4, 8], [8, 4]]);
        }
        ThemeGallery | BgLight | BgDark | BgAccent | ToggleTheme => {
            path(&[[1, 2], [11, 2], [11, 10], [1, 10], [1, 2]]);
            path(&[[1, 10], [9, 2]]);
            path(&[[6, 10], [11, 5]]);
        }
        ZoomFit | ZoomIn | ZoomOut => {
            path(&[[8, 8], [11, 11]]);
            path(&[[3, 5], [7, 5]]);
            if id == ZoomIn {
                path(&[[5, 3], [5, 7]]);
            }
            surf.stroke_rounded_rect(
                [x + w / 2. - 5. * u, y + h / 2. - 5. * u, 8. * u, 8. * u],
                4. * u,
                1.2 * u,
                color,
            );
        }
        ExportPdf | ExportPng | ExportMarkdown => {
            path(&[[2, 7], [2, 1], [10, 1], [10, 7]]);
            path(&[[6, 4], [6, 11]]);
            path(&[[3, 8], [6, 11], [9, 8]]);
        }
        PrintDeck => {
            path(&[[3, 4], [3, 1], [9, 1], [9, 4]]);
            path(&[[3, 8], [1, 8], [1, 4], [11, 4], [11, 8], [9, 8]]);
            path(&[[3, 7], [9, 7], [9, 11], [3, 11], [3, 7]]);
        }
        Quit => {
            path(&[[2, 2], [10, 10]]);
            path(&[[2, 10], [10, 2]]);
        }
        ToggleLang => {
            path(&[[1, 3], [9, 3]]);
            path(&[[5, 1], [5, 3]]);
            path(&[[7, 3], [5, 7], [1, 10]]);
            path(&[[3, 5], [6, 9]]);
            path(&[[7, 11], [9, 6], [11, 11]]);
        }
        OpenPalette => {
            path(&[[1, 2], [11, 2], [11, 10], [1, 10], [1, 2]]);
            path(&[[3, 5], [9, 5]]);
            path(&[[3, 7], [7, 7]]);
        }
        _ => {}
    }
}
