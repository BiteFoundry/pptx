//! Charts use only cached slide data and ordinary scene operations. Standard
//! charts draw every plot of a combo over primary and secondary axes, 3D
//! families as an oblique projection, and the six ChartEx families with their
//! own layouts.
use super::{
    geom_paths::{arc, ellipse, polygon, rect, PathCmd, PathCmd::*},
    scene::*,
};
use bitefoundry_pptx::{
    ChartAxisKind, ChartAxisSpec, ChartDataLabelSpec, ChartGrouping::*, ChartKind::*,
    ChartLegendSpec, ChartPlot, ChartSeriesData, ChartSummary, ColorSpec,
};
use std::f32::consts::{FRAC_PI_2, PI, TAU};
use unicode_width::UnicodeWidthStr;

const INK: Color = [48, 58, 72, 255];
const MUTED: Color = [118, 128, 142, 255];
const GRID: Color = [219, 225, 232, 255];
const WHITE: Color = [255; 4];
const ACCENTS: [Color; 6] = [
    [57, 118, 189, 255],
    [226, 124, 53, 255],
    [69, 149, 115, 255],
    [140, 94, 173, 255],
    [45, 160, 185, 255],
    [204, 79, 96, 255],
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// Per series of a plot, per point: the stack base and top it is drawn between.
type Stack = Vec<Vec<Option<(f64, f64)>>>;
type Pt = (f32, f32);

impl Builder<'_> {
    /// The theme accents, darkened or lightened for each later run of six
    /// as Office varies them.
    fn accent(&self, i: usize) -> Color {
        let base = (self.color(&ColorSpec::Scheme(format!("accent{}", i % 6 + 1), vec![])))
            .unwrap_or(ACCENTS[i % 6]);
        match i / 6 % 4 {
            0 => base,
            1 => shade(base, 0.6),
            2 => tint(base, 0.2),
            _ => shade(base, 0.8),
        }
    }

    pub(super) fn chart(&mut self, c: &ChartSummary, w: f32, h: f32) {
        let sz = (h / 15.).min(w / 20.).min(11.);
        if sz <= 0. {
            return;
        }
        if c.kind == Unsupported {
            let r = [0., 0., w, h];
            self.solid(rect(r), [237, 241, 246, 255]);
            self.stroke(rect(r), INK, 1.);
            let name = c.raw_family.as_deref().filter(|s| !s.is_empty());
            self.label(c.shape_id, name.unwrap_or("Chart"), r, sz, INK);
            return;
        }
        Draw {
            b: self,
            c,
            sz,
            marks: vec![],
        }
        .draw(w, h);
    }
}

/// A drawn data point, for data labels, trendlines and error bars.
#[derive(Clone, Copy)]
struct Mark {
    s: usize,
    j: usize,
    /// The cached value, and the X value (1-based index on category axes).
    v: f64,
    x: f64,
    /// The plotted value (a stack top) and the category axis fraction.
    top: f64,
    cf: f32,
    g: usize,
    /// A bar's rectangle, or a point as [x, y, 0, 0].
    r: [f32; 4],
    bar: bool,
}

/// The plot rectangle. Fractions run along the category (or X) axis and the
/// value axis; bar charts put categories on the vertical axis, first at the bottom.
#[derive(Clone, Copy)]
struct Frame {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    horiz: bool,
    n: usize,
    rev: bool,
}

impl Frame {
    fn at(&self, c: f32, v: f32) -> Pt {
        let c = if self.rev { 1. - c } else { c };
        if self.horiz {
            (
                self.x0 + v * (self.x1 - self.x0),
                self.y1 - c * (self.y1 - self.y0),
            )
        } else {
            (
                self.x0 + c * (self.x1 - self.x0),
                self.y1 - v * (self.y1 - self.y0),
            )
        }
    }
    fn slot(&self, j: f32) -> f32 {
        (j + 0.5) / self.n as f32
    }
    fn rect(&self, c0: f32, c1: f32, v0: f32, v1: f32) -> [f32; 4] {
        let (a, b) = (self.at(c0, v0), self.at(c1, v1));
        [
            a.0.min(b.0),
            a.1.min(b.1),
            (a.0 - b.0).abs(),
            (a.1 - b.1).abs(),
        ]
    }
}

/// A value axis: bounds and major unit, in exponents for log axes.
#[derive(Clone, Copy, Debug)]
struct Scale {
    min: f64,
    max: f64,
    step: f64,
    log: Option<f64>,
    rev: bool,
}

impl Scale {
    /// The automatic range Office picks: zero stays in unless the data sits in
    /// the top sixth, and the bounds snap to the major unit. Axis settings win.
    fn new((lo, hi): (f64, f64), axis: Option<&ChartAxisSpec>, zero: bool, room: bool) -> Self {
        let (mut lo, mut hi) = if lo.is_finite() && hi.is_finite() && lo <= hi {
            (lo, hi)
        } else {
            (0., 1.)
        };
        let rev = axis.is_some_and(|a| a.reversed);
        let (amin, amax) = (axis.and_then(|a| a.min), axis.and_then(|a| a.max));
        if let Some(base) = axis.and_then(|a| a.log_base).filter(|b| *b > 1.) {
            let l = |v: f64| v.ln() / base.ln();
            let lo = if lo > 0. { lo } else { 1. };
            let min = amin.filter(|v| *v > 0.).map_or_else(|| l(lo).floor(), l);
            let max = amax
                .filter(|v| *v > 0.)
                .map_or_else(|| l(hi.max(lo)).ceil(), l);
            return Scale {
                min,
                max: if max > min { max } else { min + 1. },
                step: 1.,
                log: Some(base),
                rev,
            };
        }
        if zero || (lo >= 0. && lo <= hi * 5. / 6.) {
            lo = lo.min(0.)
        }
        if zero || (hi <= 0. && hi >= lo * 5. / 6.) {
            hi = hi.max(0.)
        }
        lo = amin.unwrap_or(lo);
        hi = amax.unwrap_or(hi);
        if hi <= lo {
            hi = lo + 1.
        }
        let step = axis
            .and_then(|a| a.major_unit)
            .filter(|u| *u > 0. && (hi - lo) / u <= 1000.)
            .unwrap_or_else(|| nice((hi - lo) / 5.));
        let pad = if room { (hi - lo) * 0.05 } else { 0. };
        let min = match amin {
            Some(m) => m,
            None if lo < 0. => ((lo - pad) / step).floor() * step,
            None => (lo / step).floor() * step,
        };
        let max = match amax {
            Some(m) => m,
            None if hi > 0. => ((hi + pad) / step).ceil() * step,
            None => (hi / step).ceil() * step,
        };
        Scale {
            min,
            max: if max > min { max } else { min + step },
            step,
            log: None,
            rev,
        }
    }
    /// Position of a value from the axis start (0) to its end (1).
    fn frac(&self, v: f64) -> f32 {
        let v = match self.log {
            Some(b) if v > 0. => v.ln() / b.ln(),
            Some(_) => self.min,
            None => v,
        };
        let t = ((v - self.min) / (self.max - self.min)) as f32;
        if self.rev {
            1. - t
        } else {
            t
        }
    }
    fn ticks(&self) -> Vec<f64> {
        let count = ((self.max - self.min) / self.step + 1e-9)
            .floor()
            .min(1000.) as usize;
        (0..=count)
            .map(|k| {
                let t = self.min + k as f64 * self.step;
                self.log.map_or(t, |b| b.powf(t))
            })
            .collect()
    }
    /// Where the category axis crosses: zero, or the nearer bound.
    fn cross(&self) -> f64 {
        match self.log {
            Some(b) => b.powf(self.min),
            None => 0f64.clamp(self.min, self.max),
        }
    }
}

fn nice(raw: f64) -> f64 {
    if !(raw > 0. && raw.is_finite()) {
        return 1.;
    }
    let mag = 10f64.powf(raw.log10().floor());
    [1., 2., 5., 10.]
        .into_iter()
        .map(|m| m * mag)
        .find(|s| *s >= raw * 0.999)
        .unwrap_or(10. * mag)
}

/// What the axis pass lays out around the plot.
struct Axes<'s> {
    horiz: bool,
    n: usize,
    cats: Vec<String>,
    tiers: &'s [Vec<String>],
    /// The category axis, or the X value axis of scatter and bubble charts.
    cat: Option<&'s ChartAxisSpec>,
    x: Option<Scale>,
    y: [Option<Scale>; 2],
    yspec: [Option<&'s ChartAxisSpec>; 2],
    pct: [bool; 2],
    depth: f32,
}

impl Axes<'_> {
    fn ylabel(&self, g: usize, v: f64) -> String {
        let code = self.yspec[g]
            .and_then(|s| s.num_fmt.as_deref())
            .filter(|f| !f.eq_ignore_ascii_case("general"))
            .or(self.pct[g].then_some("0%"));
        fmt(v, code)
    }
}

/// One pie, doughnut ring or second-plot slice; no point for the of-pie
/// "Other" slice.
struct Slice {
    s: usize,
    j: Option<usize>,
    v: f64,
    share: f64,
    c: Pt,
    rad: Pt,
    ring: (f32, f32),
    span: (f32, f32),
    color: Color,
}

struct Draw<'a, 'b> {
    b: &'a mut Builder<'b>,
    c: &'a ChartSummary,
    sz: f32,
    marks: Vec<Mark>,
}

