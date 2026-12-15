//! Wave 5 preset, custom geometry and line geometry contracts.
use bitefoundry_pptx::{
    CustomPath, CustomTextRect, GeomGuide, LineCompound, LineEndSpec, LineJoin, LineSpec, ShapeGeom,
};
use pptx_cli::render::{geom_paths::*, StrokeCap, StrokeJoin};
use PathCmd::*;

/// Every ECMA-376 `ST_ShapeType` value, in schema order.
const ALL: [&str; 187] = [
    "line",
    "lineInv",
    "triangle",
    "rtTriangle",
    "rect",
    "diamond",
    "parallelogram",
    "trapezoid",
    "nonIsoscelesTrapezoid",
    "pentagon",
    "hexagon",
    "heptagon",
    "octagon",
    "decagon",
    "dodecagon",
    "star4",
    "star5",
    "star6",
    "star7",
    "star8",
    "star10",
    "star12",
    "star16",
    "star24",
    "star32",
    "roundRect",
    "round1Rect",
    "round2SameRect",
    "round2DiagRect",
    "snipRoundRect",
    "snip1Rect",
    "snip2SameRect",
    "snip2DiagRect",
    "plaque",
    "ellipse",
    "teardrop",
    "homePlate",
    "chevron",
    "pieWedge",
    "pie",
    "blockArc",
    "donut",
    "noSmoking",
    "rightArrow",
    "leftArrow",
    "upArrow",
    "downArrow",
    "stripedRightArrow",
    "notchedRightArrow",
    "bentUpArrow",
    "leftRightArrow",
    "upDownArrow",
    "leftUpArrow",
    "leftRightUpArrow",
    "quadArrow",
    "leftArrowCallout",
    "rightArrowCallout",
    "upArrowCallout",
    "downArrowCallout",
    "leftRightArrowCallout",
    "upDownArrowCallout",
    "quadArrowCallout",
    "bentArrow",
    "uturnArrow",
    "circularArrow",
    "leftCircularArrow",
    "leftRightCircularArrow",
    "curvedRightArrow",
    "curvedLeftArrow",
    "curvedUpArrow",
    "curvedDownArrow",
    "swooshArrow",
    "cube",
    "can",
    "lightningBolt",
    "heart",
    "sun",
    "moon",
    "smileyFace",
    "irregularSeal1",
    "irregularSeal2",
    "foldedCorner",
    "bevel",
    "frame",
    "halfFrame",
    "corner",
    "diagStripe",
    "chord",
    "arc",
    "leftBracket",
    "rightBracket",
    "leftBrace",
    "rightBrace",
    "bracketPair",
    "bracePair",
    "straightConnector1",
    "bentConnector2",
    "bentConnector3",
    "bentConnector4",
    "bentConnector5",
    "curvedConnector2",
    "curvedConnector3",
    "curvedConnector4",
    "curvedConnector5",
    "callout1",
    "callout2",
    "callout3",
    "accentCallout1",
    "accentCallout2",
    "accentCallout3",
    "borderCallout1",
    "borderCallout2",
    "borderCallout3",
    "accentBorderCallout1",
    "accentBorderCallout2",
    "accentBorderCallout3",
    "wedgeRectCallout",
    "wedgeRoundRectCallout",
    "wedgeEllipseCallout",
    "cloudCallout",
    "cloud",
    "ribbon",
    "ribbon2",
    "ellipseRibbon",
    "ellipseRibbon2",
    "leftRightRibbon",
    "verticalScroll",
    "horizontalScroll",
    "wave",
    "doubleWave",
    "plus",
    "flowChartProcess",
    "flowChartDecision",
    "flowChartInputOutput",
    "flowChartPredefinedProcess",
    "flowChartInternalStorage",
    "flowChartDocument",
    "flowChartMultidocument",
    "flowChartTerminator",
    "flowChartPreparation",
    "flowChartManualInput",
    "flowChartManualOperation",
    "flowChartConnector",
    "flowChartPunchedCard",
    "flowChartPunchedTape",
    "flowChartSummingJunction",
    "flowChartOr",
    "flowChartCollate",
    "flowChartSort",
    "flowChartExtract",
    "flowChartMerge",
    "flowChartOfflineStorage",
    "flowChartOnlineStorage",
    "flowChartMagneticTape",
    "flowChartMagneticDisk",
    "flowChartMagneticDrum",
    "flowChartDisplay",
    "flowChartDelay",
    "flowChartAlternateProcess",
    "flowChartOffpageConnector",
    "actionButtonBlank",
    "actionButtonHome",
    "actionButtonHelp",
    "actionButtonInformation",
    "actionButtonForwardNext",
    "actionButtonBackPrevious",
    "actionButtonEnd",
    "actionButtonBeginning",
    "actionButtonReturn",
    "actionButtonDocument",
    "actionButtonSound",
    "actionButtonMovie",
    "gear6",
    "gear9",
    "funnel",
    "mathPlus",
    "mathMinus",
    "mathMultiply",
    "mathDivide",
    "mathEqual",
    "mathNotEqual",
    "cornerTabs",
    "squareTabs",
    "plaqueTabs",
    "chartX",
    "chartStar",
    "chartPlus",
];

