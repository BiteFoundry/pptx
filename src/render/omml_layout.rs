//! Office Math inside a text line: the linear text a run keeps for search and
//! export, and the two-dimensional layout painted in its place.
use super::geom_paths::PathCmd::{self, *};
use bitefoundry_pptx::OmmlNode;
use cosmic_text::{fontdb, Attrs, Buffer, FontSystem, LayoutGlyph, Metrics, Shaping, Wrap};

const SUP: [(char, char); 15] = [
    ('0', '⁰'),
    ('1', '¹'),
    ('2', '²'),
    ('3', '³'),
    ('4', '⁴'),
    ('5', '⁵'),
    ('6', '⁶'),
    ('7', '⁷'),
    ('8', '⁸'),
    ('9', '⁹'),
    ('+', '⁺'),
    ('-', '⁻'),
    ('=', '⁼'),
    ('n', 'ⁿ'),
    ('i', 'ⁱ'),
];
const SUB: [(char, char); 13] = [
    ('0', '₀'),
    ('1', '₁'),
    ('2', '₂'),
    ('3', '₃'),
    ('4', '₄'),
    ('5', '₅'),
    ('6', '₆'),
    ('7', '₇'),
    ('8', '₈'),
    ('9', '₉'),
    ('+', '₊'),
    ('-', '₋'),
    ('=', '₌'),
];

/// The equation as one line of text in the linear format: a/b, x², √(x), ∑_(i=1)^n.
pub fn layout_omml_inline(node: &OmmlNode) -> String {
    let mut out = String::new();
    linear(node, &mut out);
    out
}

fn group(node: &OmmlNode, out: &mut String) {
    let s = layout_omml_inline(node);
    if s.chars().count() > 1 {
        out.push('(');
        out.push_str(&s);
        out.push(')');
    } else {
        out.push_str(&s);
    }
}

fn script(node: &OmmlNode, table: &[(char, char)], mark: char, out: &mut String) {
    let s = layout_omml_inline(node);
    let mapped: Option<String> = s
        .chars()
        .map(|c| table.iter().find(|(k, _)| *k == c).map(|(_, v)| *v))
        .collect();
    match mapped {
        Some(m) if !m.is_empty() => out.push_str(&m),
        _ => {
            out.push(mark);
            group(node, out);
        }
    }
}

fn linear(node: &OmmlNode, out: &mut String) {
    use OmmlNode::*;
    match node {
        Run(t) => out.push_str(t),
        Seq(items) => items.iter().for_each(|n| linear(n, out)),
        Fraction { num, den } => {
            group(num, out);
            out.push('/');
            group(den, out);
        }
        Sup { base, sup } => {
            linear(base, out);
            script(sup, &SUP, '^', out);
        }
        Sub { base, sub } => {
            linear(base, out);
            script(sub, &SUB, '_', out);
        }
        SubSup { base, sub, sup } => {
            linear(base, out);
            script(sub, &SUB, '_', out);
            script(sup, &SUP, '^', out);
        }
        Radical { degree, base } => {
            if let Some(d) = degree {
                script(d, &SUP, '^', out);
            }
            out.push('√');
            group(base, out);
        }
        Delim { open, close, items } => {
            out.push_str(open);
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push('|');
                }
                linear(item, out);
            }
            out.push_str(close);
        }
        Matrix(rows) => {
            out.push('[');
            for (i, row) in rows.iter().enumerate() {
                if i > 0 {
                    out.push_str("; ");
                }
                for (j, cell) in row.iter().enumerate() {
                    if j > 0 {
                        out.push(' ');
                    }
                    linear(cell, out);
                }
            }
            out.push(']');
        }
        Nary { op, sub, sup, base } => {
            out.push_str(op);
            if let Some(s) = sub {
                script(s, &SUB, '_', out);
            }
            if let Some(s) = sup {
                script(s, &SUP, '^', out);
            }
            out.push(' ');
            linear(base, out);
        }
    }
}