impl<'a> Draw<'a, '_> {
    fn draw(mut self, w: f32, h: f32) {
        let (c, sz) = (self.c, self.sz);
        // No fill and an inherited fill leave the slide showing through.
        if let Some(fill) = c.fill.as_ref().and_then(|f| self.b.ink(f)) {
            self.fill(rect([0., 0., w, h]), fill);
        }
        let mut r = [sz * 0.5, sz * 0.5, w - sz, h - sz];
        if let Some(t) = c.title.as_deref().filter(|t| !t.is_empty()) {
            self.text(t, [0., 0., w, 2. * sz], sz * 1.25, INK);
            r[1] += 1.6 * sz;
            r[3] -= 1.6 * sz;
        }
        if c.series.is_empty() {
            return;
        }
        if let Some(l) = c.legend.as_ref().filter(|l| !l.delete) {
            r = self.legend(l, r);
        }
        if matches!(
            c.kind,
            Pie | Doughnut | Pie3D | OfPie | Radar | Treemap | Sunburst | Funnel
        ) {
            self.plot_fill(r);
        }
        match c.kind {
            Pie | Doughnut | Pie3D | OfPie => self.pie(r),
            Radar => self.radar(r),
            Treemap => self.treemap(r),
            Sunburst => self.sunburst(r),
            Funnel => self.funnel(r),
            Waterfall | Histogram | BoxWhisker => self.ex_axes(r),
            _ => self.cartesian(r),
        }
    }

    fn text(&mut self, s: &str, r: [f32; 4], size: f32, color: Color) {
        if !s.is_empty() {
            self.b.label(self.c.shape_id, s, r, size, color)
        }
    }
    /// Text centred on a point.
    fn tag(&mut self, s: &str, at: Pt, size: f32) {
        self.tag_in(s, at, size, INK)
    }
    fn tag_in(&mut self, s: &str, (x, y): Pt, size: f32, color: Color) {
        let w = tw(s, size) + size;
        self.text(s, [x - w / 2., y - size * 0.7, w, size * 1.4], size, color)
    }
    /// Text reading upwards, centred on a point.
    fn vtag(&mut self, s: &str, (x, y): Pt, size: f32) {
        let ops = &mut self.b.scene.ops;
        ops.push(SceneOp::PushTransform([0., -1., 1., 0., x, y]));
        self.tag(s, (0., 0.), size);
        self.b.scene.ops.push(SceneOp::PopTransform);
    }
    fn fill(&mut self, path: Vec<PathCmd>, color: Color) {
        self.b.solid(path, color)
    }
    fn line(&mut self, path: Vec<PathCmd>, color: Color, width: f32) {
        self.b.stroke(path, color, width)
    }
    fn dash(&mut self, path: Vec<PathCmd>, color: Color, width_pt: f32) {
        self.b.scene.ops.push(SceneOp::StrokePath {
            path,
            color,
            width_pt,
            dash: Some(vec![width_pt * 4., width_pt * 2.]),
            cap: StrokeCap::Butt,
            join: StrokeJoin::Round,
        });
    }
    fn plot_fill(&mut self, r: [f32; 4]) {
        if let Some(fill) = self.c.plot_fill.as_ref().and_then(|f| self.b.ink(f)) {
            self.fill(rect(r), fill)
        }
    }

    fn color(&self, s: usize) -> Color {
        self.c
            .series
            .get(s)
            .and_then(|x| x.color.as_ref())
            .and_then(|v| self.b.color(v))
            .unwrap_or_else(|| self.b.accent(s))
    }
    /// The point's c:dPt color, else the fallback.
    fn dpt(&self, s: usize, j: usize, fallback: Color) -> Color {
        self.c
            .series
            .get(s)
            .and_then(|x| x.point_colors.iter().find(|p| p.0 == j))
            .and_then(|p| self.b.color(&p.1))
            .unwrap_or(fallback)
    }
    fn value(&self, s: usize, j: usize) -> Option<f64> {
        let v = self.c.series.get(s)?.values.get(j).copied().flatten();
        v.filter(|v| v.is_finite())
    }
    /// The chart's plots, or one plot of every series for a summary without them.
    fn plots(&self) -> Vec<ChartPlot> {
        let c = self.c;
        let mut plots: Vec<ChartPlot> = c
            .plots
            .iter()
            .map(|p| ChartPlot {
                series: p
                    .series
                    .iter()
                    .copied()
                    .filter(|&s| s < c.series.len())
                    .collect(),
                ..p.clone()
            })
            .filter(|p| !p.series.is_empty())
            .collect();
        if plots.is_empty() {
            plots.push(ChartPlot {
                kind: c.kind,
                grouping: c.grouping,
                series: (0..c.series.len()).collect(),
                axis_ids: vec![],
            })
        }
        plots
    }
    fn kind(&self, s: usize) -> bitefoundry_pptx::ChartKind {
        let c = self.c;
        c.plots
            .iter()
            .find(|p| p.series.contains(&s))
            .map_or(c.kind, |p| p.kind)
    }
    fn dl(&self) -> Option<&'a ChartDataLabelSpec> {
        self.c.data_labels.as_ref().filter(|d| {
            !d.delete && (d.show_value || d.show_category || d.show_series || d.show_percent)
        })
    }
    fn dl_text(
        &self,
        d: &ChartDataLabelSpec,
        (s, cat): (usize, &str),
        v: f64,
        share: Option<f64>,
        axis: Option<&str>,
    ) -> String {
        let mut parts = vec![];
        if d.show_series {
            parts.push(self.c.series[s].name.clone())
        }
        if d.show_category {
            parts.push(cat.into())
        }
        if d.show_value {
            parts.push(fmt(v, d.num_fmt.as_deref().or(axis)))
        }
        if let Some(p) = share.filter(|_| d.show_percent) {
            parts.push(fmt(p, Some("0%")))
        }
        parts.retain(|p| !p.is_empty());
        parts.join(", ")
    }
    /// Category and X axis first, then the value axis, of a plot.
    fn specs(&self, p: &ChartPlot) -> (Option<&'a ChartAxisSpec>, Option<&'a ChartAxisSpec>) {
        let c = self.c;
        let mine: Vec<&'a ChartAxisSpec> = c
            .axes
            .iter()
            .filter(|a| p.axis_ids.is_empty() || p.axis_ids.contains(&a.id))
            .collect();
        let vals: Vec<&'a ChartAxisSpec> = mine
            .iter()
            .copied()
            .filter(|a| a.kind == ChartAxisKind::Value)
            .collect();
        if !xy(p.kind) {
            let cat = mine
                .iter()
                .copied()
                .find(|a| a.kind != ChartAxisKind::Value);
            return (cat, vals.first().copied());
        }
        let x = vals
            .iter()
            .copied()
            .find(|a| matches!(a.position.as_deref(), Some("b" | "t")))
            .or(vals.first().copied());
        let y = vals.iter().copied().find(|a| Some(a.id) != x.map(|x| x.id));
        (x, y)
    }

    fn entries(&self) -> Vec<(String, Color, bool)> {
        let c = self.c;
        let s0 = &c.series[0];
        match c.kind {
            Pie | Doughnut | Pie3D | OfPie => s0
                .categories
                .iter()
                .enumerate()
                .map(|(j, n)| (n.clone(), self.dpt(0, j, self.b.accent(j)), false))
                .collect(),
            Treemap | Sunburst => tops(&paths(s0))
                .into_iter()
                .enumerate()
                .map(|(g, n)| (n, self.b.accent(g), false))
                .collect(),
            Waterfall => vec![
                ("Increase".into(), self.b.accent(0), false),
                ("Decrease".into(), self.b.accent(1), false),
            ],
            _ => (c.series.iter().enumerate())
                .map(|(i, s)| {
                    let line = matches!(self.kind(i), Line | Line3D | Scatter | Radar | Stock);
                    (s.name.clone(), self.color(i), line)
                })
                .collect(),
        }
    }

    /// Draws the legend at its side and returns what is left for the plot.
    fn legend(&mut self, l: &ChartLegendSpec, mut r: [f32; 4]) -> [f32; 4] {
        let items: Vec<_> = (self.entries().into_iter())
            .filter(|i| !i.0.is_empty())
            .collect();
        if items.is_empty() {
            return r;
        }
        let sz = self.sz;
        let (fs, row) = (sz * 0.85, sz * 1.4);
        let width = |s: &str| tw(s, fs) + sz * 1.8;
        let pos = l.position.as_deref().unwrap_or("r");
        let mut at = vec![(0f32, 0f32, 0f32); items.len()];
        if matches!(pos, "r" | "l" | "tr") {
            let w = (items.iter().map(|i| width(&i.0)))
                .fold(0., f32::max)
                .min(r[2] * 0.4);
            let total = row * items.len() as f32;
            let x = if pos == "l" { r[0] } else { r[0] + r[2] - w };
            let y = if pos == "tr" {
                r[1]
            } else {
                r[1] + ((r[3] - total) / 2.).max(0.)
            };
            for (k, a) in at.iter_mut().enumerate() {
                *a = (x, y + row * k as f32, w)
            }
            if !l.overlay {
                r[2] -= w + sz * 0.5;
                if pos == "l" {
                    r[0] += w + sz * 0.5
                }
            }
        } else {
            let mut rows: Vec<Vec<usize>> = vec![vec![]];
            let mut used = 0.;
            for (k, i) in items.iter().enumerate() {
                let w = width(&i.0);
                if used + w > r[2] && rows.last().is_some_and(|r| !r.is_empty()) {
                    rows.push(vec![]);
                    used = 0.
                }
                used += w;
                rows.last_mut().unwrap().push(k);
            }
            let height = row * rows.len() as f32;
            let y0 = if pos == "t" {
                r[1]
            } else {
                r[1] + r[3] - height
            };
            for (n, ks) in rows.iter().enumerate() {
                let total: f32 = ks.iter().map(|&k| width(&items[k].0)).sum();
                let mut x = r[0] + ((r[2] - total) / 2.).max(0.);
                for &k in ks {
                    let w = width(&items[k].0);
                    at[k] = (x, y0 + row * n as f32, w);
                    x += w
                }
            }
            if !l.overlay {
                r[3] -= height + sz * 0.3;
                if pos == "t" {
                    r[1] += height + sz * 0.3
                }
            }
        }
        for ((name, color, line), (x, y, w)) in items.iter().zip(at) {
            let cy = y + row / 2.;
            if *line {
                self.line(seg((x, cy), (x + sz * 1.1, cy)), *color, sz * 0.2);
                self.fill(ellipse(x + sz * 0.55, cy, sz * 0.22, sz * 0.22), *color)
            } else {
                self.fill(
                    rect([x + sz * 0.2, cy - sz * 0.35, sz * 0.7, sz * 0.7]),
                    *color,
                )
            }
            self.text(name, [x + sz * 1.3, y, w - sz * 1.5, row], fs, INK);
        }
        r
    }

    fn cartesian(&mut self, r: [f32; 4]) {
        let c = self.c;
        let plots = self.plots();
        let groups: Vec<usize> = (plots.iter().enumerate())
            .map(|(k, p)| {
                let secondary = p.series.iter().any(|&s| c.series[s].secondary_axis);
                usize::from(k > 0 && secondary)
            })
            .collect();
        let primary = plots[0].kind;
        let n = c
            .series
            .iter()
            .map(|s| s.values.len())
            .max()
            .unwrap_or(0)
            .max(1);
        let stacks: Vec<Stack> = plots.iter().map(|p| self.stack(p, n)).collect();
        let specs: Vec<_> = plots.iter().map(|p| self.specs(p)).collect();
        let empty = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut range, mut xr) = ([empty; 2], empty);
        let (mut yspec, mut pct, mut zero) = ([None; 2], [false; 2], [false; 2]);
        for (k, p) in plots.iter().enumerate() {
            let g = groups[k];
            yspec[g] = yspec[g].or(specs[k].1);
            pct[g] |= p.grouping == Some(PercentStacked);
            zero[g] |= pct[g] || matches!(p.kind, Area | Area3D);
            for (&s, row) in p.series.iter().zip(&stacks[k]) {
                for (j, (b, t)) in row.iter().enumerate().filter_map(|(j, v)| Some((j, (*v)?))) {
                    widen(&mut range[g], t);
                    if stacked(p) {
                        widen(&mut range[g], b)
                    }
                    if xy(p.kind) {
                        widen(&mut xr, x_of(&c.series[s], j))
                    }
                }
            }
        }
        let y = [0, 1].map(|g| {
            (g == 0 || groups.contains(&g))
                .then(|| Scale::new(range[g], yspec[g], zero[g], !pct[g]))
        });
        let cat = specs[0].0;
        let s0 = &c.series[plots[0].series[0]];
        let a = Axes {
            horiz: primary == Bar,
            n,
            cats: cat_labels(s0, n, cat.and_then(|a| a.num_fmt.as_deref())),
            tiers: &s0.multi_level_categories,
            cat,
            x: xy(primary).then(|| Scale::new(xr, cat, false, true)),
            y,
            yspec,
            pct,
            depth: if matches!(primary, Bar3D | Line3D | Area3D) {
                (self.sz * 1.2).min(r[2] * 0.05)
            } else {
                0.
            },
        };
        let f = self.layout(&a, r);
        self.grid(&a, &f);
        let m = self.sz * 0.4;
        self.b.scene.ops.push(SceneOp::PushClip([
            f.x0 - m,
            f.y0 - a.depth - m,
            f.x1 - f.x0 + a.depth + 2. * m,
            f.y1 - f.y0 + a.depth + 2. * m,
        ]));
        // Areas sit behind bars, bars behind lines, lines behind XY points.
        let mut order: Vec<usize> = (0..plots.len()).collect();
        order.sort_by_key(|&k| match plots[k].kind {
            Area | Area3D => 0,
            Col | Bar | Bar3D => 1,
            Line | Line3D | Stock => 2,
            _ => 3,
        });
        for k in order {
            let (p, st, g) = (&plots[k], &stacks[k], groups[k]);
            let Some(sc) = a.y[g] else { continue };
            match p.kind {
                Col | Bar | Bar3D => self.bars(&a, &f, p, st, (g, sc)),
                Area | Area3D => self.areas(&a, &f, p, st, (g, sc)),
                Stock if p.series.len() >= 3 => self.stock(&f, p, (g, sc)),
                _ => self.lines(&a, &f, p, st, (g, sc)),
            }
        }
        self.trendlines(&a, &f);
        self.error_bars(&a, &f);
        self.b.scene.ops.push(SceneOp::PopClip);
        self.axes(&a, &f, r);
        let fmts = [0, 1].map(|g| a.yspec[g].and_then(|s| s.num_fmt.as_deref()));
        self.labels(a.horiz, fmts, &plots[0].series);
    }

    fn stack(&self, p: &ChartPlot, n: usize) -> Stack {
        let c = self.c;
        let blanks = c
            .line_scatter_opts
            .as_ref()
            .and_then(|o| o.disp_blanks_as.as_deref());
        let zero = blanks == Some("zero") || matches!(p.kind, Area | Area3D);
        let val = |s: usize, j: usize| {
            self.value(s, j)
                .or_else(|| (zero && j < c.series[s].values.len()).then_some(0.))
        };
        let total: Vec<f64> = (0..n)
            .map(|j| {
                p.series
                    .iter()
                    .filter_map(|&s| val(s, j))
                    .map(f64::abs)
                    .sum()
            })
            .collect();
        let pct = p.grouping == Some(PercentStacked);
        let bar = matches!(p.kind, Col | Bar | Bar3D);
        let mut sums = vec![[0f64; 2]; n];
        let mut out = vec![];
        for &s in &p.series {
            let mut row = vec![];
            for (j, &total) in total.iter().enumerate() {
                row.push(val(s, j).map(|mut v| {
                    if pct && total > 0. {
                        v /= total
                    }
                    if !stacked(p) {
                        return (0., v);
                    }
                    let sum = &mut sums[j][usize::from(bar && v < 0.)];
                    let base = *sum;
                    *sum += v;
                    (base, *sum)
                }));
            }
            out.push(row);
        }
        out
    }

    fn layout(&self, a: &Axes, r: [f32; 4]) -> Frame {
        let sz = self.sz;
        let (fs, row) = (sz * 0.85, sz * 1.5);
        let widest = |g: usize| match a.y[g] {
            Some(y) if shown(a.yspec[g]) => {
                (y.ticks().iter().map(|&t| tw(&a.ylabel(g, t), fs))).fold(0., f32::max) + sz * 0.6
            }
            _ => 0.,
        };
        let title = |s: Option<&ChartAxisSpec>| {
            let t = s.filter(|s| !s.delete).and_then(|s| s.title.as_deref());
            if t.is_some_and(|t| !t.is_empty()) {
                row
            } else {
                0.
            }
        };
        let (mut l, mut t, mut rt, mut b) = (sz * 0.3, sz * 0.5, sz * 0.8, sz * 0.3);
        if a.horiz {
            if shown(a.cat) {
                let w = a.cats.iter().map(|s| tw(s, fs)).fold(0., f32::max);
                l += w.min(r[2] * 0.3) + sz * 0.6
            }
            l += title(a.cat);
            b += if widest(0) > 0. { row } else { 0. } + title(a.yspec[0]);
            t += if widest(1) > 0. { row } else { 0. } + title(a.yspec[1]);
        } else {
            l += widest(0) + title(a.yspec[0]);
            rt += widest(1) + title(a.yspec[1]);
            if shown(a.cat) {
                let tiers = if a.x.is_none() { a.tiers.len() } else { 0 };
                b += row * (1 + tiers) as f32
            }
            b += title(a.cat);
        }
        let (x0, y0) = (r[0] + l, r[1] + t + a.depth);
        Frame {
            x0,
            y0,
            x1: (r[0] + r[2] - rt - a.depth).max(x0 + 1.),
            y1: (r[1] + r[3] - b).max(y0 + 1.),
            horiz: a.horiz,
            n: a.n,
            rev: a.x.is_none() && a.cat.is_some_and(|s| s.reversed),
        }
    }

    /// Plot fill and gridlines; 3D charts draw them on the back and side walls.
    fn grid(&mut self, a: &Axes, f: &Frame) {
        self.plot_fill([f.x0, f.y0, f.x1 - f.x0, f.y1 - f.y0]);
        let d = a.depth;
        let back = |p: Pt| (p.0 + d, p.1 - d);
        let on = a.yspec[0].is_none_or(|s| s.major_gridlines);
        if let Some(y) = a.y[0].filter(|_| on) {
            for t in y.ticks() {
                let (p, q) = (f.at(0., y.frac(t)), f.at(1., y.frac(t)));
                self.line(polyline(&[p, back(p), back(q)]), GRID, 0.6);
            }
        }
        if a.cat.is_some_and(|s| s.major_gridlines) {
            let at: Vec<f32> = match a.x {
                Some(x) => x.ticks().into_iter().map(|t| x.frac(t)).collect(),
                None => (0..=a.n).map(|j| j as f32 / a.n as f32).collect(),
            };
            for cf in at {
                self.line(seg(back(f.at(cf, 0.)), back(f.at(cf, 1.))), GRID, 0.6)
            }
        }
    }

    fn bars(&mut self, a: &Axes, f: &Frame, p: &ChartPlot, st: &Stack, (g, y): (usize, Scale)) {
        let o = self.c.bar_opts.clone().unwrap_or_default();
        let stack = stacked(p);
        let k = if stack { 1. } else { p.series.len() as f32 };
        let ov = if stack {
            1.
        } else {
            (o.overlap_pct.unwrap_or(0) as f32 / 100.).clamp(-1., 1.)
        };
        let slot = 1. / f.n as f32;
        let group = slot / (1. + o.gap_width_pct.unwrap_or(150).min(500) as f32 / 100.);
        let bw = group / (k - (k - 1.) * ov);
        let invert = o.invert_if_negative == Some(true);
        for (i, (&s, row)) in p.series.iter().zip(st).enumerate() {
            let color = self.color(s);
            let c0 = (slot - group) / 2. + if stack { 0. } else { i as f32 * bw * (1. - ov) };
            for (j, v) in row.iter().enumerate() {
                let Some((base, top)) = *v else { continue };
                let base = if stack { base } else { y.cross() };
                let lo = j as f32 * slot + c0;
                let r = f.rect(lo, lo + bw, y.frac(base), y.frac(top));
                let raw = self.value(s, j).unwrap_or(0.);
                let fill = self.dpt(s, j, color);
                if a.depth > 0. {
                    self.box3d(r, a.depth, fill)
                } else if invert && raw < 0. {
                    self.fill(rect(r), WHITE);
                    self.line(rect(r), fill, 0.75);
                } else {
                    self.fill(rect(r), fill)
                }
                let x = j as f64 + 1.;
                let (cf, bar) = (lo + bw / 2., true);
                (self.marks).push(Mark {
                    s,
                    j,
                    v: raw,
                    x,
                    top,
                    cf,
                    g,
                    r,
                    bar,
                });
            }
        }
    }

    /// A front face with darker top and side faces receding up and right.
    fn box3d(&mut self, [x, y, w, h]: [f32; 4], d: f32, color: Color) {
        let side = [
            (x + w, y),
            (x + w + d, y - d),
            (x + w + d, y + h - d),
            (x + w, y + h),
        ];
        self.fill(polygon(&side), shade(color, 0.65));
        let top = [(x, y), (x + d, y - d), (x + w + d, y - d), (x + w, y)];
        self.fill(polygon(&top), shade(color, 0.82));
        self.fill(rect([x, y, w, h]), color);
    }

    fn ribbon(&mut self, pts: &[Pt], d: f32, color: Color) {
        for w in pts.windows(2) {
            let quad = [
                w[0],
                w[1],
                (w[1].0 + d, w[1].1 - d),
                (w[0].0 + d, w[0].1 - d),
            ];
            self.fill(polygon(&quad), shade(color, 0.78));
        }
    }

    fn lines(&mut self, a: &Axes, f: &Frame, p: &ChartPlot, st: &Stack, (g, y): (usize, Scale)) {
        let (c, sz) = (self.c, self.sz);
        let o = c.line_scatter_opts.clone().unwrap_or_default();
        let style = o.scatter_style.as_deref().unwrap_or("lineMarker");
        let scatter = p.kind == Scatter;
        let joined = p.kind != Bubble && !(scatter && matches!(style, "marker" | "none"));
        let smooth = o.smooth.unwrap_or(false) || scatter && style.starts_with("smooth");
        let dots = o.marker.as_deref() != Some("none")
            && !(scatter && matches!(style, "line" | "smooth"))
            && p.kind != Line3D;
        let span = o.disp_blanks_as.as_deref() == Some("span");
        let biggest = (p.series.iter())
            .flat_map(|&s| c.series[s].bubble_sizes.iter().flatten())
            .fold(0f64, |m, v| m.max(v.abs()));
        let reach = (f.x1 - f.x0).min(f.y1 - f.y0) * 0.125;
        for (&s, row) in p.series.iter().zip(st) {
            let color = self.color(s);
            let mut runs: Vec<Vec<Pt>> = vec![vec![]];
            let mut pts = vec![];
            for (j, v) in row.iter().enumerate() {
                let Some((_, top)) = *v else {
                    if !span {
                        runs.push(vec![])
                    }
                    continue;
                };
                let x = x_of(&c.series[s], j);
                let cf = a.x.map_or(f.slot(j as f32), |sx| sx.frac(x));
                let pt = f.at(cf, y.frac(top));
                runs.last_mut().unwrap().push(pt);
                pts.push((j, pt));
                let (v, r, bar) = (self.value(s, j).unwrap_or(0.), [pt.0, pt.1, 0., 0.], false);
                (self.marks).push(Mark {
                    s,
                    j,
                    v,
                    x,
                    top,
                    cf,
                    g,
                    r,
                    bar,
                });
            }
            if joined {
                for run in runs.iter().filter(|r| r.len() > 1) {
                    if a.depth > 0. {
                        self.ribbon(run, a.depth, color)
                    }
                    let path = if smooth { curve(run) } else { polyline(run) };
                    self.line(path, color, sz * 0.2);
                }
            }
            for (j, (px, py)) in pts {
                let fill = self.dpt(s, j, color);
                if p.kind == Bubble {
                    let size = (c.series[s].bubble_sizes.get(j).copied().flatten())
                        .unwrap_or(biggest.max(1.));
                    if size <= 0. {
                        continue;
                    }
                    let rr = reach * (size / biggest.max(size)).sqrt() as f32;
                    let mut tint = fill;
                    tint[3] = 180;
                    self.fill(ellipse(px, py, rr, rr), tint);
                    self.line(ellipse(px, py, rr, rr), fill, 0.75);
                } else if dots {
                    self.fill(ellipse(px, py, sz * 0.25, sz * 0.25), fill)
                }
            }
        }
    }

    fn areas(&mut self, a: &Axes, f: &Frame, p: &ChartPlot, st: &Stack, (g, y): (usize, Scale)) {
        let d = a.depth;
        for (&s, row) in p.series.iter().zip(st) {
            let color = self.color(s);
            let (mut top, mut base) = (vec![], vec![]);
            for (j, v) in row.iter().enumerate() {
                let (b, t) = v.unwrap_or((0., 0.));
                let b = if stacked(p) { b } else { y.cross() };
                let cf = f.slot(j as f32);
                let pt = f.at(cf, y.frac(t));
                top.push(pt);
                base.push(f.at(cf, y.frac(b)));
                if v.is_some() {
                    let (v, x, r) = (
                        self.value(s, j).unwrap_or(0.),
                        j as f64 + 1.,
                        [pt.0, pt.1, 0., 0.],
                    );
                    (self.marks).push(Mark {
                        s,
                        j,
                        v,
                        x,
                        top: t,
                        cf,
                        g,
                        r,
                        bar: false,
                    });
                }
            }
            let (Some(&lt), Some(&lb)) = (top.last(), base.last()) else {
                continue;
            };
            if d > 0. {
                self.ribbon(&top, d, color);
                let side = [lt, (lt.0 + d, lt.1 - d), (lb.0 + d, lb.1 - d), lb];
                self.fill(polygon(&side), shade(color, 0.65));
            }
            top.extend(base.into_iter().rev());
            let mut tint = color;
            if d == 0. {
                tint[3] = 215
            }
            self.fill(polygon(&top), tint);
        }
    }

    /// High-low lines, and open-close boxes (hollow when the price rose) or a close tick.
    fn stock(&mut self, f: &Frame, p: &ChartPlot, (g, y): (usize, Scale)) {
        let s = &p.series;
        let k = s.len();
        let open = (k >= 4).then(|| s[k - 4]);
        let (hi, lo, close) = (s[k - 3], s[k - 2], s[k - 1]);
        let (bw, tick) = (0.5 / f.n as f32, self.sz * 0.5);
        for j in 0..f.n {
            let cf = f.slot(j as f32);
            if let (Some(h), Some(l)) = (self.value(hi, j), self.value(lo, j)) {
                self.line(seg(f.at(cf, y.frac(l)), f.at(cf, y.frac(h))), INK, 0.9);
            }
            let Some(cl) = self.value(close, j) else {
                continue;
            };
            let pt = f.at(cf, y.frac(cl));
            match open.and_then(|o| self.value(o, j)) {
                Some(op) => {
                    let r = f.rect(cf - bw / 2., cf + bw / 2., y.frac(op), y.frac(cl));
                    self.fill(rect(r), if cl >= op { WHITE } else { INK });
                    self.line(rect(r), INK, 0.75);
                }
                None => self.line(seg(pt, (pt.0 + tick, pt.1)), INK, 1.),
            }
            let (x, r) = (j as f64 + 1., [pt.0, pt.1, 0., 0.]);
            (self.marks).push(Mark {
                s: close,
                j,
                v: cl,
                x,
                top: cl,
                cf,
                g,
                r,
                bar: false,
            });
        }
    }

    /// The category axis line where the value axis crosses, tick labels,
    /// grouped outer category tiers and axis titles.
    fn axes(&mut self, a: &Axes, f: &Frame, r: [f32; 4]) {
        let sz = self.sz;
        let (fs, row, d) = (sz * 0.85, sz * 1.5, a.depth);
        if let Some(y) = a.y[0].filter(|_| shown(a.cat)) {
            let v = y.frac(y.cross());
            self.line(seg(f.at(0., v), f.at(1., v)), MUTED, 0.75);
        }
        if shown(a.cat) {
            let code = a.cat.and_then(|s| s.num_fmt.as_deref());
            let ticks: Vec<(f32, String)> = match a.x {
                Some(x) => (x.ticks().into_iter())
                    .map(|t| (x.frac(t), fmt(t, code)))
                    .collect(),
                None => (a.cats.iter().enumerate())
                    .map(|(j, s)| (f.slot(j as f32), s.clone()))
                    .collect(),
            };
            let widest = ticks.iter().map(|t| tw(&t.1, fs)).fold(0., f32::max);
            let (span, need) = if a.horiz {
                (f.y1 - f.y0, row)
            } else {
                (f.x1 - f.x0, widest + sz * 0.4)
            };
            let every = (need * ticks.len() as f32 / span.max(1.)).ceil().max(1.) as usize;
            for (cf, s) in ticks.iter().step_by(every) {
                let (x, y) = f.at(*cf, 0.);
                if a.horiz {
                    self.tag(s, (f.x0 - sz * 0.3 - tw(s, fs) / 2., y), fs)
                } else {
                    self.tag(s, (x, f.y1 + row / 2.), fs)
                }
            }
            if !a.horiz && a.x.is_none() {
                self.tiers(a, f);
            }
        }
        for g in 0..2 {
            let Some(y) = a.y[g].filter(|_| shown(a.yspec[g])) else {
                continue;
            };
            for t in y.ticks() {
                let (s, v) = (a.ylabel(g, t), y.frac(t));
                let (x, yy) = f.at(0., v);
                let at = match (a.horiz, g) {
                    (true, 0) => (x, f.y1 + row / 2.),
                    (true, _) => (x, f.y0 - d - row / 2.),
                    (false, 0) => (f.x0 - tw(&s, fs) / 2. - sz * 0.3, yy),
                    _ => (f.x1 + d + tw(&s, fs) / 2. + sz * 0.3, yy),
                };
                self.tag(&s, at, fs);
            }
        }
        let title = |s: Option<&ChartAxisSpec>| {
            let t = s.filter(|s| !s.delete).and_then(|s| s.title.clone());
            t.filter(|t| !t.is_empty())
        };
        let (mx, my) = ((f.x0 + f.x1) / 2., (f.y0 + f.y1) / 2.);
        let (left, right) = (r[0] + row / 2., r[0] + r[2] - row / 2.);
        let (top, bottom) = (r[1] + row / 2., r[1] + r[3] - row / 2.);
        if let Some(t) = title(a.cat) {
            if a.horiz {
                self.vtag(&t, (left, my), fs)
            } else {
                self.tag(&t, (mx, bottom), fs)
            }
        }
        for g in 0..2 {
            let Some(t) = title(a.yspec[g]) else { continue };
            match (a.horiz, g) {
                (false, 0) => self.vtag(&t, (left, my), fs),
                (false, _) => self.vtag(&t, (right, my), fs),
                (true, 0) => self.tag(&t, (mx, bottom), fs),
                _ => self.tag(&t, (mx, top), fs),
            }
        }
    }

    /// Outer category levels under the axis, each label centred on its group.
    fn tiers(&mut self, a: &Axes, f: &Frame) {
        let (fs, row) = (self.sz * 0.85, self.sz * 1.5);
        for (t, lvl) in a.tiers.iter().enumerate() {
            let y0 = f.y1 + row * (t + 1) as f32;
            let label = |j: usize| lvl.get(j).map_or("", String::as_str);
            let starts: Vec<usize> = (0..a.n)
                .filter(|&j| j == 0 || !label(j).is_empty())
                .collect();
            for (k, &j0) in starts.iter().enumerate() {
                let j1 = starts.get(k + 1).copied().unwrap_or(a.n);
                let xa = f.at(j0 as f32 / a.n as f32, 0.).0;
                let xb = f.at(j1 as f32 / a.n as f32, 0.).0;
                self.tag(label(j0), ((xa + xb) / 2., y0 + row / 2.), fs);
                self.line(seg((xa, f.y1), (xa, y0 + row)), GRID, 0.6);
            }
            let end = f.at(1., 0.).0;
            self.line(seg((end, f.y1), (end, y0 + row)), GRID, 0.6);
        }
    }

    /// Data labels of the first plot's points, at the c:dLblPos position.
    fn labels(&mut self, horiz: bool, fmts: [Option<&str>; 2], series: &[usize]) {
        let Some(d) = self.dl() else { return };
        let (sz, fs) = (self.sz, self.sz * 0.8);
        let pos = d.position.as_deref();
        for m in self.marks.clone() {
            if !series.contains(&m.s) {
                continue;
            }
            let cat = self.c.series[m.s].categories.get(m.j);
            let cat = cat.map_or("", String::as_str);
            let text = self.dl_text(d, (m.s, cat), m.v, None, fmts[m.g]);
            let (w, h) = (tw(&text, fs) / 2. + sz * 0.2, fs * 0.7);
            let [x, y, rw, rh] = m.r;
            let at = if m.bar {
                let (half, ext) = if horiz {
                    (rw / 2., w)
                } else {
                    (rh / 2., h + sz * 0.1)
                };
                let k = match pos {
                    Some("ctr") => 0.,
                    Some("inEnd") => half - ext,
                    Some("inBase") => ext - half,
                    _ => half + ext,
                };
                let k = if m.v < 0. { -k } else { k };
                let (cx, cy) = (x + rw / 2., y + rh / 2.);
                if horiz {
                    (cx + k, cy)
                } else {
                    (cx, cy - k)
                }
            } else {
                match pos {
                    Some("t") => (x, y - h - sz * 0.3),
                    Some("b") => (x, y + h + sz * 0.3),
                    Some("l") => (x - w - sz * 0.2, y),
                    Some("ctr") => (x, y),
                    _ => (x + w + sz * 0.2, y),
                }
            };
            self.tag(&text, at, fs);
        }
    }

    fn trendlines(&mut self, a: &Axes, f: &Frame) {
        let (c, sz) = (self.c, self.sz);
        for t in &c.trendlines {
            let ms: Vec<Mark> = self
                .marks
                .iter()
                .filter(|m| m.s == t.series)
                .copied()
                .collect();
            let Some(y) = ms.first().and_then(|m| a.y[m.g]) else {
                continue;
            };
            let pts: Vec<(f64, f64)> = ms.iter().map(|m| (m.x, m.v)).collect();
            let at = |x: f64, v: f64| {
                let cf = a.x.map_or(((x - 0.5) / f.n as f64) as f32, |s| s.frac(x));
                f.at(cf, y.frac(v).clamp(-4., 5.))
            };
            let mut notes = vec![];
            let path: Vec<Pt> = if t.kind == "movingAvg" {
                let k = t.period.unwrap_or(2).max(2) as usize;
                (pts.windows(k))
                    .map(|w| at(w[k - 1].0, w.iter().map(|p| p.1).sum::<f64>() / k as f64))
                    .collect()
            } else if let Some(fit) = fit(&t.kind, t.order.unwrap_or(2) as usize, &pts) {
                let lo = pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
                let hi = pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
                let (lo, hi) = (lo - t.backward.unwrap_or(0.), hi + t.forward.unwrap_or(0.));
                if t.display_equation {
                    notes.push(fit.equation())
                }
                if t.display_r_squared {
                    notes.push(format!("R² = {:.4}", fit.r2(&pts)))
                }
                (0..=48)
                    .map(|i| lo + (hi - lo) * f64::from(i) / 48.)
                    .map(|x| (x, fit.at(x)))
                    .filter(|p| p.1.is_finite())
                    .map(|(x, v)| at(x, v))
                    .collect()
            } else {
                continue;
            };
            if path.len() > 1 {
                self.dash(polyline(&path), self.color(t.series), sz * 0.15)
            }
            if let Some(&(x, y)) = path.last() {
                // Inside the plot even when the line runs off it.
                let top = f.y0 + sz * (1.2 * notes.len() as f32 + 0.6);
                let y = y.max(top).min(f.y1.max(top));
                for (i, s) in notes.iter().enumerate() {
                    let w = tw(s, sz * 0.8) / 2.;
                    let at = (
                        (x - w).clamp(f.x0 + w, f.x1.max(f.x0 + 2. * w) - w),
                        y - sz * (1.2 + i as f32),
                    );
                    self.tag(s, at, sz * 0.8)
                }
            }
        }
    }

    fn error_bars(&mut self, a: &Axes, f: &Frame) {
        let (c, cap) = (self.c, self.sz * 0.3);
        for e in &c.error_bars {
            let ms: Vec<Mark> = self
                .marks
                .iter()
                .filter(|m| m.s == e.series)
                .copied()
                .collect();
            let Some(y) = ms.first().and_then(|m| a.y[m.g]) else {
                continue;
            };
            let along_x = e.direction.as_deref() == Some("x");
            let sx = match (along_x, a.x) {
                (true, None) => continue,
                (_, sx) => sx.filter(|_| along_x),
            };
            let vals: Vec<f64> = ms.iter().map(|m| if along_x { m.x } else { m.v }).collect();
            let k = vals.len() as f64;
            let mean = vals.iter().sum::<f64>() / k;
            let sd =
                (vals.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (k - 1.).max(1.)).sqrt();
            let amount = (e.value).unwrap_or(if e.value_type == "percentage" { 5. } else { 1. });
            for (m, v) in ms.iter().zip(&vals) {
                let at = if along_x { m.x } else { m.top };
                // Standard deviation bars sit around the series mean, as in Office.
                let (centre, d) = match e.value_type.as_str() {
                    "percentage" => (at, v.abs() * amount / 100.),
                    "stdDev" => (mean + at - v, amount * sd),
                    "stdErr" => (at, sd / k.sqrt()),
                    "fixedVal" => (at, amount),
                    _ => continue,
                };
                let (minus, plus) = (e.bar_type != "plus", e.bar_type != "minus");
                let lo = centre - if minus { d } else { 0. };
                let hi = centre + if plus { d } else { 0. };
                let ends = match sx {
                    Some(sx) => [lo, hi].map(|x| f.at(sx.frac(x), y.frac(m.top))),
                    None => [lo, hi].map(|v| f.at(m.cf, y.frac(v))),
                };
                self.line(seg(ends[0], ends[1]), INK, 0.8);
                if e.no_end_cap {
                    continue;
                }
                let flat = (ends[1].0 - ends[0].0).abs() > (ends[1].1 - ends[0].1).abs();
                for (p, keep) in [(ends[0], minus), (ends[1], plus)] {
                    if keep {
                        let path = if flat {
                            seg((p.0, p.1 - cap), (p.0, p.1 + cap))
                        } else {
                            seg((p.0 - cap, p.1), (p.0 + cap, p.1))
                        };
                        self.line(path, INK, 0.8);
                    }
                }
            }
        }
    }

    /// Pie, doughnut rings, the oblique 3D pie and pie of pie.
    fn pie(&mut self, r: [f32; 4]) {
        let (c, sz) = (self.c, self.sz);
        let fs = sz * 0.8;
        let o = c.pie_opts.clone().unwrap_or_default();
        let d = self.dl();
        let outside =
            d.is_some_and(|d| matches!(d.position.as_deref(), Some("outEnd" | "bestFit")));
        let (three, ofpie) = (c.kind == Pie3D, c.kind == OfPie);
        let squash = if three { 0.55 } else { 1. };
        let room = if outside { sz * 3.5 } else { sz * 0.5 };
        let explode = o.explosion_pct.unwrap_or(0).min(400) as f32 / 100.;
        let (mut cx, mut cy) = (r[0] + r[2] / 2., r[1] + r[3] / 2.);
        let mut rad = (r[2] / 2.).min(r[3] / 2. / squash) - room;
        if ofpie {
            cx = r[0] + r[2] * 0.3;
            rad = (r[2] * 0.25).min(r[3] / 2.) - room;
        }
        let rad = (rad / (1. + explode)).max(sz);
        let depth = if three { rad * 0.2 } else { 0. };
        cy -= depth / 2.;
        let rings: Vec<usize> = if c.kind == Doughnut {
            (0..c.series.len()).collect()
        } else {
            vec![0]
        };
        let hole = if c.kind == Doughnut {
            o.hole_size_pct.unwrap_or(50).clamp(10, 90) as f32 / 100.
        } else {
            0.
        };
        let start = (o.first_slice_angle.unwrap_or(0) % 360) as f32 * PI / 180. - FRAC_PI_2;
        let mut slices = vec![];
        for (k, &s) in rings.iter().enumerate() {
            let vals: Vec<f64> = (0..c.series[s].values.len())
                .map(|j| self.value(s, j).unwrap_or(0.).abs())
                .collect();
            let total: f64 = vals.iter().sum();
            if total <= 0. {
                continue;
            }
            // Pie of pie moves the last third into a second pie, joined to an
            // "Other" slice that faces it.
            let split = if ofpie && vals.len() > 1 {
                vals.len() - (vals.len() / 3).max(1)
            } else {
                vals.len()
            };
            let rest: f64 = vals[split..].iter().sum();
            let n = rings.len() as f32;
            let ring = (
                hole + (1. - hole) * k as f32 / n,
                hole + (1. - hole) * (k + 1) as f32 / n,
            );
            let mut t = if ofpie {
                (PI as f64 * rest / total) as f32
            } else {
                start
            };
            let items = (0..split).map(|j| (Some(j), vals[j]));
            for (j, v) in items.chain((split < vals.len()).then_some((None, rest))) {
                let sweep = TAU * (v / total) as f32;
                let mid = t + sweep / 2.;
                let off = explode * rad;
                // "Other" is coloured as the point after the last.
                let color = match j {
                    Some(j) => self.dpt(s, j, self.b.accent(j)),
                    None => self.b.accent(vals.len()),
                };
                slices.push(Slice {
                    s,
                    j,
                    v,
                    share: v / total,
                    c: (cx + off * mid.cos(), cy + off * mid.sin() * squash),
                    rad: (rad, rad * squash),
                    ring,
                    span: (t, sweep),
                    color,
                });
                t += sweep;
            }
            if ofpie && rest > 0. {
                let (cx2, r2) = (r[0] + r[2] * 0.78, rad * 0.65);
                let h = (PI as f64 * rest / total) as f32;
                let (ex, ey) = (cx + rad * h.cos(), rad * h.sin());
                self.line(seg((ex, cy - ey), (cx2, cy - r2)), MUTED, 0.6);
                self.line(seg((ex, cy + ey), (cx2, cy + r2)), MUTED, 0.6);
                let mut t = -FRAC_PI_2;
                for (j, v) in vals.iter().enumerate().skip(split) {
                    let sweep = TAU * (v / rest) as f32;
                    slices.push(Slice {
                        s,
                        j: Some(j),
                        v: *v,
                        share: v / total,
                        c: (cx2, cy),
                        rad: (r2, r2),
                        ring: (0., 1.),
                        span: (t, sweep),
                        color: self.dpt(s, j, self.b.accent(j)),
                    });
                    t += sweep;
                }
            }
        }
        if three {
            for sl in &slices {
                self.rim(sl.c, sl.rad, depth, sl.span, sl.color)
            }
        }
        for sl in &slices {
            self.wedge(sl.c, sl.rad, sl.ring, sl.span, sl.color)
        }
        let Some(d) = d else { return };
        for sl in &slices {
            let cat = match sl.j {
                Some(j) => c.series[sl.s].categories.get(j).map_or("", String::as_str),
                None => "Other",
            };
            let text = self.dl_text(d, (sl.s, cat), sl.v, Some(sl.share), None);
            let mid = sl.span.0 + sl.span.1 / 2.;
            let ((cs, sn), (rx, ry), (inner, outer)) = ((mid.cos(), mid.sin()), sl.rad, sl.ring);
            let at = |k: f32| (sl.c.0 + rx * k * cs, sl.c.1 + ry * k * sn);
            if outside {
                // A callout outside the slice with a leader line from its rim.
                let (p1, p2) = (at(outer), at(outer + 0.12));
                let dir = if cs >= 0. { 1. } else { -1. };
                let p3 = (p2.0 + dir * sz * 0.6, p2.1);
                self.line(polyline(&[p1, p2, p3]), MUTED, 0.6);
                let x = p3.0 + dir * (tw(&text, fs) / 2. + sz * 0.5);
                self.tag(&text, (x, p3.1), fs);
            } else {
                let k = if inner > 0. {
                    (inner + outer) / 2.
                } else {
                    0.62 * outer
                };
                self.tag(&text, at(k), fs);
            }
        }
    }

    /// A slice or ring sector, with radii as fractions of the ellipse.
    fn wedge(
        &mut self,
        (cx, cy): Pt,
        (rx, ry): Pt,
        (inner, outer): (f32, f32),
        (t, sweep): (f32, f32),
        color: Color,
    ) {
        let at = |k: f32, a: f32| (cx + rx * k * a.cos(), cy + ry * k * a.sin());
        let (p0, p1) = (at(outer, t), at(inner, t + sweep));
        let mut path = vec![MoveTo(p0.0, p0.1)];
        arc(&mut path, (cx, cy), (rx * outer, ry * outer), t, sweep);
        path.push(LineTo(p1.0, p1.1));
        if inner > 0. {
            arc(
                &mut path,
                (cx, cy),
                (rx * inner, ry * inner),
                t + sweep,
                -sweep,
            );
        }
        path.push(Close);
        self.fill(path.clone(), color);
        self.line(path, WHITE, 0.75);
    }

    /// The front-facing wall of a 3D pie slice, between 0 and pi on the ellipse.
    fn rim(
        &mut self,
        (cx, cy): Pt,
        (rx, ry): Pt,
        depth: f32,
        (t, sweep): (f32, f32),
        color: Color,
    ) {
        let t = t.rem_euclid(TAU);
        for turn in [0., TAU] {
            let (a, b) = ((t - turn).max(0.), (t + sweep - turn).min(PI));
            if b <= a {
                continue;
            }
            let mut path = vec![MoveTo(cx + rx * a.cos(), cy + ry * a.sin())];
            arc(&mut path, (cx, cy), (rx, ry), a, b - a);
            path.push(LineTo(cx + rx * b.cos(), cy + ry * b.sin() + depth));
            arc(&mut path, (cx, cy + depth), (rx, ry), b, a - b);
            path.push(Close);
            self.fill(path, shade(color, 0.7));
        }
    }

    fn radar(&mut self, r: [f32; 4]) {
        let (c, sz) = (self.c, self.sz);
        let fs = sz * 0.85;
        let n = c.series.iter().map(|s| s.values.len()).max().unwrap_or(0);
        if n == 0 {
            return;
        }
        let spec = c.axes.iter().find(|a| a.kind == ChartAxisKind::Value);
        let code = spec.and_then(|s| s.num_fmt.as_deref());
        let mut range = (f64::INFINITY, f64::NEG_INFINITY);
        for s in 0..c.series.len() {
            (0..n)
                .filter_map(|j| self.value(s, j))
                .for_each(|v| widen(&mut range, v));
        }
        let y = Scale::new(range, spec, false, false);
        let (cx, cy) = (r[0] + r[2] / 2., r[1] + r[3] / 2.);
        let rad = (r[2].min(r[3]) / 2. - sz * 1.6).max(sz);
        let at = |j: usize, k: f32| {
            let a = -FRAC_PI_2 + TAU * j as f32 / n as f32;
            (cx + rad * k * a.cos(), cy + rad * k * a.sin())
        };
        if spec.is_none_or(|s| s.major_gridlines) {
            for t in y.ticks() {
                let web: Vec<Pt> = (0..n).map(|j| at(j, y.frac(t))).collect();
                self.line(polygon(&web), GRID, 0.6);
            }
        }
        for (j, name) in cat_labels(&c.series[0], n, None).iter().enumerate() {
            let (x, yy) = at(j, 1.);
            self.line(seg((cx, cy), (x, yy)), GRID, 0.6);
            let (dx, dy) = ((x - cx) / rad, (yy - cy) / rad);
            let w = tw(name, fs) / 2. + sz * 0.3;
            self.tag(name, (x + dx * w, yy + dy * sz * 0.9), fs);
        }
        if shown(spec) {
            for t in y.ticks() {
                let (x, yy) = at(0, y.frac(t));
                self.tag(&fmt(t, code), (x - sz * 1.2, yy), sz * 0.75);
            }
        }
        for s in 0..c.series.len() {
            let color = self.color(s);
            let pts: Vec<(usize, Pt)> = (0..n)
                .filter_map(|j| Some((j, at(j, y.frac(self.value(s, j)?)))))
                .collect();
            if pts.len() > 1 {
                let web: Vec<Pt> = pts.iter().map(|p| p.1).collect();
                self.line(polygon(&web), color, sz * 0.18);
            }
            for (j, (x, yy)) in pts {
                self.fill(ellipse(x, yy, sz * 0.22, sz * 0.22), self.dpt(s, j, color));
                let (v, r) = (self.value(s, j).unwrap_or(0.), [x, yy, 0., 0.]);
                let (xv, cf, bar) = (j as f64 + 1., 0., false);
                (self.marks).push(Mark {
                    s,
                    j,
                    v,
                    x: xv,
                    top: v,
                    cf,
                    g: 0,
                    r,
                    bar,
                });
            }
        }
        let all: Vec<usize> = (0..c.series.len()).collect();
        self.labels(false, [code, None], &all);
    }

    /// Squarified rectangles: groups of the outermost category level, then
    /// their leaves, labelled where the name fits.
    fn treemap(&mut self, r: [f32; 4]) {
        let (c, sz) = (self.c, self.sz);
        let fs = sz * 0.8;
        let s0 = &c.series[0];
        let paths = paths(s0);
        let tops = tops(&paths);
        let nested = !s0.multi_level_categories.is_empty();
        let d = c.data_labels.as_ref().filter(|d| d.show_value && !d.delete);
        let leaves: Vec<(usize, usize, f64)> = (0..paths.len())
            .filter_map(|j| {
                let v = self.value(0, j)?;
                let g = tops.iter().position(|t| *t == paths[j][0]).unwrap_or(0);
                (v > 0.).then_some((g, j, v))
            })
            .collect();
        let sums: Vec<(usize, f64)> = (0..tops.len())
            .map(|g| (g, leaves.iter().filter(|l| l.0 == g).map(|l| l.2).sum()))
            .collect();
        for (g, gr) in squarify(&sums, r) {
            let color = self.b.accent(g);
            let head = if nested { fs * 1.6 } else { 0. };
            let inner = [gr[0], gr[1] + head, gr[2], (gr[3] - head).max(0.)];
            if nested {
                self.fill(rect(gr), shade(color, 0.8))
            }
            let mine: Vec<(usize, f64)> = (leaves.iter())
                .filter(|l| l.0 == g)
                .map(|l| (l.1, l.2))
                .collect();
            for (j, lr) in squarify(&mine, inner) {
                self.fill(rect(lr), self.dpt(0, j, color));
                self.line(rect(lr), WHITE, 1.);
                let name = paths[j].last().cloned().unwrap_or_default();
                let text = match d {
                    Some(d) => format!(
                        "{name} {}",
                        fmt(
                            mine.iter().find(|m| m.0 == j).map_or(0., |m| m.1),
                            d.num_fmt.as_deref()
                        )
                    ),
                    None => name,
                };
                if tw(&text, fs) < lr[2] && fs * 1.4 < lr[3] {
                    self.tag_in(&text, (lr[0] + lr[2] / 2., lr[1] + lr[3] / 2.), fs, WHITE)
                }
            }
            if nested {
                self.tag_in(&tops[g], (gr[0] + gr[2] / 2., gr[1] + head / 2.), fs, WHITE);
                self.line(rect(gr), WHITE, 2.);
            }
        }
    }

    /// Concentric rings from the outermost category level inwards to the
    /// leaves, each sector's sweep proportional to its leaves' total.
    fn sunburst(&mut self, r: [f32; 4]) {
        let (c, sz) = (self.c, self.sz);
        let fs = sz * 0.8;
        let paths = paths(&c.series[0]);
        let tops = tops(&paths);
        let vals: Vec<f64> = (0..paths.len())
            .map(|j| self.value(0, j).unwrap_or(0.).max(0.))
            .collect();
        let total: f64 = vals.iter().sum();
        let Some(levels) = paths.first().map(Vec::len).filter(|_| total > 0.) else {
            return;
        };
        let centre = (r[0] + r[2] / 2., r[1] + r[3] / 2.);
        let rad = (r[2].min(r[3]) / 2.).max(sz);
        let (hole, ring) = (rad * 0.2, rad * 0.8 / levels as f32);
        for d in 0..levels {
            let (mut j, mut t) = (0, -FRAC_PI_2);
            while j < paths.len() {
                let mut k = j;
                while k < paths.len() && paths[k][..=d] == paths[j][..=d] {
                    k += 1
                }
                let sweep = TAU * (vals[j..k].iter().sum::<f64>() / total) as f32;
                let name = &paths[j][d];
                if sweep > 0. && !name.is_empty() {
                    let g = tops.iter().position(|t| *t == paths[j][0]).unwrap_or(0);
                    let color = tint(self.b.accent(g), 0.2 * d as f32);
                    let (a, b) = (hole + ring * d as f32, hole + ring * (d + 1) as f32);
                    self.wedge(centre, (1., 1.), (a, b), (t, sweep), color);
                    let (mid, m) = (t + sweep / 2., (a + b) / 2.);
                    if sweep * m > tw(name, fs) + sz {
                        let at = (centre.0 + m * mid.cos(), centre.1 + m * mid.sin());
                        self.tag_in(name, at, fs, WHITE)
                    }
                }
                t += sweep;
                j = k;
            }
        }
    }

    /// Centred bars tapering into the next stage, labelled with the value and
    /// its share of the first stage.
    fn funnel(&mut self, r: [f32; 4]) {
        let (c, sz) = (self.c, self.sz);
        let fs = sz * 0.85;
        let s0 = &c.series[0];
        let vals: Vec<f64> = (0..s0.values.len())
            .map(|j| self.value(0, j).unwrap_or(0.).max(0.))
            .collect();
        let max = vals.iter().copied().fold(0., f64::max);
        if max <= 0. {
            return;
        }
        let cats = cat_labels(s0, vals.len(), None);
        let axis = c.axes.iter().find(|a| a.kind != ChartAxisKind::Value);
        let lw = if shown(axis) {
            cats.iter()
                .map(|s| tw(s, fs))
                .fold(0., f32::max)
                .min(r[2] * 0.3)
                + sz * 0.6
        } else {
            0.
        };
        let (full, slot) = (r[2] - lw, r[3] / vals.len() as f32);
        let cx = r[0] + lw + full / 2.;
        let d = c.data_labels.as_ref().filter(|d| !d.delete);
        let color = self.color(0);
        for (j, &v) in vals.iter().enumerate() {
            let (y, h) = (r[1] + slot * j as f32 + slot * 0.1, slot * 0.8);
            let w0 = full * (v / max) as f32;
            let w1 = vals
                .get(j + 1)
                .map_or(w0, |n| full * (n / max) as f32)
                .min(w0);
            let shape = [
                (cx - w0 / 2., y),
                (cx + w0 / 2., y),
                (cx + w1 / 2., y + h),
                (cx - w1 / 2., y + h),
            ];
            self.fill(polygon(&shape), self.dpt(0, j, color));
            if d.is_none_or(|d| d.show_value) {
                let mut text = fmt(v, d.and_then(|d| d.num_fmt.as_deref()));
                if vals[0] > 0. {
                    text = format!("{text} ({})", fmt(v / vals[0], Some("0%")))
                }
                let ink = if tw(&text, fs) < w1 { WHITE } else { INK };
                self.tag_in(&text, (cx, y + h / 2.), fs, ink);
            }
            if lw > 0. {
                self.tag(&cats[j], (r[0] + lw / 2., y + h / 2.), fs)
            }
        }
    }

    /// A value axis over category slots for the ChartEx column families.
    fn ex_frame(
        &mut self,
        r: [f32; 4],
        cats: Vec<String>,
        range: (f64, f64),
        zero: bool,
    ) -> (Axes<'a>, Frame, Scale) {
        let c = self.c;
        let cat = c.axes.iter().find(|a| a.kind != ChartAxisKind::Value);
        let val = c.axes.iter().find(|a| a.kind == ChartAxisKind::Value);
        let y = Scale::new(range, val, zero, true);
        let a = Axes {
            horiz: false,
            n: cats.len().max(1),
            cats,
            tiers: &[],
            cat,
            x: None,
            y: [Some(y), None],
            yspec: [val, None],
            pct: [false; 2],
            depth: 0.,
        };
        let f = self.layout(&a, r);
        self.grid(&a, &f);
        (a, f, y)
    }

    fn ex_axes(&mut self, r: [f32; 4]) {
        let c = self.c;
        let s0 = &c.series[0];
        match c.kind {
            Waterfall => {
                // Running-total bars, coloured by direction, joined by connectors.
                let vals: Vec<f64> = (0..s0.values.len())
                    .map(|j| self.value(0, j).unwrap_or(0.))
                    .collect();
                let mut run = 0.;
                let bars: Vec<(f64, f64)> = (vals.iter())
                    .map(|v| {
                        let b = run;
                        run += v;
                        (b, run)
                    })
                    .collect();
                let mut range = (0f64, 0f64);
                for &(b, t) in &bars {
                    widen(&mut range, b);
                    widen(&mut range, t)
                }
                let cats = cat_labels(s0, vals.len(), None);
                let (a, f, y) = self.ex_frame(r, cats, range, true);
                let bw = 0.6 / f.n as f32;
                for (j, &(b, t)) in bars.iter().enumerate() {
                    let c0 = f.slot(j as f32) - bw / 2.;
                    let rr = f.rect(c0, c0 + bw, y.frac(b), y.frac(t));
                    let color = self.dpt(0, j, self.b.accent(usize::from(t < b)));
                    self.fill(rect(rr), color);
                    let (x, cf) = (j as f64 + 1., c0 + bw / 2.);
                    (self.marks).push(Mark {
                        s: 0,
                        j,
                        v: vals[j],
                        x,
                        top: t,
                        cf,
                        g: 0,
                        r: rr,
                        bar: true,
                    });
                    if j + 1 < bars.len() {
                        let next = f.slot(j as f32 + 1.) - bw / 2.;
                        self.line(
                            seg(f.at(c0 + bw, y.frac(t)), f.at(next, y.frac(t))),
                            MUTED,
                            0.6,
                        );
                    }
                }
                self.axes(&a, &f, r);
                self.labels(false, [None; 2], &[0]);
            }
            Histogram => {
                // Adjacent bins of Scott's normal reference width.
                let mut data: Vec<f64> = (c.series.iter())
                    .flat_map(|s| s.values.iter().flatten().copied())
                    .filter(|v| v.is_finite())
                    .collect();
                if data.is_empty() {
                    return;
                }
                data.sort_by(f64::total_cmp);
                let (lo, hi, k) = (data[0], data[data.len() - 1], data.len() as f64);
                let mean = data.iter().sum::<f64>() / k;
                let sd = (data.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / k).sqrt();
                let scott = 3.5 * sd / k.cbrt();
                let bins = if scott > 0. && hi > lo {
                    ((hi - lo) / scott).ceil().clamp(1., 64.) as usize
                } else {
                    1
                };
                let width = if hi > lo {
                    scott.max((hi - lo) / bins as f64)
                } else {
                    1.
                };
                let mut counts = vec![0usize; bins];
                for v in &data {
                    let i = ((v - lo) / width).ceil() as usize;
                    counts[i.saturating_sub(1).min(bins - 1)] += 1;
                }
                let cats = (0..bins)
                    .map(|i| {
                        let (a, b) = (lo + width * i as f64, lo + width * (i + 1) as f64);
                        let open = if i == 0 { '[' } else { '(' };
                        format!(
                            "{open}{}, {}]",
                            fmt(a, Some("#,##0.##")),
                            fmt(b, Some("#,##0.##"))
                        )
                    })
                    .collect();
                let most = counts.iter().copied().max().unwrap_or(0) as f64;
                let (a, f, y) = self.ex_frame(r, cats, (0., most), true);
                let color = self.color(0);
                for (j, &n) in counts.iter().enumerate() {
                    let (c0, n) = (j as f32 / bins as f32, n as f64);
                    let rr = f.rect(c0, c0 + 1. / bins as f32, y.frac(0.), y.frac(n));
                    self.fill(rect(rr), color);
                    self.line(rect(rr), WHITE, 0.75);
                    let (x, cf) = (j as f64 + 1., f.slot(j as f32));
                    (self.marks).push(Mark {
                        s: 0,
                        j,
                        v: n,
                        x,
                        top: n,
                        cf,
                        g: 0,
                        r: rr,
                        bar: true,
                    });
                }
                self.axes(&a, &f, r);
                self.labels(false, [None; 2], &[0]);
            }
            _ => self.boxes(r),
        }
    }

    /// Box and whisker: per category, each series' quartile box, median,
    /// mean cross, whiskers to the last points within 1.5 IQR, and outliers.
    fn boxes(&mut self, r: [f32; 4]) {
        let (c, e) = (self.c, self.sz * 0.25);
        let keyed = c
            .series
            .iter()
            .any(|s| s.categories.iter().any(|x| !x.is_empty()));
        let mut cats: Vec<String> = vec![];
        for x in c.series.iter().flat_map(|s| &s.categories) {
            if !cats.contains(x) {
                cats.push(x.clone())
            }
        }
        if !keyed {
            cats = vec![String::new()]
        }
        let groups: Vec<Vec<Vec<f64>>> = (cats.iter())
            .map(|k| {
                (c.series.iter())
                    .map(|s| {
                        let mut v: Vec<f64> = (s.values.iter().enumerate())
                            .filter(|(j, _)| !keyed || s.categories.get(*j) == Some(k))
                            .filter_map(|(_, v)| v.filter(|v| v.is_finite()))
                            .collect();
                        v.sort_by(f64::total_cmp);
                        v
                    })
                    .collect()
            })
            .collect();
        let mut range = (f64::INFINITY, f64::NEG_INFINITY);
        groups
            .iter()
            .flatten()
            .flatten()
            .for_each(|&v| widen(&mut range, v));
        let (a, f, y) = self.ex_frame(r, cats, range, false);
        let slot = 1. / f.n as f32;
        let bw = slot * 0.6 / c.series.len() as f32;
        for (j, row) in groups.iter().enumerate() {
            for (s, v) in row.iter().enumerate().filter(|(_, v)| !v.is_empty()) {
                let color = self.color(s);
                let (q1, med, q3) = (quantile(v, 0.25), quantile(v, 0.5), quantile(v, 0.75));
                let fence = 1.5 * (q3 - q1);
                let lo = v.iter().copied().find(|x| *x >= q1 - fence).unwrap_or(q1);
                let hi = v
                    .iter()
                    .rev()
                    .copied()
                    .find(|x| *x <= q3 + fence)
                    .unwrap_or(q3);
                let c0 = j as f32 * slot + slot * 0.2 + s as f32 * bw;
                let cm = c0 + bw / 2.;
                let p = |cf: f32, val: f64| f.at(cf, y.frac(val));
                self.line(seg(p(cm, lo), p(cm, q1)), INK, 0.75);
                self.line(seg(p(cm, q3), p(cm, hi)), INK, 0.75);
                for w in [lo, hi] {
                    self.line(seg(p(cm - bw / 4., w), p(cm + bw / 4., w)), INK, 0.75)
                }
                let rr = f.rect(c0, c0 + bw, y.frac(q1), y.frac(q3));
                self.fill(rect(rr), color);
                self.line(rect(rr), shade(color, 0.6), 0.75);
                self.line(seg(p(c0, med), p(c0 + bw, med)), WHITE, 1.2);
                let (mx, my) = p(cm, v.iter().sum::<f64>() / v.len() as f64);
                let cross = vec![
                    MoveTo(mx - e, my - e),
                    LineTo(mx + e, my + e),
                    MoveTo(mx - e, my + e),
                    LineTo(mx + e, my - e),
                ];
                self.line(cross, INK, 1.);
                for o in v.iter().filter(|x| **x < lo || **x > hi) {
                    let (ox, oy) = p(cm, *o);
                    self.line(ellipse(ox, oy, e, e), color, 0.75)
                }
            }
        }
        self.axes(&a, &f, r);
    }
}

