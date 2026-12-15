//! Shape once in point space. Both painting and overflow use the same lines.
use super::{omml_layout::layout_omml_inline, scene::*};
use bitefoundry_pptx::*;
use cosmic_text::{
    fontdb,
    skrifa::{raw::TableProvider, FontRef},
    Align, Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, Weight, Wrap,
};
use std::collections::HashMap;

/// The laid out size of a text body, shared by painting, table row heights,
/// canvas editing, hit testing and export.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextBoxMeasure {
    /// The widest line, including paragraph margins.
    pub width_pt: f32,
    /// The text's height, without the body insets.
    pub height_pt: f32,
    /// The text is taller than its box, and the box does not grow to fit.
    pub overflow: bool,
}

struct TextLayout {
    box_pt: [f32; 4],
    runs: Vec<ShapedTextRun>,
    links: Vec<LinkRegion>,
    measure: TextBoxMeasure,
}

fn permits_subset(fs_type: u16) -> bool {
    fs_type & (0x0002 | 0x0100 | 0x0200) == 0
}

pub fn font_is_pdf_embeddable(bytes: &[u8], face_index: u32) -> bool {
    FontRef::from_index(bytes, face_index)
        .ok()
        .and_then(|f| f.os2().ok())
        .is_some_and(|os| permits_subset(os.fs_type()))
}

/// Return distance above and below baseline per em for the actual selected TTC face.
fn face_metrics(fonts: &FontSystem, id: fontdb::ID) -> Option<(f32, f32)> {
    let db = fonts.db();
    db.with_face_data(id, |bytes, index| {
        let f = FontRef::from_index(bytes, index).ok()?;
        let em = f.head().ok()?.units_per_em() as f32;
        let h = f.hhea().ok()?;
        let asc = h.ascender().to_i16() as f32;
        let desc = -(h.descender().to_i16() as f32);
        let os = f.os2().ok();
        let (a, d) = os.as_ref().map_or((asc, desc), |t| {
            (t.us_win_ascent() as f32, t.us_win_descent() as f32)
        });
        let korean = os
            .and_then(|o| o.ul_code_page_range_1())
            .unwrap_or_default()
            & (1 << 19)
            != 0
            && db.face(id)?.families.iter().any(|(name, _)| {
                matches!(
                    name.as_str(),
                    "Malgun Gothic" | "Batang" | "Gulim" | "맑은 고딕" | "바탕" | "굴림"
                )
            });
        let (above, below) = if korean {
            let extra = 0.15 * (a + d);
            (a + extra, d + extra)
        } else {
            let total = asc + desc + h.line_gap().to_i16() as f32;
            (a + (total - a - d).max(0.), d)
        };
        Some((above / em, below / em))
    })?
}

fn script(ch: char) -> &'static str {
    match ch as u32 {
        0x1100..=0x11ff | 0x3130..=0x318f | 0xac00..=0xd7ff => "Hang",
        0x3040..=0x30ff => "Jpan",
        0x3000..=0x303f | 0x3400..=0x9fff | 0xf900..=0xfaff | 0x20000..=0x323af => "Hans",
        _ => "Latn",
    }
}

fn number(scheme: &str, mut n: u32) -> String {
    let mut s = String::new();
    if scheme.starts_with("alpha") {
        while n > 0 {
            n -= 1;
            s.insert(0, (b'A' + (n % 26) as u8) as char);
            n /= 26;
        }
    } else if scheme.starts_with("roman") && n <= 3999 {
        for (v, roman) in [
            (1000, "M"),
            (900, "CM"),
            (500, "D"),
            (400, "CD"),
            (100, "C"),
            (90, "XC"),
            (50, "L"),
            (40, "XL"),
            (10, "X"),
            (9, "IX"),
            (5, "V"),
            (4, "IV"),
            (1, "I"),
        ] {
            while n >= v {
                s.push_str(roman);
                n -= v;
            }
        }
    } else {
        s = n.to_string();
    }
    if scheme.contains("Lc") {
        s.make_ascii_lowercase();
    }
    if scheme.ends_with("ParenBoth") {
        format!("({s})")
    } else if scheme.ends_with("ParenR") {
        format!("{s})")
    } else if scheme.ends_with("Plain") {
        s
    } else {
        format!("{s}.")
    }
}

