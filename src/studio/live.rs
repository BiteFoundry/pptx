//! Live collaboration with agents: reload the deck after an edit made outside the Studio, and a
//! loopback bridge that shows agents the selection and lets them move the view.
use super::{
    canvas_edit, clipboard, geom::DirtySlots, DrawerKind, EditMode, FormatPainterMode, StudioApp,
    ViewMode,
};
use bitefoundry_runtime::live_watch::{ExternalChangeTracker, LiveWatcher};
use bitefoundry_serve::studio_bridge::{
    GotoRequest, SelectionSnapshot, SharedSelection, StudioBridge,
};
use ratatui::crossterm::event::Event;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    mem,
    path::{Path, PathBuf},
    sync::{mpsc::Sender, Arc, PoisonError, RwLock},
};

/// What wakes the event loop.
pub enum StudioEvent {
    Terminal(Event),
    /// The terminal reader stopped, so no more input can arrive.
    InputClosed,
    /// The open file may have changed on disk.
    ExternalChange,
    /// An agent asks for a slide or shape.
    Goto(GotoRequest),
}

/// Reports the end of terminal input when the reader thread drops it. The watcher and the bridge
/// hold senders too, so the channel itself never closes.
pub(super) struct InputSender(pub Sender<StudioEvent>);

impl InputSender {
    pub fn send(&self, ev: Event) -> bool {
        self.0.send(StudioEvent::Terminal(ev)).is_ok()
    }
}

impl Drop for InputSender {
    fn drop(&mut self) {
        let _ = self.0.send(StudioEvent::InputClosed);
    }
}

/// (session, deck epoch, slide, shapes, view, slideshow, dirty) of the published selection.
type ShownKey = (u64, u64, u32, BTreeSet<u32>, ViewMode, bool, bool);

#[derive(Default)]
pub(super) struct Live {
    /// Set while an event loop runs. Without one the file is neither watched nor registered.
    events: Option<Sender<StudioEvent>>,
    bridge_enabled: bool,
    path: Option<PathBuf>,
    tracker: Option<ExternalChangeTracker>,
    watcher: Option<LiveWatcher>,
    bridge: Option<StudioBridge>,
    check_disk: bool,
    /// An external version waits until the deck is clean and idle.
    reload_due: bool,
    gotos: Vec<GotoRequest>,
    shared: SharedSelection,
    shown: Option<ShownKey>,
}

impl StudioApp {
    /// The next key or mouse release belongs to something the user has started, so neither a
    /// reload nor a goto may change what it applies to.
    pub fn has_active_interaction(&self) -> bool {
        let ui = &self.ui;
        let focused = self.drawer_focus;
        let drawer = self.right_drawer.as_ref().is_some_and(|d| match d.kind {
            DrawerKind::Format => ui.format_editing || (focused && ui.format_focus > 0),
            DrawerKind::Review => {
                focused
                    && (!d.query.is_empty() || ui.editing_comment_id.is_some() || d.row_selected)
            }
            DrawerKind::Selection => focused,
            DrawerKind::Transitions => focused && ui.transition_selected > 0,
            DrawerKind::Animations => focused && d.row_selected,
            DrawerKind::Files => focused && !d.query.is_empty(),
            DrawerKind::Audit => false,
        });
        drawer
            || !matches!(ui.edit_mode, EditMode::Normal)
            || self.is_drag_active()
            || ui.drag_reorder.as_ref().is_some_and(|d| d.is_engaged())
            || ui.active_popover.is_some()
            || ui.keytips_open
            || ui.format_painter != FormatPainterMode::Off
            || !self.draft.is_empty()
            || self.manip.text_draft.is_some()
            || (ui.find.open && ui.find.focused)
            || ui.slideshow.is_some()
            || clipboard::has_pending_slide_move(self.session.deck())
    }

    /// Hand the keyboard back to the canvas while the drawer stays open. A comment being edited
    /// keeps its draft.
    pub(super) fn leave_drawer(&mut self) {
        self.drawer_focus = false;
        self.ui.format_editing = false;
        self.ui.format_draft.clear();
        self.ui.format_focus = 0;
        self.ui.transition_selected = 0;
        if let Some(d) = self.right_drawer.as_mut() {
            d.row_selected = false;
        }
    }

    /// Close the drawer with everything that was focused or typed in it.
    pub(super) fn close_drawer(&mut self) {
        self.leave_drawer();
        self.ui.editing_comment_id = None;
        self.right_drawer = None;
    }

