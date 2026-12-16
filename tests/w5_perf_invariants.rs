//! Public-contract integration tests for v0.5.1 performance and memory invariants.
use bitefoundry_pptx::{PptxEdit, WorkingParts};
use pptx_cli::{
    audit::SlideAudit,
    session::{DeckSession, SaveOptions},
    studio::{audit_drawer, ActionId, StudioApp},
};
use ratatui::{backend::TestBackend, Terminal};
use std::fs;

#[test]
fn session_save_rebases_keeps_history_and_detects_tamper_past_64k() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.pptx");
    let mut deck = bitefoundry_pptx::PptxDeck::blank().unwrap();
    let mut w = WorkingParts::new(deck.package());
    // Store an incompressible > 100 KiB part so the ZIP itself exceeds the 64 KiB streaming chunk.
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let blob: Vec<u8> = (0..120_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect();
    w.stage("ppt/media/blob.bin", blob);
    let (patch, _) = w.into_patch_and_replay(false).unwrap();
    fs::write(&path, deck.save_patched_to_bytes(&patch).unwrap()).unwrap();
    deck = bitefoundry_pptx::PptxDeck::from_bytes(fs::read(&path).unwrap(), Default::default())
        .unwrap();
    let slide_id = deck.slides()[0].slide_id;
    assert!(deck.package().source_bytes().len() > 65_536);

    let mut session = DeckSession::open(&path).unwrap();
    assert!(!session.has_external_change().unwrap());
    session
        .apply_edits_labeled(
            &[PptxEdit::SetSlideHidden {
                slide_id,
                hidden: true,
            }],
            &Default::default(),
            Some("Hide"),
        )
        .unwrap();
    assert!(session.deck().package().has_overlay());
    session.save(SaveOptions::default()).unwrap();
    assert!(!session.deck().package().has_overlay());
    assert_eq!(session.undo_label(), Some("Hide"));
    assert!(!session.has_external_change().unwrap());

    // Flip 1 byte past the 64 KiB boundary with the same file length.
    let mut disk = fs::read(&path).unwrap();
    let flip_at = 70_000.min(disk.len() - 1);
    disk[flip_at] ^= 0x01;
    fs::write(&path, &disk).unwrap();
    assert!(session.has_external_change().unwrap());
}

#[test]
fn duplicate_shape_is_single_undo_step_and_independent() {
    let mut app = StudioApp::blank(false, true).unwrap();
    let slide_id = app.current_slide_id().unwrap();
    app.perform_action(ActionId::InsertRect);
    let orig_id = app.ui.selected_shape_id.unwrap();
    assert_eq!(app.session.deck().shapes(slide_id).unwrap().len(), 1);
    app.perform_action(ActionId::DuplicateSlide);
    let shapes = app.session.deck().shapes(slide_id).unwrap();
    assert_eq!(shapes.len(), 2);
    let dup_id = app.ui.selected_shape_id.unwrap();
    assert_ne!(dup_id, orig_id);
    // Undo removes the duplicate in a single step, leaving only the original.
    app.perform_action(ActionId::Undo);
    let after_undo = app.session.deck().shapes(slide_id).unwrap();
    assert_eq!(after_undo.len(), 1);
    assert_eq!(after_undo[0].id, orig_id);
}

#[test]
fn read_only_audit_runs_and_blocks_mutating_quick_fix() {
    let mut app = StudioApp::blank(false, true).unwrap();
    app.read_only = true;
    app.perform_action(ActionId::ToggleAuditDrawer);
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.draw_text(f).unwrap()).unwrap();
    let report = SlideAudit::run(app.session.deck()).unwrap();
    assert!(
        !report.findings.is_empty(),
        "blank deck should report findings such as empty_slide / missing_notes"
    );
    if let Some((idx, _)) = report
        .findings
        .iter()
        .enumerate()
        .find(|(_, f)| audit_drawer::QuickFix::for_check(f.check).is_some_and(|q| q.mutates()))
    {
        assert!(audit_drawer::apply_quick_fix(&mut app, idx).is_err());
    }
    // F6 stays unlocked on an unprobed Text UI app.
    app.perform_action(ActionId::ToggleTextUi);
    assert!(!app.text_ui);
    app.perform_action(ActionId::ToggleTextUi);
    assert!(app.text_ui);
}
