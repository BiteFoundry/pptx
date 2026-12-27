//! Live collaboration with agents: reload the deck after an edit made outside the Studio, and a
//! loopback bridge that shows agents the selection and lets them move the view.
use super::{
    canvas_edit, clipboard, geom::DirtySlots, text_ui, DrawerKind, EditMode, FormatPainterMode,
    StudioApp, StudioHit, ViewMode,
};
use bitefoundry_runtime::live_watch::{ExternalChangeTracker, LiveWatcher};
use bitefoundry_serve::studio_bridge::{
    GotoRequest, SelectionSnapshot, SharedSelection, StudioBridge,
};
use bitefoundry_tui_mouse::HitMap;
use ratatui::{buffer::Buffer, crossterm::event::Event};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, VecDeque},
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

/// A goto that is answered once its target is on the screen.
struct Moved {
    request: GotoRequest,
    target: Target,
    from: Place,
}

type Target = (u32, Option<u32>);

/// Where the user was before a goto.
struct Place {
    slide_id: u32,
    shapes: BTreeSet<u32>,
    primary: Option<u32>,
    group: Option<u32>,
    cell: Option<(u32, usize, usize)>,
    pan: [f32; 2],
}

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
    gotos: VecDeque<GotoRequest>,
    /// The view moved to this target, and no frame has shown it yet.
    moved: Option<Moved>,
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
    /// arrives on `events` to [`Self::receive`], then call [`Self::settle`], and
    /// [`Self::frame_drawn`] after each frame.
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
            StudioEvent::Goto(request) => self.live.gotos.push_back(request),
            StudioEvent::Terminal(_) | StudioEvent::InputClosed => {}
        }
    }

    /// Act on outside changes once every key and click that arrived is handled. Returns true
    /// when the frame needs a repaint. After a goto moved the view, the next one waits until
    /// [`Self::frame_drawn`] has answered it.
    pub fn settle(&mut self) -> bool {
        let mut repaint = self.live.check_disk && self.check_disk();
        if self.live.reload_due && !self.dirty && !self.has_active_interaction() {
            repaint = true;
            // After a failed open the banner stays, and the next change tries again.
            self.live.reload_due = false;
            let _ = self.reload_deck();
        }
        while self.live.moved.is_none() {
            let Some(request) = self.live.gotos.pop_front() else {
                break;
            };
            if !request.is_active() {
                continue;
            }
            repaint = true;
            match self.goto(&request.payload) {
                Ok((target, from)) => {
                    self.live.moved = Some(Moved {
                        request,
                        target,
                        from,
                    })
                }
                Err(reason) => request.reject(reason),
            }
        }
        self.publish_selection();
        repaint
    }

    /// A goto moved the view and waits for its frame.
    pub(super) fn awaits_frame(&self) -> bool {
        self.live.moved.is_some()
    }

    /// Another goto waits for [`Self::settle`].
    pub(super) fn has_queued_goto(&self) -> bool {
        !self.live.gotos.is_empty()
    }

    /// Answer the goto whose target the frame just drawn shows.
    pub fn frame_drawn(&mut self) {
        let Some(moved) = self.live.moved.take() else {
            return;
        };
        let (slide_id, shape_id) = moved.target;
        if self.other_view().is_some()
            || self.current_slide_id() != Some(slide_id)
            || !canvas_edit::selection(self).into_iter().eq(shape_id)
        {
            return moved.request.reject("active_interaction");
        }
        if let Some(id) = shape_id {
            let bounds = if self.text_ui {
                None
            } else {
                canvas_edit::drawn_bounds(self, slide_id, id)
            };
            let shown = match &bounds {
                Some(b) => canvas_edit::is_visible(self, b),
                None => self.text_ui && has_shape(&self.hits, id),
            };
            if !shown {
                // The canvas changed size before this frame. A pan may still show the shape.
                if bounds.is_some_and(|b| canvas_edit::reveal(self, &b)) {
                    self.mark_dirty(DirtySlots::ALL);
                    self.live.moved = Some(moved);
                    return;
                }
                self.go_back(moved.from);
                self.publish_selection();
                return moved.request.reject("not_visible");
            }
        }
        self.publish_selection();
        let target = json!({"slide_id":slide_id,"shape_id":shape_id});
        moved.request.accept(target);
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

    /// Move to the slide and shape an agent asked for, or say why not without moving anything.
    fn goto(&mut self, payload: &Value) -> Result<(Target, Place), &'static str> {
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
        // The target may exist only in the version on disk. With no edits left to keep, that
        // includes a version dismissed with [K].
        self.check_disk();
        let tracker = self.live.tracker.as_ref();
        let stale = mem::take(&mut self.live.reload_due)
            || tracker.is_some_and(ExternalChangeTracker::save_conflicts);
        if stale && self.reload_deck().is_err() {
            return Err("reload_failed");
        }
        let deck = self.session.deck();
        let slide = deck.slides().iter().find(|s| s.slide_id == slide_id);
        let slide = slide.ok_or("not_found")?;
        let (index, part) = (slide.index, slide.part_path.clone());
        let from = self.place();
        let mut group = None;
        if let Some(id) = shape_id {
            let shapes = deck.shapes(slide_id).map_err(|_| "not_found")?;
            let found = shapes.into_iter().find(|s| canvas_edit::owns(s, id));
            let found = found.ok_or("not_found")?;
            let hidden = crate::render::hidden_shape_ids(deck, &part);
            if hidden.contains(&id) || hidden.contains(&found.id) {
                return Err("hidden_shape");
            }
            group = Some(found.id).filter(|g| *g != id);
            if self.text_ui {
                if !self.text_view_shows(index, &hidden, id) {
                    return Err("not_visible");
                }
            } else {
                // Only a shape in a hidden group is left out of the scene.
                let bounds = canvas_edit::drawn_bounds(self, slide_id, id).ok_or("hidden_shape")?;
                if !canvas_edit::reveal(self, &bounds) {
                    return Err("not_visible");
                }
            }
        }
        self.select_slide(slide_id);
        // A shape inside a group is selected the way a double-click enters the group.
        self.ui.group_edit_id = group;
        canvas_edit::select(self, shape_id);
        self.mark_dirty(DirtySlots::ALL);
        Ok(((slide_id, shape_id), from))
    }

    /// Whether the text view would draw the shape on the slide at `index`. Text view loads no
    /// fonts, so this asks its own renderer instead of building a scene.
    fn text_view_shows(&self, index: usize, hidden: &BTreeSet<u32>, id: u32) -> bool {
        let stage = self.hits.find_rect(|h| *h == StudioHit::CanvasStage);
        let area = stage.unwrap_or(self.layout.canvas);
        let mut view = self.frame_view();
        view.active_slide_index = index;
        view.active_shapes = None;
        view.active_hidden_shapes = hidden;
        view.active_animations = &[];
        let (mut buf, mut hits) = (Buffer::empty(area), HitMap::new());
        text_ui::slide_card(&mut buf, &view, &mut hits, area, None);
        has_shape(&hits, id)
    }

    fn place(&self) -> Place {
        Place {
            slide_id: self.ui.selected_slide_id,
            shapes: self.manip.selected_ids.clone(),
            primary: self.ui.selected_shape_id,
            group: self.ui.group_edit_id,
            cell: self.ui.table_cell,
            pan: self.ui.pan_pt,
        }
    }

    /// Undo the move of a goto whose target did not show.
    fn go_back(&mut self, from: Place) {
        self.select_slide(from.slide_id);
        if self.current_slide_id() == Some(from.slide_id) {
            self.manip.selected_ids = from.shapes;
            self.ui.selected_shape_id = from.primary;
            self.ui.group_edit_id = from.group;
            self.ui.table_cell = from.cell;
            self.ui.pan_pt = from.pan;
        }
        self.mark_dirty(DirtySlots::ALL);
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

fn has_shape(hits: &HitMap<StudioHit>, id: u32) -> bool {
    hits.find_rect(|h| *h == StudioHit::CanvasShape(id))
        .is_some()
}

/// `{slide_id, shape_id?}` of a goto.
fn parse_target(payload: &Value) -> Option<Target> {
    let id = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok());
    let shape = match &payload["shape_id"] {
        Value::Null => None,
        v => Some(id(v)?),
    };
    Some((id(&payload["slide_id"])?, shape))
}