fn stacked(p: &ChartPlot) -> bool {
    matches!(p.grouping, Some(Stacked | PercentStacked))
}
fn xy(kind: bitefoundry_pptx::ChartKind) -> bool {
    matches!(kind, Scatter | Bubble)
}
fn shown(axis: Option<&ChartAxisSpec>) -> bool {
    axis.is_none_or(|a| !a.delete)
}
fn widen(r: &mut (f64, f64), v: f64) {
    *r = (r.0.min(v), r.1.max(v))
}
/// The X value of a point, or its 1-based index without one.
fn x_of(s: &ChartSeriesData, j: usize) -> f64 {
    let x = s.x_values.get(j).copied().flatten();
    x.filter(|x| x.is_finite()).unwrap_or(j as f64 + 1.)
}
/// Category labels, numbered without a category cache; with an axis number
/// format, numeric categories (dates arrive as serials) are formatted.
fn cat_labels(s: &ChartSeriesData, n: usize, code: Option<&str>) -> Vec<String> {
    (0..n)
        .map(|j| match s.categories.get(j) {
            Some(c) => match (code, c.trim().parse::<f64>()) {
                (Some(_), Ok(v)) => fmt(v, code),
                _ => c.clone(),
            },
            None => (j + 1).to_string(),
        })
        .collect()
}
/// Each point's category path from the outermost level in; a blank label
/// continues the group above it.
fn paths(s: &ChartSeriesData) -> Vec<Vec<String>> {
    let levels: Vec<&Vec<String>> = (s.multi_level_categories.iter().rev())
        .chain([&s.categories])
        .collect();
    let mut path = vec![String::new(); levels.len()];
    (0..s.values.len())
        .map(|j| {
            for (d, l) in levels.iter().enumerate() {
                if let Some(x) = l.get(j).filter(|x| !x.is_empty()) {
                    path[d].clone_from(x);
                    path[d + 1..].iter_mut().for_each(String::clear);
                }
            }
            path.clone()
        })
        .collect()
}
fn tops(paths: &[Vec<String>]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for t in paths.iter().filter_map(|p| p.first()) {
        if !out.contains(t) {
            out.push(t.clone())
        }
    }
    out
}

