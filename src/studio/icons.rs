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
        FindText => {
            path(&[[8, 8], [11, 11]]);
            surf.stroke_rounded_rect(
                [x + w / 2. - 5. * u, y + h / 2. - 5. * u, 8. * u, 8. * u],
                4. * u,
                1.2 * u,
                color,
            );
        }
        ReplaceText => {
            path(&[[1, 4], [10, 4]]);
            path(&[[8, 2], [10, 4], [8, 6]]);
            path(&[[11, 8], [2, 8]]);
            path(&[[4, 6], [2, 8], [4, 10]]);
        }
        FormatPainter => {
            path(&[[1, 1], [9, 1], [9, 4], [1, 4], [1, 1]]);
            path(&[[9, 2], [11, 2], [11, 6], [6, 6], [6, 8]]);
            path(&[[5, 8], [7, 8], [7, 11], [5, 11], [5, 8]]);
        }
        ReloadDeck => {
            path(&[
                [10, 5],
                [9, 2],
                [6, 1],
                [3, 2],
                [1, 5],
                [2, 9],
                [5, 11],
                [8, 11],
                [10, 9],
            ]);
            path(&[[11, 2], [10, 5], [7, 4]]);
        }
        ToggleLock => {
            path(&[[2, 6], [10, 6], [10, 11], [2, 11], [2, 6]]);
            path(&[[4, 6], [4, 3], [5, 1], [7, 1], [8, 3], [8, 6]]);
            path(&[[6, 8], [6, 9]]);
        }
        ToggleSnap => {
            path(&[[2, 1], [2, 7], [4, 10], [8, 10], [10, 7], [10, 1]]);
            path(&[[5, 1], [5, 7], [6, 8], [7, 7], [7, 1]]);
            path(&[[2, 3], [5, 3]]);
            path(&[[7, 3], [10, 3]]);
        }
        FlipH | FlipV => {
            let t = |[a, b]: [u8; 2]| if id == FlipV { [b, a] } else { [a, b] };
            path(&[[6, 0], [6, 2]].map(t));
            path(&[[6, 4], [6, 8]].map(t));
            path(&[[6, 10], [6, 12]].map(t));
            path(&[[4, 3], [1, 9], [4, 9], [4, 3]].map(t));
            path(&[[8, 3], [11, 9], [8, 9], [8, 3]].map(t));
        }
        Rotate90Cw | Rotate90Ccw => {
            let t = |[a, b]: [u8; 2]| [if id == Rotate90Ccw { 12 - a } else { a }, b];
            path(&[[2, 11], [2, 7], [3, 4], [6, 2], [10, 3]].map(t));
            path(&[[7, 1], [10, 3], [8, 6]].map(t));
            path(&[[5, 8], [10, 8], [10, 11], [5, 11], [5, 8]].map(t));
        }
        ToggleStrikethrough => {
            path(&[[9, 2], [7, 1], [4, 1], [2, 3], [4, 5]]);
            path(&[[8, 7], [10, 9], [8, 11], [4, 11], [2, 10]]);
            path(&[[1, 6], [11, 6]]);
        }
        ToggleSubscript | ToggleSuperscript => {
            path(&[[1, 3], [7, 10]]);
            path(&[[7, 3], [1, 10]]);
            let y = if id == ToggleSubscript { 9 } else { 1 };
            path(&[[8, y], [11, y], [11, y + 1], [8, y + 2], [11, y + 2]]);
        }
        ClearFormatting => {
            path(&[[1, 10], [4, 2], [7, 10]]);
            path(&[[2, 7], [6, 7]]);
            path(&[[7, 6], [11, 11]]);
            path(&[[11, 6], [7, 11]]);
        }
        ToggleNumbering => {
            for y in [2, 6, 10] {
                path(&[[1, y - 1], [2, y - 1], [2, y + 1]]);
                path(&[[4, y], [11, y]]);
            }
        }
        IndentIncrease | IndentDecrease => {
            for y in [2, 6, 10] {
                path(&[[5, y], [11, y]]);
            }
            if id == IndentIncrease {
                path(&[[1, 4], [3, 6], [1, 8]]);
            } else {
                path(&[[3, 4], [1, 6], [3, 8]]);
            }
        }
        SlideSize => {
            path(&[[1, 2], [11, 2], [11, 10], [1, 10], [1, 2]]);
            path(&[[3, 8], [9, 4]]);
            path(&[[7, 4], [9, 4], [9, 6]]);
            path(&[[3, 6], [3, 8], [5, 8]]);
        }
        HeaderFooter => {
            path(&[[2, 1], [10, 1], [10, 11], [2, 11], [2, 1]]);
            path(&[[4, 3], [8, 3]]);
            path(&[[4, 9], [8, 9]]);
        }
        FormatBackground => {
            path(&[[1, 2], [11, 2], [11, 10], [1, 10], [1, 2]]);
            path(&[[1, 6], [5, 2]]);
            path(&[[3, 10], [11, 2]]);
            path(&[[7, 10], [11, 6]]);
        }
        Paste | PasteSpecial => {
            path(&[[3, 2], [1, 2], [1, 11], [11, 11], [11, 2], [9, 2]]);
            path(&[[4, 1], [8, 1], [8, 3], [4, 3], [4, 1]]);
            if id == PasteSpecial {
                path(&[[6, 5], [6, 9]]);
                path(&[[4, 7], [8, 7]]);
            }
        }
        Copy => {
            path(&[[1, 1], [7, 1], [7, 8], [1, 8], [1, 1]]);
            path(&[[9, 3], [11, 3], [11, 11], [4, 11], [4, 10]]);
        }
        Cut => {
            path(&[[3, 1], [8, 8]]);
            path(&[[9, 1], [4, 8]]);
            for cx in [3, 9] {
                surf.stroke_rounded_rect(
                    [
                        x + w / 2. + (cx as f32 - 7.5) * u,
                        y + h / 2. + 2. * u,
                        3. * u,
                        3. * u,
                    ],
                    1.5 * u,
                    1.2 * u,
                    color,
                );
            }
        }
        EditSizePos => {
            path(&[[4, 4], [11, 4], [11, 11], [4, 11], [4, 4]]);
            path(&[[4, 1], [11, 1]]);
            path(&[[1, 4], [1, 11]]);
            path(&[[4, 0], [4, 2]]);
            path(&[[11, 0], [11, 2]]);
        }
        ExportHtml => {
            path(&[[4, 3], [1, 6], [4, 9]]);
            path(&[[8, 3], [11, 6], [8, 9]]);
            path(&[[7, 2], [5, 10]]);
        }
        ExportSvg => {
            path(&[[1, 10], [3, 5], [6, 4], [9, 6], [11, 2]]);
            path(&[[1, 3], [6, 4], [10, 11]]);
        }
        TableInsertRow | TableDeleteRow | TableInsertCol | TableDeleteCol => {
            path(&[[1, 1], [9, 1], [9, 7], [1, 7], [1, 1]]);
            if matches!(id, TableInsertRow | TableDeleteRow) {
                path(&[[1, 4], [9, 4]]);
            } else {
                path(&[[5, 1], [5, 7]]);
            }
            if matches!(id, TableInsertRow | TableInsertCol) {
                path(&[[7, 10], [11, 10]]);
                path(&[[9, 8], [9, 12]]);
            } else {
                path(&[[7, 8], [11, 12]]);
                path(&[[11, 8], [7, 12]]);
            }
        }
        TableMergeCells | TableUnmergeCells => {
            path(&[[1, 2], [11, 2], [11, 10], [1, 10], [1, 2]]);
            if id == TableMergeCells {
                path(&[[2, 6], [5, 6]]);
                path(&[[4, 5], [5, 6], [4, 7]]);
                path(&[[10, 6], [7, 6]]);
                path(&[[8, 5], [7, 6], [8, 7]]);
            } else {
                path(&[[6, 2], [6, 10]]);
                path(&[[5, 6], [2, 6]]);
                path(&[[3, 5], [2, 6], [3, 7]]);
                path(&[[7, 6], [10, 6]]);
                path(&[[9, 5], [10, 6], [9, 7]]);
            }
        }
        TableStyleGallery => {
            path(&[[1, 2], [11, 2], [11, 10], [1, 10], [1, 2]]);
            path(&[[1, 3], [11, 3]]);
            path(&[[1, 4], [11, 4]]);
            path(&[[1, 7], [11, 7]]);
            path(&[[6, 4], [6, 10]]);
        }
        InsertTableGrid => {
            path(&[[1, 1], [11, 1], [11, 11], [1, 11], [1, 1]]);
            for v in [4, 8] {
                path(&[[1, v], [11, v]]);
                path(&[[v, 1], [v, 11]]);
            }
        }
        DistributeH | DistributeV => {
            let t = |[a, b]: [u8; 2]| if id == DistributeV { [b, a] } else { [a, b] };
            path(&[[1, 1], [1, 11]].map(t));
            path(&[[11, 1], [11, 11]].map(t));
            path(&[[4, 3], [8, 3], [8, 9], [4, 9], [4, 3]].map(t));
        }
        AlignLeft | AlignRight | AlignTop | AlignBottom => {
            let t = |[a, b]: [u8; 2]| match id {
                AlignRight => [12 - a, b],
                AlignTop => [b, a],
                AlignBottom => [b, 12 - a],
                _ => [a, b],
            };
            path(&[[1, 1], [1, 11]].map(t));
            path(&[[3, 2], [11, 2], [11, 5], [3, 5], [3, 2]].map(t));
            path(&[[3, 7], [7, 7], [7, 10], [3, 10], [3, 7]].map(t));
        }
        AlignCenter | AlignMiddle => {
            let t = |[a, b]: [u8; 2]| if id == AlignMiddle { [b, a] } else { [a, b] };
            path(&[[6, 0], [6, 12]].map(t));
            path(&[[2, 2], [10, 2], [10, 5], [2, 5], [2, 2]].map(t));
            path(&[[4, 7], [8, 7], [8, 10], [4, 10], [4, 7]].map(t));
        }
        BringForward | SendBackward | BringToFront | SendToBack => {
            path(&[[1, 1], [7, 1], [7, 7], [1, 7], [1, 1]]);
            path(&[[4, 4], [10, 4], [10, 10], [4, 10], [4, 4]]);
            let up = matches!(id, BringForward | BringToFront);
            let (tip, tail) = if up { (0, 3) } else { (3, 0) };
            path(&[[12, tail], [12, tip]]);
            path(&[[11, if up { 1 } else { 2 }], [12, tip], [12, tip]]);
            if matches!(id, BringToFront | SendToBack) {
                path(&[[11, 11], [12, 11]]);
                path(&[[11, 12], [12, 12]]);
            }
        }
        CropPicture => {
            path(&[[3, 0], [3, 9], [12, 9]]);
            path(&[[0, 3], [9, 3], [9, 12]]);
        }
        ReplacePicture => {
            path(&[[1, 1], [9, 1], [9, 7], [1, 7], [1, 1]]);
            path(&[[1, 6], [4, 3], [6, 5], [9, 2]]);
            path(&[[11, 5], [11, 11], [5, 11]]);
            path(&[[7, 9], [5, 11], [7, 12]]);
        }
        RemoveHyperlink => {
            path(&[[3, 5], [1, 7], [1, 9], [3, 11], [5, 11], [6, 10]]);
            path(&[[6, 2], [7, 1], [9, 1], [11, 3], [11, 5], [9, 7]]);
            path(&[[2, 2], [10, 10]]);
        }
        OpenHyperlink => {
            path(&[[5, 2], [1, 2], [1, 11], [10, 11], [10, 7]]);
            path(&[[7, 1], [11, 1], [11, 5]]);
            path(&[[11, 1], [5, 7]]);
        }
        DocProperties => {
            path(&[[2, 1], [8, 1], [10, 3], [10, 11], [2, 11], [2, 1]]);
            path(&[[6, 5], [6, 9]]);
            path(&[[5, 3], [7, 3]]);
        }
        SanitizeDeck => {
            path(&[[1, 8], [6, 3], [11, 8], [8, 11], [4, 11], [1, 8]]);
            path(&[[3, 6], [8, 11]]);
            path(&[[8, 1], [11, 4]]);
        }
        FillTemplate => {
            path(&[[2, 1], [10, 1], [10, 11], [2, 11], [2, 1]]);
            path(&[[5, 3], [4, 4], [4, 5], [3, 6], [4, 7], [4, 8], [5, 9]]);
            path(&[[7, 3], [8, 4], [8, 5], [9, 6], [8, 7], [8, 8], [7, 9]]);
        }
        ImportMarkdown => {
            path(&[[3, 4], [3, 1], [11, 1], [11, 11], [3, 11], [3, 8]]);
            path(&[[0, 6], [7, 6]]);
            path(&[[5, 4], [7, 6], [5, 8]]);
        }
        EditBody => {
            path(&[[1, 2], [11, 2]]);
            path(&[[1, 5], [11, 5]]);
            path(&[[1, 8], [7, 8]]);
            path(&[[9, 7], [9, 11]]);
        }
        EditChartData => {
            path(&[[1, 1], [1, 11], [11, 11]]);
            path(&[[5, 2], [11, 2], [11, 8], [5, 8], [5, 2]]);
            path(&[[5, 5], [11, 5]]);
            path(&[[8, 2], [8, 8]]);
        }
        ToggleRibbonCollapse => {
            path(&[[1, 2], [11, 2]]);
            path(&[[3, 9], [6, 6], [9, 9]]);
        }
        ToggleKeyTips => {
            path(&[[1, 2], [11, 2], [11, 10], [1, 10], [1, 2]]);
            path(&[[4, 4], [4, 8]]);
            path(&[[8, 4], [4, 6], [8, 8]]);
        }
        ToggleIme => {
            path(&[[1, 3], [5, 3], [5, 10]]);
            path(&[[8, 1], [8, 11]]);
            path(&[[8, 6], [11, 6]]);
        }
        ViewNormal => {
            path(&[[1, 2], [11, 2], [11, 10], [1, 10], [1, 2]]);
            path(&[[4, 2], [4, 10]]);
        }
        ViewSlideSorter => {
            for [a, b] in [[1, 1], [7, 1], [1, 7], [7, 7]] {
                path(&[[a, b], [a + 4, b], [a + 4, b + 4], [a, b + 4], [a, b]]);
            }
        }
        ViewSlideMaster => {
            path(&[[3, 1], [11, 1], [11, 7], [9, 7]]);
            path(&[[1, 3], [9, 3], [9, 9], [1, 9], [1, 3]]);
            path(&[[1, 11], [9, 11]]);
        }
        ViewFocus => {
            path(&[[1, 4], [1, 1], [4, 1]]);
            path(&[[8, 1], [11, 1], [11, 4]]);
            path(&[[11, 8], [11, 11], [8, 11]]);
            path(&[[4, 11], [1, 11], [1, 8]]);
        }
        ToggleRulers => {
            path(&[[1, 4], [11, 4], [11, 8], [1, 8], [1, 4]]);
            for x in [3, 5, 7, 9] {
                path(&[[x, 4], [x, if x == 5 || x == 9 { 7 } else { 6 }]]);
            }
        }
        ToggleGridlines => {
            path(&[[1, 4], [11, 4]]);
            path(&[[1, 8], [11, 8]]);
            path(&[[4, 1], [4, 11]]);
            path(&[[8, 1], [8, 11]]);
        }
        ToggleGuides => {
            path(&[[6, 0], [6, 12]]);
            path(&[[0, 6], [12, 6]]);
            path(&[[2, 2], [4, 2], [4, 4], [2, 4], [2, 2]]);
        }
        ToggleSelectionPane => {
            path(&[[1, 2], [7, 2]]);
            path(&[[1, 6], [7, 6]]);
            path(&[[1, 10], [7, 10]]);
            path(&[[9, 1], [11, 1], [11, 11], [9, 11], [9, 1]]);
        }
        OpenThemePicker => {
            path(&[
                [4, 1],
                [8, 1],
                [11, 4],
                [11, 8],
                [8, 11],
                [4, 11],
                [1, 8],
                [1, 4],
                [4, 1],
            ]);
            path(&[[4, 4], [5, 4]]);
            path(&[[7, 4], [8, 4]]);
            path(&[[4, 7], [5, 7]]);
        }
        OpenPreferences => {
            path(&[[3, 3], [9, 3], [9, 9], [3, 9], [3, 3]]);
            path(&[[6, 0], [6, 3]]);
            path(&[[6, 9], [6, 12]]);
            path(&[[0, 6], [3, 6]]);
            path(&[[9, 6], [12, 6]]);
        }
        ToggleMouseCapture => {
            path(&[[3, 3], [6, 1], [9, 3], [9, 9], [6, 11], [3, 9], [3, 3]]);
            path(&[[6, 1], [6, 5]]);
            path(&[[3, 5], [9, 5]]);
        }
        CloseMasterView => {
            path(&[[1, 1], [11, 1], [11, 11], [1, 11], [1, 1]]);
            path(&[[4, 4], [8, 8]]);
            path(&[[8, 4], [4, 8]]);
        }
        MasterEditBackground => {
            path(&[[1, 1], [11, 1], [11, 11], [1, 11], [1, 1]]);
            path(&[[1, 7], [7, 1]]);
            path(&[[5, 11], [11, 5]]);
        }
        MasterRenameLayout => {
            path(&[[1, 4], [8, 4], [8, 8], [1, 8], [1, 4]]);
            path(&[[10, 2], [10, 10]]);
            path(&[[9, 2], [11, 2]]);
            path(&[[9, 10], [11, 10]]);
        }
        MasterInsertPlaceholder => {
            path(&[[1, 3], [1, 1], [3, 1]]);
            path(&[[9, 1], [11, 1], [11, 3]]);
            path(&[[11, 9], [11, 11], [9, 11]]);
            path(&[[3, 11], [1, 11], [1, 9]]);
            path(&[[5, 1], [7, 1]]);
            path(&[[5, 11], [7, 11]]);
        }
        MasterInsertShape => path(&[[6, 1], [11, 11], [1, 11], [6, 1]]),
        AddSection | RenameSection | DeleteSection | ToggleSectionCollapse => {
            path(&[[1, 2], [11, 2]]);
            match id {
                AddSection => {
                    path(&[[1, 6], [6, 6]]);
                    path(&[[9, 6], [9, 11]]);
                    path(&[[7, 9], [11, 9]]);
                }
                RenameSection => {
                    path(&[[1, 6], [6, 6]]);
                    path(&[[6, 11], [6, 9], [10, 5], [12, 7], [8, 11], [6, 11]]);
                }
                DeleteSection => {
                    path(&[[1, 6], [6, 6]]);
                    path(&[[8, 8], [11, 11]]);
                    path(&[[11, 8], [8, 11]]);
                }
                _ => {
                    path(&[[3, 5], [6, 8], [9, 5]]);
                    path(&[[1, 11], [11, 11]]);
                }
            }
        }
        DrawSelect => path(&[
            [2, 1],
            [2, 10],
            [5, 7],
            [8, 11],
            [9, 10],
            [6, 6],
            [10, 6],
            [2, 1],
        ]),
        DrawPen => {
            path(&[[1, 11], [2, 8], [9, 1], [11, 3], [4, 10], [1, 11]]);
            path(&[[7, 3], [9, 5]]);
        }
        DrawHighlighter => {
            path(&[[1, 11], [5, 11]]);
            path(&[[3, 9], [3, 6], [8, 1], [11, 4], [6, 9], [3, 9]]);
        }
        DrawEraser => {
            path(&[[1, 7], [5, 3], [10, 8], [6, 12], [1, 7]]);
            path(&[[3, 5], [8, 10]]);
            path(&[[8, 12], [12, 12]]);
        }
        DrawColor => path(&[[6, 1], [10, 7], [9, 10], [6, 11], [3, 10], [2, 7], [6, 1]]),
        TransitionNone | TransitionFade | TransitionPush | TransitionWipe => {
            path(&[[1, 2], [11, 2], [11, 10], [1, 10], [1, 2]]);
            match id {
                TransitionNone => path(&[[1, 10], [11, 2]]),
                TransitionFade => {
                    path(&[[5, 2], [5, 10]]);
                    path(&[[8, 2], [8, 10]]);
                    path(&[[10, 2], [10, 10]]);
                }
                TransitionPush => {
                    path(&[[3, 6], [9, 6]]);
                    path(&[[7, 4], [9, 6], [7, 8]]);
                }
                _ => path(&[[4, 10], [8, 2]]),
            }
        }
        TransitionMorph => {
            path(&[[1, 6], [3, 3], [6, 6], [9, 9], [11, 6]]);
            path(&[[1, 6], [3, 9], [6, 6], [9, 3], [11, 6]]);
        }
        TransitionApplyAll | ToggleTransitionsDrawer => {
            path(&[[1, 4], [8, 4], [8, 11], [1, 11], [1, 4]]);
            path(&[[3, 4], [3, 2], [10, 2], [10, 9], [8, 9]]);
            if id == TransitionApplyAll {
                path(&[[3, 8], [4, 9], [6, 6]]);
            } else {
                path(&[[3, 7], [6, 7]]);
            }
        }
        ToggleAnimationsDrawer => path(&[
            [6, 1],
            [7, 5],
            [11, 5],
            [8, 7],
            [9, 11],
            [6, 9],
            [3, 11],
            [4, 7],
            [1, 5],
            [5, 5],
            [6, 1],
        ]),
        AddAnimation => {
            path(&[
                [4, 1],
                [5, 4],
                [8, 4],
                [5, 6],
                [6, 9],
                [4, 7],
                [2, 9],
                [3, 6],
                [0, 4],
                [3, 4],
                [4, 1],
            ]);
            path(&[[10, 7], [10, 11]]);
            path(&[[8, 9], [12, 9]]);
        }
        AnimMoveUp | AnimMoveDown => {
            let flip = |[x, y]: [u8; 2]| [x, if id == AnimMoveDown { 12 - y } else { y }];
            path(&[[6, 11], [6, 2]].map(flip));
            path(&[[3, 5], [6, 2], [9, 5]].map(flip));
            path(&[[1, 11], [3, 11]].map(flip));
        }
        AnimDelete => {
            path(&[[2, 3], [10, 3]]);
            path(&[[3, 3], [4, 11], [8, 11], [9, 3]]);
            path(&[[5, 1], [7, 1]]);
        }
        MergeDeck => {
            path(&[[1, 1], [6, 6], [11, 1]]);
            path(&[[6, 6], [6, 11]]);
        }
        SplitDeck => {
            path(&[[6, 1], [6, 6]]);
            path(&[[1, 11], [6, 6], [11, 11]]);
        }
        DiffDeck => {
            path(&[[1, 2], [5, 2], [5, 10], [1, 10], [1, 2]]);
            path(&[[7, 2], [11, 2], [11, 10], [7, 10], [7, 2]]);
            path(&[[2, 6], [4, 6]]);
            path(&[[8, 6], [10, 6]]);
            path(&[[9, 5], [9, 7]]);
        }
        EditThemeVariant => {
            path(&[[1, 1], [5, 1], [5, 5], [1, 5], [1, 1]]);
            path(&[[7, 1], [11, 1], [11, 5], [7, 5], [7, 1]]);
            path(&[[1, 8], [11, 8]]);
            path(&[[1, 11], [8, 11]]);
        }
        InsertMedia => {
            path(&[[1, 2], [11, 2], [11, 10], [1, 10], [1, 2]]);
            path(&[[5, 4], [8, 6], [5, 8], [5, 4]]);
        }
        ManageCustomShows => {
            path(&[[1, 2], [6, 2]]);
            path(&[[1, 6], [6, 6]]);
            path(&[[1, 10], [6, 10]]);
            path(&[[8, 3], [11, 6], [8, 9], [8, 3]]);
        }
        PlayCustomShow => {
            path(&[[3, 1], [10, 6], [3, 11], [3, 1]]);
            path(&[[1, 1], [1, 11]]);
        }
        _ => {}
    }
}