    /// Start watching the open file, and register it for agents when `bridge` is set. Pass what
    /// arrives on `events` to [`Self::receive`], then call [`Self::settle`].
    pub fn go_live(&mut self, events: Sender<StudioEvent>, bridge: bool) {
        self.live.events = Some(events);
        self.live.bridge_enabled = bridge;
        self.connect();
    }

    /// The session now matches its file. `switched` means another document was opened.
    pub(super) fn watch_source(&mut self, switched: bool) {
        let path = self.session.path().map(Path::to_path_buf);
        self.external_changed = false;
        self.live.reload_due = false;
        self.live.tracker = path.as_ref().map(|path| {
            let bytes = self.session.deck().package().source_bytes();
            ExternalChangeTracker::new(path, bytes)
        });
        if let Some(path) = &path {
            self.recent.push(path.clone());
        }
        if switched || self.live.path != path {
            self.live.path = path;
            self.connect();
        }
    }

    /// Point the watcher and the bridge at the open file. A deck without a file has neither.
    fn connect(&mut self) {
        self.live.watcher = None;
        let old = self.live.bridge.take();
        let (Some(events), Some(path)) = (self.live.events.clone(), self.live.path.clone()) else {
            return;
        };
        let changed = events.clone();
        let on_change = move || drop(changed.send(StudioEvent::ExternalChange));
        match LiveWatcher::spawn(&path, on_change) {
            Ok(watcher) => self.live.watcher = Some(watcher),
            Err(e) => self.toasts.warn(e.to_string()),
        }
        // The file can have changed after it was read and before the watcher started.
        self.live.check_disk = true;
        if !self.live.bridge_enabled {
            return;
        }
        // The old token must never read this document, so it gets its own snapshot.
        let shared = Arc::new(RwLock::new(self.selection_snapshot()));
        self.live.shared = shared.clone();
        self.live.shown = None;
        let bridge = match old {
            Some(bridge) => bridge.rotate(&path, shared),
            None => StudioBridge::start("pptx", &path, shared, move |request| {
                drop(events.send(StudioEvent::Goto(request)))
            }),
        };
        match bridge {
            Ok(bridge) => self.live.bridge = Some(bridge),
            Err(e) => self.toasts.warn(if self.ui.ko {
                format!("에이전트 연결 꺼짐: {e}")
            } else {
                format!("Agent bridge is off: {e}")
            }),
        }
    }

    /// Prefer this Studio when several have the same file open.
    pub(super) fn mark_active(&self) {
        if let Some(bridge) = &self.live.bridge {
            bridge.mark_active();
        }
    }

    /// Queue what the watcher or the bridge sent until [`Self::settle`].
    pub fn receive(&mut self, ev: StudioEvent) {
        match ev {
            StudioEvent::ExternalChange => self.live.check_disk = true,
            StudioEvent::Goto(request) => self.live.gotos.push(request),
            StudioEvent::Terminal(_) | StudioEvent::InputClosed => {}
        }
    }

    /// Act on outside changes once every key and click that arrived is handled. Returns true
    /// when the frame needs a repaint.
    pub fn settle(&mut self) -> bool {
        let mut repaint = self.live.check_disk && self.check_disk();
        if self.live.reload_due && !self.dirty && !self.has_active_interaction() {
            repaint = true;
            // After a failed open the banner stays, and the next change tries again.
            self.live.reload_due = false;
            let _ = self.reload_deck();
        }
        for request in mem::take(&mut self.live.gotos) {
            if !request.is_active() {
                continue;
            }
            repaint = true;
            match self.goto(&request.payload) {
                Ok(target) => {
                    self.publish_selection();
                    request.accept(target);
                }
                Err(reason) => request.reject(reason),
            }
        }
        self.publish_selection();
        repaint
    }

    /// Compare the file with the loaded deck. Returns true when the banner came or went.
    fn check_disk(&mut self) -> bool {
        self.live.check_disk = false;
        let tracker = self.live.tracker.as_mut();
        let changed = tracker.is_some_and(ExternalChangeTracker::has_external_change);
        self.live.reload_due = changed;
        let flipped = mem::replace(&mut self.external_changed, changed) != changed;
        if flipped {
            self.mark_dirty(DirtySlots::TOP | DirtySlots::STATUS);
        }
        flipped
    }

    /// Dismiss the banner for this external version. Saving still refuses to overwrite it, and a
    /// newer version brings the banner back.
    pub(super) fn keep_my_edits(&mut self) {
        if let Some(tracker) = self.live.tracker.as_mut() {
            tracker.keep_my_edits();
        }
        self.live.reload_due = false;
        self.external_changed = false;
    }