/// Squarified treemap layout: largest first, each row along the shorter side
/// grows while that improves its worst aspect ratio.
fn squarify(items: &[(usize, f64)], r: [f32; 4]) -> Vec<(usize, [f32; 4])> {
    let mut items: Vec<(usize, f64)> = items.iter().copied().filter(|i| i.1 > 0.).collect();
    items.sort_by(|a, b| b.1.total_cmp(&a.1));
    let total: f64 = items.iter().map(|i| i.1).sum();
    let mut out = vec![];
    if total <= 0. {
        return out;
    }
    let scale = f64::from(r[2] * r[3]) / total;
    let [mut x, mut y, mut w, mut h] = r;
    let mut rest = &items[..];
    while !rest.is_empty() {
        let side = f64::from(w.min(h)).max(1e-6);
        let worst = |row: &[(usize, f64)]| {
            let s: f64 = row.iter().map(|i| i.1 * scale).sum();
            let (big, small) = (row[0].1 * scale, row[row.len() - 1].1 * scale);
            (side * side * big / (s * s)).max(s * s / (side * side * small))
        };
        let mut k = 1;
        while k < rest.len() && worst(&rest[..=k]) <= worst(&rest[..k]) {
            k += 1
        }
        let area: f64 = rest[..k].iter().map(|i| i.1 * scale).sum();
        let thick = (area / side) as f32;
        let mut at = 0.;
        for &(id, v) in &rest[..k] {
            let len = (v * scale / area * side) as f32;
            out.push(if w >= h {
                (id, [x, y + at, thick, len])
            } else {
                (id, [x + at, y, len, thick])
            });
            at += len;
        }
        if w >= h {
            (x, w) = (x + thick, w - thick)
        } else {
            (y, h) = (y + thick, h - thick)
        }
        rest = &rest[k..];
    }
    out
}

