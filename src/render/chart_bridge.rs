//! Charts use only cached slide data and ordinary scene operations.
use super::{
    geom_paths::{arc, ellipse, rect, PathCmd::*},
    scene::*,
};
use bitefoundry_pptx::{ChartGrouping, ChartKind, ChartSummary, ColorSpec};
use std::f32::consts::{FRAC_PI_2, TAU};

const INK: Color = [48, 58, 72, 255];
const GRID: Color = [219, 225, 232, 255];
const ACCENTS: [Color; 6] = [
    [57, 118, 189, 255],
    [226, 124, 53, 255],
    [69, 149, 115, 255],
    [140, 94, 173, 255],
    [45, 160, 185, 255],
    [204, 79, 96, 255],
];

impl Builder<'_> {
    fn accent(&self, i: usize) -> Color {
        let i = i % 6;
        self.color(&ColorSpec::Scheme(format!("accent{}", i + 1), vec![]))
            .unwrap_or(ACCENTS[i])
    }

    pub(super) fn chart(&mut self, c: &ChartSummary, w: f32, h: f32) {
        use ChartKind::*;
        let id = c.shape_id;
        let size = (h / 15.).min(w / 20.).min(11.);
        if size <= 0. {
            return;
        }
        if c.kind == Unsupported {
            let r = [0., 0., w, h];
            self.solid(rect(r), [237, 241, 246, 255]);
            self.stroke(rect(r), INK, 1.);
            self.label(
                id,
                c.raw_family
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Chart"),
                r,
                size,
                INK,
            );
            return;
        }
        self.solid(rect([0., 0., w, h]), [255; 4]);
        let top = if let Some(title) = &c.title {
            self.label(id, title, [0., 0., w, 2. * size], size * 1.25, INK);
            2.25 * size
        } else {
            size
        };
        let bottom = h - 3.6 * size;
        let left = 3.8 * size;
        let right = w - size;
        let (pw, ph) = (right - left, bottom - top);
        let n = c
            .series
            .iter()
            .map(|s| s.values.len())
            .max()
            .unwrap_or_default();
        if n == 0 {
            return;
        }
        let colors: Vec<_> = c
            .series
            .iter()
            .enumerate()
            .map(|(i, s)| {
                s.color
                    .as_ref()
                    .and_then(|v| self.color(v))
                    .unwrap_or_else(|| self.accent(i))
            })
            .collect();
        let circular = matches!(c.kind, Pie | Doughnut);
        let labels: Vec<_> = if circular {
            c.series[0].categories.iter().collect()
        } else {
            c.series.iter().map(|s| &s.name).collect()
        };
        let step = w / labels.len().max(1) as f32;
        for (i, label) in labels.iter().enumerate() {
            let color = if circular { self.accent(i) } else { colors[i] };
            let x = i as f32 * step + size / 2.;
            self.solid(rect([x, h - 1.3 * size, size * 0.8, size * 0.8]), color);
            self.label(
                id,
                label,
                [x + size, h - 1.8 * size, step - 2. * size, 1.8 * size],
                size,
                INK,
            );
        }
        if circular {
            let rings = if c.kind == Pie { 1 } else { c.series.len() };
            let (cx, cy, r) = (w / 2., (top + bottom) / 2., pw.min(ph) / 2.);
            for (i, series) in c.series.iter().take(rings).enumerate() {
                let total = series
                    .values
                    .iter()
                    .flatten()
                    .filter(|v| v.is_finite())
                    .map(|v| v.abs())
                    .sum::<f64>();
                if total == 0. {
                    continue;
                }
                let outer = r * (1. - 0.6 * i as f32 / rings as f32);
                let inner = if c.kind == Pie {
                    0.
                } else {
                    outer - 0.6 * r / rings as f32
                };
                let mut t = -FRAC_PI_2;
                for (j, value) in series.values.iter().enumerate() {
                    let sweep = TAU * (value.unwrap_or_default().abs() / total) as f32;
                    if !sweep.is_finite() || sweep <= 0. {
                        continue;
                    }
                    let mut path = vec![MoveTo(cx + outer * t.cos(), cy + outer * t.sin())];
                    arc(&mut path, (cx, cy), (outer, outer), t, sweep);
                    t += sweep;
                    path.push(LineTo(cx + inner * t.cos(), cy + inner * t.sin()));
                    if inner > 0. {
                        arc(&mut path, (cx, cy), (inner, inner), t, -sweep);
                    }
                    path.push(Close);
                    self.solid(path, self.accent(j));
                }
            }
            return;
        }
        let horizontal = c.kind == Bar;
        let scatter = c.kind == Scatter;
        let percent = c.grouping == Some(ChartGrouping::PercentStacked);
        let stacked = !scatter && (percent || c.grouping == Some(ChartGrouping::Stacked));
        let mut totals = vec![0.; n];
        if percent {
            for s in &c.series {
                for (sum, v) in totals.iter_mut().zip(&s.values) {
                    *sum += v.filter(|v| v.is_finite()).unwrap_or_default().abs();
                }
            }
        }
        let (mut min, mut max) = (0f64, 0f64);
        let (mut xmin, mut xmax) = (f64::INFINITY, f64::NEG_INFINITY);
        let mut sums = vec![[0.; 2]; n];
        let mut data = vec![];
        for s in &c.series {
            let mut points = vec![];
            for (j, value) in s.values.iter().enumerate() {
                let Some(mut v) = *value else { continue };
                let x = s.x_values.get(j).copied().flatten().unwrap_or(j as f64);
                if !v.is_finite() || !x.is_finite() {
                    continue;
                }
                if percent && totals[j] > 0. {
                    v /= totals[j];
                }
                let sum = &mut sums[j][usize::from(v < 0.)];
                let base = if stacked { *sum } else { 0. };
                if !(base + v).is_finite() {
                    continue;
                }
                *sum = base + v;
                min = min.min(*sum);
                max = max.max(*sum);
                xmin = xmin.min(x);
                xmax = xmax.max(x);
                points.push((j, x, base, *sum));
            }
            data.push(points);
        }
        if max == min {
            max += 1.;
        }
        if !(max - min).is_finite() || (scatter && !(xmax - xmin).is_finite()) {
            return;
        }
        let val = |v| ((v - min) / (max - min)) as f32;
        let cat = |j| (j as f32 + 0.5) / n as f32;
        let line = |x, y, a, b| vec![MoveTo(x, y), LineTo(a, b)];
        for i in 0..=4 {
            let f = i as f32 / 4.;
            let v = min + (max - min) * f as f64;
            let label = if percent {
                format!("{:.0}%", v * 100.)
            } else {
                format!("{:.1}", v)
            };
            if horizontal {
                let x = left + pw * f;
                self.stroke(line(x, top, x, bottom), GRID, 0.6);
                self.label(
                    id,
                    &label,
                    [x - size * 1.5, bottom, 3. * size, 1.6 * size],
                    size * 0.85,
                    INK,
                );
            } else {
                let y = bottom - ph * f;
                self.stroke(line(left, y, right, y), GRID, 0.6);
                self.label(
                    id,
                    &label,
                    [0., y - size / 2., left, size],
                    size * 0.85,
                    INK,
                );
                if scatter && xmin.is_finite() && xmax.is_finite() {
                    self.label(
                        id,
                        &format!("{:.1}", xmin + (xmax - xmin) * f as f64),
                        [left + pw * f - size * 1.5, bottom, size * 3., 1.6 * size],
                        size * 0.8,
                        INK,
                    );
                }
            }
        }
        self.stroke(
            vec![
                MoveTo(left, top),
                LineTo(left, bottom),
                LineTo(right, bottom),
            ],
            INK,
            0.7,
        );
        if !scatter {
            for (j, name) in c.series[0].categories.iter().take(n).enumerate() {
                let r = if horizontal {
                    [0., top + ph * cat(j) - size / 2., left, size]
                } else {
                    [
                        left + pw * j as f32 / n as f32,
                        bottom,
                        pw / n as f32,
                        1.6 * size,
                    ]
                };
                self.label(id, name, r, size * 0.85, INK);
            }
        }
        for (i, points) in data.iter().enumerate() {
            let color = colors[i];
            let mut path = vec![];
            let mut base_path = vec![];
            for &(j, x, base, v) in points {
                let (a, b) = (val(base), val(v));
                if matches!(c.kind, Col | Bar) {
                    let slots = if stacked { 1 } else { c.series.len() };
                    let band = 0.78 / n as f32;
                    let width = band / slots as f32;
                    let offset = cat(j) - band / 2. + if stacked { 0. } else { width * i as f32 };
                    let r = if horizontal {
                        [
                            left + pw * a.min(b),
                            top + ph * offset,
                            pw * (b - a).abs(),
                            ph * width,
                        ]
                    } else {
                        [
                            left + pw * offset,
                            bottom - ph * a.max(b),
                            pw * width,
                            ph * (b - a).abs(),
                        ]
                    };
                    self.solid(rect(r), color);
                } else {
                    let f = if scatter {
                        if xmin == xmax {
                            0.5
                        } else {
                            ((x - xmin) / (xmax - xmin)) as f32
                        }
                    } else {
                        cat(j)
                    };
                    let (x, y) = (left + pw * f, bottom - ph * b);
                    if scatter || c.kind == Line {
                        self.solid(ellipse(x, y, size * 0.22, size * 0.22), color);
                    }
                    if !scatter {
                        path.push(if path.is_empty() {
                            MoveTo(x, y)
                        } else {
                            LineTo(x, y)
                        });
                        base_path.push(LineTo(x, bottom - ph * a));
                    }
                }
            }
            if c.kind == Line {
                self.stroke(path, color, size * 0.18);
            } else if c.kind == Area {
                path.extend(base_path.into_iter().rev());
                path.push(Close);
                let mut tint = color;
                tint[3] = 190;
                self.solid(path, tint);
            }
        }
    }
}