fn spacing(value: Option<&TextSpacing>, natural: f32, default: f32) -> f32 {
    match value {
        Some(TextSpacing::Points(p)) => *p as f32 / 100.,
        Some(TextSpacing::Percent(p)) => natural * (*p as f32 / 100000.),
        None => default,
    }
}

struct Span<'a> {
    text: &'a str,
    attrs: Attrs<'a>,
    color: Color,
    underline: bool,
    strike: bool,
    link: Option<&'a HyperlinkAction>,
}

impl<'b> Builder<'b> {
    fn span<'a>(
        &self,
        text: &'a str,
        styles: [&'a TextStyle; 4],
        scale: f32,
        link: Option<&'a HyperlinkAction>,
        bullet_font: Option<&'a str>,
    ) -> Span<'a>
    where
        'b: 'a,
    {
        let size = styles
            .iter()
            .find_map(|s| s.size_100pt.filter(|v| *v > 0))
            .unwrap_or(1800) as f32
            / 100.
            * scale;
        let bold = styles.iter().find_map(|s| s.bold).unwrap_or(false);
        let italic = styles.iter().find_map(|s| s.italic).unwrap_or(false);
        let script = script(text.chars().next().unwrap_or(' '));
        let face = bullet_font.unwrap_or_else(|| {
            if script == "Latn" {
                styles
                    .iter()
                    .find_map(|s| s.latin.as_deref())
                    .unwrap_or("+mn-lt")
            } else {
                styles
                    .iter()
                    .find_map(|s| s.ea.as_deref())
                    .unwrap_or("+mn-ea")
            }
        });
        let font = if face.starts_with('+') {
            self.inherit.theme.font(face, script)
        } else {
            Some(face)
        };
        let family = font
            .filter(|v| !v.is_empty())
            .map_or(Family::SansSerif, Family::Name);
        let attrs = Attrs::new()
            .family(family)
            .weight(if bold { Weight::BOLD } else { Weight::NORMAL })
            .style(if italic { Style::Italic } else { Style::Normal })
            .metrics(Metrics::new(size, size));
        let color = styles
            .iter()
            .find_map(|s| s.fill.as_ref())
            .and_then(|f| self.ink(f))
            .or_else(|| {
                self.color(&ColorSpec::Scheme(
                    if link.is_some() { "hlink" } else { "tx1" }.into(),
                    vec![],
                ))
            })
            .unwrap_or([0, 0, 0, 255]);
        Span {
            text,
            attrs,
            color,
            link,
            underline: styles
                .iter()
                .find_map(|s| s.underline.as_deref())
                .map_or(link.is_some(), |u| u != "none"),
            strike: styles
                .iter()
                .find_map(|s| s.strike.as_deref())
                .is_some_and(|s| s != "noStrike" && s != "none"),
        }
    }

    /// Faces of `p:embeddedFontLst` that the font system can read as stored, loaded
    /// once per font system. Families installed on the system take precedence.
    pub(super) fn register_embedded_fonts(&mut self) {
        let Ok(fonts) = self.deck.embedded_fonts() else {
            return;
        };
        for font in fonts {
            let known = self
                .fonts
                .db()
                .faces()
                .any(|f| f.families.iter().any(|(name, _)| *name == font.typeface));
            if font.typeface.is_empty() || known {
                continue;
            }
            for face in &font.faces {
                if let Ok(data) = self.deck.embedded_font_data(face) {
                    self.fonts.db_mut().load_font_data(data.bytes);
                }
            }
        }
    }

