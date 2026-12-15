use super::{
    input::InputOutcome,
    review_drawer::{clicked, navigate},
    selected_shape, ActionId, DrawerKind, StudioApp, StudioFrameView, StudioHit,
};
use crate::audit::{plain, AuditReport, Finding, SlideAudit};
use anyhow::{ensure, Context, Result};
use bitefoundry_pptx::{PptxDeck, ShapeKind};
use bitefoundry_tui_chrome::{wrap_plain_text, Editor};
use ratatui::crossterm::event::{Event, KeyCode, MouseButton, MouseEventKind};
use std::{
    cell::RefCell,
    hash::{DefaultHasher, Hasher},
    rc::Rc,
};

// The app may replace the entire session. Include the package in the key so
// independent Studio instances on the same UI thread can share the painter.
struct Cached {
    epoch: u64,
    digest: u64,
    report: Rc<AuditReport>,
}
fn report(deck: &PptxDeck, epoch: u64) -> bitefoundry_pptx::Result<Rc<AuditReport>> {
    thread_local! {static CACHE:RefCell<Option<Cached>>=const{RefCell::new(None)};}
    let mut hash = DefaultHasher::new();
    hash.write(deck.package().source_bytes());
    let digest = hash.finish();
    CACHE.with_borrow_mut(|cache| {
        if let Some(c) = cache
            .as_ref()
            .filter(|c| c.epoch == epoch && c.digest == digest)
        {
            return Ok(c.report.clone());
        }
        let report = Rc::new(SlideAudit::run(deck)?);
        *cache = Some(Cached {
            epoch,
            digest,
            report: report.clone(),
        });
        Ok(report)
    })
}

/// The one-step repair a finding offers. Only [QuickFix::FindToken] leaves the
/// deck untouched, so it alone stays available on a read-only deck.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickFix {
    AltText,
    FindToken,
    EditText,
    Hyperlink,
    EditTitle,
    EditNotes,
}

impl QuickFix {
    pub fn for_check(check: &str) -> Option<Self> {
        Some(match check {
            "missing_alt" => Self::AltText,
            "unreplaced_token" => Self::FindToken,
            "text_overflow" => Self::EditText,
            "broken_link" => Self::Hyperlink,
            "empty_slide" => Self::EditTitle,
            "missing_notes" => Self::EditNotes,
            _ => return None,
        })
    }

    pub fn mutates(self) -> bool {
        self != Self::FindToken
    }

    pub fn label(self, ko: bool) -> &'static str {
        let (en, kr) = match self {
            Self::AltText => ("Alt text", "대체 텍스트"),
            Self::FindToken => ("Find", "찾기"),
            Self::EditText => ("Edit text", "텍스트 편집"),
            Self::Hyperlink => ("Fix link", "링크 수정"),
            Self::EditTitle => ("Add title", "제목 추가"),
            Self::EditNotes => ("Add notes", "노트 추가"),
        };
        if ko {
            kr
        } else {
            en
        }
    }
}

/// The fix finding `index` offers in this session, if any.
pub fn quick_fix(view: &StudioFrameView<'_>, index: usize) -> Option<QuickFix> {
    let report = report(view.deck, view.deck_epoch).ok()?;
    let fix = QuickFix::for_check(report.findings.get(index)?.check)?;
    (!view.read_only || !fix.mutates()).then_some(fix)
}

fn jump(app: &mut StudioApp, finding: &Finding) {
    app.select_slide(finding.slide_id);
    app.ui.selected_shape_id = finding.shape_id;
    app.manip.selected_ids = finding.shape_id.into_iter().collect();
}

/// The first placeholder in `text` the audit's token check would flag.
fn token(text: &str) -> Option<String> {
    if let Some(start) = text.find("{{") {
        if let Some(len) = text[start..].find("}}") {
            return Some(text[start..start + len + 2].into());
        }
    }
    ["<TODO>", "TODO:", "TBD"]
        .into_iter()
        .find(|t| text.contains(t))
        .map(Into::into)
}

fn format_drawer(app: &mut StudioApp) {
    if app
        .right_drawer
        .as_ref()
        .is_none_or(|d| d.kind != DrawerKind::Format)
    {
        app.perform_action(ActionId::ToggleFormatDrawer)
    }
}

