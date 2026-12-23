//! The wasm glue: one `Editor` owns the replica, the engine scene, the
//! cameras and pane layout, the reducer state, and the GPU. DOM handlers, the socket, and storage reach
//! it through `Shared`. Signals hold only plain copies, refreshed by `sync`
//! after every mutation, so no borrow is held while Leptos reacts.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::rc::{Rc, Weak};
use std::time::Duration;

use client::camera::{Cameras, Layout, QUAD, Sight};
use client::components::{self, Source};
use client::dimension;
use client::documents::{self, Documents, Home, Remembered};
use client::elevation::{self, Lift};
use client::file;
use client::floors::Floors;
use client::history::History;
use client::interaction::{
    self, Command, Ctx, DocOp, Event, GROUND, Key, Mode, Mods, Pointer, State, Tool,
};
use client::look;
use client::overlay;
use client::style::{self, Style};
use client::touch::{Gesture, Touches};
use doc::{Change, Dimension, Dirty, Doc, NodeId, Point3, Presence, Profile, WorkPlane};
use engine::{Camera, Gpu, HoloParams, Scene, View};
use glam::DVec3;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Blob, Element, HtmlAnchorElement, HtmlCanvasElement, Url};

use crate::collab::{self, Collab, Got, Invite, Socket};
use crate::store::Store;

pub type Shared = Rc<RefCell<Editor>>;

/// A remote client, for the peer list.
#[derive(Clone, Debug, PartialEq)]
pub struct Peer {
    pub id: u32,
    pub hue: f64,
    pub me: bool,
}

/// Where the text overlay sits, in CSS pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct TextBox {
    pub key: String,
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    pub value: String,
}

/// Plain copies of editor state for the chrome.
#[derive(Copy, Clone, Debug)]
pub struct Ui {
    pub status: RwSignal<String>,
    /// GPU init state, kept apart so connection updates never hide it.
    pub gpu: RwSignal<String>,
    /// Frames a second and triangles a frame, for the status readout.
    pub perf: RwSignal<String>,
    pub peers: RwSignal<Vec<Peer>>,
    /// Bumped on every document change.
    pub rev: RwSignal<u64>,
    pub tool: RwSignal<Tool>,
    pub selected: RwSignal<usize>,
    /// The first styleable selected node's style; None hides the panel.
    pub style: RwSignal<Option<Style>>,
    /// The first movable selected node's height above the ground; None when
    /// nothing selected can move.
    pub elevation: RwSignal<Option<i32>>,
    pub text: RwSignal<Option<TextBox>>,
    pub floor: RwSignal<Option<i32>>,
    pub layout: RwSignal<Layout>,
    /// None until the document is loaded.
    pub dimension: RwSignal<Option<Dimension>>,
    pub holo: RwSignal<HoloParams>,
    pub lab: RwSignal<bool>,
    pub library: RwSignal<bool>,
    /// The invite control to show, if any.
    pub invite: RwSignal<Option<Invite>>,
}

impl Ui {
    pub fn new(holo: HoloParams) -> Ui {
        Ui {
            status: RwSignal::new("connecting".into()),
            gpu: RwSignal::new("starting GPU".into()),
            perf: RwSignal::new(String::new()),
            peers: RwSignal::new(Vec::new()),
            rev: RwSignal::new(0),
            tool: RwSignal::new(Tool::Select),
            selected: RwSignal::new(0),
            style: RwSignal::new(None),
            elevation: RwSignal::new(None),
            text: RwSignal::new(None),
            floor: RwSignal::new(None),
            layout: RwSignal::new(Layout::default()),
            dimension: RwSignal::new(None),
            holo: RwSignal::new(holo),
            lab: RwSignal::new(false),
            library: RwSignal::new(false),
            invite: RwSignal::new(None),
        }
    }
}

fn set<T: PartialEq + Send + Sync + 'static>(s: RwSignal<T>, v: T) {
    if s.with_untracked(|old| *old != v) {
        s.set(v);
    }
}

#[derive(Debug)]
pub struct Editor {
    pub ui: Ui,
    pub collab: Collab,
    pub page: Option<NodeId>,
    pub scene: Scene,
    pub cams: Cameras,
    pub layout: Layout,
    /// Index into `panes()` of the pane under the pointer, held from a press
    /// to its release.
    pub active: usize,
    /// Canvas size in device pixels.
    pub size: [u32; 2],
    pub dpr: f64,
    pub state: State,
    pub tool: Tool,
    pub history: History,
    pub floors: Option<Floors>,
    pub gpu: Option<Gpu>,
    pub canvas: Option<HtmlCanvasElement>,
    pub overlay: Option<Element>,
    pub space: bool,
    pub touches: Touches,
    /// The last pointer was a finger, which needs bigger targets.
    pub finger: bool,
    hover: Option<NodeId>,
    cursor: Option<DVec3>,
    pending_text: Option<String>,
    flush_scheduled: bool,
    pub composing: bool,
    sent: Option<Presence>,
    sent_at: f64,
    /// When each draw of the last second happened, oldest first.
    frames: VecDeque<f64>,
    /// When `Ui::perf` was last written.
    perf_at: f64,
    rev: u64,
    empty: Doc,
    /// What the document list last recorded for this copy.
    remembered: Option<Remembered>,
}

