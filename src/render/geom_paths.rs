//! Local geometry in points, shared by scene producers and output backends.
use super::scene::{StrokeCap, StrokeJoin};
use bitefoundry_pptx::{
    xml_util::{parse, Element, NS_DML, NS_PML, NS_REL},
    CustomPath, CustomTextRect, GeomGuide, LineCompound, LineEndSpec, LineJoin, LineSpec,
    ShapeGeom,
};
use std::{
    collections::HashMap,
    f32::consts::{FRAC_PI_2, PI, TAU},
};

/// Shape guides and unscaled path coordinates count in EMU.
const EMU_PER_PT: f64 = 12700.;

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
            av_lst,
            gd_lst,
            text_rect,
            paths,
        }) => custom_geom(av_lst, gd_lst, paths, text_rect.as_ref(), w, h),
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

/// A preset shape's geometry; a name outside ECMA-376 `ST_ShapeType` draws a rectangle.
pub fn preset_geom_path(name: &str, av_lst: &[(String, String)], w: f32, h: f32) -> GeomResult {
    super::presets_187::preset_shape_geom(name, w, h, av_lst)
        .unwrap_or_else(|| GeomResult::single(rect([0., 0., w, h])))
}

/// DrawingML shape guides: lengths in EMU, angles in 60000ths of a degree.
#[derive(Clone, Debug, Default)]
pub struct Guides<'a> {
    w: f64,
    h: f64,
    vals: HashMap<&'a str, f64>,
}

impl<'a> Guides<'a> {
    /// The built-in guides of a `w` by `h` box.
    pub fn new(w: f64, h: f64) -> Self {
        Self {
            w,
            h,
            vals: HashMap::new(),
        }
    }

    /// Evaluates `fmla` and keeps it as `name` for later formulas and coordinates.
    pub fn define(&mut self, name: &'a str, fmla: &str) -> f64 {
        let v = self.eval(fmla);
        self.vals.insert(name, v);
        v
    }

    /// A number, a defined guide or a built-in such as `w`, `hc`, `ssd8` or `3cd4`; 0 when unknown.
    pub fn value(&self, token: &str) -> f64 {
        // Only a number can start like one, so names skip the float parser.
        let numeric = token.starts_with(|c: char| c.is_ascii_digit() || "-+.".contains(c));
        let number = numeric.then(|| token.parse::<f64>().ok()).flatten();
        if let Some(v) = number.filter(|v| v.is_finite()) {
            return v;
        }
        if let Some(&v) = self.vals.get(token) {
            return v;
        }
        let (w, h) = (self.w, self.h);
        let ss = w.min(h);
        // `wd2`, `hd10`, `ssd32`, ...: the extent divided by the suffix.
        let part = |prefix: &str, of: f64| {
            let d: f64 = token.strip_prefix(prefix)?.parse().ok()?;
            (d != 0.).then(|| of / d)
        };
        match token {
            "l" | "t" => 0.,
            "w" | "r" => w,
            "h" | "b" => h,
            "hc" => w / 2.,
            "vc" => h / 2.,
            "ls" => w.max(h),
            "ss" => ss,
            "cd2" => 10_800_000.,
            "cd4" => 5_400_000.,
            "cd8" => 2_700_000.,
            "3cd4" => 16_200_000.,
            "3cd8" => 8_100_000.,
            "5cd8" => 13_500_000.,
            "7cd8" => 18_900_000.,
            _ => part("ssd", ss)
                .or_else(|| part("wd", w))
                .or_else(|| part("hd", h))
                .unwrap_or(0.),
        }
    }