#[test]
fn milestone2_actions_draw_distinct_icons() {
    use ActionId::*;
    let first = ViewNormal as usize;
    let mut seen: Vec<Vec<u8>> = vec![];
    for meta in &super::actions::ACTIONS[first..] {
        let mut rgba = vec![0; 24 * 24 * 4];
        let mut surf = PixelSurface::new(&mut rgba, 24, 24);
        paint_action_icon(&mut surf, [0., 0., 24., 24.], meta.id, [255, 255, 255, 255]);
        assert!(
            rgba.chunks(4).any(|p| p[3] > 0),
            "{:?} draws nothing",
            meta.id
        );
        assert!(!seen.contains(&rgba), "{:?} repeats another icon", meta.id);
        seen.push(rgba);
    }
    assert_eq!(seen.len(), 44);
}

#[test]
fn new_ribbon_actions_draw_distinct_icons() {
    use ActionId::*;
    let ids = [
        FindText,
        ReplaceText,
        FormatPainter,
        ReloadDeck,
        ToggleLock,
        ToggleSnap,
        FlipH,
        FlipV,
        Rotate90Cw,
        Rotate90Ccw,
        ToggleStrikethrough,
        ToggleNumbering,
        IndentIncrease,
        IndentDecrease,
        SlideSize,
        HeaderFooter,
        FormatBackground,
        PasteSpecial,
        EditSizePos,
        ExportHtml,
        ExportSvg,
        TableInsertRow,
        TableDeleteRow,
        TableInsertCol,
        TableDeleteCol,
        TableMergeCells,
        TableUnmergeCells,
        DistributeH,
        DistributeV,
        AlignLeft,
        AlignCenter,
        AlignRight,
        AlignTop,
        AlignMiddle,
        AlignBottom,
        BringForward,
        SendBackward,
        BringToFront,
        SendToBack,
        CropPicture,
        RemoveHyperlink,
        DocProperties,
        SanitizeDeck,
        FillTemplate,
        ImportMarkdown,
        EditBody,
        ToggleRibbonCollapse,
    ];
    let mut seen: Vec<Vec<u8>> = vec![];
    for id in ids {
        let mut rgba = vec![0; 24 * 24 * 4];
        let mut surf = PixelSurface::new(&mut rgba, 24, 24);
        paint_action_icon(&mut surf, [0., 0., 24., 24.], id, [255, 255, 255, 255]);
        assert!(rgba.chunks(4).any(|p| p[3] > 0), "{id:?} draws nothing");
        assert!(!seen.contains(&rgba), "{id:?} repeats another icon");
        seen.push(rgba);
    }
}