impl Editor {
    pub fn new(ui: Ui, room: String, home: Home, remembered: Remembered) -> Editor {
        let cams = Cameras::new(Camera {
            target: DVec3::new(4.0, 4.0, 0.0),
            ..Camera::default()
        });
        Editor {
            ui,
            collab: Collab::new(room, home, remembered),
            page: None,
            scene: Scene::default(),
            cams,
            layout: Layout::default(),
            active: 0,
            size: [1, 1],
            dpr: 1.0,
            state: State::default(),
            tool: Tool::Select,
            history: History::default(),
            floors: None,
            gpu: None,
            canvas: None,
            overlay: None,
            space: false,
            touches: Touches::default(),
            finger: false,
            hover: None,
            cursor: None,
            pending_text: None,
            flush_scheduled: false,
            composing: false,
            sent: None,
            sent_at: 0.0,
            frames: VecDeque::new(),
            perf_at: 0.0,
            rev: 0,
            empty: Doc::default(),
            remembered: Some(remembered),
        }
    }

    pub fn doc(&self) -> &Doc {
        self.collab.replica().map_or(&self.empty, |r| r.doc())
    }

    fn locked(&self) -> Option<WorkPlane> {
        self.floors.map(Floors::plane)
    }

    pub fn panes(&self) -> Vec<(Sight, [u32; 4])> {
        self.layout.panes(self.size)
    }

    /// The active pane's sight, camera, and rect.
    pub fn pane(&self) -> (Sight, Camera, [u32; 4]) {
        let panes = self.panes();
        let (sight, rect) = panes[self.active.min(panes.len() - 1)];
        (sight, self.cams.camera(sight), rect)
    }

    /// Device pixel `px` in the active pane's own pixels. Between gestures
    /// the pane under `px` becomes the active one first.
    fn locate(&mut self, px: [f64; 2]) -> [f64; 2] {
        if self.state.mode == Mode::Idle {
            let inside = |r: [u32; 4]| {
                let [x, y, w, h] = r.map(f64::from);
                px[0] >= x && px[0] < x + w && px[1] >= y && px[1] < y + h
            };
            if let Some(i) = self.panes().iter().position(|p| inside(p.1)) {
                self.active = i;
            }
        }
        let (_, _, r) = self.pane();
        [px[0] - f64::from(r[0]), px[1] - f64::from(r[1])]
    }

    /// Runs one input through the reducer and its commands through the doc.
    pub fn dispatch(&mut self, ev: Event) {
        let doc = self.collab.replica().map_or(&self.empty, |r| r.doc());
        let cx = Ctx {
            doc,
            locked: self.floors.map(Floors::plane),
            sight: self.pane().0,
        };
        let (state, cmds) = interaction::step(std::mem::take(&mut self.state), ev, self.tool, cx);
        self.state = state;
        let idle = self.state.mode == Mode::Idle;
        if !idle {
            self.history.begin();
        }
        for c in cmds {
            self.run(c);
        }
        if idle && self.state.mode == Mode::Idle {
            self.history.end();
        }
    }

    fn run(&mut self, cmd: Command) {
        match cmd {
            Command::Doc(op) => {
                let Some(page) = self.page else { return };
                let Some(rep) = self.collab.replica_mut() else {
                    return;
                };
                let minted = matches!(
                    op,
                    DocOp::Create { .. } | DocOp::Connect { .. } | DocOp::Place { .. }
                )
                .then(|| rep.new_id());
                let typing = match op {
                    DocOp::Place { face, .. } => Some(face),
                    _ => None,
                };
                if typing.is_some() {
                    // The placement and the first text share one undo step.
                    self.history.begin();
                }
                let changes = interaction::changes(op, rep.doc(), page, &mut || {
                    minted.expect("an id is minted for every create")
                });
                if self.submit(changes)
                    && let Some(id) = minted
                {
                    self.state.selection = vec![id];
                    if let Some(face) = typing {
                        self.state.mode = Mode::EditingText {
                            node: id,
                            face: Some(face),
                        };
                    }
                }
            }
            Command::Abort => {
                if let Some(revert) = self.history.abort() {
                    self.apply(revert);
                }
            }
            Command::UseTool(t) => self.tool = t,
            Command::Camera(op) => {
                let (sight, _, [.., w, h]) = self.pane();
                self.cams.apply(sight, op, [w, h]);
            }
            Command::Undo => {
                if let Some(inv) = self.history.undo()
                    && let Some((b, redo)) = self.apply(inv)
                {
                    self.history.undone(b, redo);
                }
            }
            Command::Redo => {
                if let Some(inv) = self.history.redo()
                    && let Some((b, undo)) = self.apply(inv)
                {
                    self.history.redone(b, undo);
                }
            }
        }
    }

    /// An edit that goes on the undo stack. False if the doc refused it.
    pub fn submit(&mut self, changes: Vec<Change>) -> bool {
        match self.apply(changes) {
            Some((b, inv)) => {
                self.history.record(b, inv);
                true
            }
            None => false,
        }
    }

    fn apply(&mut self, changes: Vec<Change>) -> Option<(doc::BatchNo, Vec<Change>)> {
        match self.collab.edit(changes)? {
            Ok(e) => {
                self.changed(e.dirty);
                Some((e.batch, e.inverse))
            }
            Err(why) => {
                leptos::logging::warn!("edit refused: {why:?}");
                None
            }
        }
    }