    /// The view that hides the slide editor, if one is open.
    fn other_view(&self) -> Option<&'static str> {
        match self.ui.view_mode {
            _ if self.ui.slideshow.is_some() => Some("slideshow"),
            ViewMode::SlideMaster => Some("slide_master"),
            ViewMode::SlideSorter => Some("slide_sorter"),
            ViewMode::Normal | ViewMode::Focus => None,
        }
    }

    /// Show the slide and shape an agent asked for, or say why not without moving anything.
    fn goto(&mut self, payload: &Value) -> Result<Value, &'static str> {
        let (slide_id, shape_id) = parse_target(payload).ok_or("invalid_target")?;
        if let Some(view) = self.other_view() {
            return Err(view);
        }
        if self.dirty {
            return Err("dirty");
        }
        if self.has_active_interaction() {
            return Err("active_interaction");
        }
        // The target may exist only in the version on disk.
        self.check_disk();
        if mem::take(&mut self.live.reload_due) && self.reload_deck().is_err() {
            return Err("reload_failed");
        }
        let deck = self.session.deck();
        let slide = deck.slides().iter().find(|s| s.slide_id == slide_id);
        let part = slide.ok_or("not_found")?.part_path.clone();
        let mut top = None;
        if let Some(id) = shape_id {
            let shapes = deck.shapes(slide_id).map_err(|_| "not_found")?;
            let found = shapes.into_iter().find(|s| canvas_edit::owns(s, id));
            let found = found.ok_or("not_found")?;
            let hidden = crate::render::hidden_shape_ids(deck, &part);
            if hidden.contains(&id) || hidden.contains(&found.id) {
                return Err("hidden_shape");
            }
            top = Some(found);
        }
        self.select_slide(slide_id);
        // A shape inside a group is selected the way a double-click enters the group.
        self.ui.group_edit_id = top.as_ref().map(|s| s.id).filter(|g| Some(*g) != shape_id);
        canvas_edit::select(self, shape_id);
        if let Some(top) = &top {
            canvas_edit::reveal(self, top);
        }
        self.mark_dirty(DirtySlots::ALL);
        let shown = canvas_edit::selection(self);
        if self.current_slide_id() != Some(slide_id) || !shown.iter().copied().eq(shape_id) {
            return Err("not_found");
        }
        Ok(json!({"slide_id":slide_id,"shape_id":shape_id}))
    }

    /// The selection as agents see it.
    pub fn selection_snapshot(&self) -> SelectionSnapshot {
        let selection = match (self.other_view(), self.current_slide_id()) {
            (Some(view), _) => json!({"kind":"none","reason":view}),
            (None, None) => json!({"kind":"none","reason":"no_slides"}),
            (None, Some(slide_id)) => {
                let ids = canvas_edit::selection(self);
                let shapes = self.session.deck().shapes(slide_id).unwrap_or_default();
                let text: Vec<_> = canvas_edit::flat(&shapes)
                    .into_iter()
                    .filter(|s| ids.contains(&s.id))
                    .map(clipboard::description)
                    .collect();
                json!({
                    "kind": "pptx_shapes",
                    "slide_id": slide_id,
                    "shape_ids": ids,
                    "text_preview": text.join("\n"),
                })
            }
        };
        let path = self.session.path().unwrap_or(Path::new(""));
        SelectionSnapshot {
            app: "pptx".into(),
            file: path.display().to_string(),
            dirty: self.dirty,
            selection,
        }
    }

    /// Give the bridge the current selection if it changed since the last call.
    fn publish_selection(&mut self) {
        if self.live.bridge.is_none() {
            return;
        }
        let key = (
            self.session_id,
            self.deck_epoch,
            self.ui.selected_slide_id,
            canvas_edit::selection(self),
            self.ui.view_mode,
            self.ui.slideshow.is_some(),
            self.dirty,
        );
        if self.live.shown.as_ref() == Some(&key) {
            return;
        }
        let snapshot = self.selection_snapshot();
        let mut shared = (self.live.shared.write()).unwrap_or_else(PoisonError::into_inner);
        *shared = snapshot;
        drop(shared);
        self.live.shown = Some(key);
    }
}

/// `{slide_id, shape_id?}` of a goto.
fn parse_target(payload: &Value) -> Option<(u32, Option<u32>)> {
    let id = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok());
    let shape = match &payload["shape_id"] {
        Value::Null => None,
        v => Some(id(v)?),
    };
    Some((id(&payload["slide_id"])?, shape))
}
