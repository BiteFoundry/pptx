use super::{
    input::InputOutcome,
    review_drawer::{clicked, navigate},
    StudioApp, StudioFrameView,
};
use crate::audit::{AuditReport, SlideAudit};
use bitefoundry_pptx::PptxDeck;
use bitefoundry_tui_chrome::wrap_plain_text;
use ratatui::crossterm::event::{Event, KeyCode};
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

pub(super) fn handle_event(app: &mut StudioApp, event: &Event) -> Option<InputOutcome> {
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
                app.select_slide(finding.slide_id);
                app.ui.selected_shape_id = finding.shape_id;
                app.manip.selected_ids = finding.shape_id.into_iter().collect();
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
    let summary = if ko {
        format!("경고 {} · 정보 {}", s.warnings, s.info)
    } else {
        format!("{} warnings · {} info", s.warnings, s.info)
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
        lines.push((i, format!("{severity} {label} {}", f.slide_index + 1)));
        lines.extend(
            wrap_plain_text(&message, width)
                .into_iter()
                .map(|line| (i, line)),
        );
    }
    (summary, lines)
}
