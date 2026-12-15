//! Chart rendering from cached data: combos with secondary axes, formatting,
//! every standard and ChartEx family, and the workbooks charts reference.
use bitefoundry_pptx::{xml_util::Element, *};
use bitefoundry_xlsx::{CellCoord, CellValue, XlsxWorkbook};
use cosmic_text::FontSystem;
use pptx_cli::{ops::chart_workbook, render::*};
use ChartAxisKind::*;
use ChartKind::*;

const W: f32 = 480.;
const H: f32 = 300.;
const PLACEHOLDER: Color = [237, 241, 246, 255];

fn ser(name: &str, values: &[f64]) -> ChartSeriesData {
    ChartSeriesData {
        name: name.into(),
        categories: (1..=values.len()).map(|i| format!("Q{i}")).collect(),
        values: values.iter().map(|v| Some(*v)).collect(),
        ..Default::default()
    }
}

fn payload(kind: ChartKind, series: Vec<ChartSeriesData>) -> ChartEditPayload {
    ChartEditPayload {
        kind: Some(kind),
        chart_ex: matches!(
            kind,
            Waterfall | Treemap | Sunburst | Funnel | Histogram | BoxWhisker
        ),
        series: Some(series),
        ..Default::default()
    }
}

/// A blank deck with the chart at the slide origin, its workbook built by
/// chart_workbook.
fn deck_with(mut p: ChartEditPayload) -> PptxDeck {
    let deck = PptxDeck::blank().unwrap();
    let series = p.series.as_ref().unwrap();
    p.workbook_bytes = Some(chart_workbook(&deck, None, p.kind.unwrap(), series).unwrap());
    let edit = PptxEdit::UpsertChart {
        slide_id: 256,
        shape_id: None,
        xfrm: Some(Transform2D {
            ext_cx: (W * 12700.) as i64,
            ext_cy: (H * 12700.) as i64,
            ..Default::default()
        }),
        payload: Box::new(p),
    };
    let patch = deck.apply_edits(&[edit], &Default::default()).unwrap().0;
    let bytes = deck.package().save_patched_to_bytes(&patch).unwrap();
    PptxDeck::from_bytes(bytes, Default::default()).unwrap()
}

#[derive(Default)]
struct Drawn {
    fills: Vec<(Vec<PathCmd>, Color)>,
    strokes: Vec<(Vec<PathCmd>, Color, bool)>,
    texts: Vec<(String, [f32; 2])>,
}

impl Drawn {
    fn text(&self, s: &str) -> Option<[f32; 2]> {
        self.texts.iter().find(|t| t.0 == s).map(|t| t.1)
    }
    fn fills_in(&self, color: Color) -> Vec<[f32; 4]> {
        (self.fills.iter())
            .filter(|f| f.1 == color)
            .map(|f| bounds(&f.0))
            .collect()
    }
    /// The chart drew its own geometry rather than the unsupported card.
    fn real(&self) -> bool {
        !self.fills.iter().any(|f| f.1 == PLACEHOLDER) && self.fills.len() > 2
    }
}

fn draw(p: ChartEditPayload) -> Drawn {
    let d = deck_with(p);
    let scene = SlideScene::build(&d, 256, &mut FontSystem::new()).unwrap();
    let mut out = Drawn::default();
    for op in scene.ops {
        match op {
            SceneOp::FillPath {
                path,
                fill: SceneFill::Solid(c),
                ..
            } => out.fills.push((path, c)),
            SceneOp::StrokePath {
                path, color, dash, ..
            } => out.strokes.push((path, color, dash.is_some())),
            SceneOp::DrawText { runs, .. } => out
                .texts
                .extend(runs.into_iter().map(|r| (r.text, r.baseline))),
            _ => {}
        }
    }
    out
}

/// [x0, y0, x1, y1] of a path's points.
fn bounds(path: &[PathCmd]) -> [f32; 4] {
    let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for cmd in path {
        let (x, y) = match *cmd {
            PathCmd::MoveTo(x, y) | PathCmd::LineTo(x, y) => (x, y),
            PathCmd::QuadTo(.., x, y) | PathCmd::CubicTo(.., x, y) => (x, y),
            PathCmd::Close => continue,
        };
        b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
    }
    b
}

fn curved(path: &[PathCmd]) -> bool {
    path.iter().any(|c| matches!(c, PathCmd::CubicTo(..)))
}

