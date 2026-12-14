use super::{
    chrome::{rows, Chrome},
    input::InputOutcome,
    review_drawer::{clicked, navigate},
    StudioApp, StudioFrameView, StudioHit,
};
use crate::audit::{AuditReport, SlideAudit};
use bitefoundry_pixel_ui::UiFontRole;
use bitefoundry_pptx::PptxDeck;
use bitefoundry_tui_chrome::wrap_plain_text;
use ratatui::{
    crossterm::event::{Event, KeyCode},
    layout::Rect,
};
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

pub(super) fn paint(view: &StudioFrameView<'_>, bar: &mut Chrome<'_, '_>, mut area: Rect) {
    let report = match report(view.deck, view.deck_epoch) {
        Ok(report) => report,
        Err(e) => {
            return bar.label(
                rows(&mut area, 1),
                &e.to_string(),
                view.palette.ink,
                UiFontRole::Secondary,
            )
        }
    };
    let selected = view
        .right_drawer
        .unwrap()
        .selected
        .min(report.findings.len().saturating_sub(1));
    let summary = &report.summary;
    bar.label(
        rows(&mut area, 1),
        &format!("{} warnings · {} info", summary.warnings, summary.info),
        view.palette.ink,
        UiFontRole::Secondary,
    );
    let mut slide = None;
    let mut lines = Vec::new();
    let mut start = 0;
    for (i, f) in report.findings.iter().enumerate() {
        if slide != Some(f.slide_id) {
            lines.push((i, format!("Slide {}", f.slide_index + 1), true));
            slide = Some(f.slide_id)
        }
        let ratio = f
            .contrast_ratio
            .map_or(String::new(), |n| format!(" · {n:.2}:1"));
        let severity = if f.severity == "info" { "i" } else { "!" };
        lines.push((i, format!("{severity} {}{ratio}", f.check), false));
        for line in wrap_plain_text(&f.message, usize::from(area.width.max(1))) {
            lines.push((i, line, false))
        }
        if i == selected {
            start = lines.len().saturating_sub(usize::from(area.height))
        }
    }
    for (i, text, heading) in lines.into_iter().skip(start).take(area.height as usize) {
        let row = rows(&mut area, 1);
        bar.register(row, StudioHit::ModalItem(i));
        let color = if i == selected {
            view.palette.accent
        } else {
            view.palette.ink
        };
        bar.label(
            row,
            &text,
            color,
            if heading {
                UiFontRole::Primary
            } else {
                UiFontRole::Secondary
            },
        );
    }
}
