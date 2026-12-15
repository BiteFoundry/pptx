//! Local geometry in points, shared by scene producers and output backends.
use super::scene::{StrokeCap, StrokeJoin};
use bitefoundry_pptx::{
    xml_util::{parse, Element, NS_DML, NS_PML, NS_REL},
    CustomPath, CustomTextRect, LineEndSpec, LineJoin, LineSpec, ShapeGeom,
};
use std::f32::consts::{FRAC_PI_2, TAU};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathCmd {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo(f32, f32, f32, f32),
    CubicTo(f32, f32, f32, f32, f32, f32),
    Close,
}
use PathCmd::*;

/// How a geometry path fills: `a:path/@fill`. The shaded modes tint the shape fill.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PathFillMode {
    None,
    #[default]
    Norm,
    Lighten,
    LightenLess,
    Darken,
    DarkenLess,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StyledPath {
    pub cmds: Vec<PathCmd>,
    pub fill_mode: PathFillMode,
    pub stroke: bool,
}

/// A shape's geometry in local points: its paths and the rectangle its text lays out in.
#[derive(Clone, Debug, PartialEq)]
pub struct GeomResult {
    pub paths: Vec<StyledPath>,
    /// [x, y, width, height]; None uses the whole shape.
    pub text_rect: Option<[f32; 4]>,
}

impl GeomResult {
    pub fn single(cmds: Vec<PathCmd>) -> Self {
        Self {
            paths: vec![StyledPath {
                cmds,
                fill_mode: PathFillMode::Norm,
                stroke: true,
            }],
            text_rect: None,
        }
    }
    /// Every path, for clips and effects.
    pub fn outline(&self) -> Vec<PathCmd> {
        self.paths
            .iter()
            .flat_map(|p| p.cmds.iter().copied())
            .collect()
    }
}

/// The geometry a shape draws, with `default` when it has none.
pub fn shape_geom(geom: Option<&ShapeGeom>, default: &str, w: f32, h: f32) -> GeomResult {
    match geom {
        Some(ShapeGeom::Custom {
            paths, text_rect, ..
        }) => custom_geom_paths(paths, text_rect.as_ref(), w, h),
        Some(ShapeGeom::Preset { name, av_lst }) => preset_geom_path(name, av_lst, w, h),
        None => preset_geom_path(default, &[], w, h),
    }
}

pub fn to_tiny_skia_path(path: &[PathCmd]) -> Option<tiny_skia::Path> {
    let mut b = tiny_skia::PathBuilder::new();
    for &cmd in path {
        match cmd {
            MoveTo(x, y) => b.move_to(x, y),
            LineTo(x, y) => b.line_to(x, y),
            QuadTo(a, b1, x, y) => b.quad_to(a, b1, x, y),
            CubicTo(a, b1, c, d, x, y) => b.cubic_to(a, b1, c, d, x, y),
            Close => b.close(),
        }
    }
    b.finish()
}

pub(super) fn polygon(points: &[(f32, f32)]) -> Vec<PathCmd> {
    let mut path = vec![MoveTo(points[0].0, points[0].1)];
    path.extend(points[1..].iter().map(|&(x, y)| LineTo(x, y)));
    path.push(Close);
    path
}

pub(super) fn rect([x, y, w, h]: [f32; 4]) -> Vec<PathCmd> {
    polygon(&[(x, y), (x + w, y), (x + w, y + h), (x, y + h)])
}

/// Append elliptical arc segments, splitting at most every quarter turn.
pub(super) fn arc(
    path: &mut Vec<PathCmd>,
    (cx, cy): (f32, f32),
    (rx, ry): (f32, f32),
    start: f32,
    sweep: f32,
) {
    if sweep == 0.
        || ![cx, cy, rx, ry, start, sweep]
            .into_iter()
            .all(f32::is_finite)
    {
        return;
    }
    let n = (sweep.abs() / FRAC_PI_2).ceil() as usize;
    let step = sweep / n as f32;
    let k = 4. / 3. * (step / 4.).tan();
    for i in 0..n {
        let t = start + step * i as f32;
        let (s, c) = t.sin_cos();
        let (v, u) = (t + step).sin_cos();
        path.push(CubicTo(
            cx + rx * (c - k * s),
            cy + ry * (s + k * c),
            cx + rx * (u + k * v),
            cy + ry * (v - k * u),
            cx + rx * u,
            cy + ry * v,
        ));
    }
}

pub(super) fn ellipse(cx: f32, cy: f32, rx: f32, ry: f32) -> Vec<PathCmd> {
    let mut p = vec![MoveTo(cx + rx, cy)];
    arc(&mut p, (cx, cy), (rx, ry), 0., TAU);
    p.push(Close);
    p
}