/// Presets whose ECMA-376 definitions draw the same geometry at their default adjust values.
const SPEC_TWINS: [&[&str]; 5] = [
    &["rect", "flowChartProcess", "actionButtonBlank"],
    &["triangle", "flowChartExtract"],
    &["diamond", "flowChartDecision"],
    &["trapezoid", "nonIsoscelesTrapezoid"],
    &["ellipse", "flowChartConnector"],
];

fn points(cmds: &[PathCmd]) -> Vec<(f32, f32)> {
    cmds.iter()
        .flat_map(|&c| match c {
            MoveTo(x, y) | LineTo(x, y) => vec![(x, y)],
            QuadTo(a, b, x, y) => vec![(a, b), (x, y)],
            CubicTo(a, b, c, d, x, y) => vec![(a, b), (c, d), (x, y)],
            Close => vec![],
        })
        .collect()
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

fn near_pt(a: (f32, f32), b: (f32, f32)) -> bool {
    near(a.0, b.0) && near(a.1, b.1)
}

fn adj(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

fn bbox(pts: &[(f32, f32)]) -> [f32; 4] {
    let (mut l, mut t, mut r, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for &(x, y) in pts {
        (l, t, r, b) = (l.min(x), t.min(y), r.max(x), b.max(y));
    }
    [l, t, r, b]
}

fn cubic_at(p0: (f32, f32), c: [f32; 6], t: f32) -> (f32, f32) {
    let u = 1. - t;
    let k = [u * u * u, 3. * u * u * t, 3. * u * t * t, t * t * t];
    (
        k[0] * p0.0 + k[1] * c[0] + k[2] * c[2] + k[3] * c[4],
        k[0] * p0.1 + k[1] * c[1] + k[2] * c[3] + k[3] * c[5],
    )
}

/// Even-odd point in polygon for MoveTo/LineTo outlines.
fn contains(poly: &[(f32, f32)], (x, y): (f32, f32)) -> bool {
    let mut inside = false;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
        if (a.1 > y) != (b.1 > y) && x < a.0 + (y - a.1) * (b.0 - a.0) / (b.1 - a.1) {
            inside = !inside;
        }
    }
    inside
}

#[test]
fn every_st_shape_type_draws_finite_paths_and_a_text_rect_inside_the_shape() {
    for (w, h) in [
        (120., 70.),
        (70., 120.),
        (300., 40.),
        (40., 300.),
        (100., 100.),
    ] {
        for name in ALL {
            let g = preset_geom_path(name, &[], w, h);
            assert!(!g.paths.is_empty(), "{name}");
            for p in &g.paths {
                assert!(
                    matches!(p.cmds.first(), Some(MoveTo(..))),
                    "{name}: {:?}",
                    p.cmds
                );
                assert!(
                    points(&p.cmds)
                        .iter()
                        .all(|(x, y)| x.is_finite() && y.is_finite()),
                    "{name} {w}x{h}"
                );
            }
            assert!(to_tiny_skia_path(&g.outline()).is_some(), "{name}");
            let [x, y, tw, th] = g
                .text_rect
                .unwrap_or_else(|| panic!("{name} has no text rect"));
            assert!(tw > 0. && th > 0., "{name} {w}x{h}: {:?}", g.text_rect);
            assert!(
                x >= -1e-3 && y >= -1e-3 && x + tw <= w + 1e-3 && y + th <= h + 1e-3,
                "{name} {w}x{h}: {:?}",
                g.text_rect
            );
        }
    }
    // Zero-height connectors and empty frames stay finite.
    for (w, h) in [(0., 50.), (50., 0.), (0., 0.)] {
        for name in ALL {
            let g = preset_geom_path(name, &[], w, h);
            assert!(
                points(&g.outline())
                    .iter()
                    .all(|(x, y)| x.is_finite() && y.is_finite()),
                "{name} {w}x{h}"
            );
        }
    }
}

#[test]
fn presets_are_distinct_apart_from_spec_identical_definitions() {
    let geoms: Vec<_> = ALL
        .iter()
        .map(|n| preset_geom_path(n, &[], 120., 70.))
        .collect();
    let mut groups: Vec<Vec<&str>> = vec![];
    for (i, g) in geoms.iter().enumerate() {
        if geoms[..i].contains(g) {
            continue;
        }
        let same: Vec<_> = (i..ALL.len())
            .filter(|&j| geoms[j] == *g)
            .map(|j| ALL[j])
            .collect();
        if same.len() > 1 {
            groups.push(same);
        }
    }
    let mut expected: Vec<Vec<&str>> = SPEC_TWINS.iter().map(|g| g.to_vec()).collect();
    for list in [&mut groups, &mut expected] {
        list.iter_mut().for_each(|g| g.sort_unstable());
        list.sort();
    }
    assert_eq!(groups, expected);
    // The twins part as soon as their adjust values differ.
    let skewed = adj(&[("adj1", "val 10000"), ("adj2", "val 40000")]);
    assert_ne!(
        preset_geom_path("trapezoid", &[], 120., 70.),
        preset_geom_path("nonIsoscelesTrapezoid", &skewed, 120., 70.)
    );
    let left = adj(&[("adj", "val 0")]);
    assert_ne!(
        preset_geom_path("triangle", &left, 120., 70.),
        preset_geom_path("flowChartExtract", &[], 120., 70.)
    );
}

#[test]
fn only_rectangular_definitions_draw_a_rectangle() {
    let plain = GeomResult::single(vec![
        MoveTo(0., 0.),
        LineTo(120., 0.),
        LineTo(120., 70.),
        LineTo(0., 70.),
        Close,
    ]);
    assert_eq!(preset_geom_path("notAShape", &[], 120., 70.), plain);
    for name in ALL {
        let g = preset_geom_path(name, &[], 120., 70.);
        let rectangular = SPEC_TWINS[0].contains(&name);
        assert_eq!(g.outline() == plain.outline(), rectangular, "{name}");
    }
}

#[test]
fn line_inv_is_the_rising_diagonal() {
    let line = preset_geom_path("line", &[], 120., 70.);
    let inv = preset_geom_path("lineInv", &[], 120., 70.);
    assert_eq!(line.outline(), [MoveTo(0., 0.), LineTo(120., 70.)]);
    assert_eq!(inv.outline(), [MoveTo(0., 70.), LineTo(120., 0.)]);
    assert_eq!(inv.text_rect, Some([0., 0., 120., 70.]));
}

#[test]
fn three_d_and_button_presets_paint_shaded_faces() {
    let shaded = |m: PathFillMode| {
        matches!(
            m,
            PathFillMode::Lighten
                | PathFillMode::LightenLess
                | PathFillMode::Darken
                | PathFillMode::DarkenLess
        )
    };
    let names = ALL
        .iter()
        .filter(|n| n.starts_with("actionButton") && **n != "actionButtonBlank");
    let names: Vec<_> = ["cube", "can", "bevel", "ribbon", "ribbon2", "ellipseRibbon"]
        .into_iter()
        .chain(names.copied())
        .collect();
    assert_eq!(names.len(), 17);
    for name in names {
        let g = preset_geom_path(name, &[], 120., 70.);
        assert!(g.paths.len() >= 2, "{name}");
        assert!(g.paths.iter().any(|p| shaded(p.fill_mode)), "{name}");
        // Faces fill without an outline; one unfilled path strokes the edges.
        assert!(
            g.paths
                .iter()
                .any(|p| p.fill_mode == PathFillMode::None && p.stroke),
            "{name}"
        );
        assert!(
            g.paths
                .iter()
                .filter(|p| shaded(p.fill_mode))
                .all(|p| !p.stroke),
            "{name}"
        );
    }
    let cube = preset_geom_path("cube", &[], 120., 70.);
    assert_eq!(
        cube.paths.iter().map(|p| p.fill_mode).collect::<Vec<_>>(),
        [
            PathFillMode::Norm,
            PathFillMode::DarkenLess,
            PathFillMode::LightenLess,
            PathFillMode::None
        ]
    );
}

#[test]
fn text_rects_are_inscribed_in_pointed_shapes() {
    let (w, h) = (120., 70.);
    let cases = [
        "triangle",
        "diamond",
        "star5",
        "rightArrow",
        "leftArrow",
        "upArrow",
        "downArrow",
    ];
    for name in cases {
        let g = preset_geom_path(name, &[], w, h);
        let poly = points(&g.outline());
        let [x, y, tw, th] = g.text_rect.unwrap();
        assert!(tw * th < w * h * 0.8, "{name}: {:?}", g.text_rect);
        let e = 0.01;
        for corner in [
            (x + e, y + e),
            (x + tw - e, y + e),
            (x + tw - e, y + th - e),
            (x + e, y + th - e),
        ] {
            assert!(
                contains(&poly, corner),
                "{name}: {corner:?} outside {poly:?}"
            );
        }
    }
    assert_eq!(
        preset_geom_path("triangle", &[], w, h).text_rect,
        Some([30., 35., 60., 35.])
    );
    assert_eq!(
        preset_geom_path("diamond", &[], w, h).text_rect,
        Some([30., 17.5, 60., 35.])
    );
}

#[test]
fn adjust_values_replace_preset_defaults() {
    let tri = preset_geom_path("triangle", &adj(&[("adj", "val 0")]), 120., 70.);
    assert_eq!(
        tri.outline(),
        [MoveTo(0., 70.), LineTo(0., 0.), LineTo(120., 70.), Close]
    );
    // Out-of-range values pin to the preset's limits, and any formula is accepted.
    let stadium = preset_geom_path("roundRect", &adj(&[("adj", "val 90000")]), 120., 70.);
    assert_eq!(stadium.outline()[0], MoveTo(0., 35.));
    let half = preset_geom_path("roundRect", &adj(&[("adj", "*/ 100000 1 2")]), 120., 70.);
    assert_eq!(half.outline(), stadium.outline());
    // Unknown names do nothing.
    assert_eq!(
        preset_geom_path("roundRect", &adj(&[("nope", "val 1")]), 120., 70.),
        preset_geom_path("roundRect", &[], 120., 70.)
    );
    let arrow = preset_geom_path(
        "rightArrow",
        &adj(&[("adj1", "val 100000"), ("adj2", "val 0")]),
        120.,
        70.,
    );
    assert_eq!(bbox(&points(&arrow.outline())), [0., 0., 120., 70.]);
}

#[test]
fn round_rect_corners_are_circular_arcs() {
    let g = preset_geom_path("roundRect", &[], 120., 70.);
    let cmds = g.outline();
    let r = 70. * 16667. / 100000.;
    let mut cur = (0., 0.);
    let mut corners = 0;
    for &c in &cmds {
        if let CubicTo(a, b, c1, d, x, y) = c {
            // The arc's center is the corner pulled in by the radius on both axes.
            let center = (
                if x.max(cur.0) > 60. { 120. - r } else { r },
                if y.max(cur.1) > 35. { 70. - r } else { r },
            );
            for t in [0.25, 0.5, 0.75] {
                let p = cubic_at(cur, [a, b, c1, d, x, y], t);
                let dist = (p.0 - center.0).hypot(p.1 - center.1);
                assert!((dist - r).abs() < r * 0.002, "{dist} vs {r}");
            }
            corners += 1;
        }
        if let Some(&p) = points(&[c]).last() {
            cur = p;
        }
    }
    assert_eq!(corners, 4);
}

#[test]
fn wedge_round_rect_callout_tail_points_to_any_quadrant() {
    let (w, h) = (120., 70.);
    for (dx, dy) in [
        (-20833, 62500),
        (70000, 0),
        (0, -80000),
        (-70000, 10000),
        (30000, 70000),
    ] {
        let a = adj(&[
            ("adj1", &format!("val {dx}")),
            ("adj2", &format!("val {dy}")),
        ]);
        let g = preset_geom_path("wedgeRoundRectCallout", &a, w, h);
        let tip = (
            w / 2. + w * dx as f32 / 100000.,
            h / 2. + h * dy as f32 / 100000.,
        );
        let pts = points(&g.outline());
        assert!(
            pts.iter().any(|&p| near_pt(p, tip)),
            "{tip:?} not in {pts:?}"
        );
        assert_eq!(
            g.outline()
                .iter()
                .filter(|c| matches!(c, CubicTo(..)))
                .count(),
            4
        );
        assert_eq!(bbox(&pts), bbox(&[(0., 0.), (w, h), tip]));
    }
}

#[test]
fn curved_connectors_are_smooth_cubic_chains() {
    for name in [
        "curvedConnector2",
        "curvedConnector3",
        "curvedConnector4",
        "curvedConnector5",
    ] {
        let cmds = preset_geom_path(name, &[], 120., 70.).outline();
        assert_eq!(cmds[0], MoveTo(0., 0.), "{name}");
        assert!(
            cmds[1..].iter().all(|c| matches!(c, CubicTo(..))),
            "{name}: {cmds:?}"
        );
        assert!(matches!(cmds.last(), Some(&CubicTo(.., x, y)) if near(x, 120.) && near(y, 70.)));
        for pair in cmds[1..].windows(2) {
            let (CubicTo(_, _, c, d, x, y), CubicTo(a, b, ..)) = (pair[0], pair[1]) else {
                unreachable!()
            };
            let (u, v) = ((x - c, y - d), (a - x, b - y));
            assert!(
                (u.0 * v.1 - u.1 * v.0).abs() < 1e-2,
                "{name}: kink at ({x}, {y})"
            );
            assert!(u.0 * v.0 + u.1 * v.1 >= 0., "{name}");
        }
    }
}

#[test]
fn guide_formulas_cover_the_17_operators() {
    let g = Guides::new(1000., 600.);
    for (fmla, want) in [
        ("*/ 10 3 2", 15.),
        ("+- 10 3 2", 11.),
        ("+/ 10 2 4", 3.),
        ("?: 1 5 7", 5.),
        ("?: 0 5 7", 7.),
        ("?: -1 5 7", 7.),
        ("abs -4", 4.),
        ("at2 1 1", 2_700_000.),
        ("at2 0 -1", -5_400_000.),
        ("cat2 10 3 4", 6.),
        ("cos 10 3600000", 5.),
        ("max 3 7", 7.),
        ("min 3 7", 3.),
        ("mod 2 3 6", 7.),
        ("pin 0 50 100", 50.),
        ("pin 0 -5 100", 0.),
        ("pin 0 150 100", 100.),
        ("sat2 10 3 4", 8.),
        ("sin 10 1800000", 5.),
        ("sqrt 16", 4.),
        ("tan 10 2700000", 10.),
        ("val 42", 42.),
        ("*/ 1 2 0", 0.),
        ("sqrt -1", 0.),
    ] {
        let v = g.eval(fmla);
        assert!((v - want).abs() < 1e-6, "{fmla}: {v} != {want}");
    }
}

#[test]
fn guide_builtins_and_chained_definitions() {
    let mut g = Guides::new(1000., 600.);
    for (name, want) in [
        ("w", 1000.),
        ("h", 600.),
        ("l", 0.),
        ("t", 0.),
        ("r", 1000.),
        ("b", 600.),
        ("hc", 500.),
        ("vc", 300.),
        ("ls", 1000.),
        ("ss", 600.),
        ("wd2", 500.),
        ("wd4", 250.),
        ("wd5", 200.),
        ("wd6", 1000. / 6.),
        ("wd8", 125.),
        ("wd10", 100.),
        ("wd32", 31.25),
        ("hd2", 300.),
        ("hd3", 200.),
        ("hd4", 150.),
        ("hd5", 120.),
        ("hd6", 100.),
        ("hd8", 75.),
        ("hd10", 60.),
        ("ssd2", 300.),
        ("ssd4", 150.),
        ("ssd6", 100.),
        ("ssd8", 75.),
        ("ssd16", 37.5),
        ("ssd32", 18.75),
        ("cd2", 10_800_000.),
        ("cd4", 5_400_000.),
        ("cd8", 2_700_000.),
        ("3cd4", 16_200_000.),
        ("3cd8", 8_100_000.),
        ("5cd8", 13_500_000.),
        ("7cd8", 18_900_000.),
        ("nothing", 0.),
    ] {
        assert!((g.value(name) - want).abs() < 1e-9, "{name}");
    }
    assert_eq!(g.define("a", "*/ w 1 4"), 250.);
    assert_eq!(g.define("b", "+- a hd2 0"), 550.);
    assert_eq!(g.value("b"), 550.);
    // A defined guide shadows the built-in of the same name.
    g.define("wd2", "val 7");
    assert_eq!(g.eval("+- wd2 0 0"), 7.);
}

fn guide(name: &str, fmla: &str) -> GeomGuide {
    GeomGuide {
        name: name.into(),
        fmla: fmla.into(),
    }
}

#[test]
fn custom_geometry_evaluates_guides_per_path() {
    const NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
    let geom = ShapeGeom::Custom {
        av_lst: vec![guide("adj", "val 25000")],
        gd_lst: vec![guide("x1", "*/ w adj 100000"), guide("r2", "*/ h 1 4")],
        text_rect: Some(CustomTextRect {
            l: "x1".into(),
            t: "r2".into(),
            r: "r".into(),
            b: "b".into(),
        }),
        paths: vec![
            CustomPath {
                xml_cmds: r#"<a:moveTo><a:pt x="x1" y="t"/></a:moveTo><a:lnTo><a:pt x="r" y="vc"/></a:lnTo><a:close/><a:arcTo wR="wd4" hR="r2" stAng="0" swAng="cd4"/>"#.into(),
                ..Default::default()
            },
            CustomPath {
                fill: Some("none".into()),
                xml_cmds: format!(
                    r#"<d:moveTo xmlns:d="{NS}"><d:pt x="0" y="0"/></d:moveTo><lnTo xmlns="{NS}"><pt x="wd2" y="b"/></lnTo>"#
                ),
                ..Default::default()
            },
            CustomPath {
                w: Some(200),
                h: Some(100),
                stroke: Some(false),
                xml_cmds: r#"<a:moveTo><a:pt x="0" y="0"/></a:moveTo><a:lnTo><a:pt x="hc" y="b"/></a:lnTo>"#.into(),
                ..Default::default()
            },
        ],
    };
    let g = shape_geom(Some(&geom), "rect", 100., 80.);
    let p = &g.paths[0].cmds;
    assert_eq!(p[..3], [MoveTo(25., 0.), LineTo(100., 40.), Close]);
    // The arc starts where the closed subpath began: center (0, 0), 25 by 20 radii.
    let Some(&CubicTo(.., x, y)) = p.last() else {
        panic!("{p:?}")
    };
    assert!(near_pt((x, y), (0., 20.)), "{p:?}");
    assert_eq!(
        (g.paths[0].fill_mode, g.paths[0].stroke),
        (PathFillMode::Norm, true)
    );
    assert_eq!(g.paths[1].cmds, [MoveTo(0., 0.), LineTo(50., 80.)]);
    assert_eq!(g.paths[1].fill_mode, PathFillMode::None);
    // A path with its own w and h counts guides in that space too.
    assert_eq!(g.paths[2].cmds, [MoveTo(0., 0.), LineTo(50., 80.)]);
    assert!(!g.paths[2].stroke);
    assert_eq!(g.text_rect, Some([25., 20., 75., 60.]));
}

#[test]
fn custom_arcs_use_visual_angles() {
    // A 45 degree start on a 2:1 ellipse is not the parametric 45 degrees.
    let path = CustomPath {
        xml_cmds: r#"<a:moveTo><a:pt x="0" y="0"/></a:moveTo><a:arcTo wR="254000" hR="127000" stAng="2700000" swAng="-2700000"/>"#.into(),
        ..Default::default()
    };
    let g = custom_geom_paths(&[path], None, 100., 100.);
    let Some(&CubicTo(.., x, y)) = g.paths[0].cmds.last() else {
        panic!()
    };
    // The start point sits at 45 degrees from the center, so the center is (-k, -k).
    let k = 20. * 10. / (20f32.powi(2) + 10f32.powi(2)).sqrt();
    assert!(near_pt((x, y), (-k + 20., -k)), "({x}, {y})");
    assert_eq!(g.text_rect, None);
}

fn end(kind: &str, w: &str, len: &str) -> LineEndSpec {
    LineEndSpec {
        kind: kind.into(),
        width: Some(w.into()),
        length: Some(len.into()),
    }
}

#[test]
fn arrowhead_sizes_follow_sm_med_lg() {
    for (wn, kw) in [("sm", 2.), ("med", 3.), ("lg", 5.)] {
        for (ln, kl) in [("sm", 2.), ("med", 3.), ("lg", 5.)] {
            let head = arrowhead(&end("triangle", wn, ln), (100., 50.), (0., 50.), 2.);
            let [l, t, r, b] = bbox(&points(&head));
            assert!(near(r, 100.) && near(l, 100. - kl * 2.), "{wn}/{ln}");
            assert!(near(b - t, kw * 2.) && near((t + b) / 2., 50.), "{wn}/{ln}");
        }
    }
}

#[test]
fn diamond_and_oval_heads_center_on_the_end_point() {
    for kind in ["diamond", "oval"] {
        for (tip, toward) in [
            ((100., 50.), (0., 50.)),
            ((10., 10.), (10., 90.)),
            ((5., 5.), (45., 35.)),
        ] {
            let head = arrowhead(&end(kind, "med", "lg"), tip, toward, 2.);
            let ends: Vec<_> = head
                .iter()
                .filter_map(|&c| points(&[c]).last().copied())
                .collect();
            let [l, t, r, b] = bbox(&ends);
            assert!(
                near_pt(((l + r) / 2., (t + b) / 2.), tip),
                "{kind} {tip:?}: {ends:?}"
            );
        }
        // An lg-long, med-wide head on a 2 pt line spans 10 by 6 around the tip.
        let head = arrowhead(&end(kind, "med", "lg"), (100., 50.), (0., 50.), 2.);
        let ends: Vec<_> = head
            .iter()
            .filter_map(|&c| points(&[c]).last().copied())
            .collect();
        let [l, t, r, b] = bbox(&ends);
        assert!(
            near(l, 95.) && near(r, 105.) && near(t, 47.) && near(b, 53.),
            "{kind}: {ends:?}"
        );
    }
    // Pointed heads keep their tip on the end point.
    for kind in ["triangle", "stealth", "arrow"] {
        let head = arrowhead(&end(kind, "med", "med"), (100., 50.), (0., 50.), 2.);
        assert!(points(&head).contains(&(100., 50.)), "{kind}");
    }
}

fn line_with(head: Option<LineEndSpec>, tail: Option<LineEndSpec>) -> LineSpec {
    LineSpec {
        head,
        tail,
        ..Default::default()
    }
}

#[test]
fn strokes_stop_short_of_pointed_heads() {
    let path = [MoveTo(0., 0.), LineTo(100., 0.)];
    let tail = line_with(None, Some(end("triangle", "med", "med")));
    assert_eq!(
        shorten_line_ends(&path, &tail, 4.),
        [MoveTo(0., 0.), LineTo(96., 0.)]
    );
    let head = line_with(Some(end("stealth", "lg", "sm")), None);
    assert_eq!(
        shorten_line_ends(&path, &head, 4.),
        [MoveTo(1.6, 0.), LineTo(100., 0.)]
    );
    let open = line_with(
        Some(end("arrow", "sm", "lg")),
        Some(end("arrow", "med", "med")),
    );
    assert_eq!(
        shorten_line_ends(&path, &open, 2.),
        [MoveTo(5., 0.), LineTo(98., 0.)]
    );
    for kind in ["diamond", "oval", "none"] {
        let l = line_with(Some(end(kind, "med", "med")), Some(end(kind, "lg", "lg")));
        assert_eq!(shorten_line_ends(&path, &l, 4.), path, "{kind}");
    }
    // Where the stroke ends, the head is at least as wide as the stroke.
    for (wn, ln) in [("sm", "lg"), ("med", "med"), ("lg", "sm"), ("sm", "sm")] {
        let spec = end("triangle", wn, ln);
        let l = line_with(None, Some(spec.clone()));
        let Some(&LineTo(x, _)) = shorten_line_ends(&path, &l, 4.).last() else {
            panic!()
        };
        let poly = points(&arrowhead(&spec, (100., 0.), (0., 0.), 4.));
        assert!(
            contains(&poly, (x - 0.01, 1.99)) && contains(&poly, (x - 0.01, -1.99)),
            "{wn}/{ln}"
        );
    }
    // Curves pull back along their end tangents; the middle stays put.
    let curve = [
        MoveTo(0., 0.),
        LineTo(10., 0.),
        CubicTo(40., 0., 70., 40., 100., 40.),
    ];
    let both = line_with(
        Some(end("triangle", "med", "med")),
        Some(end("triangle", "med", "med")),
    );
    assert_eq!(
        shorten_line_ends(&curve, &both, 2.),
        [
            MoveTo(2., 0.),
            LineTo(10., 0.),
            CubicTo(40., 0., 70., 40., 98., 40.)
        ]
    );
}

#[test]
fn line_ends_fill_closed_heads_and_stroke_open_ones() {
    let path = [MoveTo(0., 0.), LineTo(100., 0.)];
    let l = line_with(
        Some(end("arrow", "med", "med")),
        Some(end("diamond", "med", "med")),
    );
    let ends = line_ends(&path, &l, 2.);
    assert_eq!(ends.len(), 2);
    assert!(ends[0].0 && !ends[1].0);
    let [l0, _, r0, _] = bbox(&points(&ends[1].1));
    assert!(near((l0 + r0) / 2., 100.));
}

#[test]
fn all_preset_dashes_and_custom_dashes_scale_with_width() {
    let dash = |name: &str| {
        let line = LineSpec {
            dash: Some(name.into()),
            ..Default::default()
        };
        stroke_style(&line, 2.).0
    };
    for (name, want) in [
        ("solid", None),
        ("dot", Some(vec![2., 6.])),
        ("dash", Some(vec![8., 6.])),
        ("lgDash", Some(vec![16., 6.])),
        ("dashDot", Some(vec![8., 6., 2., 6.])),
        ("lgDashDot", Some(vec![16., 6., 2., 6.])),
        ("lgDashDotDot", Some(vec![16., 6., 2., 6., 2., 6.])),
        ("sysDot", Some(vec![2., 2.])),
        ("sysDash", Some(vec![6., 2.])),
        ("sysDashDot", Some(vec![6., 2., 2., 2.])),
        ("sysDashDotDot", Some(vec![6., 2., 2., 2., 2., 2.])),
    ] {
        assert_eq!(dash(name), want, "{name}");
    }
    let custom = LineSpec {
        dash: Some("dot".into()),
        cust_dash: vec![(100_000, 300_000), (250_000, 50_000)],
        ..Default::default()
    };
    assert_eq!(stroke_style(&custom, 2.).0, Some(vec![2., 6., 5., 1.]));
}

#[test]
fn caps_and_joins_map_to_stroke_styles() {
    let style = |cap: Option<&str>, join: Option<LineJoin>| {
        let line = LineSpec {
            cap: cap.map(Into::into),
            join,
            ..Default::default()
        };
        let (_, c, j) = stroke_style(&line, 1.);
        (c, j)
    };
    assert!(matches!(
        style(Some("rnd"), Some(LineJoin::Round)),
        (StrokeCap::Round, StrokeJoin::Round)
    ));
    assert!(matches!(
        style(Some("sq"), Some(LineJoin::Bevel)),
        (StrokeCap::Square, StrokeJoin::Bevel)
    ));
    assert!(matches!(
        style(Some("flat"), Some(LineJoin::Miter(Some(800_000)))),
        (StrokeCap::Butt, StrokeJoin::Miter)
    ));
    assert!(matches!(
        style(None, None),
        (StrokeCap::Butt, StrokeJoin::Miter)
    ));
}

#[test]
fn compound_lines_split_the_width_into_bands() {
    let path = [MoveTo(0., 0.), LineTo(100., 0.)];
    let strokes = |c: Option<LineCompound>| {
        let line = LineSpec {
            compound: c,
            ..Default::default()
        };
        compound_strokes(&path, &line, 6.)
            .into_iter()
            .map(|(p, w)| {
                let pts = points(&p);
                assert!(pts.iter().all(|&(_, y)| near(y, pts[0].1)));
                assert!(near(pts[0].0, 0.) && near(pts[pts.len() - 1].0, 100.));
                (pts[0].1, w)
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(strokes(None), [(0., 6.)]);
    assert_eq!(strokes(Some(LineCompound::Single)), [(0., 6.)]);
    // Bands sit left of travel first; for a rightward line, left is up.
    for (c, want) in [
        (LineCompound::Double, vec![(-2., 2.), (2., 2.)]),
        (LineCompound::ThickThin, vec![(-1.5, 3.), (2.25, 1.5)]),
        (LineCompound::ThinThick, vec![(-2.25, 1.5), (1.5, 3.)]),
        (LineCompound::Triple, vec![(-2.5, 1.), (0., 2.), (2.5, 1.)]),
    ] {
        let got = strokes(Some(c));
        assert_eq!(got.len(), want.len(), "{c:?}");
        for (g, w) in got.iter().zip(&want) {
            assert!(near(g.0, w.0) && near(g.1, w.1), "{c:?}: {got:?}");
        }
        // The bands fill the line's width without overlapping.
        assert!(near(got[0].0 - got[0].1 / 2., -3.));
        assert!(near(got[got.len() - 1].0 + got[got.len() - 1].1 / 2., 3.));
        for pair in got.windows(2) {
            assert!(pair[0].0 + pair[0].1 / 2. < pair[1].0 - pair[1].1 / 2.);
        }
    }
}

#[test]
fn offsets_join_corners_as_miter_bevel_or_round() {
    let square = [
        MoveTo(0., 0.),
        LineTo(10., 0.),
        LineTo(10., 10.),
        LineTo(0., 10.),
        Close,
    ];
    let miter = offset_path(&square, 1., Some(LineJoin::Miter(None)));
    assert_eq!(
        points(&miter),
        [(-1., -1.), (11., -1.), (11., 11.), (-1., 11.)]
    );
    assert_eq!(miter.last(), Some(&Close));
    assert_eq!(offset_path(&square, 1., None), miter);
    // A limit below the 90 degree miter ratio (1.414) bevels.
    let limited = offset_path(&square, 1., Some(LineJoin::Miter(Some(100_000))));
    assert_eq!(points(&limited).len(), 8);
    let bevel = points(&offset_path(&square, 1., Some(LineJoin::Bevel)));
    assert_eq!(bevel[..2], [(-1., 0.), (0., -1.)]);
    assert_eq!(bevel.len(), 8);
    let round = points(&offset_path(&square, 1., Some(LineJoin::Round)));
    assert_eq!(round.len(), 36);
    let corners = [(0., 0.), (10., 0.), (10., 10.), (0., 10.)];
    for (i, p) in round.iter().enumerate() {
        let c = corners[i / 9];
        assert!(near((p.0 - c.0).hypot(p.1 - c.1), 1.), "{p:?}");
    }
    // Inner corners meet where the offset edges cross.
    let inner = offset_path(&square, -1., Some(LineJoin::Round));
    assert_eq!(points(&inner), [(1., 1.), (9., 1.), (9., 9.), (1., 9.)]);
    // Curves offset along their normals.
    let circle = preset_geom_path("ellipse", &[], 20., 20.).outline();
    let ring = points(&offset_path(&circle, 2., None));
    assert!(ring.len() > 32);
    for p in ring {
        assert!(((p.0 - 10.).hypot(p.1 - 10.) - 12.).abs() < 0.05, "{p:?}");
    }
}
