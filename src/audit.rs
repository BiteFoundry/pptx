use bitefoundry_pptx::{
    FillSpec, GraphicFrameKind, Inheritance, PptxDeck, Result, RgbaColor, ShapeKind, ShapeNode,
    SlideInfo, SlideSize, TextBody, TextStyleCascade,
};
use serde::Serialize;

const CHECKS: [&str; 7] = [
    "missing_alt",
    "unreplaced_token",
    "empty_slide",
    "missing_notes",
    "shape_off_slide",
    "low_contrast",
    "text_overflow",
];
#[derive(Serialize, Debug)]
pub struct Finding {
    pub slide_id: u32,
    pub slide_index: usize,
    pub shape_id: Option<u32>,
    pub check: &'static str,
    pub severity: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contrast_ratio: Option<f64>,
}

#[derive(Serialize, Debug)]
pub struct Summary {
    pub slides: usize,
    pub warnings: usize,
    pub info: usize,
}

#[derive(Serialize, Debug)]
pub struct AuditReport {
    pub checks_run: Vec<String>,
    pub summary: Summary,
    pub findings: Vec<Finding>,
}

pub(crate) fn plain(body: &TextBody) -> String {
    body.paragraphs
        .iter()
        .map(|p| p.runs.iter().map(|r| r.text.as_str()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn luminance(c: RgbaColor) -> f64 {
    let linear = |v: u8| {
        let v = v as f64 / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
}

fn token(s: &str) -> bool {
    s.split_once("{{").is_some_and(|(_, v)| v.contains("}}"))
        || s.contains("<TODO>")
        || s.contains("TODO:")
        || s.split(|c: char| !c.is_alphanumeric()).any(|v| v == "TBD")
}

pub struct SlideAudit<'a> {
    slide: &'a SlideInfo,
    size: &'a SlideSize,
    inherit: &'a Inheritance,
    findings: &'a mut Vec<Finding>,
    content: bool,
}

impl SlideAudit<'_> {
    pub fn run(deck: &PptxDeck) -> Result<AuditReport> {
        let mut findings = vec![];
        let mut fonts = cosmic_text::FontSystem::new();
        for slide in deck.slides() {
            let resolved = deck.slide_resolved(slide.slide_id)?;
            let mut audit = SlideAudit {
                slide,
                size: &deck.summary().slide_size,
                inherit: &resolved.slide,
                findings: &mut findings,
                content: false,
            };
            let shapes = deck.shapes(slide.slide_id)?;
            for shape in &shapes {
                audit.shape(shape)
            }
            let scene = crate::render::SlideScene::from_parts(
                deck,
                slide.slide_id,
                &mut fonts,
                &resolved.slide,
                &shapes,
            )?;
            for overflow in scene.overflows {
                audit.add(
                    Some(overflow.shape_id),
                    "text_overflow",
                    &format!(
                        "Text height {:.2} pt exceeds the {:.2} pt inner box by {:.2} pt",
                        overflow.content_height_pt, overflow.box_height_pt, overflow.overflow_pt
                    ),
                    None,
                );
            }
            let notes = deck
                .notes(slide.slide_id)?
                .map(|n| plain(&n.body))
                .unwrap_or_default();
            if token(&notes) {
                audit.add(
                    None,
                    "unreplaced_token",
                    "Unresolved placeholder in notes",
                    None,
                )
            }
            if !slide.hidden {
                if !audit.content {
                    audit.add(None, "empty_slide", "Slide has no visible content", None)
                }
                if notes.trim().is_empty() {
                    audit.add(None, "missing_notes", "No speaker notes", None)
                }
            }
        }
        let info = findings.iter().filter(|f| f.severity == "info").count();
        Ok(AuditReport {
            checks_run: CHECKS.map(String::from).into(),
            summary: Summary {
                slides: deck.slides().len(),
                warnings: findings.len() - info,
                info,
            },
            findings,
        })
    }

    fn add(
        &mut self,
        shape_id: Option<u32>,
        check: &'static str,
        message: &str,
        contrast_ratio: Option<f64>,
    ) {
        self.findings.push(Finding {
            slide_id: self.slide.slide_id,
            slide_index: self.slide.index,
            shape_id,
            check,
            severity: if check == "missing_notes" {
                "info"
            } else {
                "warning"
            },
            message: message.into(),
            contrast_ratio,
        })
    }

    fn shape(&mut self, s: &ShapeNode) {
        let picture = matches!(s.kind, ShapeKind::Picture { .. });
        if picture
            || matches!(
                s.kind,
                ShapeKind::GraphicFrame(GraphicFrameKind::Chart(_) | GraphicFrameKind::Table(_))
            )
        {
            self.content = true;
            if [s.alt_desc.as_deref(), s.alt_title.as_deref()]
                .iter()
                .all(|v| v.unwrap_or_default().trim().is_empty())
            {
                self.add(
                    Some(s.id),
                    "missing_alt",
                    "Add a description or title",
                    None,
                )
            }
        }
        if let Some(t) = s.effective_xfrm {
            let (w, h) = (self.size.cx_emu, self.size.cy_emu);
            let (right, bottom) = (
                t.off_x.saturating_add(t.ext_cx),
                t.off_y.saturating_add(t.ext_cy),
            );
            let covered = right.min(w).saturating_sub(t.off_x.max(0)).max(0) as f64
                * bottom.min(h).saturating_sub(t.off_y.max(0)).max(0) as f64;
            if (t.off_x < 0 || t.off_y < 0 || right > w || bottom > h)
                && !(picture && covered >= 0.95 * w as f64 * h as f64)
            {
                self.add(
                    Some(s.id),
                    "shape_off_slide",
                    "Shape extends past the slide edge",
                    None,
                )
            }
        }
        match &s.kind {
            ShapeKind::Shape {
                text: Some(body),
                fill,
                ..
            } => self.text(s.id, body, fill),
            ShapeKind::Group { children, .. } => {
                for child in children {
                    self.shape(child)
                }
            }
            ShapeKind::GraphicFrame(GraphicFrameKind::Table(t)) => {
                for cell in t.rows.iter().flat_map(|r| &r.cells) {
                    self.text(s.id, &cell.text, &cell.fill)
                }
            }
            _ => {}
        }
    }

    fn solid(&self, fill: &FillSpec) -> Option<RgbaColor> {
        match fill {
            FillSpec::Solid(c) => self
                .inherit
                .theme
                .resolve(c, &self.inherit.color_map, None)
                .filter(|c| c.a == 255),
            _ => None,
        }
    }

    fn text(&mut self, id: u32, body: &TextBody, fill: &FillSpec) {
        let text = plain(body);
        if text.trim().is_empty() {
            return;
        }
        self.content = true;
        if token(&text) {
            self.add(
                Some(id),
                "unreplaced_token",
                "Unresolved placeholder in text",
                None,
            )
        }
        let Some(bg) = (match fill {
            FillSpec::None | FillSpec::Inherit => self
                .inherit
                .background
                .as_ref()
                .and_then(|b| b.effective_color)
                .filter(|c| c.a == 255),
            _ => self.solid(fill),
        }) else {
            return;
        };
        let cascade: &TextStyleCascade = self
            .inherit
            .placeholders
            .iter()
            .find(|p| p.shape_id == id)
            .map_or(&self.inherit.default_style, |p| &p.styles);
        for p in &body.paragraphs {
            let base = &cascade.levels[usize::from(p.level).min(8)];
            for r in &p.runs {
                if r.text.trim().is_empty() {
                    continue;
                }
                let Some(fg) = r
                    .style
                    .fill
                    .as_ref()
                    .or(p.style.fill.as_ref())
                    .or(base.fill.as_ref())
                    .and_then(|f| self.solid(f))
                else {
                    continue;
                };
                let (a, b) = (luminance(bg), luminance(fg));
                let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                let size = r
                    .style
                    .size_100pt
                    .or(p.style.size_100pt)
                    .or(base.size_100pt)
                    .unwrap_or_default();
                let bold = r
                    .style
                    .bold
                    .or(p.style.bold)
                    .or(base.bold)
                    .unwrap_or_default();
                let threshold = if size >= 1800 || (bold && size >= 1400) {
                    3.0
                } else {
                    4.5
                };
                if ratio < threshold {
                    self.add(
                        Some(id),
                        "low_contrast",
                        &format!("Contrast {ratio:.2}:1 is below {threshold:.1}:1"),
                        Some(ratio),
                    )
                }
            }
        }
    }
}