pub fn preset_geom_path(name: &str, av_lst: &[(String, String)], w: f32, h: f32) -> GeomResult {
    super::presets_187::preset_shape_geom(name, w, h, av_lst)
        .unwrap_or_else(|| GeomResult::single(builtin_preset(name, av_lst, w, h)))
}

fn builtin_preset(name: &str, av_lst: &[(String, String)], w: f32, h: f32) -> Vec<PathCmd> {
    let adj = |key: &str, default: f32| {
        av_lst
            .iter()
            .find(|(k, _)| k == key)
            .and_then(|(_, v)| v.split_whitespace().last()?.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .map_or(default, |v| v / 100_000.)
    };
    let (x, y) = (w / 2., h / 2.);
    let short = w.min(h);
    let d = (short * adj("adj", 0.25)).clamp(0., x.max(0.));
    match name {
        "roundRect" | "wedgeRectCallout" | "wedgeRoundRectCallout" => {
            let r = if name == "wedgeRectCallout" {
                0.
            } else {
                short * adj("adj", 1. / 6.).clamp(0., 0.5)
            };
            let mut path = vec![
                MoveTo(r, 0.),
                LineTo(w - r, 0.),
                QuadTo(w, 0., w, r),
                LineTo(w, h - r),
                QuadTo(w, h, w - r, h),
            ];
            if name != "roundRect" {
                path.extend([
                    LineTo(x, h),
                    LineTo(x + w * adj("adj1", -1. / 6.), y + h * adj("adj2", 0.625)),
                    LineTo(w / 4., h),
                ]);
            }
            path.extend([
                LineTo(r, h),
                QuadTo(0., h, 0., h - r),
                LineTo(0., r),
                QuadTo(0., 0., r, 0.),
                Close,
            ]);
            path
        }
        "ellipse" => ellipse(x, y, x, y),
        "triangle" => polygon(&[(w * adj("adj", 0.5), 0.), (w, h), (0., h)]),
        "rtTriangle" => polygon(&[(0., 0.), (w, h), (0., h)]),
        "diamond" => polygon(&[(x, 0.), (w, y), (x, h), (0., y)]),
        "parallelogram" => polygon(&[(d, 0.), (w, 0.), (w - d, h), (0., h)]),
        "trapezoid" => polygon(&[(d, 0.), (w - d, 0.), (w, h), (0., h)]),
        "pentagon" => polygon(&[
            (x, 0.),
            (w, 0.382 * h),
            (0.809 * w, h),
            (0.191 * w, h),
            (0., 0.382 * h),
        ]),
        "hexagon" => polygon(&[(d, 0.), (w - d, 0.), (w, y), (w - d, h), (d, h), (0., y)]),
        "octagon" => polygon(&[
            (d, 0.),
            (w - d, 0.),
            (w, d),
            (w, h - d),
            (w - d, h),
            (d, h),
            (0., h - d),
            (0., d),
        ]),
        "chevron" => polygon(&[(0., 0.), (w - d, 0.), (w, y), (w - d, h), (0., h), (d, y)]),
        "homePlate" => polygon(&[(0., 0.), (w - d, 0.), (w, y), (w - d, h), (0., h)]),
        "plus" => polygon(&[
            (d, 0.),
            (w - d, 0.),
            (w - d, d),
            (w, d),
            (w, h - d),
            (w - d, h - d),
            (w - d, h),
            (d, h),
            (d, h - d),
            (0., h - d),
            (0., d),
            (d, d),
        ]),
        "star5" => polygon(
            &(0..10)
                .map(|i| {
                    let r = if i % 2 == 0 {
                        1.
                    } else {
                        2. * adj("adj", 0.191)
                    };
                    let (s, c) = (TAU * i as f32 / 10.).sin_cos();
                    (x + x * s * r / 0.951057, h * (1. - c * r) / 1.809017)
                })
                .collect::<Vec<_>>(),
        ),
        "rightArrow" | "leftArrow" | "upArrow" | "downArrow" | "leftRightArrow" | "upDownArrow" => {
            let vertical = matches!(name, "upArrow" | "downArrow" | "upDownArrow");
            let double = matches!(name, "leftRightArrow" | "upDownArrow");
            let (len, width) = if vertical { (h, w) } else { (w, h) };
            let tip = (short * adj("adj2", 0.5)).min(if double { len / 2. } else { len });
            let inset = width * (1. - adj("adj1", 0.5)) / 2.;
            let a = if double { tip } else { 0. };
            let mut points = vec![
                (a, inset),
                (len - tip, inset),
                (len - tip, 0.),
                (len, width / 2.),
                (len - tip, width),
                (len - tip, width - inset),
                (a, width - inset),
            ];
            if double {
                points.extend([(a, width), (0., width / 2.), (a, 0.)]);
            }
            for (u, v) in &mut points {
                if matches!(name, "leftArrow" | "upArrow") {
                    *u = len - *u;
                }
                if vertical {
                    std::mem::swap(u, v);
                }
            }
            polygon(&points)
        }
        "line" | "straightConnector1" => vec![MoveTo(0., 0.), LineTo(w, h)],
        "bentConnector2" | "bentConnector3" | "bentConnector4" | "bentConnector5"
        | "curvedConnector2" | "curvedConnector3" | "curvedConnector4" | "curvedConnector5" => {
            let a = w * adj("adj1", 0.5);
            let b = h * adj("adj2", 0.5);
            let c = w * adj("adj3", 0.75);
            let mut pts = vec![(0., 0.)];
            match name.as_bytes().last() {
                Some(b'2') => pts.push((w, 0.)),
                Some(b'3') => pts.extend([(a, 0.), (a, h)]),
                Some(b'4') => pts.extend([(a, 0.), (a, b), (w, b)]),
                _ => pts.extend([(a, 0.), (a, b), (c, b), (c, h)]),
            }
            pts.push((w, h));
            let mut path = vec![MoveTo(0., 0.)];
            if name.starts_with("curved") {
                for (i, pair) in pts[1..].windows(2).enumerate() {
                    let [(u, v), (m, n)] = pair else {
                        unreachable!()
                    };
                    let (tx, ty) = if i + 3 == pts.len() {
                        (w, h)
                    } else {
                        ((u + m) / 2., (v + n) / 2.)
                    };
                    path.push(QuadTo(*u, *v, tx, ty));
                }
            } else {
                path.extend(pts[1..].iter().map(|&(u, v)| LineTo(u, v)));
            }
            path
        }
        _ => rect([0., 0., w, h]),
    }
}

pub fn arrowhead(
    spec: &LineEndSpec,
    tip: (f32, f32),
    toward: (f32, f32),
    width: f32,
) -> Vec<PathCmd> {
    let scale = |v: Option<&str>| {
        width
            * match v {
                Some("sm") => 2.,
                Some("lg") => 5.,
                _ => 3.,
            }
    };
    let (l, r) = (
        scale(spec.length.as_deref()),
        scale(spec.width.as_deref()) / 2.,
    );
    let (s, c) = (toward.1 - tip.1).atan2(toward.0 - tip.0).sin_cos();
    let point = |u: f32, v: f32| (tip.0 + c * u - s * v, tip.1 + s * u + c * v);
    let (a, b) = (point(l, r), point(l, -r));
    match spec.kind.as_str() {
        "triangle" => polygon(&[tip, a, b]),
        "stealth" => polygon(&[tip, a, point(l * 0.65, 0.), b]),
        "diamond" => polygon(&[tip, point(l / 2., r), point(l, 0.), point(l / 2., -r)]),
        "oval" => polygon(
            &(0..32)
                .map(|i| {
                    let (v, u) = (TAU * i as f32 / 32.).sin_cos();
                    point((1. + u) * l / 2., r * v)
                })
                .collect::<Vec<_>>(),
        ),
        "arrow" => vec![MoveTo(a.0, a.1), LineTo(tip.0, tip.1), LineTo(b.0, b.1)],
        _ => vec![],
    }
}

pub(super) fn fragment(xml: &str) -> Option<Element> {
    parse(&format!(
        r#"<root xmlns:a="{NS_DML}" xmlns:p="{NS_PML}" xmlns:r="{NS_REL}">{xml}</root>"#
    ))
    .ok()
}

/// `a:custGeom` paths. Each path keeps its own fill mode and stroke flag.
pub fn custom_geom_paths(
    paths: &[CustomPath],
    text_rect: Option<&CustomTextRect>,
    w: f32,
    h: f32,
) -> GeomResult {
    let mut out = vec![];
    for path in paths {
        let Some(root) = fragment(&path.xml_cmds) else {
            continue;
        };
        let scale = |v: Option<i64>, size: f32| {
            v.filter(|v| *v > 0)
                .map_or(1. / 12700., |v| size / v as f32)
        };
        let (sx, sy) = (scale(path.w, w), scale(path.h, h));
        let mut cmds = vec![];
        let mut cur = (0., 0.);
        for cmd in &root.children {
            let pts: Vec<_> = cmd
                .children
                .iter()
                .filter_map(|p| Some((p.num::<f32>("x")? * sx, p.num::<f32>("y")? * sy)))
                .filter(|(x, y)| x.is_finite() && y.is_finite())
                .collect();
            match (cmd.name.as_str(), pts.as_slice()) {
                ("moveTo", &[(x, y)]) => cmds.push(MoveTo(x, y)),
                ("lnTo", &[(x, y)]) => cmds.push(LineTo(x, y)),
                ("quadBezTo", &[(a, b), (x, y)]) => cmds.push(QuadTo(a, b, x, y)),
                ("cubicBezTo", &[(a, b), (c, d), (x, y)]) => cmds.push(CubicTo(a, b, c, d, x, y)),
                ("arcTo", _) => {
                    let val = |key| {
                        cmd.num::<f32>(key)
                            .filter(|v| v.is_finite())
                            .unwrap_or_default()
                    };
                    let (rx, ry) = (val("wR") * sx, val("hR") * sy);
                    let t = (val("stAng") / 60000.).to_radians();
                    let sweep = (val("swAng") / 60000.).to_radians().clamp(-TAU, TAU);
                    let center = (cur.0 - rx * t.cos(), cur.1 - ry * t.sin());
                    arc(&mut cmds, center, (rx, ry), t, sweep);
                    cur = (
                        center.0 + rx * (t + sweep).cos(),
                        center.1 + ry * (t + sweep).sin(),
                    );
                }
                ("close", _) => cmds.push(Close),
                _ => continue,
            }
            if let Some(&pt) = pts.last() {
                cur = pt;
            }
        }
        out.push(StyledPath {
            cmds,
            fill_mode: match path.fill.as_deref() {
                Some("none") => PathFillMode::None,
                Some("lighten") => PathFillMode::Lighten,
                Some("lightenLess") => PathFillMode::LightenLess,
                Some("darken") => PathFillMode::Darken,
                Some("darkenLess") => PathFillMode::DarkenLess,
                _ => PathFillMode::Norm,
            },
            stroke: path.stroke.unwrap_or(true),
        });
    }
    // Shape coordinates are EMU; the edge guides name the shape's own bounds.
    let coord = |v: &str, size: f32| match v {
        "l" | "t" => Some(0.),
        "r" | "b" | "w" | "h" => Some(size),
        "hc" | "vc" => Some(size / 2.),
        _ => v.parse::<f32>().ok().map(|v| v / 12700.),
    };
    let text_rect = text_rect.and_then(|r| {
        let (l, t) = (coord(&r.l, w)?, coord(&r.t, h)?);
        Some([l, t, coord(&r.r, w)? - l, coord(&r.b, h)? - t])
    });
    GeomResult {
        paths: out,
        text_rect,
    }
}

/// Dash, cap and join for a line of `width_pt`.
pub fn stroke_style(line: &LineSpec, width_pt: f32) -> (Option<Vec<f32>>, StrokeCap, StrokeJoin) {
    let cap = match line.cap.as_deref() {
        Some("rnd") => StrokeCap::Round,
        Some("sq") => StrokeCap::Square,
        _ => StrokeCap::Butt,
    };
    let dash = if line.cust_dash.is_empty() {
        match line.dash.as_deref() {
            Some("dot" | "sysDot") => Some(vec![1., 2.]),
            Some("dash" | "sysDash") => Some(vec![4., 3.]),
            Some("lgDash") => Some(vec![8., 3.]),
            Some("dashDot" | "lgDashDot" | "sysDashDot") => Some(vec![4., 2., 1., 2.]),
            _ => None,
        }
    } else {
        Some(
            line.cust_dash
                .iter()
                .flat_map(|&(d, s)| [d as f32 / 100000., s as f32 / 100000.])
                .collect(),
        )
    }
    .map(|v| v.into_iter().map(|x| x * width_pt).collect());
    let join = match line.join {
        Some(LineJoin::Round) => StrokeJoin::Round,
        Some(LineJoin::Bevel) => StrokeJoin::Bevel,
        _ => StrokeJoin::Miter,
    };
    (dash, cap, join)
}

/// The line's arrowheads: open ends stroke, the others fill.
pub fn line_ends(path: &[PathCmd], line: &LineSpec, width_pt: f32) -> Vec<(bool, Vec<PathCmd>)> {
    let mut ends = vec![];
    if line.head.is_none() && line.tail.is_none() {
        return ends;
    }
    let mut points = vec![];
    for &cmd in path {
        match cmd {
            MoveTo(x, y) | LineTo(x, y) => points.push((x, y)),
            QuadTo(a, b, x, y) => points.extend([(a, b), (x, y)]),
            CubicTo(a, b, c, d, x, y) => points.extend([(a, b), (c, d), (x, y)]),
            Close => {}
        }
    }
    points.dedup();
    let n = points.len();
    if n >= 2 {
        for (end, i, j) in [(&line.head, 0, 1), (&line.tail, n - 1, n - 2)] {
            if let Some(spec) = end {
                ends.push((
                    spec.kind == "arrow",
                    arrowhead(spec, points[i], points[j], width_pt),
                ));
            }
        }
    }
    ends
}