fn axis(id: u32, kind: ChartAxisKind, position: &str, cross: u32) -> ChartAxisSpec {
    ChartAxisSpec {
        id,
        kind,
        position: Some(position.into()),
        cross_axis_id: Some(cross),
        ..Default::default()
    }
}

#[test]
fn combo_secondary_axis_legend_labels_trendline_and_error_bars() {
    let red = [192, 0, 0];
    let mut series = vec![
        ser("East", &[4., 8., 6., 9.]),
        ser("West", &[3., 5., 7., 4.]),
        ser("Share", &[0.2, 0.45, 0.3, 0.6]),
    ];
    series[0].color = Some(ColorSpec::Srgb(red, vec![]));
    series[2].secondary_axis = true;
    let combo = ChartEditPayload {
        grouping: Some(ChartGrouping::Clustered),
        plots: vec![
            ChartPlot {
                kind: Col,
                grouping: Some(ChartGrouping::Clustered),
                series: vec![0, 1],
                axis_ids: vec![1, 2],
            },
            ChartPlot {
                kind: Line,
                grouping: Some(ChartGrouping::Standard),
                series: vec![2],
                axis_ids: vec![3, 4],
            },
        ],
        axes: vec![
            axis(1, Category, "b", 2),
            ChartAxisSpec {
                major_gridlines: true,
                ..axis(2, Value, "l", 1)
            },
            ChartAxisSpec {
                delete: true,
                ..axis(3, Category, "b", 4)
            },
            ChartAxisSpec {
                num_fmt: Some("0.0%".into()),
                ..axis(4, Value, "r", 3)
            },
        ],
        legend: Some(ChartLegendSpec {
            position: Some("t".into()),
            ..Default::default()
        }),
        data_labels: Some(ChartDataLabelSpec {
            show_value: true,
            ..Default::default()
        }),
        trendlines: vec![ChartTrendlineSpec {
            series: 0,
            kind: "linear".into(),
            display_r_squared: true,
            ..Default::default()
        }],
        fill: Some(FillSpec::None),
        ..payload(Col, series)
    };
    let with_bars = ChartEditPayload {
        error_bars: vec![ChartErrorBarSpec {
            series: 0,
            direction: Some("y".into()),
            bar_type: "both".into(),
            value_type: "fixedVal".into(),
            value: Some(1.),
            no_end_cap: false,
        }],
        ..combo.clone()
    };
    let plain = draw(combo);
    let d = draw(with_bars);
    assert!(d.real());
    // No opaque card behind a chart without a fill.
    assert!(!d
        .fills
        .iter()
        .any(|(p, c)| c[3] == 255 && bounds(p) == [0., 0., W, H]));
    // The secondary axis labels percentages on the right, the primary counts on the left.
    let pct: Vec<_> = d.texts.iter().filter(|t| t.0.ends_with('%')).collect();
    assert!(pct.iter().any(|t| t.0 == "60.0%"), "{pct:?}");
    assert!(pct.iter().all(|t| t.1[0] > W * 0.75), "{pct:?}");
    assert!(d.text("10").is_some_and(|p| p[0] < W * 0.25));
    // Line points sit on the secondary scale, not squashed at the primary zero.
    // The legend key and four bars; the legend sits above the plot.
    let mut east = d.fills_in([red[0], red[1], red[2], 255]);
    east.sort_by(|a, b| a[1].total_cmp(&b[1]));
    assert_eq!(east.len(), 5);
    let (key, bar_top) = (east[0], east[1][1]);
    let legend = d.text("East").unwrap();
    assert!(key[3] < bar_top && legend[1] < bar_top && legend[1] < H * 0.2);
    assert!(d.text("9").is_some(), "data label");
    assert!(d.strokes.iter().any(|s| s.2), "dashed trendline");
    assert!(d.texts.iter().any(|t| t.0.starts_with("R² = 0.")));
    // A bar and two caps per point.
    assert_eq!(d.strokes.len(), plain.strokes.len() + 12);
}

#[test]
fn negative_bars_hang_from_the_zero_baseline() {
    let d = draw(payload(Col, vec![ser("Net", &[-5., 10.])]));
    let bars = d.fills_in([68, 114, 196, 255]);
    let bars = if bars.len() == 2 {
        bars
    } else {
        (d.fills.iter())
            .filter(|f| f.1[3] == 255 && f.1 != [255; 4])
            .map(|f| bounds(&f.0))
            .filter(|b| b[2] - b[0] < W / 2.)
            .collect()
    };
    assert_eq!(bars.len(), 2, "{bars:?}");
    let (neg, pos) = (bars[0], bars[1]);
    let zero = d
        .strokes
        .iter()
        .map(|s| bounds(&s.0))
        .find(|b| b[1] == b[3] && (b[1] - neg[1]).abs() < 0.01)
        .expect("category axis at zero");
    assert!(neg[3] > zero[1] && (pos[3] - zero[1]).abs() < 0.01 && pos[1] < zero[1]);
    assert!(d.text("-6").is_some() || d.text("-5").is_some());
}