    /// The doc observer: brings the scene up to date and bumps `rev`.
    fn changed(&mut self, dirty: Dirty) {
        let Some(rep) = self.collab.replica() else {
            return;
        };
        let page = components::canvas_page(rep.doc());
        if page.is_some() && page == self.scene.page() {
            self.scene.refresh(rep.doc(), &dirty);
        } else if let Some(p) = page {
            self.scene = Scene::build(rep.doc(), p);
        }
        self.page = page;
        let doc = rep.doc();
        let to = Layout::of(doc.dimension());
        if to.deep() != self.layout.deep() {
            if to.deep() {
                self.cams.orbit_from_flat();
            }
            self.layout = to;
            self.active = 0;
        }
        self.state.selection.retain(|n| doc.is_live(*n));
        self.rev += 1;
    }

    /// An empty room has no page. Create one only then, so two tabs opened
    /// together converge on ROOT's first child. A document older than types
    /// gets the one its content has. Neither goes on the undo stack.
    fn ensure_page(&mut self) {
        let Some(rep) = self.collab.replica_mut() else {
            return;
        };
        let changes = if rep.doc().children(NodeId::ROOT).next().is_none() {
            let id = rep.new_id();
            dimension::first_page(rep.doc(), id, Dimension::Two)
        } else {
            dimension::stamp(rep.doc()).into_iter().collect()
        };
        if !changes.is_empty() {
            self.apply(changes);
        }
    }

    /// Turns a 2D document into a 3D one, for everyone in it and for good:
    /// it is not an undo step, because the document refuses the way back.
    pub fn convert(&mut self) {
        if self.state.mode == Mode::Idle
            && self.doc().dimension() == Some(Dimension::Two)
            && let Some(page) = self.page
        {
            self.apply(vec![dimension::set(page, Dimension::Three)]);
        }
    }

    /// The replica was built or rebuilt.
    fn welcomed(&mut self) {
        self.changed(Dirty::All);
        self.ensure_page();
        self.sent = None;
    }

    /// The replica is gone: the session ended. Show nothing.
    fn cleared(&mut self) {
        self.scene = Scene::default();
        self.page = None;
        self.state = State::default();
        self.history = History::default();
        self.hover = None;
        self.sent = None;
        self.rev += 1;
    }

    /// This document's stored copy, or why it could not be read.
    fn hosted(&mut self, loaded: Result<(Store, Option<Vec<u8>>), &'static str>) {
        if self.collab.host(loaded) {
            self.welcomed();
        }
    }

    /// One server frame. False when the socket must be dropped.
    fn on_frame(&mut self, bytes: &[u8]) -> bool {
        match self.collab.receive(bytes) {
            Ok(Got::Welcome { aside }) => {
                if let Some(bytes) = aside {
                    self.keep_aside(&bytes);
                }
                self.welcomed();
                true
            }
            Ok(Got::Alone | Got::TakeOver) => {
                self.welcomed();
                true
            }
            Ok(Got::Quiet) => true,
            Ok(Got::Ended) => {
                self.cleared();
                true
            }
            Ok(Got::Update(u)) => {
                if let Some(r) = u.rejected {
                    leptos::logging::warn!("batch rejected: {:?}", r.why);
                    self.history.rejected(r.batch);
                }
                let before = self.layout;
                self.changed(u.dirty);
                // A peer converted the document under a gesture that was
                // measured in the old pane.
                if self.layout != before {
                    self.cancel();
                }
                true
            }
            Err(e) => {
                leptos::logging::warn!("protocol error, reconnecting: {e:?}");
                false
            }
        }
    }

    /// Saves `bytes`, this copy as it was before a room replaced it, as a
    /// new document named "<name> (your version)".
    fn keep_aside(&self, bytes: &[u8]) {
        let id = random_id();
        let Some(write) = self.collab.keep_aside(&id, bytes) else {
            return;
        };
        let mut docs = load_documents();
        let name = docs
            .get(&self.collab.room)
            .map_or_else(|| self.collab.room.clone(), |e| e.label().to_owned());
        docs.create(&id, &format!("{name} (your version)"), js_sys::Date::now());
        save_documents(&docs);
        spawn_local(async move {
            if let Err(e) = write.await {
                leptos::logging::warn!("could not keep your version: {e:?}");
            }
        });
    }

    /// Drops the gesture in progress. Text being typed stays open.
    pub fn cancel(&mut self) {
        if !matches!(self.state.mode, Mode::Idle | Mode::EditingText { .. }) {
            self.dispatch(Event::Key(Key::Escape));
        }
    }

    /// Runs what the fingers did. Points are CSS pixels.
    pub fn touch(&mut self, gestures: Vec<Gesture>) {
        self.finger = true;
        for g in gestures {
            match g {
                Gesture::Press(button, at) => {
                    let p = self.pointer(at, false);
                    self.dispatch(Event::Down(button, p));
                }
                Gesture::Move(at) => {
                    let p = self.pointer(at, false);
                    self.dispatch(Event::Move(p));
                }
                Gesture::Release(at) => {
                    let p = self.pointer(at, false);
                    self.dispatch(Event::Up(p));
                    // No finger rests on what it touched last.
                    self.hover = None;
                }
                Gesture::Zoom { at, factor } => {
                    let px = self.wheel_at(at);
                    self.dispatch(Event::Pinch { px, factor });
                }
                Gesture::DoubleTap(at) => {
                    let p = self.pointer(at, false);
                    self.dispatch(Event::DoubleClick(p));
                    self.hover = None;
                }
                Gesture::Cancel => self.cancel(),
            }
        }
    }