/// QUARTILE.EXC, Office's default for box and whisker charts, held to the
/// data at the ends of small sets. The values are sorted.
fn quantile(v: &[f64], q: f64) -> f64 {
    let pos = (q * (v.len() + 1) as f64 - 1.).clamp(0., (v.len() - 1) as f64);
    let i = pos as usize;
    v[i] + (v.get(i + 1).unwrap_or(&v[i]) - v[i]) * pos.fract()
}

/// A fitted trendline: polynomial coefficients from the constant up, or
/// [a, b] of a·e^(bx), a + b·ln x and a·x^b.
struct Fit {
    kind: &'static str,
    c: Vec<f64>,
}

fn fit(kind: &str, order: usize, pts: &[(f64, f64)]) -> Option<Fit> {
    let (xs, ys): (Vec<f64>, Vec<f64>) = pts.iter().copied().unzip();
    let ln = |v: &[f64]| {
        (v.iter().all(|v| *v > 0.)).then(|| v.iter().map(|v| v.ln()).collect::<Vec<_>>())
    };
    let (kind, c) = match kind {
        "linear" => ("poly", lsq(&xs, &ys, 1)?),
        "poly" => ("poly", lsq(&xs, &ys, order.clamp(2, 6))?),
        "exp" => ("exp", lsq(&xs, &ln(&ys)?, 1)?),
        "log" => ("log", lsq(&ln(&xs)?, &ys, 1)?),
        "power" => ("power", lsq(&ln(&xs)?, &ln(&ys)?, 1)?),
        _ => return None,
    };
    let c = if matches!(kind, "exp" | "power") {
        vec![c[0].exp(), c[1]]
    } else {
        c
    };
    Some(Fit { kind, c })
}