#[test]
fn axis_number_formats_turn_serials_into_dates_and_currency() {
    for (code, want) in [
        ("yyyy-mm-dd", ["2025-01-01", "2025-02-01"]),
        ("mmm yy", ["Jan 25", "Feb 25"]),
    ] {
        let mut s = ser("Sales", &[400., 1200.]);
        s.categories = vec!["45658".into(), "45689".into()];
        let d = draw(ChartEditPayload {
            axes: vec![
                ChartAxisSpec {
                    num_fmt: Some(code.into()),
                    ..axis(1, Date, "b", 2)
                },
                ChartAxisSpec {
                    num_fmt: Some("$#,##0".into()),
                    ..axis(2, Value, "l", 1)
                },
            ],
            ..payload(Col, vec![s])
        });
        for w in want {
            assert!(d.text(w).is_some(), "{w}: {:?}", d.texts);
        }
        assert!(d.text("$1,000").is_some(), "{:?}", d.texts);
        assert!(!d.texts.iter().any(|t| t.0.contains("4565")));
    }
}

#[test]
fn standard_families_draw_their_own_geometry() {
    let five = &[3., 5., 2., 6., 4.];
    let mut bubbles = vec![ser("A", &[2., 5., 3.]), ser("B", &[4., 1., 6.])];
    for (i, s) in bubbles.iter_mut().enumerate() {
        s.categories.clear();
        s.x_values = vec![Some(1.), Some(2.5), Some(4.)];
        s.bubble_sizes = vec![Some(1.), Some(4. + i as f64), Some(9.)];
    }
    let stock = vec![
        ser("Open", &[10., 12., 11.]),
        ser("High", &[13., 14., 13.]),
        ser("Low", &[9., 11., 10.]),
        ser("Close", &[12., 11., 12.5]),
    ];
    let pair = || {
        vec![
            ser("East", &[4., 8., 6., 9.]),
            ser("West", &[3., 5., 7., 4.]),
        ]
    };
    let one = || vec![ser("Share", &[5., 3., 2., 2., 1., 1.])];

    let d = draw(payload(Bubble, bubbles));
    assert!(d.real());
    assert_eq!(d.fills.iter().filter(|f| f.1[3] == 180).count(), 6);

    let d = draw(ChartEditPayload {
        axes: vec![
            axis(1, Category, "b", 2),
            ChartAxisSpec {
                major_gridlines: true,
                ..axis(2, Value, "l", 1)
            },
        ],
        ..payload(Radar, vec![ser("A", five), ser("B", &[1., 2., 3., 4., 5.])])
    });
    assert!(d.real());
    let closed = |s: &&(Vec<PathCmd>, Color, bool)| s.0.last() == Some(&PathCmd::Close);
    let webs: Vec<_> = d.strokes.iter().filter(closed).map(|s| s.0.len()).collect();
    // Five-sided gridline webs and two series outlines.
    assert!(webs.len() >= 4 && webs.iter().all(|n| *n == 6), "{webs:?}");
    assert_eq!(
        d.strokes.iter().filter(|s| s.0.len() == 2).count(),
        5,
        "spokes"
    );

    let d = draw(payload(Stock, stock));
    let candles: Vec<_> = (d.fills.iter())
        .filter(|f| f.1 == [255; 4] || f.1 == [48, 58, 72, 255])
        .filter(|f| bounds(&f.0)[2] < W * 0.9)
        .collect();
    assert_eq!(candles.len(), 3, "an open-close box per day");

    let d = draw(payload(OfPie, one()));
    assert!(d.real());
    // Four slices and "Other" in the pie, two in the second pie.
    assert_eq!(d.fills.iter().filter(|f| curved(&f.0)).count(), 7);

    for kind in [Bar3D, Line3D, Area3D] {
        let d = draw(payload(kind, pair()));
        assert!(d.real(), "{kind:?}");
        assert!(d.fills.len() >= 8, "{kind:?} faces: {}", d.fills.len());
    }
    let flat = draw(payload(Col, pair())).fills.len();
    assert!(
        draw(payload(Bar3D, pair())).fills.len() >= flat + 16,
        "side and top faces"
    );

    let d = draw(payload(Pie3D, one()));
    assert!(d.real());
    assert!(
        d.fills.iter().filter(|f| curved(&f.0)).count() > 6,
        "slices and rims"
    );
}