    /// One guide formula such as `*/ w adj 100000`, with the 17 ECMA-376 operators.
    /// A result that is not finite (a division by zero) counts as 0.
    pub fn eval(&self, fmla: &str) -> f64 {
        let mut it = fmla.split_whitespace();
        let op = it.next().unwrap_or_default();
        let [x, y, z]: [f64; 3] = std::array::from_fn(|_| it.next().map_or(0., |t| self.value(t)));
        let rad = |a: f64| (a / 60_000.).to_radians();
        let v = match op {
            "*/" => x * y / z,
            "+-" => x + y - z,
            "+/" => (x + y) / z,
            "?:" => {
                if x > 0. {
                    y
                } else {
                    z
                }
            }
            "abs" => x.abs(),
            "at2" => y.atan2(x).to_degrees() * 60_000.,
            "cat2" => x * z.atan2(y).cos(),
            "cos" => x * rad(y).cos(),
            "max" => x.max(y),
            "min" => x.min(y),
            "mod" => (x * x + y * y + z * z).sqrt(),
            "pin" => {
                if y < x {
                    x
                } else if y > z {
                    z
                } else {
                    y
                }
            }
            "sat2" => x * z.atan2(y).sin(),
            "sin" => x * rad(y).sin(),
            "sqrt" => x.sqrt(),
            "tan" => x * rad(y).tan(),
            "val" => x,
            // A bare number or guide name.
            _ => self.value(op),
        };
        if v.is_finite() {
            v
        } else {
            0.
        }
    }
}