impl Fit {
    fn at(&self, x: f64) -> f64 {
        let c = &self.c;
        match self.kind {
            "exp" => c[0] * (c[1] * x).exp(),
            "log" => c[0] + c[1] * x.ln(),
            "power" => c[0] * x.powf(c[1]),
            _ => c.iter().rev().fold(0., |acc, k| acc * x + k),
        }
    }
    /// R² on the scale the fit was made in, as Office reports it.
    fn r2(&self, pts: &[(f64, f64)]) -> f64 {
        let t = |y: f64| {
            if matches!(self.kind, "exp" | "power") {
                y.ln()
            } else {
                y
            }
        };
        let mean = pts.iter().map(|p| t(p.1)).sum::<f64>() / pts.len() as f64;
        let (res, tot) = pts.iter().fold((0., 0.), |(r, s), &(x, y)| {
            (
                r + (t(y) - t(self.at(x))).powi(2),
                s + (t(y) - mean).powi(2),
            )
        });
        if tot > 0. {
            1. - res / tot
        } else {
            1.
        }
    }
    fn equation(&self) -> String {
        let n = |v: f64| fmt(v, Some("0.####"));
        let c = &self.c;
        match self.kind {
            "exp" => format!("y = {}e^({}x)", n(c[0]), n(c[1])),
            "log" => format!("y = {}ln(x) {}", n(c[1]), signed(c[0], "")),
            "power" => format!("y = {}x^{}", n(c[0]), n(c[1])),
            _ => {
                let mut s = String::from("y =");
                for (i, &k) in c.iter().enumerate().rev() {
                    let x = match i {
                        0 => String::new(),
                        1 => "x".into(),
                        2 => "x²".into(),
                        3 => "x³".into(),
                        _ => format!("x^{i}"),
                    };
                    if i + 1 == c.len() {
                        s += &format!(" {}{x}", n(k))
                    } else {
                        s += &format!(" {}", signed(k, &x))
                    }
                }
                s
            }
        }
    }
}