    /// Pane-local device pixels for a wheel at `client` (CSS pixels).
    pub fn wheel_at(&mut self, client: [f64; 2]) -> [f64; 2] {
        self.locate([client[0] * self.dpr, client[1] * self.dpr])
    }

    /// A pointer sample with every hit test run in the active pane.
    pub fn pointer(&mut self, client: [f64; 2], shift: bool) -> Pointer {
        let px = self.locate([client[0] * self.dpr, client[1] * self.dpr]);
        let (sight, camera, [.., w, h]) = self.pane();
        let size = [w, h];
        // CSS pixels to device pixels, wider for a finger.
        let reach = self.dpr * if self.finger { 2.2 } else { 1.0 };
        let ray = camera.ray(px, size);
        let hit = engine::pick::pick(&self.scene, &ray).or_else(|| {
            let facing = sight.facing()?;
            overlay::edge_at(&self.scene, &camera, size, px, 6.0 * reach, facing)
        });
        let doc = self.doc();
        let gizmo = (self.tool == Tool::Select)
            .then(|| overlay::gizmo_at(doc, &self.state.selection, &camera, size, px, 10.0 * reach))
            .flatten();
        let link = overlay::link_at(&self.scene, &camera, size, px, 6.0 * reach);
        let handle = (self.tool == Tool::Select)
            .then(|| {
                let hs = overlay::handles(doc, &self.state.selection, sight);
                overlay::handle_at(&hs, &camera, size, px, 8.0 * reach)
            })
            .flatten();
        if let Some(c) = &self.canvas {
            let active = match self.state.mode {
                Mode::Resizing { handle, .. } => Some(handle),
                _ => handle,
            };
            let cursor = match self.tool {
                Tool::Erase => "crosshair",
                _ => active.map_or("", |h| resize_cursor(doc, &camera, size, h)),
            };
            let _ = web_sys::HtmlElement::style(c).set_property("cursor", cursor);
        }
        let plane =
            interaction::plane_from(sight, self.locked().into_iter().chain([self.state.plane]));
        self.cursor = hit
            .as_ref()
            .map(|h| h.point)
            .or_else(|| engine::pick::on_plane(&ray, &plane).map(|(p, _)| p));
        self.hover = hit.as_ref().map(|h| h.id.selects()).or(link);
        Pointer {
            px,
            ray,
            hit,
            gizmo,
            link,
            handle,
            mods: Mods {
                shift,
                space: self.space,
            },
        }
    }

    pub fn set_tool(&mut self, tool: Tool) {
        if self.state.mode == Mode::Idle && available(tool, self.layout) {
            if tool == Tool::Erase {
                self.state.selection.clear();
            }
            self.tool = tool;
        }
    }

    /// Applies one style panel edit to every styleable selected node, as one
    /// undo step.
    pub fn restyle(&mut self, edit: style::Edit) {
        if self.state.mode != Mode::Idle {
            return;
        }
        let nodes = style::styled(self.doc(), &self.state.selection);
        let changes = style::changes(&self.scene, &nodes, edit);
        if !changes.is_empty() {
            self.submit(changes);
        }
    }

    /// Sets or nudges the height of every movable selected node, as one undo
    /// step.
    pub fn lift(&mut self, lift: Lift) {
        if self.state.mode != Mode::Idle || !self.layout.deep() {
            return;
        }
        let changes = elevation::changes(self.doc(), &self.state.selection, lift);
        if !changes.is_empty() {
            self.submit(changes);
        }
    }

    /// Fills the canvas with Quad's pane `sight`, or goes back to all four
    /// when one is filling it. Only between gestures.
    pub fn enlarge(&mut self, sight: Sight) {
        let Layout::Quad { enlarged } = self.layout else {
            return;
        };
        if self.state.mode != Mode::Idle {
            return;
        }
        let (enlarged, active) = match enlarged {
            None => (Some(sight), 0),
            Some(was) => (None, QUAD.iter().position(|s| *s == was).unwrap_or(0)),
        };
        self.layout = Layout::Quad { enlarged };
        self.active = active;
        if !available(self.tool, self.layout) {
            self.tool = Tool::Select;
        }
    }

    /// Q: enlarges the pane under the pointer, or shrinks the enlarged one.
    pub fn enlarge_active(&mut self) {
        self.enlarge(self.pane().0);
    }

    pub fn toggle_floors(&mut self) {
        if !self.layout.deep() {
            return;
        }
        self.floors = match self.floors {
            Some(_) => None,
            None => Some(Floors::default()),
        };
        self.state.plane = self.locked().unwrap_or(GROUND);
    }

    pub fn step_floor(&mut self, up: bool) {
        if let Some(f) = self.floors {
            let f = if up { f.up() } else { f.down() };
            self.floors = Some(f);
            self.state.plane = f.plane();
        }
    }

    /// The lattice cell under the active pane's pixel `px` on the plane that
    /// pane draws on.
    fn cell_at(&self, px: [f64; 2]) -> doc::CellVec {
        let (sight, camera, [.., w, h]) = self.pane();
        let ray = camera.ray(px, [w, h]);
        let plane = interaction::plane_from(sight, self.locked());
        engine::pick::on_plane(&ray, &plane)
            .map(|(_, c)| c)
            .unwrap_or_else(|| engine::pick::world_to_cell(camera.target))
    }