/// Scripts, limits and radical degrees are set this much smaller than their base.
pub const SCRIPT_SCALE: f32 = 0.68;
/// N-ary operators (∑, ∫, ∏) are set this much larger than the text.
pub const NARY_SCALE: f32 = 1.45;
const INTEGRALS: &str = "∫∬∭∮∯∰∱∲∳";

/// Glyphs of one face, with the left end of their baseline relative to the
/// equation's origin.
#[derive(Clone, Debug)]
pub struct MathRun {
    pub origin: [f32; 2],
    pub size_pt: f32,
    pub font_id: fontdb::ID,
    pub glyphs: Vec<LayoutGlyph>,
    pub text: String,
}

/// An equation around its baseline at y = 0, starting at x = 0 (points, Y down).
/// `strokes` are fraction bars, radical signs and delimiters with their pen widths.
#[derive(Clone, Debug, Default)]
pub struct MathLayout {
    pub width: f32,
    pub ascent: f32,
    pub descent: f32,
    pub runs: Vec<MathRun>,
    pub strokes: Vec<(Vec<PathCmd>, f32)>,
}

impl MathLayout {
    /// Add `other` with its origin at (dx, dy).
    fn place(&mut self, other: MathLayout, dx: f32, dy: f32) {
        self.width = self.width.max(dx + other.width);
        self.ascent = self.ascent.max(other.ascent - dy);
        self.descent = self.descent.max(other.descent + dy);
        self.runs.extend(other.runs.into_iter().map(|mut r| {
            r.origin = [r.origin[0] + dx, r.origin[1] + dy];
            r
        }));
        self.strokes.extend(
            other
                .strokes
                .into_iter()
                .map(|(p, w)| (translate(p, dx, dy), w)),
        );
    }
}

pub(super) fn translate(path: Vec<PathCmd>, dx: f32, dy: f32) -> Vec<PathCmd> {
    path.into_iter()
        .map(|c| match c {
            MoveTo(x, y) => MoveTo(x + dx, y + dy),
            LineTo(x, y) => LineTo(x + dx, y + dy),
            QuadTo(a, b, x, y) => QuadTo(a + dx, b + dy, x + dx, y + dy),
            CubicTo(a, b, c, d, x, y) => CubicTo(a + dx, b + dy, c + dx, d + dy, x + dx, y + dy),
            Close => Close,
        })
        .collect()
}

/// Lay out `node` at `size` points in the faces `attrs` names.
pub fn layout_omml(
    node: &OmmlNode,
    size: f32,
    fonts: &mut FontSystem,
    attrs: &Attrs<'_>,
) -> MathLayout {
    Typesetter { fonts, attrs }.node(node, size)
}

struct Typesetter<'a, 'b> {
    fonts: &'a mut FontSystem,
    attrs: &'a Attrs<'b>,
}

impl Typesetter<'_, '_> {
    fn text(&mut self, s: &str, size: f32) -> MathLayout {
        let metrics = Metrics::new(size, size);
        let mut buffer = Buffer::new_empty(metrics);
        buffer.set_wrap(Wrap::None);
        buffer.set_text(
            s,
            &self.attrs.clone().metrics(metrics),
            Shaping::Advanced,
            None,
        );
        buffer.shape_until_scroll(self.fonts, false);
        let mut out = MathLayout {
            ascent: 0.75 * size,
            descent: 0.25 * size,
            ..Default::default()
        };
        for line in buffer.layout_runs() {
            out.width = out.width.max(line.line_w);
            for glyphs in line.glyphs.chunk_by(|a, b| a.font_id == b.font_id) {
                let start = glyphs.iter().map(|g| g.start).min().unwrap_or(0);
                let end = glyphs.iter().map(|g| g.end).max().unwrap_or(0);
                out.runs.push(MathRun {
                    origin: [0., 0.],
                    size_pt: size,
                    font_id: glyphs[0].font_id,
                    glyphs: glyphs.to_vec(),
                    text: line.text[start..end].into(),
                });
            }
        }
        out
    }