fn signed(k: f64, x: &str) -> String {
    let sign = if k < 0. { '-' } else { '+' };
    format!("{sign} {}{x}", fmt(k.abs(), Some("0.####")))
}

/// Least squares polynomial coefficients, constant first.
fn lsq(xs: &[f64], ys: &[f64], deg: usize) -> Option<Vec<f64>> {
    let k = deg + 1;
    if xs.len() < k {
        return None;
    }
    let mut m = vec![vec![0.; k + 1]; k];
    for (&x, &y) in xs.iter().zip(ys) {
        for (r, row) in m.iter_mut().enumerate() {
            for (c, cell) in row.iter_mut().take(k).enumerate() {
                *cell += x.powi((r + c) as i32)
            }
            row[k] += y * x.powi(r as i32);
        }
    }
    for col in 0..k {
        let p = (col..k).max_by(|&a, &b| m[a][col].abs().total_cmp(&m[b][col].abs()))?;
        if m[p][col].abs() < 1e-12 {
            return None;
        }
        m.swap(col, p);
        let pivot = m[col].clone();
        for (_, row) in m.iter_mut().enumerate().filter(|(r, _)| *r != col) {
            let f = row[col] / pivot[col];
            for (a, b) in row.iter_mut().zip(&pivot).skip(col) {
                *a -= f * b
            }
        }
    }
    Some(
        m.iter()
            .enumerate()
            .map(|(r, row)| row[k] / row[r])
            .collect(),
    )
}

fn seg(a: Pt, b: Pt) -> Vec<PathCmd> {
    vec![MoveTo(a.0, a.1), LineTo(b.0, b.1)]
}
fn polyline(pts: &[Pt]) -> Vec<PathCmd> {
    (pts.iter().enumerate())
        .map(|(i, &(x, y))| if i == 0 { MoveTo(x, y) } else { LineTo(x, y) })
        .collect()
}
/// A Catmull-Rom spline through the points, as cubic Béziers.
fn curve(pts: &[Pt]) -> Vec<PathCmd> {
    let mut path = vec![MoveTo(pts[0].0, pts[0].1)];
    for i in 0..pts.len() - 1 {
        let (a, b, c) = (pts[i.saturating_sub(1)], pts[i], pts[i + 1]);
        let d = pts[(i + 2).min(pts.len() - 1)];
        path.push(CubicTo(
            b.0 + (c.0 - a.0) / 6.,
            b.1 + (c.1 - a.1) / 6.,
            c.0 - (d.0 - b.0) / 6.,
            c.1 - (d.1 - b.1) / 6.,
            c.0,
            c.1,
        ));
    }
    path
}
fn shade([r, g, b, a]: Color, k: f32) -> Color {
    let s = |v: u8| (f32::from(v) * k) as u8;
    [s(r), s(g), s(b), a]
}
fn tint([r, g, b, a]: Color, k: f32) -> Color {
    let t = |v: u8| (f32::from(v) + (255. - f32::from(v)) * k) as u8;
    [t(r), t(g), t(b), a]
}
/// Approximate width of a label, wide characters counting double.
fn tw(s: &str, size: f32) -> f32 {
    s.width() as f32 * size * 0.55
}