/// One path command; its arguments are guide names or numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum GeomCmd<'a> {
    MoveTo([&'a str; 2]),
    LnTo([&'a str; 2]),
    ArcTo([&'a str; 4]),
    QuadBezTo([&'a str; 4]),
    CubicBezTo([&'a str; 6]),
    Close,
}

/// An `a:path`: its own coordinate space (`w`, `h`), paint flags and commands.
#[derive(Clone, Debug)]
pub(super) struct GeomPath<'a> {
    pub w: Option<f64>,
    pub h: Option<f64>,
    pub fill_mode: PathFillMode,
    pub stroke: bool,
    pub cmds: Vec<GeomCmd<'a>>,
}

impl Default for GeomPath<'_> {
    fn default() -> Self {
        Self {
            w: None,
            h: None,
            fill_mode: PathFillMode::Norm,
            stroke: true,
            cmds: vec![],
        }
    }
}

/// A geometry definition: `a:avLst`, `a:gdLst`, `a:rect` and `a:pathLst`.
#[derive(Clone, Debug, Default)]
pub(super) struct GeomDef<'a> {
    pub av: Vec<(&'a str, &'a str)>,
    pub gd: Vec<(&'a str, &'a str)>,
    pub rect: Option<[&'a str; 4]>,
    pub paths: Vec<GeomPath<'a>>,
}

impl<'a> GeomDef<'a> {
    fn guides(&self, adj: &[(&str, &str)], w: f64, h: f64) -> Guides<'a> {
        let mut g = Guides::new(w, h);
        for &(name, fmla) in &self.av {
            let fmla = adj
                .iter()
                .find(|(k, _)| *k == name)
                .map_or(fmla, |&(_, v)| v);
            g.define(name, fmla);
        }
        for &(name, fmla) in &self.gd {
            g.define(name, fmla);
        }
        g
    }

    /// The paths and text rectangle in points of a `w` by `h` point shape; `adj`
    /// (name, formula) pairs replace `a:avLst` defaults.
    pub(super) fn eval(&self, adj: &[(&str, &str)], w: f32, h: f32) -> GeomResult {
        let (w, h) = (f64::from(w), f64::from(h));
        let (we, he) = (w * EMU_PER_PT, h * EMU_PER_PT);
        let shape = self.guides(adj, we, he);
        // A path with its own `w` and `h` counts in that space, guides included.
        let space = |own: Option<f64>, emu: f64, pt: f64| {
            own.filter(|v| *v > 0.)
                .map_or((emu, 1. / EMU_PER_PT), |v| (v, pt / v))
        };
        let paths = self
            .paths
            .iter()
            .map(|p| {
                let ((pw, sx), (ph, sy)) = (space(p.w, we, w), space(p.h, he, h));
                let local = (pw != we || ph != he).then(|| self.guides(adj, pw, ph));
                StyledPath {
                    cmds: trace(&p.cmds, local.as_ref().unwrap_or(&shape), sx, sy),
                    fill_mode: p.fill_mode,
                    stroke: p.stroke,
                }
            })
            .collect();
        let text_rect = self.rect.map(|edges| {
            let [l, t, r, b] = edges.map(|k| (shape.value(k) / EMU_PER_PT) as f32);
            [l.min(r), t.min(b), (r - l).abs(), (b - t).abs()]
        });
        GeomResult { paths, text_rect }
    }
}

/// Guide-addressed commands in points, path units scaled by (`sx`, `sy`).
fn trace(cmds: &[GeomCmd], g: &Guides, sx: f64, sy: f64) -> Vec<PathCmd> {
    let pt = |x: &str, y: &str| (g.value(x) * sx, g.value(y) * sy);
    let f = |v: f64| v as f32;
    let mut out = vec![];
    let (mut cur, mut start) = ((0., 0.), (0., 0.));
    for &cmd in cmds {
        match cmd {
            GeomCmd::MoveTo([x, y]) => {
                cur = pt(x, y);
                start = cur;
                out.push(MoveTo(f(cur.0), f(cur.1)));
            }
            GeomCmd::LnTo([x, y]) => {
                cur = pt(x, y);
                out.push(LineTo(f(cur.0), f(cur.1)));
            }
            GeomCmd::QuadBezTo([a, b, x, y]) => {
                let c = pt(a, b);
                cur = pt(x, y);
                out.push(QuadTo(f(c.0), f(c.1), f(cur.0), f(cur.1)));
            }
            GeomCmd::CubicBezTo([a, b, c, d, x, y]) => {
                let (p, q) = (pt(a, b), pt(c, d));
                cur = pt(x, y);
                out.push(CubicTo(f(p.0), f(p.1), f(q.0), f(q.1), f(cur.0), f(cur.1)));
            }
            GeomCmd::ArcTo([wr, hr, st, sw]) => {
                let (rx, ry) = (g.value(wr), g.value(hr));
                let st = (g.value(st) / 60_000.).to_radians();
                let sw = (g.value(sw) / 60_000.).to_radians();
                // The angles are visual; the arc runs on the parametric ones.
                let (t0, t1) = (ellipse_angle(st, rx, ry), ellipse_angle(st + sw, rx, ry));
                let (rx, ry) = (rx * sx, ry * sy);
                let c = (cur.0 - rx * t0.cos(), cur.1 - ry * t0.sin());
                arc(
                    &mut out,
                    (f(c.0), f(c.1)),
                    (f(rx), f(ry)),
                    f(t0),
                    f(t1 - t0),
                );
                cur = (c.0 + rx * t1.cos(), c.1 + ry * t1.sin());
            }
            GeomCmd::Close => {
                out.push(Close);
                cur = start;
            }
        }
    }
    out
}

/// The parametric angle of the point at visual angle `a` on an `rx` by `ry` ellipse.
fn ellipse_angle(a: f64, rx: f64, ry: f64) -> f64 {
    use std::f64::consts::{PI, TAU};
    let skew = (rx * a.sin()).atan2(ry * a.cos()) - a;
    a + (skew + PI).rem_euclid(TAU) - PI
}

pub(super) fn fill_mode(v: Option<&str>) -> PathFillMode {
    match v {
        Some("none") => PathFillMode::None,
        Some("lighten") => PathFillMode::Lighten,
        Some("lightenLess") => PathFillMode::LightenLess,
        Some("darken") => PathFillMode::Darken,
        Some("darkenLess") => PathFillMode::DarkenLess,
        _ => PathFillMode::Norm,
    }
}

pub(super) fn fragment(xml: &str) -> Option<Element> {
    parse(&format!(
        r#"<root xmlns:a="{NS_DML}" xmlns:p="{NS_PML}" xmlns:r="{NS_REL}">{xml}</root>"#
    ))
    .ok()
}

/// A path command element, matched by local name whatever its prefix.
fn xml_cmd(e: &Element) -> Option<GeomCmd<'_>> {
    let pts: Vec<[&str; 2]> = e
        .children
        .iter()
        .filter(|p| p.name == "pt")
        .filter_map(|p| Some([p.attr("x")?, p.attr("y")?]))
        .collect();
    let attr = |k| e.attr(k).unwrap_or("0");
    Some(match (e.name.as_str(), pts.as_slice()) {
        ("moveTo", &[p, ..]) => GeomCmd::MoveTo(p),
        ("lnTo", &[p, ..]) => GeomCmd::LnTo(p),
        ("quadBezTo", &[[a, b], [x, y], ..]) => GeomCmd::QuadBezTo([a, b, x, y]),
        ("cubicBezTo", &[[a, b], [c, d], [x, y], ..]) => GeomCmd::CubicBezTo([a, b, c, d, x, y]),
        ("arcTo", _) => GeomCmd::ArcTo([attr("wR"), attr("hR"), attr("stAng"), attr("swAng")]),
        ("close", _) => GeomCmd::Close,
        _ => return None,
    })
}

fn guide_pairs(list: &[GeomGuide]) -> Vec<(&str, &str)> {
    list.iter()
        .map(|g| (g.name.as_str(), g.fmla.as_str()))
        .collect()
}

/// `a:custGeom` paths without guides. Each path keeps its own fill mode and stroke flag.
pub fn custom_geom_paths(
    paths: &[CustomPath],
    text_rect: Option<&CustomTextRect>,
    w: f32,
    h: f32,
) -> GeomResult {
    custom_geom(&[], &[], paths, text_rect, w, h)
}

/// `a:custGeom`: `a:avLst` and `a:gdLst` name the coordinates of the paths and `a:rect`.
fn custom_geom(
    av_lst: &[GeomGuide],
    gd_lst: &[GeomGuide],
    paths: &[CustomPath],
    text_rect: Option<&CustomTextRect>,
    w: f32,
    h: f32,
) -> GeomResult {
    let roots: Vec<_> = paths.iter().map(|p| fragment(&p.xml_cmds)).collect();
    GeomDef {
        av: guide_pairs(av_lst),
        gd: guide_pairs(gd_lst),
        rect: text_rect.map(|r| [r.l.as_str(), r.t.as_str(), r.r.as_str(), r.b.as_str()]),
        paths: paths
            .iter()
            .zip(&roots)
            .map(|(p, root)| GeomPath {
                w: p.w.map(|v| v as f64),
                h: p.h.map(|v| v as f64),
                fill_mode: fill_mode(p.fill.as_deref()),
                stroke: p.stroke.unwrap_or(true),
                cmds: root
                    .iter()
                    .flat_map(|r| &r.children)
                    .filter_map(xml_cmd)
                    .collect(),
            })
            .collect(),
    }
    .eval(&[], w, h)
}

/// `a:prstDash` dash and gap lengths in line widths; `solid` has none.
fn preset_dash(name: &str) -> Option<&'static [f32]> {
    Some(match name {
        "dot" => &[1., 3.],
        "dash" => &[4., 3.],
        "lgDash" => &[8., 3.],
        "dashDot" => &[4., 3., 1., 3.],
        "lgDashDot" => &[8., 3., 1., 3.],
        "lgDashDotDot" => &[8., 3., 1., 3., 1., 3.],
        "sysDot" => &[1., 1.],
        "sysDash" => &[3., 1.],
        "sysDashDot" => &[3., 1., 1., 1.],
        "sysDashDotDot" => &[3., 1., 1., 1., 1., 1.],
        _ => return None,
    })
}

/// Dash, cap and join for a line of `width_pt`.
pub fn stroke_style(line: &LineSpec, width_pt: f32) -> (Option<Vec<f32>>, StrokeCap, StrokeJoin) {
    let cap = match line.cap.as_deref() {
        Some("rnd") => StrokeCap::Round,
        Some("sq") => StrokeCap::Square,
        _ => StrokeCap::Butt,
    };
    let dash = if line.cust_dash.is_empty() {
        line.dash
            .as_deref()
            .and_then(preset_dash)
            .map(<[f32]>::to_vec)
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

/// Arrowhead length and width in line widths: `sm`, `med` and `lg` are 2, 3 and 5.
fn head_size(spec: &LineEndSpec) -> (f32, f32) {
    let k = |v: Option<&str>| match v {
        Some("sm") => 2.,
        Some("lg") => 5.,
        _ => 3.,
    };
    (k(spec.length.as_deref()), k(spec.width.as_deref()))
}

/// The head at `tip`, its body toward `toward`; `diamond` and `oval` center on the tip.
pub fn arrowhead(
    spec: &LineEndSpec,
    tip: (f32, f32),
    toward: (f32, f32),
    width: f32,
) -> Vec<PathCmd> {
    let (kl, kw) = head_size(spec);
    let (l, r) = (kl * width, kw * width / 2.);
    let (s, c) = (toward.1 - tip.1).atan2(toward.0 - tip.0).sin_cos();
    let point = |u: f32, v: f32| (tip.0 + c * u - s * v, tip.1 + s * u + c * v);
    let (a, b) = (point(l, r), point(l, -r));
    match spec.kind.as_str() {
        "triangle" => polygon(&[tip, a, b]),
        "stealth" => polygon(&[tip, a, point(l * 0.65, 0.), b]),
        "diamond" => polygon(&[
            point(-l / 2., 0.),
            point(0., r),
            point(l / 2., 0.),
            point(0., -r),
        ]),
        "oval" => ellipse(0., 0., l / 2., r)
            .into_iter()
            .map(|cmd| map_points(cmd, point))
            .collect(),
        "arrow" => vec![MoveTo(a.0, a.1), LineTo(tip.0, tip.1), LineTo(b.0, b.1)],
        _ => vec![],
    }
}

fn map_points(cmd: PathCmd, f: impl Fn(f32, f32) -> (f32, f32)) -> PathCmd {
    match cmd {
        MoveTo(x, y) => {
            let (x, y) = f(x, y);
            MoveTo(x, y)
        }
        LineTo(x, y) => {
            let (x, y) = f(x, y);
            LineTo(x, y)
        }
        QuadTo(a, b, x, y) => {
            let ((a, b), (x, y)) = (f(a, b), f(x, y));
            QuadTo(a, b, x, y)
        }
        CubicTo(a, b, c, d, x, y) => {
            let ((a, b), (c, d), (x, y)) = (f(a, b), f(c, d), f(x, y));
            CubicTo(a, b, c, d, x, y)
        }
        Close => Close,
    }
}

/// How far a line stops short of a pointed head: where the head is as wide as the line.
fn end_inset(spec: &LineEndSpec, width: f32) -> f32 {
    let (kl, kw) = head_size(spec);
    match spec.kind.as_str() {
        "triangle" | "stealth" | "arrow" => kl * width / kw,
        _ => 0.,
    }
}

/// `p` moved `d` toward `q`, at most onto it.
fn pull(p: (f32, f32), q: (f32, f32), d: f32) -> (f32, f32) {
    let len = (q.0 - p.0).hypot(q.1 - p.1);
    if len == 0. {
        return p;
    }
    let k = d.min(len) / len;
    (p.0 + (q.0 - p.0) * k, p.1 + (q.1 - p.1) * k)
}

fn end_point(cmd: PathCmd) -> Option<(f32, f32)> {
    match cmd {
        MoveTo(x, y) | LineTo(x, y) | QuadTo(_, _, x, y) | CubicTo(_, _, _, _, x, y) => {
            Some((x, y))
        }
        Close => None,
    }
}

/// The line stopped short of its pointed heads, so a wide stroke ends inside them
/// instead of poking through the tip. Curves keep their end tangents.
pub fn shorten_line_ends(path: &[PathCmd], line: &LineSpec, width: f32) -> Vec<PathCmd> {
    let inset = |end: &Option<LineEndSpec>| end.as_ref().map_or(0., |s| end_inset(s, width));
    let (head, tail) = (inset(&line.head), inset(&line.tail));
    let mut out = path.to_vec();
    if let Some(i) = out.iter().position(|c| matches!(c, MoveTo(..))) {
        let next = match out.get(i + 1) {
            Some(&(LineTo(x, y) | QuadTo(x, y, ..) | CubicTo(x, y, ..))) => Some((x, y)),
            _ => None,
        };
        if let (MoveTo(x, y), Some(next)) = (out[i], next) {
            let (x, y) = pull((x, y), next, head);
            out[i] = MoveTo(x, y);
        }
    }
    let before = out.len().checked_sub(2).and_then(|i| end_point(out[i]));
    if let Some(last) = out.last_mut() {
        *last = match *last {
            LineTo(x, y) => before.map_or(*last, |q| {
                let (x, y) = pull((x, y), q, tail);
                LineTo(x, y)
            }),
            QuadTo(a, b, x, y) => {
                let (x, y) = pull((x, y), (a, b), tail);
                QuadTo(a, b, x, y)
            }
            CubicTo(a, b, c, d, x, y) => {
                let (x, y) = pull((x, y), (c, d), tail);
                CubicTo(a, b, c, d, x, y)
            }
            other => other,
        };
    }
    out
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

/// A compound line's bands as (offset, width) in line widths, offsets to the left of
/// travel: `dbl` is 1:1:1, `thickThin` and `thinThick` 2:1:1, `tri` 1:1:2:1:1.
fn compound_bands(compound: Option<LineCompound>) -> &'static [(f32, f32)] {
    match compound {
        Some(LineCompound::Double) => &[(1. / 3., 1. / 3.), (-1. / 3., 1. / 3.)],
        Some(LineCompound::ThickThin) => &[(0.25, 0.5), (-0.375, 0.25)],
        Some(LineCompound::ThinThick) => &[(0.375, 0.25), (-0.25, 0.5)],
        Some(LineCompound::Triple) => &[(5. / 12., 1. / 6.), (0., 1. / 3.), (-5. / 12., 1. / 6.)],
        Some(LineCompound::Single) | None => &[(0., 1.)],
    }
}

/// The strokes a compound line draws: each band's center line and width.
pub fn compound_strokes(path: &[PathCmd], line: &LineSpec, width: f32) -> Vec<(Vec<PathCmd>, f32)> {
    compound_bands(line.compound)
        .iter()
        .map(|&(off, k)| {
            let p = if off == 0. {
                path.to_vec()
            } else {
                offset_path(path, off * width, line.join)
            };
            (p, k * width)
        })
        .collect()
}

/// `path` moved `d` to the left of travel, curves as lines, outer corners
/// joined as `join` (a miter past its limit bevels).
pub fn offset_path(path: &[PathCmd], d: f32, join: Option<LineJoin>) -> Vec<PathCmd> {
    let mut out = vec![];
    for (pts, closed) in flatten(path) {
        let pts = offset_points(&pts, closed, d, join);
        let Some(&(x, y)) = pts.first() else {
            continue;
        };
        out.push(MoveTo(x, y));
        out.extend(pts[1..].iter().map(|&(x, y)| LineTo(x, y)));
        if closed {
            out.push(Close);
        }
    }
    out
}

/// Each subpath as points, curves split into 16 lines, and whether it closes.
fn flatten(path: &[PathCmd]) -> Vec<(Vec<(f32, f32)>, bool)> {
    let mut subs: Vec<(Vec<(f32, f32)>, bool)> = vec![];
    let mut cur = (0., 0.);
    for &cmd in path {
        match cmd {
            MoveTo(x, y) => {
                cur = (x, y);
                subs.push((vec![cur], false));
                continue;
            }
            Close => {
                if let Some(s) = subs.last_mut() {
                    s.1 = true;
                    cur = s.0[0];
                }
                continue;
            }
            _ => {}
        }
        if !matches!(subs.last(), Some((_, false))) {
            subs.push((vec![cur], false));
        }
        let Some((pts, _)) = subs.last_mut() else {
            continue;
        };
        let steps = (1..=16).map(|i| i as f32 / 16.);
        match cmd {
            LineTo(x, y) => pts.push((x, y)),
            QuadTo(a, b, x, y) => pts.extend(steps.map(|t| {
                let u = 1. - t;
                let (k0, k1, k2) = (u * u, 2. * u * t, t * t);
                (k0 * cur.0 + k1 * a + k2 * x, k0 * cur.1 + k1 * b + k2 * y)
            })),
            CubicTo(a, b, c, d, x, y) => pts.extend(steps.map(|t| {
                let u = 1. - t;
                let (k0, k1, k2, k3) = (u * u * u, 3. * u * u * t, 3. * u * t * t, t * t * t);
                (
                    k0 * cur.0 + k1 * a + k2 * c + k3 * x,
                    k0 * cur.1 + k1 * b + k2 * d + k3 * y,
                )
            })),
            MoveTo(..) | Close => {}
        }
        cur = pts[pts.len() - 1];
    }
    // Arcs end a rounding error away from where they started.
    let same = |a: &mut (f32, f32), b: &mut (f32, f32)| (a.0 - b.0).hypot(a.1 - b.1) < 1e-3;
    for (pts, closed) in &mut subs {
        pts.dedup_by(same);
        if let [first, .., last] = pts.as_mut_slice() {
            if *closed && same(first, last) {
                pts.pop();
            }
        }
    }
    subs
}

fn offset_points(
    pts: &[(f32, f32)],
    closed: bool,
    d: f32,
    join: Option<LineJoin>,
) -> Vec<(f32, f32)> {
    let n = pts.len();
    if n < 2 {
        return pts.to_vec();
    }
    // The left normal of the segment from point i to the next.
    let normal = |i: usize| {
        let (a, b) = (pts[i], pts[(i + 1) % n]);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = dx.hypot(dy);
        (dy / len, -dx / len)
    };
    let limit = match join {
        Some(LineJoin::Miter(Some(lim))) => lim as f32 / 100_000.,
        _ => 4.,
    };
    let mut out = vec![];
    for (i, &p) in pts.iter().enumerate() {
        let prev = (i > 0 || closed).then(|| normal((i + n - 1) % n));
        let next = (i + 1 < n || closed).then(|| normal(i));
        match (prev, next) {
            (Some(a), Some(b)) => corner(&mut out, p, (a, b), d, join, limit),
            (Some(a), None) | (None, Some(a)) => out.push((p.0 + a.0 * d, p.1 + a.1 * d)),
            (None, None) => {}
        }
    }
    out
}

/// The offset corner at `p` between segments with left normals `a` and `b`. Inner
/// corners meet where the offset segments cross; outer ones follow the join. A corner
/// sharper than the miter limit keeps both offset ends.
fn corner(
    out: &mut Vec<(f32, f32)>,
    p: (f32, f32),
    (a, b): ((f32, f32), (f32, f32)),
    d: f32,
    join: Option<LineJoin>,
    limit: f32,
) {
    let at = |(nx, ny): (f32, f32)| (p.0 + nx * d, p.1 + ny * d);
    let cos = a.0 * b.0 + a.1 * b.1;
    let outer = (a.0 * b.1 - a.1 * b.0) * d > 0.;
    let miter_fits = 1. + cos > 1e-6 && (2. / (1. + cos)).sqrt() <= limit;
    let mitered = matches!(join, None | Some(LineJoin::Miter(_)));
    if miter_fits && (!outer || mitered) {
        let k = d / (1. + cos);
        out.push((p.0 + (a.0 + b.0) * k, p.1 + (a.1 + b.1) * k));
    } else if outer && join == Some(LineJoin::Round) {
        let a0 = a.1.atan2(a.0);
        let sweep = (b.1.atan2(b.0) - a0 + PI).rem_euclid(TAU) - PI;
        out.extend((0..=8).map(|i| {
            let t = a0 + sweep * i as f32 / 8.;
            at((t.cos(), t.sin()))
        }));
    } else {
        out.extend([at(a), at(b)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guide_values_read_numbers_before_names() {
        let g = Guides::new(200., 100.);
        let cases = [
            ("+1", 1.),
            (".5", 0.5),
            ("-3", -3.),
            ("3cd4", 16_200_000.),
            ("w", 200.),
            ("hd2", 50.),
            ("-inf", 0.),
            ("nan", 0.),
        ];
        for (token, want) in cases {
            assert_eq!(g.value(token), want, "{token}");
        }
    }
}