    /// Places a library entry ("builtin:i" or "room:i") at `client` (CSS
    /// pixels), or at the middle of the active pane.
    pub fn place(&mut self, key: &str, client: Option<[f64; 2]>) {
        let px = match client {
            Some(c) => self.locate([c[0] * self.dpr, c[1] * self.dpr]),
            None => {
                let [.., w, h] = self.pane().2;
                [f64::from(w) / 2.0, f64::from(h) / 2.0]
            }
        };
        let at = self.cell_at(px);
        let (Some(page), Some(rep)) = (self.page, self.collab.replica_mut()) else {
            return;
        };
        let source = match key.split_once(':') {
            Some(("builtin", i)) => i
                .parse::<usize>()
                .ok()
                .and_then(|i| components::builtins().into_iter().nth(i))
                .map(Source::Builtin),
            Some(("room", i)) => i
                .parse::<usize>()
                .ok()
                .and_then(|i| components::room(rep.doc()).get(i).map(|m| m.0))
                .map(Source::Master),
            _ => None,
        };
        let deep = |s: &Source| matches!(s, Source::Builtin(d) if !dimension::flat_def(d));
        if let Some(source) = source.filter(|s| self.layout.deep() || !deep(s)) {
            let changes = components::place(rep, page, source, at);
            self.submit(changes);
        }
    }

    pub fn save_component(&mut self, name: &str) {
        let (Some(page), Some(rep)) = (self.page, self.collab.replica_mut()) else {
            return;
        };
        match components::save_selection(rep, page, &self.state.selection, name) {
            Ok((inst, changes)) => {
                if self.submit(changes) {
                    self.state.selection = vec![inst];
                }
            }
            Err(e) => leptos::logging::warn!("save as component: {e}"),
        }
    }

    /// Text typed into the overlay. Sent at most every 120 ms and never
    /// mid-composition.
    pub fn typed(&mut self, value: String) -> bool {
        self.pending_text = Some(value);
        !std::mem::replace(&mut self.flush_scheduled, true)
    }

    pub fn flush_text(&mut self) {
        self.flush_scheduled = false;
        if !self.composing
            && let Some(t) = self.pending_text.take()
        {
            self.dispatch(Event::Text(t));
        }
    }

    fn presence(&self) -> Presence {
        let point = |v: DVec3| Point3::new(v.x as f32, v.y as f32, v.z as f32);
        let camera = match self.layout {
            Layout::Sheet => self.cams.camera(Sight::Flat(View::Top)),
            Layout::Quad { .. } => self.cams.orbit,
        };
        Presence {
            cursor: self.cursor.and_then(point),
            selection: self.state.selection.clone(),
            camera: point(camera.eye())
                .zip(point(camera.target))
                .map(|(eye, look)| doc::Camera { eye, look }),
            plane: Some(self.locked().unwrap_or(self.state.plane)),
            presenting: None,
        }
    }

    /// The status readout, at most once per `PERF_EVERY_MS`.
    fn perf(&mut self, now_ms: f64) -> Option<String> {
        let g = self.gpu.as_ref()?;
        if now_ms - self.perf_at < PERF_EVERY_MS {
            return None;
        }
        self.perf_at = now_ms;
        Some(perf_line(self.frames.len(), g.triangles()))
    }

    /// One animation frame: fit the canvas, draw, overlay, presence.
    fn frame(&mut self, now_ms: f64) {
        if let Some(c) = &self.canvas {
            let dpr = web_sys::window().map_or(1.0, |w| w.device_pixel_ratio());
            let w = (f64::from(c.client_width()) * dpr).round().max(1.0) as u32;
            let h = (f64::from(c.client_height()) * dpr).round().max(1.0) as u32;
            if [w, h] != self.size || dpr != self.dpr {
                c.set_width(w);
                c.set_height(h);
                self.size = [w, h];
                self.dpr = dpr;
                if let Some(g) = &mut self.gpu {
                    g.resize(w, h);
                }
            }
        }
        let mut holo = self.ui.holo.get_untracked();
        holo.time = (now_ms / 1000.0) as f32;
        let markers = self.markers();
        let panes: Vec<(Sight, Camera, [u32; 4])> = self
            .panes()
            .into_iter()
            .map(|(sight, rect)| (sight, self.cams.camera(sight), rect))
            .collect();
        if let Some(g) = &mut self.gpu {
            let panes: Vec<engine::Pane> = panes
                .iter()
                .map(|(sight, camera, rect)| engine::Pane {
                    rect: *rect,
                    camera,
                    style: sight.style(),
                })
                .collect();
            g.set_markers(&markers);
            g.draw(&self.scene, &panes, &holo);
            self.frames.push_back(now_ms);
            while self.frames.front().is_some_and(|t| now_ms - t > 1000.0) {
                self.frames.pop_front();
            }
        }
        if let Some(el) = &self.overlay {
            el.set_inner_html(&self.overlay_html(&panes));
        }
        if self.collab.online() && now_ms - self.sent_at > 50.0 {
            let p = self.presence();
            if self.sent.as_ref() != Some(&p) {
                self.collab.presence(&p);
                self.sent = Some(p);
                self.sent_at = now_ms;
            }
        }
    }

    /// Remote 3D cursors, drawn by the engine as glowing markers.
    fn markers(&self) -> Vec<engine::Marker> {
        let Some(r) = self.collab.replica() else {
            return Vec::new();
        };
        r.peers()
            .iter()
            .filter(|(c, _)| **c != r.client())
            .filter_map(|(c, p)| {
                Some(engine::Marker {
                    pos: glam::Vec3::from(p.cursor?.get()),
                    color: overlay::peer_rgba(c.get()),
                })
            })
            .collect()
    }