#[test]
fn chart_ex_families_draw_real_geometry() {
    let ex = |kind, series| {
        let d = draw(payload(kind, series));
        assert!(d.real(), "{kind:?}");
        d
    };
    let mut tree = ser("Sales", &[5., 3., 4., 2., 1.]);
    tree.categories = ["Apples", "Pears", "Kale", "Leek", "Okra"]
        .map(String::from)
        .to_vec();
    tree.multi_level_categories = vec![["Fruit", "", "Veg", "", ""].map(String::from).to_vec()];

    let d = ex(Waterfall, vec![ser("Cash", &[10., -3., 5., -2.])]);
    let flat: Vec<_> = d.strokes.iter().filter(|s| s.0.len() == 2).collect();
    assert!(flat.len() >= 3, "connectors");
    let bars: Vec<_> = (d.fills.iter())
        .filter(|f| f.0.len() == 5 && bounds(&f.0)[2] - bounds(&f.0)[0] < W / 4.)
        .collect();
    assert!(bars.len() >= 4);
    let colors: std::collections::HashSet<_> = bars.iter().map(|f| f.1).collect();
    assert!(colors.len() >= 2, "rises and falls differ");

    let d = ex(Treemap, vec![tree.clone()]);
    for leaf in ["Apples", "Kale"] {
        assert!(d.text(leaf).is_some(), "{leaf}");
    }
    assert!(d.text("Fruit").is_some() && d.text("Veg").is_some());

    let d = ex(Sunburst, vec![tree]);
    // Two groups and five leaves.
    assert!(d.fills.iter().filter(|f| curved(&f.0)).count() >= 7);

    let d = ex(Funnel, vec![ser("Leads", &[100., 60., 30.])]);
    let stages: Vec<_> = (d.fills.iter().map(|f| bounds(&f.0)))
        .filter(|b| b[2] <= W)
        .collect();
    assert_eq!(stages.len(), 3, "{stages:?}");
    // Centred and narrowing.
    let mid = |b: &[f32; 4]| (b[0] + b[2]) / 2.;
    assert!(stages
        .windows(2)
        .all(|w| w[1][2] - w[1][0] < w[0][2] - w[0][0]));
    assert!(stages
        .iter()
        .all(|b| (mid(b) - mid(&stages[0])).abs() < 0.01));
    assert!(d.text("60 (60%)").is_some(), "{:?}", d.texts);

    let values: Vec<f64> = (0..40).map(|i| f64::from((i * 37) % 23)).collect();
    let d = ex(Histogram, vec![ser("Scores", &values)]);
    let mut bins: Vec<[f32; 4]> = (d.fills.iter())
        .filter(|f| f.0.len() == 5 && f.1 != [255; 4])
        .map(|f| bounds(&f.0))
        .filter(|b| b[2] - b[0] < W / 2.)
        .collect();
    bins.sort_by(|a, b| a[0].total_cmp(&b[0]));
    assert!(bins.len() >= 3);
    assert!(
        bins.windows(2).all(|w| (w[0][2] - w[1][0]).abs() < 0.01),
        "no gaps"
    );
    assert!(d.texts.iter().any(|t| t.0.starts_with('[')), "bin ranges");

    let mut boxes = ser("Times", &[3., 4., 5., 5., 6., 7., 30.]);
    boxes.categories = vec!["A".into(); 7];
    let d = ex(BoxWhisker, vec![boxes]);
    let crosses = d.strokes.iter().filter(|s| {
        matches!(
            s.0.as_slice(),
            [
                PathCmd::MoveTo(..),
                PathCmd::LineTo(..),
                PathCmd::MoveTo(..),
                PathCmd::LineTo(..)
            ]
        )
    });
    assert_eq!(crosses.count(), 1, "mean marker");
    assert!(d.strokes.iter().any(|s| curved(&s.0)), "outlier at 30");
}