    fn row<'n>(&mut self, items: impl IntoIterator<Item = &'n OmmlNode>, size: f32) -> MathLayout {
        let mut out = MathLayout::default();
        for item in items {
            let b = self.node(item, size);
            let x = out.width;
            out.place(b, x, 0.);
        }
        out
    }

    fn node(&mut self, node: &OmmlNode, size: f32) -> MathLayout {
        use OmmlNode::*;
        match node {
            Run(t) => self.text(t, size),
            Seq(items) => self.row(items, size),
            Fraction { num, den } => self.fraction(num, den, size),
            Sup { base, sup } => self.scripts(base, None, Some(sup), size),
            Sub { base, sub } => self.scripts(base, Some(sub), None, size),
            SubSup { base, sub, sup } => self.scripts(base, Some(sub), Some(sup), size),
            Radical { degree, base } => self.radical(degree.as_deref(), base, size),
            Delim { open, close, items } => self.delim(open, close, items, size),
            Matrix(rows) => self.matrix(rows, size),
            Nary { op, sub, sup, base } => {
                self.nary(op, sub.as_deref(), sup.as_deref(), base, size)
            }
        }
    }

    /// Numerator centered over a bar on the math axis, denominator centered below.
    fn fraction(&mut self, num: &OmmlNode, den: &OmmlNode, size: f32) -> MathLayout {
        let (num, den) = (self.node(num, size), self.node(den, size));
        let (axis, gap, pad, pen) = (0.25 * size, 0.15 * size, 0.1 * size, 0.06 * size);
        let width = num.width.max(den.width) + 2. * pad;
        let mut out = MathLayout {
            width,
            ascent: axis + pen,
            ..Default::default()
        };
        let (nx, ny) = ((width - num.width) / 2., -axis - gap - num.descent);
        let (dx, dy) = ((width - den.width) / 2., -axis + gap + den.ascent);
        out.place(num, nx, ny);
        out.place(den, dx, dy);
        out.strokes.push((
            vec![MoveTo(pad / 2., -axis), LineTo(width - pad / 2., -axis)],
            pen,
        ));
        out
    }

    /// Base at full size; superscript raised and subscript lowered after it.
    fn scripts(
        &mut self,
        base: &OmmlNode,
        sub: Option<&OmmlNode>,
        sup: Option<&OmmlNode>,
        size: f32,
    ) -> MathLayout {
        let mut out = self.node(base, size);
        let (x, ascent, descent) = (out.width + 0.05 * size, out.ascent, out.descent);
        if let Some(sup) = sup {
            let s = self.node(sup, size * SCRIPT_SCALE);
            let up = (ascent - 0.5 * s.ascent).max(0.35 * size);
            out.place(s, x, -up);
        }
        if let Some(sub) = sub {
            let s = self.node(sub, size * SCRIPT_SCALE);
            out.place(s, x, (descent + 0.05 * size).max(0.2 * size));
        }
        out
    }

    /// Degree, a radical hook drawn as a path, and an overbar spanning the radicand.
    fn radical(&mut self, degree: Option<&OmmlNode>, base: &OmmlNode, size: f32) -> MathLayout {
        let body = self.node(base, size);
        let pen = 0.06 * size;
        let (top, bottom) = (-(body.ascent + 0.12 * size), body.descent);
        let degree = degree.map(|d| self.node(d, size * 0.5));
        let lead = degree
            .as_ref()
            .map_or(0., |d| (d.width - 0.3 * size).max(0.));
        let tick = top + 0.6 * (bottom - top);
        let [x0, x1, x2, x3] = [0., 0.12, 0.3, 0.55].map(|f| lead + f * size);
        let x4 = x3 + 0.1 * size;
        let right = x4 + body.width + 0.05 * size;
        let mut out = MathLayout {
            width: right,
            ascent: pen - top,
            descent: bottom,
            ..Default::default()
        };
        out.strokes.push((
            vec![
                MoveTo(x0, tick),
                LineTo(x1, tick - 0.06 * size),
                LineTo(x2, bottom),
                LineTo(x3, top),
                LineTo(right, top),
            ],
            pen,
        ));
        if let Some(d) = degree {
            let w = d.width;
            out.place(d, x2 - w, tick - 0.12 * size);
        }
        out.place(body, x4, 0.);
        out
    }

    /// Delimiters stretched to the content's height, with bars between items.
    fn delim(&mut self, open: &str, close: &str, items: &[OmmlNode], size: f32) -> MathLayout {
        let mut inner = MathLayout {
            ascent: 0.75 * size,
            descent: 0.25 * size,
            ..Default::default()
        };
        let mut bars = vec![];
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                bars.push(inner.width + 0.15 * size);
                inner.width += 0.3 * size;
            }
            let b = self.node(item, size);
            let x = inner.width;
            inner.place(b, x, 0.);
        }
        let (top, bottom) = (-inner.ascent - 0.05 * size, inner.descent + 0.05 * size);
        let mut out = MathLayout::default();
        let left = self.bracket(&mut out, open, 0., [top, bottom], true, size);
        let width = inner.width;
        out.place(inner, left, 0.);
        for x in bars {
            out.strokes.push((
                vec![MoveTo(left + x, top), LineTo(left + x, bottom)],
                0.06 * size,
            ));
        }
        let right = self.bracket(&mut out, close, left + width, [top, bottom], false, size);
        out.width = left + width + right;
        out.ascent = out.ascent.max(-top);
        out.descent = out.descent.max(bottom);
        out
    }

    /// A delimiter at `x` from `top` to `bottom`; its width. Common ones are
    /// paths, others the glyph scaled to the height.
    fn bracket(
        &mut self,
        out: &mut MathLayout,
        c: &str,
        x: f32,
        [top, bottom]: [f32; 2],
        open: bool,
        size: f32,
    ) -> f32 {
        let w = 0.35 * size;
        let mid = (top + bottom) / 2.;
        // a: the x of the ends, b: of the far side; mirrored for closing delimiters.
        let (a, b) = if open {
            (x + 0.75 * w, x + 0.25 * w)
        } else {
            (x + 0.25 * w, x + 0.75 * w)
        };
        let (c1, c2) = (x + w / 3., x + 2. * w / 3.);
        let path = match c {
            "" => return 0.,
            "(" | ")" => vec![MoveTo(a, top), QuadTo(2. * b - a, mid, a, bottom)],
            "[" | "]" => vec![
                MoveTo(a, top),
                LineTo(b, top),
                LineTo(b, bottom),
                LineTo(a, bottom),
            ],
            "{" | "}" => {
                let m = (a + b) / 2.;
                vec![
                    MoveTo(a, top),
                    CubicTo(m, top, m, mid, b, mid),
                    CubicTo(m, mid, m, bottom, a, bottom),
                ]
            }
            "⟨" | "⟩" | "〈" | "〉" | "<" | ">" => {
                vec![MoveTo(a, top), LineTo(b, mid), LineTo(a, bottom)]
            }
            "|" => vec![MoveTo(x + w / 2., top), LineTo(x + w / 2., bottom)],
            "‖" => vec![
                MoveTo(c1, top),
                LineTo(c1, bottom),
                MoveTo(c2, top),
                LineTo(c2, bottom),
            ],
            "⌊" | "⌋" => vec![MoveTo(b, top), LineTo(b, bottom), LineTo(a, bottom)],
            "⌈" | "⌉" => vec![MoveTo(a, top), LineTo(b, top), LineTo(b, bottom)],
            _ => {
                let height = bottom - top;
                let glyph = self.text(c, height);
                let width = glyph.width;
                out.place(glyph, x, bottom - 0.25 * height);
                return width;
            }
        };
        out.strokes.push((path, 0.06 * size));
        w
    }

    /// Cells centered in columns as wide as their widest cell, rows as tall as
    /// their tallest, the grid centered on the math axis.
    fn matrix(&mut self, rows: &[Vec<OmmlNode>], size: f32) -> MathLayout {
        let mut cells = vec![];
        for row in rows {
            let mut laid = vec![];
            for cell in row {
                laid.push(self.node(cell, size));
            }
            cells.push(laid);
        }
        let cols = cells.iter().map(Vec::len).max().unwrap_or(0);
        let widths: Vec<f32> = (0..cols)
            .map(|j| {
                cells
                    .iter()
                    .filter_map(|r| r.get(j))
                    .map(|c| c.width)
                    .fold(0., f32::max)
            })
            .collect();
        let heights: Vec<(f32, f32)> = cells
            .iter()
            .map(|r| {
                (
                    r.iter().map(|c| c.ascent).fold(0.75 * size, f32::max),
                    r.iter().map(|c| c.descent).fold(0.25 * size, f32::max),
                )
            })
            .collect();
        let (col_gap, row_gap) = (0.8 * size, 0.2 * size);
        let total = heights.iter().map(|(a, d)| a + d).sum::<f32>()
            + row_gap * rows.len().saturating_sub(1) as f32;
        let axis = 0.25 * size;
        let mut out = MathLayout {
            width: widths.iter().sum::<f32>() + col_gap * cols.saturating_sub(1) as f32,
            ascent: axis + total / 2.,
            descent: total / 2. - axis,
            ..Default::default()
        };
        let mut y = -axis - total / 2.;
        for (row, (a, d)) in cells.into_iter().zip(heights) {
            let mut x = 0.;
            for (cell, w) in row.into_iter().zip(&widths) {
                let cw = cell.width;
                out.place(cell, x + (w - cw) / 2., y + a);
                x += w + col_gap;
            }
            y += a + d + row_gap;
        }
        out
    }

    /// An enlarged operator on the math axis, limits above and below it (or
    /// beside an integral), then the operand.
    fn nary(
        &mut self,
        op: &str,
        sub: Option<&OmmlNode>,
        sup: Option<&OmmlNode>,
        base: &OmmlNode,
        size: f32,
    ) -> MathLayout {
        let big = NARY_SCALE * size;
        let glyph = self.text(op, big);
        let shift = 0.35 * big - 0.25 * size;
        let sub = sub.map(|n| self.node(n, size * SCRIPT_SCALE));
        let sup = sup.map(|n| self.node(n, size * SCRIPT_SCALE));
        let gw = glyph.width;
        let mut out = MathLayout::default();
        if !op.is_empty() && op.chars().all(|c| INTEGRALS.contains(c)) {
            out.place(glyph, 0., shift);
            let (top, bottom) = (out.ascent, out.descent);
            if let Some(s) = sup {
                let a = s.ascent;
                out.place(s, gw, a - top);
            }
            if let Some(s) = sub {
                let d = s.descent;
                out.place(s, gw * 0.8, bottom - d);
            }
        } else {
            let width = [Some(&glyph), sub.as_ref(), sup.as_ref()]
                .into_iter()
                .flatten()
                .map(|l| l.width)
                .fold(0., f32::max);
            out.place(glyph, (width - gw) / 2., shift);
            let (top, bottom, gap) = (out.ascent, out.descent, 0.1 * size);
            if let Some(s) = sup {
                let (w, d) = (s.width, s.descent);
                out.place(s, (width - w) / 2., -top - gap - d);
            }
            if let Some(s) = sub {
                let (w, a) = (s.width, s.ascent);
                out.place(s, (width - w) / 2., bottom + gap + a);
            }
        }
        let body = self.node(base, size);
        let x = out.width + 0.15 * size;
        out.place(body, x, 0.);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use OmmlNode::*;
    fn run(s: &str) -> Box<OmmlNode> {
        Box::new(Run(s.into()))
    }
    #[test]
    fn linear_format() {
        let eq = Seq(vec![
            Sup {
                base: run("x"),
                sup: run("2"),
            },
            Run("+".into()),
            Fraction {
                num: run("a+b"),
                den: run("c"),
            },
            Radical {
                degree: None,
                base: run("y"),
            },
        ]);
        assert_eq!(layout_omml_inline(&eq), "x²+(a+b)/c√y");
    }
}