    /// One SVG per pane, placed over its rect and clipped to it.
    fn overlay_html(&self, panes: &[(Sight, Camera, [u32; 4])]) -> String {
        let me = self.collab.replica().map(|r| r.client());
        let peers = self
            .collab
            .replica()
            .map(|r| {
                let mut v: Vec<(u32, &Presence)> = r
                    .peers()
                    .iter()
                    .filter(|(c, _)| Some(**c) != me)
                    .map(|(c, p)| (c.get(), p))
                    .collect();
                v.sort_by_key(|(c, _)| *c);
                v
            })
            .unwrap_or_default();
        let quad = panes.len() > 1;
        let [palette, toolbar] = chrome_edges();
        let mut html = String::new();
        for (sight, camera, [x, y, w, h]) in panes {
            let inset = if *x == 0 { palette } else { 0.0 };
            let body = overlay::svg(&overlay::Frame {
                doc: self.doc(),
                scene: &self.scene,
                camera,
                size: [*w, *h],
                dpr: self.dpr,
                state: &self.state,
                tool: self.tool,
                hover: self.hover,
                peers: peers.clone(),
                floors: self.floors,
                sight: *sight,
                inset,
            });
            let d = self.dpr;
            let (fw, fh) = (f64::from(*w), f64::from(*h));
            // Labels clear the palette and toolbar that sit over the page's
            // left and top edges.
            let label = [inset + 10.0, if *y == 0 { toolbar + 20.0 } else { 20.0 }];
            let border = if quad {
                format!(
                    r#"<rect x="0" y="0" width="{fw}" height="{fh}" style="fill: none; stroke: rgba(120,220,255,0.35); stroke-width: {}"/>"#,
                    2.0 * d
                )
            } else {
                String::new()
            };
            let _ = write!(
                html,
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" preserveAspectRatio="none" style="position:absolute;left:{}px;top:{}px;width:{}px;height:{}px;overflow:hidden">{body}{border}<text x="{}" y="{}" style="fill: rgba(160,230,255,0.75); font: {}px system-ui, sans-serif">{}</text></svg>"#,
                f64::from(*x) / d,
                f64::from(*y) / d,
                fw / d,
                fh / d,
                label[0] * d,
                label[1] * d,
                12.0 * d,
                sight.label(),
            );
        }
        html
    }

    fn text_box(&self) -> Option<TextBox> {
        let Mode::EditingText { node, face } = self.state.mode else {
            return None;
        };
        let (_, camera, [x, y, pw, ph]) = self.pane();
        let [l, t, w, h] = overlay::text_rect(&self.scene, &camera, [pw, ph], node, face)?;
        let (l, t) = (l + f64::from(x), t + f64::from(y));
        let value = match self.doc().node(node) {
            Some(
                doc::Node::Shape { body, .. }
                | doc::Node::Frame(body)
                | doc::Node::Text(body)
                | doc::Node::Component(body),
            ) => body.label.map(|l| l.text.to_string()),
            Some(doc::Node::Connector { label, .. }) => label.map(|l| l.text.to_string()),
            _ => None,
        };
        Some(TextBox {
            key: format!("{node:?}/{face:?}"),
            left: l / self.dpr,
            top: t / self.dpr,
            width: w / self.dpr,
            height: h / self.dpr,
            value: value.unwrap_or_default(),
        })
    }
}

/// Push/pull needs a pane with depth to pull into, and a sphere a document
/// with depth to sit in.
pub fn available(tool: Tool, layout: Layout) -> bool {
    match tool {
        Tool::PushPull => layout.has_orbit(),
        Tool::Draw(Profile::Sphere) => layout.deep(),
        _ => true,
    }
}

/// CSS pixels from the canvas's corner: how far the palette reaches in from
/// its left and the toolbar down from its top. Zero for one that sits
/// outside the canvas, as both do on a narrow screen.
fn chrome_edges() -> [f64; 2] {
    let doc = web_sys::window().and_then(|w| w.document());
    let rect = |sel: &str| {
        doc.as_ref()
            .and_then(|d| d.query_selector(sel).ok().flatten())
            .map(|e| e.get_bounding_client_rect())
    };
    let Some(stage) = rect(".stage") else {
        return [0.0; 2];
    };
    let over = |sel: &str| rect(sel).filter(|r| r.top() < stage.bottom() && r.height() > 0.0);
    [
        over(".palette").map_or(0.0, |r| r.right() - stage.left()),
        over(".toolbar").map_or(0.0, |r| r.bottom() - stage.top()),
    ]
}

/// The resize cursor whose diagonal runs the way `h` sits from its box's
/// centre on screen.
fn resize_cursor(
    doc: &Doc,
    camera: &Camera,
    size: [u32; 2],
    h: interaction::Handle,
) -> &'static str {
    let centre = overlay::world(doc, h.node).map(interaction::center);
    match centre.and_then(|c| camera.project(c, size).zip(camera.project(h.at, size))) {
        Some((c, at)) if (at[0] - c[0]) * (at[1] - c[1]) < 0.0 => "nesw-resize",
        _ => "nwse-resize",
    }
}