    /// Paint a text body. `style` sits between the paragraph and its list level:
    /// a table cell's text style, or a shape's `a:fontRef`.
    pub(super) fn text(
        &mut self,
        shape_id: u32,
        body: &TextBody,
        rect: [f32; 4],
        transform: SceneAffine,
        style: Option<&TextStyle>,
        in_table: bool,
    ) {
        let Some(l) = self.layout(shape_id, body, rect, transform, style, in_table) else {
            return;
        };
        self.scene.links.extend(l.links);
        let m = l.measure;
        if m.overflow {
            self.scene.overflows.push(TextOverflowInfo {
                shape_id,
                box_height_pt: l.box_pt[3],
                content_height_pt: m.height_pt,
                overflow_pt: m.height_pt - l.box_pt[3],
            });
        }
        self.scene.ops.push(SceneOp::DrawText {
            shape_id,
            box_pt: l.box_pt,
            runs: l.runs,
            measure: m,
        });
    }

    /// The size `text` would lay the body out at, without painting it.
    pub(super) fn measure_text_box(
        &mut self,
        shape_id: u32,
        body: &TextBody,
        rect: [f32; 4],
        style: Option<&TextStyle>,
        in_table: bool,
    ) -> TextBoxMeasure {
        self.layout(
            shape_id,
            body,
            rect,
            [1., 0., 0., 1., 0., 0.],
            style,
            in_table,
        )
        .map(|l| l.measure)
        .unwrap_or_default()
    }