/// A value under an Excel number format: positive, negative and zero
/// sections, quoted and escaped literals, digit placeholders with thousands
/// separators and scaling commas, percent, scientific, and dates and times
/// from 1900-system serials.
fn fmt(v: f64, code: Option<&str>) -> String {
    let Some(code) = code.filter(|c| !c.is_empty() && !c.eq_ignore_ascii_case("general")) else {
        return general(v);
    };
    let toks: Vec<Vec<Tok>> = tokens(code);
    let (toks, v, minus) = match toks.len() {
        n if v < 0. && n > 1 => (&toks[1], -v, false),
        n if v == 0. && n > 2 => (&toks[2], v, false),
        _ => (&toks[0], v.abs(), v < 0.),
    };
    if toks.iter().any(|t| matches!(t, Tok::Date(_))) {
        return date(v, toks);
    }
    let pct = toks.iter().filter(|t| matches!(t, Tok::Pct)).count();
    let v = v * 100f64.powi(pct as i32);
    let mut done = false;
    let mut out = String::new();
    for t in toks {
        match t {
            Tok::Lit(s) => out += s,
            Tok::Pct => out.push('%'),
            Tok::Num(p) if !done => {
                out += &number(v, p);
                done = true
            }
            _ => {}
        }
    }
    if minus {
        out.insert(0, '-')
    }
    out
}

enum Tok {
    Lit(String),
    Num(String),
    Date(String),
    Pct,
}

/// Each section of a format code as literals, number patterns and date parts.
fn tokens(code: &str) -> Vec<Vec<Tok>> {
    let ch: Vec<char> = code.chars().collect();
    let mut secs = vec![vec![]];
    let mut i = 0;
    let rest = |i: usize| ch[i..].iter().collect::<String>().to_ascii_lowercase();
    while i < ch.len() {
        let out: &mut Vec<Tok> = secs.last_mut().unwrap();
        let c = ch[i];
        let num = matches!(out.last(), Some(Tok::Num(_)));
        let lit = |out: &mut Vec<Tok>, s: &str| match out.last_mut() {
            Some(Tok::Lit(l)) => l.push_str(s),
            _ => out.push(Tok::Lit(s.into())),
        };
        i += 1;
        match c {
            ';' => secs.push(vec![]),
            '"' => {
                let s: String = ch[i..].iter().take_while(|c| **c != '"').collect();
                i += s.chars().count() + 1;
                lit(out, &s)
            }
            // An escaped character, or the width of one as a space.
            '\\' => {
                lit(out, &ch.get(i).map(char::to_string).unwrap_or_default());
                i += 1
            }
            '_' => {
                lit(out, " ");
                i += 1
            }
            '*' => i += 1,
            '[' => {
                let s: String = ch[i..].iter().take_while(|c| **c != ']').collect();
                i += s.chars().count() + 1;
                if let Some(cur) = s.strip_prefix('$') {
                    lit(out, cur.split('-').next().unwrap_or_default())
                }
            }
            '%' => out.push(Tok::Pct),
            '@' => out.push(Tok::Num("@".into())),
            '0' | '#' | '?' => match out.last_mut() {
                Some(Tok::Num(p)) => p.push(c),
                _ => out.push(Tok::Num(c.into())),
            },
            '.' | ',' if num || ch.get(i).is_some_and(|c| matches!(c, '0' | '#' | '?')) => {
                match out.last_mut() {
                    Some(Tok::Num(p)) => p.push(c),
                    _ => out.push(Tok::Num(c.into())),
                }
            }
            'E' | 'e' if num && ch.get(i).is_some_and(|c| matches!(c, '+' | '-')) => {
                if let Some(Tok::Num(p)) = out.last_mut() {
                    p.push('E');
                    p.push(ch[i]);
                }
                i += 1;
            }
            'a' | 'A' if rest(i - 1).starts_with("am/pm") => {
                out.push(Tok::Date("am/pm".into()));
                i += 4
            }
            'a' | 'A' if rest(i - 1).starts_with("a/p") => {
                out.push(Tok::Date("a/p".into()));
                i += 2
            }
            'y' | 'Y' | 'm' | 'M' | 'd' | 'D' | 'h' | 'H' | 's' | 'S' => {
                let mut s = c.to_ascii_lowercase().to_string();
                while ch.get(i).is_some_and(|n| n.eq_ignore_ascii_case(&c)) {
                    s.push(c.to_ascii_lowercase());
                    i += 1
                }
                out.push(Tok::Date(s))
            }
            _ => lit(out, &c.to_string()),
        }
    }
    secs
}

/// Digits under a pattern such as #,##0.00, 0.0E+00 or #,##0,, (thousands).
fn number(v: f64, pat: &str) -> String {
    if pat == "@" {
        return general(v);
    }
    let (mant, exp) = match pat.split_once('E') {
        Some((m, e)) => (m, Some(e)),
        None => (pat, None),
    };
    let (int, frac) = mant.split_once('.').unwrap_or((mant, ""));
    let (it, ft) = (int.trim_end_matches(','), frac.trim_end_matches(','));
    let scale = int.len() - it.len() + frac.len() - ft.len();
    let v = v / 1000f64.powi(scale as i32);
    let digits = |s: &str, set: &str| s.chars().filter(|c| set.contains(*c)).count();
    let (places, keep, min_int) = (digits(ft, "0#?"), digits(ft, "0"), digits(it, "0"));
    let show = |m: f64| {
        let k = 10f64.powi(places as i32);
        let s = format!("{:.places$}", (m * k).round() / k);
        let (i, f) = s.split_once('.').unwrap_or((&s, ""));
        let mut f = f.to_string();
        while f.len() > keep && f.ends_with('0') {
            f.pop();
        }
        let mut i = format!("{:0>min_int$}", i.trim_start_matches('0'));
        if it.contains(',') {
            i = thousands(&i)
        }
        if f.is_empty() {
            i
        } else {
            format!("{i}.{f}")
        }
    };
    let Some(e) = exp else { return show(v) };
    let mut x = if v > 0. { v.log10().floor() as i32 } else { 0 };
    let mut m = v / 10f64.powi(x);
    if show(m).starts_with("10") {
        (m, x) = (m / 10., x + 1)
    }
    let sign = if x < 0 {
        "-"
    } else if e.starts_with('+') {
        "+"
    } else {
        ""
    };
    let width = digits(e, "0#?").max(1);
    format!("{}E{sign}{:0width$}", show(m), x.abs())
}

fn thousands(i: &str) -> String {
    let n = i.len();
    let mut out = String::new();
    for (k, c) in i.chars().enumerate() {
        if k > 0 && (n - k).is_multiple_of(3) {
            out.push(',')
        }
        out.push(c)
    }
    out
}

/// Excel's General format: about ten significant digits, scientific for very
/// large or small magnitudes.
fn general(v: f64) -> String {
    let a = v.abs();
    if a != 0. && !(1e-9..1e11).contains(&a) {
        let x = a.log10().floor() as i32;
        let m = trim(format!("{:.2}", v / 10f64.powi(x)));
        let sign = if x < 0 { '-' } else { '+' };
        return format!("{m}E{sign}{:02}", x.abs());
    }
    let places = if a == 0. {
        0
    } else {
        (9 - a.log10().floor() as i32).clamp(0, 10) as usize
    };
    trim(format!("{v:.places$}"))
}
fn trim(s: String) -> String {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').into()
    } else {
        s
    }
}

/// A 1900-system serial under date and time parts; m is minutes after h or
/// before s.
fn date(v: f64, toks: &[Tok]) -> String {
    let mut days = v.floor() as i64;
    let mut secs = ((v - v.floor()) * 86400.).round() as i64;
    if secs >= 86400 {
        (days, secs) = (days + 1, 0)
    }
    // Serials before 1 March 1900 count from 31 December 1899 (Excel's 1900
    // leap year), later ones from 30 December.
    let unix = days - 25569 + i64::from(days < 61);
    let (y, mo, d) = civil(unix);
    let wd = (unix + 4).rem_euclid(7) as usize;
    let twelve = toks
        .iter()
        .any(|t| matches!(t, Tok::Date(s) if s.contains('/')));
    let (h, mi, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    let parts: Vec<&str> = (toks.iter())
        .filter_map(|t| match t {
            Tok::Date(s) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    let mut k: usize = 0;
    let mut out = String::new();
    for t in toks {
        let part = match t {
            Tok::Lit(s) => s.clone(),
            Tok::Pct => "%".into(),
            Tok::Num(_) => String::new(),
            Tok::Date(p) => {
                let near = |i: Option<usize>, c: char| {
                    i.and_then(|i| parts.get(i))
                        .is_some_and(|p| p.starts_with(c))
                };
                let minute = p.len() <= 2
                    && p.starts_with('m')
                    && (near(k.checked_sub(1), 'h') || near(Some(k + 1), 's'));
                k += 1;
                let pad = |n: i64| {
                    if p.len() > 1 {
                        format!("{n:02}")
                    } else {
                        n.to_string()
                    }
                };
                match p.as_str() {
                    _ if minute => pad(mi),
                    "y" | "yy" => format!("{:02}", y.rem_euclid(100)),
                    p if p.starts_with('y') => y.to_string(),
                    "m" | "mm" => pad(mo as i64),
                    "mmm" => MONTHS[mo - 1][..3].into(),
                    "mmmmm" => MONTHS[mo - 1][..1].into(),
                    p if p.starts_with('m') => MONTHS[mo - 1].into(),
                    "d" | "dd" => pad(d as i64),
                    "ddd" => DAYS[wd][..3].into(),
                    p if p.starts_with('d') => DAYS[wd].into(),
                    p if p.starts_with('h') => pad(if twelve { (h + 11) % 12 + 1 } else { h }),
                    p if p.starts_with('s') => pad(s),
                    "am/pm" => (if h < 12 { "AM" } else { "PM" }).into(),
                    _ => (if h < 12 { "A" } else { "P" }).into(),
                }
            }
        };
        out += &part;
    }
    out
}

/// Year, month and day of a day count from 1970-01-01 (Hinnant's algorithm).
fn civil(z: i64) -> (i64, usize, usize) {
    let z = z + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m as usize, d as usize)
}

#[cfg(test)]
mod tests {
    use super::fmt;

    #[test]
    fn excel_number_formats() {
        for (v, code, want) in [
            (1234.5, None, "1234.5"),
            (0.1 + 0.2, Some("General"), "0.3"),
            (2.5e12, None, "2.5E+12"),
            (-1234.5, Some("$#,##0"), "-$1,235"),
            (-1234.5, Some("#,##0.00;(#,##0.00)"), "(1,234.50)"),
            (0., Some("0;-0;\"zero\""), "zero"),
            (0.256, Some("0.0%"), "25.6%"),
            (1234567., Some("#,##0"), "1,234,567"),
            (2_500_000., Some("#,##0.0,,\"M\""), "2.5M"),
            (1234.5, Some("[$€-407]#,##0.00"), "€1,234.50"),
            (12345., Some("0.00E+00"), "1.23E+04"),
            (45658., Some("yyyy-mm-dd"), "2025-01-01"),
            (45689., Some("mmm yy"), "Feb 25"),
            (45658.75, Some("dddd h:mm AM/PM"), "Wednesday 6:00 PM"),
            (59., Some("m/d/yyyy"), "2/28/1900"),
        ] {
            assert_eq!(fmt(v, code), want, "{code:?}");
        }
    }
}