/// Copies editor state into the chrome's signals. Call with no borrow held.
pub fn sync(sh: &Shared) {
    let (ui, status, peers, rev, tool, selected, text, floor, layout, dimension, styled, height) = {
        let ed = sh.borrow();
        let status = ed.collab.status();
        let me = ed.collab.replica().map(|r| r.client().get());
        let mut peers: Vec<Peer> = ed
            .collab
            .replica()
            .map(|r| {
                r.peers()
                    .keys()
                    .map(|c| Peer {
                        id: c.get(),
                        hue: overlay::peer_hue(c.get()),
                        me: Some(c.get()) == me,
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Some(id) = me
            && !peers.iter().any(|p| p.me)
        {
            peers.push(Peer {
                id,
                hue: overlay::peer_hue(id),
                me: true,
            });
        }
        peers.sort_by_key(|p| (!p.me, p.id));
        let text = match (ed.ui.text.get_untracked(), ed.text_box()) {
            (Some(open), Some(now)) if open.key == now.key => Some(open),
            (_, now) => now,
        };
        (
            ed.ui,
            (status, ed.collab.invite()),
            peers,
            ed.rev,
            ed.tool,
            ed.state.selection.len(),
            text,
            ed.floors.map(|f| f.level),
            ed.layout,
            ed.doc().dimension(),
            style::styled(ed.doc(), &ed.state.selection)
                .first()
                .and_then(|n| style::of(&ed.scene, *n)),
            ed.state
                .selection
                .iter()
                .filter(|_| ed.layout.deep())
                .find_map(|n| elevation::of(ed.doc(), *n)),
        )
    };
    set(ui.status, status.0);
    set(ui.invite, status.1);
    set(ui.peers, peers);
    set(ui.rev, rev);
    set(ui.tool, tool);
    set(ui.selected, selected);
    set(ui.text, text);
    set(ui.floor, floor);
    set(ui.layout, layout);
    set(ui.dimension, dimension);
    set(ui.style, styled);
    set(ui.elevation, height);
    remember(sh);
}

/// Records what this copy is doing in the document list when it changed.
fn remember(sh: &Shared) {
    let mut ed = sh.borrow_mut();
    let now = ed.collab.remembered();
    if now.is_none() || now == ed.remembered {
        return;
    }
    ed.remembered = now;
    let mut docs = load_documents();
    docs.remember(&ed.collab.room, now.unwrap_or_default());
    save_documents(&docs);
}

/// Opens the document where it lives: this browser's copy, or the server's
/// session for a guest.
pub fn open(sh: &Shared) {
    if sh.borrow().collab.loading() {
        host(sh);
    } else {
        connect(sh);
    }
}

/// Reads this browser's copy and hosts it, then connects if the link
/// wants a socket and writes the copy at once.
fn host(sh: &Shared) {
    let sh = sh.clone();
    spawn_local(async move {
        let id = sh.borrow().collab.room.clone();
        let loaded = load(&id).await;
        sh.borrow_mut().hosted(loaded);
        connect(&sh);
        save(&sh, None);
        sync(&sh);
    });
}

/// Opens the doorbell and copies the page's link for a guest.
pub fn invite(sh: &Shared) {
    if !sh.borrow_mut().collab.start_inviting() {
        return;
    }
    if let Some(w) = web_sys::window()
        && let Ok(href) = w.location().href()
    {
        let _ = w.navigator().clipboard().write_text(&href);
    }
    connect(sh);
    sync(sh);
}

/// Closes the doorbell. In a room, leaves it and hosts the copy in this
/// tab again.
pub fn stop_inviting(sh: &Shared) {
    let rebuilt = sh.borrow_mut().collab.stop_inviting();
    if rebuilt {
        sh.borrow_mut().welcomed();
    }
    sync(sh);
}

async fn load(id: &str) -> Result<(Store, Option<Vec<u8>>), &'static str> {
    let store = Store::open().await.map_err(|e| {
        leptos::logging::warn!("IndexedDB unavailable: {e:?}");
        "this browser cannot store documents"
    })?;
    let bytes = store.get(id).await.map_err(|e| {
        leptos::logging::warn!("IndexedDB read failed: {e:?}");
        "could not read this document"
    })?;
    Ok((store, bytes))
}

/// Writes a browser document once it has been still a moment at `at`, or at
/// once when `at` is None.
pub fn save(sh: &Shared, at: Option<f64>) {
    let Some(write) = sh.borrow_mut().collab.save(at) else {
        return;
    };
    let sh = sh.clone();
    spawn_local(async move {
        let done = write.await;
        if let Err(e) = &done {
            leptos::logging::warn!("save failed: {e:?}");
        }
        sh.borrow_mut().collab.saved(done.is_ok());
        if done.is_ok() {
            // A document listed before browsers kept copies is now kept here.
            let id = sh.borrow().collab.room.clone();
            let mut docs = load_documents();
            if docs.home(&id) != Home::Browser {
                docs.keep(&id);
                save_documents(&docs);
            }
        }
        sync(&sh);
    });
}

/// Closes the socket without reopening it, as the page leaves.
pub fn hang_up(sh: &Shared) {
    sh.borrow_mut().collab.hang_up();
    sync(sh);
}

/// Reopens the socket for a page restored from the back-forward cache.
pub fn resume(sh: &Shared) {
    connect(sh);
}

/// Opens a socket to the room and keeps reopening it with backoff while the
/// link wants one.
fn connect(sh: &Shared) {
    if !sh.borrow().collab.connects() {
        return;
    }
    let url = collab::url(&sh.borrow().collab.room);
    let w: Weak<RefCell<Editor>> = Rc::downgrade(sh);
    let (w1, w2, w3) = (w.clone(), w.clone(), w);
    let socket = Socket::open(
        &url,
        Rc::new(move || {
            if let Some(sh) = w1.upgrade() {
                sh.borrow().collab.opened();
            }
        }),
        Rc::new(move |bytes: Vec<u8>| {
            if let Some(sh) = w2.upgrade() {
                let ok = sh.borrow_mut().on_frame(&bytes);
                if !ok {
                    lost(&sh);
                }
                // A guest left alone keeps the document from here on.
                if sh.borrow().collab.loading() {
                    host(&sh);
                }
                sync(&sh);
            }
        }),
        Rc::new(move || {
            if let Some(sh) = w3.upgrade() {
                lost(&sh);
            }
        }),
    );
    match socket {
        Some(s) => sh.borrow_mut().collab.attach(s),
        None => lost(sh),
    }
}

fn lost(sh: &Shared) {
    let wait = sh.borrow_mut().collab.closed();
    sync(sh);
    let Some(wait) = wait else {
        return;
    };
    let sh = sh.clone();
    set_timeout(move || connect(&sh), Duration::from_millis(u64::from(wait)));
}

/// Draws every animation frame for the life of the page.
pub fn animate(sh: Shared) {
    fn tick(sh: Shared) {
        request_animation_frame(move || {
            let now = collab::now();
            let (ui, perf) = {
                let mut ed = sh.borrow_mut();
                ed.frame(now);
                (ed.ui, ed.perf(now))
            };
            if let Some(perf) = perf {
                set(ui.perf, perf);
            }
            save(&sh, Some(now));
            tick(sh);
        });
    }
    tick(sh);
}

/// Loads the look lab's saved values. Any storage failure means defaults.
pub fn load_look() -> HoloParams {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(LOOK_KEY).ok().flatten())
        .and_then(|t| look::from_ron(&t))
        .unwrap_or_default()
}

pub fn save_look(p: &HoloParams) {
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = s.set_item(LOOK_KEY, &look::to_ron(p));
    }
}

const LOOK_KEY: &str = "lightdraw.look";

/// How often the fps and triangle readout updates.
const PERF_EVERY_MS: f64 = 100.0;

/// `fps` frames a second, drawing `triangles` each, as the status shows it.
fn perf_line(fps: usize, triangles: u64) -> String {
    let tris = match triangles {
        0..1_000 => triangles.to_string(),
        1_000..1_000_000 => format!("{:.1}k", triangles as f64 / 1e3),
        _ => format!("{:.2}M", triangles as f64 / 1e6),
    };
    format!("{fps} fps · {tris} triangles")
}

/// This browser's document list. Any storage failure means an empty one.
pub fn load_documents() -> Documents {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(DOCUMENTS_KEY).ok().flatten())
        .map(|t| Documents::from_ron(&t))
        .unwrap_or_default()
}