/// Jump to finding `index` and start its fix: the format drawer, an inline
/// editor, the link field or a search pre-filled with the placeholder.
pub fn apply_quick_fix(app: &mut StudioApp, index: usize) -> Result<()> {
    let report = report(app.session.deck(), app.deck_epoch)?;
    let finding = report.findings.get(index).context("No such finding")?;
    let fix = QuickFix::for_check(finding.check).context(if app.ui.ko {
        "이 항목에는 빠른 수정이 없습니다"
    } else {
        "This finding has no quick fix"
    })?;
    ensure!(
        !(app.read_only && fix.mutates()),
        "writes disabled by --read-only"
    );
    if let Some(d) = app.right_drawer.as_mut() {
        d.selected = index
    }
    jump(app, finding);
    let slide_id = finding.slide_id;
    match fix {
        QuickFix::FindToken => {
            let deck = app.session.deck();
            let text = match finding.shape_id {
                Some(id) => match selected_shape(deck.shapes(slide_id)?, id).map(|s| s.kind) {
                    Some(ShapeKind::Shape { text: Some(b), .. }) => plain(&b),
                    _ => String::new(),
                },
                None => deck
                    .notes(slide_id)?
                    .map(|n| plain(&n.body))
                    .unwrap_or_default(),
            };
            let query = token(&text).unwrap_or_else(|| "{{".into());
            app.editor = Editor::new(app.ui.ime_hangul);
            app.editor.caret = query.len();
            let find = &mut app.ui.find;
            find.open = true;
            find.focused = true;
            find.focus_replace = false;
            find.query = query;
            app.find_refresh();
        }
        // Pictures take their alt text in the picture dialog.
        QuickFix::AltText
            if finding.shape_id.is_some_and(|id| {
                selected_shape(app.session.deck().shapes(slide_id).unwrap_or_default(), id)
                    .is_some_and(|s| matches!(s.kind, ShapeKind::Picture { .. }))
            }) =>
        {
            super::popovers::open_dialog(app, ActionId::CropPicture)?
        }
        QuickFix::AltText => format_drawer(app),
        QuickFix::EditText => {
            if app.begin_inline(slide_id, ActionId::InsertTextBox).is_err() {
                format_drawer(app)
            }
        }
        QuickFix::Hyperlink => app.execute(ActionId::InsertHyperlink, false)?,
        QuickFix::EditTitle => app.begin_inline(slide_id, ActionId::EditTitle)?,
        QuickFix::EditNotes => app.begin_inline(slide_id, ActionId::EditNotes)?,
    }
    Ok(())
}

pub(super) fn handle_event(app: &mut StudioApp, event: &Event) -> Option<InputOutcome> {
    if let Event::Mouse(m) = event {
        if m.kind == MouseEventKind::Down(MouseButton::Left) {
            if let Some(StudioHit::AuditQuickFix(i)) = app.hits.hit(m.column, m.row) {
                if let Err(e) = apply_quick_fix(app, i) {
                    app.toasts.error(e.to_string())
                }
                return Some(InputOutcome::Base);
            }
        }
    }
    let click = clicked(app, event);
    let key = match event {
        Event::Key(k) if matches!(k.code, KeyCode::Up | KeyCode::Down | KeyCode::Enter) => k.code,
        _ if click.is_some() => KeyCode::Enter,
        _ => return None,
    };
    match report(app.session.deck(), app.deck_epoch) {
        Ok(report) => {
            let drawer = app.right_drawer.as_mut()?;
            if let Some(index) = click {
                drawer.selected = index
            }
            navigate(&mut drawer.selected, report.findings.len(), key);
            if let Some(finding) = report.findings.get(drawer.selected) {
                jump(app, finding)
            }
        }
        Err(e) => app.toasts.error(e.to_string()),
    }
    Some(InputOutcome::Base)
}

pub(super) fn findings(view: &StudioFrameView<'_>, width: usize) -> (String, Vec<(usize, String)>) {
    let report = match report(view.deck, view.deck_epoch) {
        Ok(report) => report,
        Err(e) => return (e.to_string(), vec![]),
    };
    let ko = view.ui.ko;
    let s = &report.summary;
    let (structural, fidelity) = (report.checks_run.len(), report.fidelity_checks_run.len());
    let summary = if ko {
        let full = format!(
            "구조 {structural} · 충실도 {fidelity} · 경고 {} · 정보 {}",
            s.warnings, s.info
        );
        if unicode_width::UnicodeWidthStr::width(full.as_str()) <= width {
            full
        } else {
            format!(
                "검사 {} · 경고 {} · 정보 {}",
                structural + fidelity,
                s.warnings,
                s.info
            )
        }
    } else {
        let full = format!(
            "Structural {structural} · Fidelity {fidelity} · {} warnings · {} info",
            s.warnings, s.info
        );
        if full.len() <= width {
            full
        } else {
            format!(
                "{structural}+{fidelity} · {} warn · {} info",
                s.warnings, s.info
            )
        }
    };
    let mut lines = vec![];
    for (i, f) in report.findings.iter().enumerate() {
        let severity = if f.severity == "info" { "[i]" } else { "[!]" };
        let label = if ko { "슬라이드" } else { "Slide" };
        let message = if ko {
            match f.check {
                "missing_notes" => "발표자 노트가 없습니다".into(),
                "empty_slide" => "표시할 내용이 없습니다".into(),
                "shape_off_slide" => "도형이 슬라이드 경계를 벗어납니다".into(),
                "missing_alt" => "설명이나 제목을 추가하세요".into(),
                "unreplaced_token" if f.message.ends_with("notes") => {
                    "노트에 미완성 자리 표시자가 있습니다".into()
                }
                "unreplaced_token" => "본문에 미완성 자리 표시자가 있습니다".into(),
                "text_overflow" => f
                    .message
                    .replace("Text height", "텍스트 높이")
                    .replace("pt exceeds the", "pt, 상자 높이")
                    .replace("pt inner box by", "pt, 초과량"),
                "low_contrast" => f
                    .message
                    .replace("Contrast", "명암비")
                    .replace("is below", "미달, 기준"),
                _ => f.message.clone(),
            }
        } else {
            f.message.clone()
        };
        let kind = match (report.fidelity_checks_run.iter().any(|c| c == f.check), ko) {
            (false, _) => "",
            (true, true) => " · 충실도",
            (true, false) => " · Fidelity",
        };
        lines.push((i, format!("{severity} {label} {}{kind}", f.slide_index + 1)));
        lines.extend(
            wrap_plain_text(&message, width)
                .into_iter()
                .map(|line| (i, line)),
        );
    }
    (summary, lines)
}