/// Every reference in the chart part points at workbook cells holding its
/// cached values.
fn check_references(d: &PptxDeck) -> usize {
    let chart = d.charts(256).unwrap().pop().unwrap();
    let book = d
        .package()
        .read_part(chart.workbook_part.as_ref().unwrap())
        .unwrap();
    let wb = XlsxWorkbook::from_bytes(book, Default::default()).unwrap();
    let xml = d.package().read_part_xml_utf8(&chart.part_path).unwrap();
    let root = bitefoundry_pptx::xml_util::parse(&xml).unwrap();
    let mut refs = vec![];
    walk(&root, &mut refs);
    let mut checked = 0;
    for r in refs {
        let f = &child(r, "f").unwrap().text;
        let (sheet, range) = f.rsplit_once('!').unwrap();
        let cell = |s: &str| {
            let s = s.replace('$', "");
            let split = s.find(|c: char| c.is_ascii_digit()).unwrap();
            let col = s[..split]
                .bytes()
                .fold(0, |n, b| n * 26 + u32::from(b - b'A' + 1));
            (col, s[split..].parse::<u32>().unwrap())
        };
        let (first, last) = range.split_once(':').unwrap_or((range, range));
        let ((c0, row), (c1, _)) = (cell(first), cell(last));
        let cache = r
            .children
            .iter()
            .find(|c| c.name.ends_with("Cache"))
            .unwrap();
        let lvls: Vec<&Element> = match r.name.as_str() {
            "multiLvlStrRef" => cache.children.iter().filter(|c| c.name == "lvl").collect(),
            _ => vec![cache],
        };
        for (k, lvl) in lvls.iter().enumerate() {
            let col = if lvls.len() > 1 { c1 - k as u32 } else { c0 };
            for pt in lvl.children.iter().filter(|p| p.name == "pt") {
                let idx: u32 = pt.attrs["idx"].parse().unwrap();
                let v = &child(pt, "v").unwrap().text;
                let got = wb
                    .get_cell(
                        sheet,
                        CellCoord {
                            row: row + idx,
                            col,
                        },
                    )
                    .unwrap();
                match got.value {
                    CellValue::Number(n) => assert_eq!(n, v.parse::<f64>().unwrap(), "{f}"),
                    CellValue::Text(t) => assert_eq!(&t, v, "{f}"),
                    other => panic!("{f} row {}: {other:?}", row + idx),
                }
                checked += 1;
            }
        }
    }
    checked
}
fn walk<'a>(n: &'a Element, out: &mut Vec<&'a Element>) {
    if matches!(n.name.as_str(), "numRef" | "strRef" | "multiLvlStrRef") {
        out.push(n)
    }
    n.children.iter().for_each(|c| walk(c, out))
}
fn child<'a>(n: &'a Element, name: &str) -> Option<&'a Element> {
    n.children.iter().find(|c| c.name == name)
}

#[test]
fn chart_workbook_matches_combo_bubble_and_multi_level_references() {
    let mut series = vec![
        ser("East", &[4., 8., 6.]),
        ser("West", &[3., 5., 7.]),
        ser("Share", &[0.2, 0.4, 0.3]),
    ];
    series[2].secondary_axis = true;
    let combo = ChartEditPayload {
        plots: vec![
            ChartPlot {
                kind: Col,
                series: vec![0, 1],
                ..Default::default()
            },
            ChartPlot {
                kind: Line,
                series: vec![2],
                ..Default::default()
            },
        ],
        ..payload(Col, series)
    };
    // Names, categories and values of three series.
    assert_eq!(check_references(&deck_with(combo)), 3 + 3 * 3 + 3 * 3);

    let mut bubbles = vec![ser("A", &[2., 5.]), ser("B", &[4., 1.])];
    for s in &mut bubbles {
        s.categories.clear();
        s.x_values = vec![Some(1.), Some(3.)];
        s.bubble_sizes = vec![Some(2.), Some(8.)];
    }
    // Names, X, Y and sizes of two series.
    assert_eq!(
        check_references(&deck_with(payload(Bubble, bubbles))),
        2 + 3 * 2 * 2
    );

    let mut tiers = ser("Sales", &[1., 2., 3., 4.]);
    tiers.multi_level_categories = vec![["H1", "", "H2", ""].map(String::from).to_vec()];
    let d = deck_with(payload(Col, vec![tiers]));
    // The name, four values, four leaves and two outer labels.
    assert_eq!(check_references(&d), 1 + 4 + 4 + 2);
    let chart = d.charts(256).unwrap().pop().unwrap();
    assert_eq!(chart.series[0].multi_level_categories[0][2], "H2");
}