pub fn save_documents(d: &Documents) {
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = s.set_item(DOCUMENTS_KEY, &d.to_ron());
    }
}

/// Downloads the open document as a `.lightdraw` file.
pub fn export(sh: &Shared) {
    let ed = sh.borrow();
    let Some(rep) = ed.collab.replica() else {
        return;
    };
    let bytes = file::export(rep.doc());
    let room = &ed.collab.room;
    let name = load_documents()
        .get(room)
        .map_or_else(|| room.clone(), |e| e.label().to_owned());
    if let Err(e) = download(&file::file_name(&name), &bytes) {
        leptos::logging::warn!("export failed: {e:?}");
    }
}

fn download(name: &str, bytes: &[u8]) -> Result<(), JsValue> {
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(bytes));
    let blob = Blob::new_with_u8_array_sequence(&parts)?;
    let url = Url::create_object_url_with_blob(&blob)?;
    let document = web_sys::window()
        .and_then(|w| w.document())
        .ok_or(JsValue::NULL)?;
    let a: HtmlAnchorElement = document.create_element("a")?.dyn_into()?;
    a.set_href(&url);
    a.set_download(name);
    a.click();
    // Safari reads the blob after the click returns.
    set_timeout(
        move || {
            let _ = Url::revoke_object_url(&url);
        },
        Duration::from_secs(60),
    );
    Ok(())
}

/// Stores `bytes` as a new document named `name` and lists it once they are
/// durable, since opening it reloads the page. Returns its id.
pub async fn create(name: &str, bytes: &[u8]) -> Result<String, &'static str> {
    let failed = |e| {
        leptos::logging::warn!("could not store a new document: {e:?}");
        "This browser could not store the document."
    };
    let id = random_id();
    let store = Store::open().await.map_err(failed)?;
    store
        .put(&id, bytes)
        .map_err(failed)?
        .await
        .map_err(failed)?;
    let mut docs = load_documents();
    docs.create(&id, name, js_sys::Date::now());
    save_documents(&docs);
    Ok(id)
}

const DOCUMENTS_KEY: &str = "lightdraw.documents";

/// A fresh document id from the browser's crypto RNG (Math.random if
/// crypto is unavailable).
pub fn random_id() -> String {
    let mut bytes = [0u8; 12];
    let filled = web_sys::window()
        .and_then(|w| w.crypto().ok())
        .is_some_and(|c| c.get_random_values_with_u8_array(&mut bytes).is_ok());
    if !filled {
        for b in &mut bytes {
            *b = (js_sys::Math::random() * 256.0) as u8;
        }
    }
    documents::new_id(bytes)
}