    fn layout(
        &mut self,
        shape_id: u32,
        body: &TextBody,
        [x, y, w, h]: [f32; 4],
        transform: SceneAffine,
        cell: Option<&TextStyle>,
        in_table: bool,
    ) -> Option<TextLayout> {
        if !body
            .paragraphs
            .iter()
            .flat_map(|p| &p.runs)
            .any(|r| !r.text.trim().is_empty())
        {
            return None;
        }
        let props = &body.props;
        let (left, top) = (
            pt(props.left_inset.unwrap_or(91440)),
            pt(props.top_inset.unwrap_or(45720)),
        );
        let width = (w - left - pt(props.right_inset.unwrap_or(91440))).max(0.);
        let height = (h - top - pt(props.bottom_inset.unwrap_or(45720))).max(0.);
        let box_pt = [x + left, y + top, width, height];
        let (scale, reduction) = match props.autofit {
            Some(AutofitMode::Normal {
                font_scale_pct,
                ln_spc_reduction_pct,
            }) => (
                if font_scale_pct > 0 {
                    font_scale_pct as f32 / 100000.
                } else {
                    1.
                },
                (1. - ln_spc_reduction_pct as f32 / 100000.).clamp(0.1, 1.),
            ),
            _ => (1., 1.),
        };
        // Slide shape IDs say nothing about decorations from other parts, and
        // table cells take no placeholder lists.
        let cascade = if self.is_master_decor || in_table {
            &self.inherit.default_style
        } else {
            self.inherit
                .placeholders
                .iter()
                .find(|p| p.shape_id == shape_id)
                .map(|p| &p.styles)
                .or_else(|| self.lists.get(&shape_id))
                .unwrap_or(&self.inherit.default_style)
        };
        let empty = TextStyle::default();
        let mut runs = vec![];
        let mut metrics = HashMap::new();
        let mut counters = [0u32; 9];
        let mut cursor = 0.;
        let mut offset = 0;
        let mut links = vec![];
        let mut widest = 0f32;
        for para in &body.paragraphs {
            let level = usize::from(para.level).min(8);
            let base = &cascade.levels[level];
            let p = &para.style;
            let margin = pt(p.margin_left.or(base.margin_left).unwrap_or_default());
            let indent = pt(p.indent.or(base.indent).unwrap_or_default());
            let align = match p.align.as_ref().or(base.align.as_ref()) {
                Some(TextAlign::Center) => Align::Center,
                Some(TextAlign::Right) => Align::Right,
                Some(TextAlign::Justified | TextAlign::Distributed) => Align::Justified,
                _ => Align::Left,
            };
            counters[level + 1..].fill(0);
            let inherited_bullet = base.bullet.as_ref().filter(|_| !in_table);
            let bullet = match p.bullet.as_ref().or(inherited_bullet) {
                Some(BulletSpec::AutoNum { scheme, start_at }) => {
                    let n = counters[level].saturating_add(1).max(*start_at);
                    counters[level] = n;
                    format!("{} ", number(scheme, n))
                }
                Some(BulletSpec::Char(c)) => format!("{c} "),
                _ => String::new(),
            };
            let styles = |r| [r, p, cell.unwrap_or(&empty), base];
            let default = para.runs.first().map_or(&empty, |r| &r.style);
            let mut spans = vec![];
            if !bullet.is_empty() {
                spans.push(self.span(
                    &bullet,
                    styles(default),
                    scale,
                    None,
                    p.bullet_font.as_deref().or(base.bullet_font.as_deref()),
                ));
            }
            let equations: Vec<Option<String>> = para
                .runs
                .iter()
                .map(|r| r.equation.as_deref().map(layout_omml_inline))
                .collect();
            for (run, equation) in para.runs.iter().zip(&equations) {
                let s = match equation {
                    _ if run.line_break => "\n",
                    Some(e) => e.as_str(),
                    None => &run.text,
                };
                let mut start = 0;
                for (i, ch) in s.char_indices() {
                    if i > start && script(ch) != script(s[start..].chars().next().unwrap()) {
                        spans.push(self.span(
                            &s[start..i],
                            styles(&run.style),
                            scale,
                            run.hyperlink.as_ref(),
                            None,
                        ));
                        start = i;
                    }
                }
                if start < s.len() {
                    spans.push(self.span(
                        &s[start..],
                        styles(&run.style),
                        scale,
                        run.hyperlink.as_ref(),
                        None,
                    ));
                }
            }
            let attrs = self.span("", styles(default), scale, None, None).attrs;
            let size = Metrics::from(attrs.metrics_opt.unwrap()).font_size;
            let mut buffer = Buffer::new_empty(Metrics::new(size, size));
            buffer.set_size(Some((width - margin).max(0.)), None);
            buffer.set_wrap(if props.wrap == Some(false) {
                Wrap::None
            } else {
                Wrap::WordOrGlyph
            });
            buffer.set_rich_text(
                spans
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (s.text, s.attrs.clone().metadata(i))),
                &attrs,
                Shaping::Advanced,
                Some(align),
            );
            buffer.shape_until_scroll(self.fonts, false);
            let mut line_offsets = vec![0];
            for line in &buffer.lines {
                line_offsets.push(
                    line_offsets.last().unwrap() + line.text().len() + line.ending().as_str().len(),
                );
            }
            let mut last_height = 0.;
            for (index, line) in buffer.layout_runs().enumerate() {
                let mut above = 0f32;
                let mut below = 0f32;
                let mut measure = |id, size: f32| {
                    let Some((a, d)) = *metrics
                        .entry(id)
                        .or_insert_with(|| face_metrics(self.fonts, id))
                    else {
                        return;
                    };
                    above = above.max(a * size);
                    below = below.max(d * size);
                };
                for g in line.glyphs {
                    measure(g.font_id, g.font_size);
                }
                if line.glyphs.is_empty() {
                    if let Some(id) = self.fonts.db().query(&fontdb::Query {
                        families: &[attrs.family],
                        weight: attrs.weight,
                        style: attrs.style,
                        stretch: attrs.stretch,
                    }) {
                        measure(id, size);
                    }
                }
                if above + below == 0. {
                    above = line.line_y - line.line_top;
                    below = line.line_height - above;
                }
                let natural = above + below;
                if index == 0 {
                    cursor += spacing(
                        p.space_before.as_ref().or(base.space_before.as_ref()),
                        natural,
                        0.,
                    );
                }
                let advance = spacing(
                    p.line_spacing.as_ref().or(base.line_spacing.as_ref()),
                    natural,
                    natural,
                ) * reduction;
                let vx = box_pt[0] + margin + if index == 0 { indent } else { 0. };
                widest = widest.max(vx - box_pt[0] + line.line_w);
                let vy = box_pt[1] + cursor + above + (advance - natural) / 2.;
                for glyphs in line
                    .glyphs
                    .chunk_by(|a, b| a.metadata == b.metadata && a.font_id == b.font_id)
                {
                    let g = &glyphs[0];
                    let span = &spans[g.metadata];
                    let start = glyphs.iter().map(|g| g.start).min().unwrap();
                    let end = glyphs.iter().map(|g| g.end).max().unwrap();
                    let source = |n: usize| {
                        offset + (line_offsets[line.line_i] + n).saturating_sub(bullet.len())
                    };
                    if let Some(target) = span.link {
                        let right = glyphs.iter().map(|g| g.x + g.w).fold(g.x, f32::max);
                        links.push(LinkRegion {
                            rect_pt: [vx + g.x, box_pt[1] + cursor, right - g.x, advance],
                            transform,
                            target: target.clone(),
                        });
                    }
                    runs.push(ShapedTextRun {
                        baseline: [vx, vy],
                        glyphs: glyphs.to_vec(),
                        font_id: g.font_id,
                        size_pt: g.font_size,
                        color: span.color,
                        bold: span.attrs.weight >= Weight::BOLD,
                        italic: span.attrs.style == Style::Italic,
                        underline: span.underline,
                        strike: span.strike,
                        source_byte_span: source(start)..source(end),
                        text: line.text[start..end].into(),
                    });
                }
                cursor += advance;
                last_height = natural;
            }
            cursor += spacing(
                p.space_after.as_ref().or(base.space_after.as_ref()),
                last_height,
                0.,
            );
            offset += spans.iter().map(|s| s.text.len()).sum::<usize>() - bullet.len() + 1;
        }
        let dy = match props.anchor {
            Some(TextAnchor::Center) => (height - cursor) / 2.,
            Some(TextAnchor::Bottom) => height - cursor,
            _ => 0.,
        };
        for run in &mut runs {
            run.baseline[1] += dy;
        }
        for link in &mut links {
            link.rect_pt[1] += dy;
        }
        Some(TextLayout {
            box_pt,
            runs,
            links,
            measure: TextBoxMeasure {
                width_pt: widest,
                height_pt: cursor,
                overflow: props.autofit != Some(AutofitMode::Shape) && cursor > height,
            },
        })
    }

    pub(super) fn label(
        &mut self,
        shape_id: u32,
        text: &str,
        box_pt: [f32; 4],
        size: f32,
        color: Color,
    ) {
        let mut buffer = Buffer::new_empty(Metrics::new(size, size));
        buffer.set_wrap(Wrap::None);
        buffer.set_size(Some(box_pt[2]), None);
        buffer.set_text(text, &Attrs::new(), Shaping::Advanced, Some(Align::Center));
        buffer.shape_until_scroll(self.fonts, false);
        let mut runs = vec![];
        let mut width_pt = 0f32;
        for line in buffer.layout_runs() {
            width_pt = width_pt.max(line.line_w);
            for group in line.glyphs.chunk_by(|a, b| a.font_id == b.font_id) {
                let start = group.iter().map(|g| g.start).min().unwrap();
                let end = group.iter().map(|g| g.end).max().unwrap();
                runs.push(ShapedTextRun {
                    baseline: [box_pt[0], box_pt[1] + (box_pt[3] - size) / 2. + line.line_y],
                    glyphs: group.to_vec(),
                    font_id: group[0].font_id,
                    size_pt: size,
                    color,
                    bold: false,
                    italic: false,
                    underline: false,
                    strike: false,
                    source_byte_span: start..end,
                    text: line.text[start..end].into(),
                });
            }
        }
        self.scene.ops.push(SceneOp::DrawText {
            shape_id,
            box_pt,
            runs,
            measure: TextBoxMeasure {
                width_pt,
                height_pt: size,
                overflow: false,
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedding_rights() {
        assert!(permits_subset(0));
        for flag in [2, 0x100, 0x200] {
            assert!(!permits_subset(flag));
        }
    }
    #[test]
    fn numbering() {
        assert_eq!(number("alphaLcParenR", 27), "aa)");
        assert_eq!(number("romanUcPeriod", 14), "XIV.");
        assert_eq!(number("arabicParenBoth", 4), "(4)");
    }
}
