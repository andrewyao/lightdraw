//! The editor's input reducer. Pure: `step` takes the current state, one
//! input event, the active tool, and a read-only view of the document, and
//! returns the next state with the commands the shell must run.
//!
//! Write policy. Drawing and Connecting hold a draft and emit one create on
//! release, so Escape there writes nothing. Dragging, PushPull, and GizmoDrag
//! write live, once per change of the snapped cell, so peers watch the move.
//! Escape there emits `Abort`, which the shell turns into the gesture's
//! undo; it is omitted when nothing was written yet.
//!
//! Selection, the work plane, and the text-edit target are client state and
//! live in `State`. `Command` carries doc writes, camera motion, and history.

use doc::{
    Attr, Axis, Cell, CellBox, CellVec, Change, Doc, Endpoint, Extent, Face, Intrinsic, Kind, Node,
    NodeId, OccId, Position, Profile, Rgba, Tip, WorkPlane,
};
use engine::camera::{Ray, View};
use engine::pick::{Hit, on_plane};
use glam::DVec3;

use crate::camera::Sight;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Draw(Profile),
    PushPull,
    Connect(Tip),
    Text,
    Note,
    /// Deletes whatever the pointer presses or drags across.
    Erase,
}

/// What a click with the Text or Note tool places.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Placed {
    Text,
    Note,
}

impl Placed {
    /// Cells across and down the work plane, counting both end cells.
    fn size(self) -> (i32, i32) {
        match self {
            Placed::Text => (6, 1),
            Placed::Note => (4, 4),
        }
    }
}

const NOTE_FILL: Rgba = Rgba([255, 214, 102, 255]);

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    /// Space held: a primary drag pans.
    pub space: bool,
}

/// One pointer sample, with the shell's hit tests already run.
#[derive(Clone, Debug)]
pub struct Pointer {
    /// Device pixels, origin top-left.
    pub px: [f64; 2],
    pub ray: Ray,
    pub hit: Option<Hit>,
    /// The gizmo arrow under the pointer, with the gizmo's origin.
    pub gizmo: Option<(Axis, DVec3)>,
    /// The connector under the pointer. `pick` skips connectors.
    pub link: Option<NodeId>,
    /// The resize handle under the pointer.
    pub handle: Option<Handle>,
    pub mods: Mods,
}

/// A corner of a box's outline in a view plane: on the high side of the
/// plane's first axis (u), and of its second (v), or not. The axes are the
/// two that are not the plane's normal, in x, y, z order.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Corner {
    pub high_u: bool,
    pub high_v: bool,
}

impl Corner {
    pub const ALL: [Corner; 4] = [
        Corner {
            high_u: false,
            high_v: false,
        },
        Corner {
            high_u: true,
            high_v: false,
        },
        Corner {
            high_u: true,
            high_v: true,
        },
        Corner {
            high_u: false,
            high_v: true,
        },
    ];
}

/// A resize handle: one corner of a selected node's outline as seen from
/// the flat view whose viewer-facing face is `facing`, at `at` in the world.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Handle {
    pub node: NodeId,
    pub corner: Corner,
    pub facing: Face,
    pub at: DVec3,
}

/// The two axes in the plane normal to `face`, in x, y, z order.
pub fn in_plane(face: Face) -> [usize; 2] {
    match face_axis(face) {
        0 => [1, 2],
        1 => [0, 2],
        _ => [0, 1],
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Button {
    Primary,
    Middle,
    Secondary,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Escape,
    Delete,
    Undo,
    Redo,
    View(View),
}

#[derive(Clone, Debug)]
pub enum Event {
    Down(Button, Pointer),
    Move(Pointer),
    Up(Pointer),
    DoubleClick(Pointer),
    Wheel {
        px: [f64; 2],
        delta: f64,
    },
    /// Two fingers changed their spread: scale the distance by `factor`.
    Pinch {
        px: [f64; 2],
        factor: f64,
    },
    Key(Key),
    /// The text overlay's whole value changed.
    Text(String),
    /// The text overlay lost focus or was committed.
    TextDone,
}

/// Camera motion. Orbit is in radians, pan in device pixels.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum CamOp {
    Orbit { yaw: f64, pitch: f64 },
    Pan([f64; 2]),
    Dolly { factor: f64, px: [f64; 2] },
    Snap(View),
}

/// One doc batch, before ids are minted. `changes` turns it into `Change`s.
#[derive(Clone, Debug, PartialEq)]
pub enum DocOp {
    Create {
        profile: Profile,
        axis: Axis,
        bounds: CellBox,
    },
    Connect {
        from: Endpoint,
        to: Endpoint,
        tip: Tip,
    },
    /// A new node the shell opens for typing on `face`.
    Place {
        what: Placed,
        bounds: CellBox,
        face: Face,
    },
    Set(Vec<Change>),
    Delete(Vec<NodeId>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Doc(DocOp),
    /// Revert every write of the gesture in progress.
    Abort,
    Camera(CamOp),
    Undo,
    Redo,
    /// Hand the pointer to this tool. Sent after a creation finishes.
    UseTool(Tool),
}

/// What a drag moves: each node with its parent-relative box at the start.
#[derive(Clone, Debug, PartialEq)]
pub struct Grab {
    pub start: Vec<(NodeId, CellBox)>,
    /// World point under the pointer at the start.
    pub at: DVec3,
    /// Offset written so far.
    pub delta: CellVec,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    Idle,
    Drawing {
        profile: Profile,
        plane: WorkPlane,
        from: CellVec,
        to: CellVec,
    },
    PushPull {
        node: NodeId,
        face: Face,
        start: CellBox,
        at: DVec3,
        delta: i32,
    },
    /// Slides on the work plane, or along the normal of the pressed face when
    /// `out_of` is set (Shift-drag in 3D).
    Dragging {
        grab: Grab,
        out_of: Option<Face>,
        /// A shift-press on an already selected node deselects it if the
        /// pointer never moves.
        toggle: Option<NodeId>,
    },
    GizmoDrag {
        axis: Axis,
        grab: Grab,
    },
    /// Drags one corner of `handle.node`'s outline in the view plane; the
    /// opposite corner stays put.
    Resizing {
        handle: Handle,
        start: CellBox,
        /// Cells the corner has moved along the plane's two axes, as written.
        delta: [i32; 2],
    },
    Connecting {
        tip: Tip,
        from: Endpoint,
        /// World point the preview line starts at.
        start: DVec3,
        to: Endpoint,
        end: DVec3,
    },
    Orbiting {
        last: [f64; 2],
    },
    Panning {
        last: [f64; 2],
    },
    EditingText {
        node: NodeId,
        face: Option<Face>,
    },
    /// The primary button is down with the Erase tool. Everything already
    /// deleted this gesture, so a node is deleted once.
    Erasing {
        erased: Vec<NodeId>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub mode: Mode,
    pub selection: Vec<NodeId>,
    pub plane: WorkPlane,
}

pub const GROUND: WorkPlane = WorkPlane {
    origin: CellVec::new(0, 0, 0),
    normal: Face::PosZ,
};

impl Default for State {
    fn default() -> State {
        State {
            mode: Mode::Idle,
            selection: Vec::new(),
            plane: GROUND,
        }
    }
}

/// What the reducer may read.
#[derive(Copy, Clone, Debug)]
pub struct Ctx<'a> {
    pub doc: &'a Doc,
    /// Prototype B: the work plane is fixed to the active floor.
    pub locked: Option<WorkPlane>,
    /// The pane the gesture is in. Flat views have no orbit, axis views,
    /// push/pull, or moves out of their view plane.
    pub sight: Sight,
}

const ORBIT_PER_PX: f64 = 0.006;
const DOLLY_PER_WHEEL: f64 = 0.0015;

pub fn step(state: State, event: Event, tool: Tool, cx: Ctx) -> (State, Vec<Command>) {
    let State {
        mode,
        mut selection,
        mut plane,
    } = state;
    let mut out = Vec::new();
    let mode = match (mode, event) {
        (mode, Event::Wheel { px, delta }) => {
            out.push(Command::Camera(CamOp::Dolly {
                factor: (delta * DOLLY_PER_WHEEL).exp(),
                px,
            }));
            mode
        }

        (mode, Event::Pinch { px, factor }) => {
            out.push(Command::Camera(CamOp::Dolly { factor, px }));
            mode
        }

        (Mode::Idle, Event::Down(Button::Secondary, p)) => match cx.sight {
            Sight::Flat(_) => Mode::Panning { last: p.px },
            Sight::Orbit => Mode::Orbiting { last: p.px },
        },
        (Mode::Idle, Event::Down(Button::Middle, p)) => Mode::Panning { last: p.px },
        (Mode::Idle, Event::Down(Button::Primary, p)) if p.mods.space => {
            Mode::Panning { last: p.px }
        }
        (Mode::Idle, Event::Down(Button::Primary, p)) if tool == Tool::Erase => {
            erase(&p, cx.doc, Vec::new(), &mut selection, &mut out)
        }
        (Mode::Erasing { erased }, Event::Move(p)) => {
            erase(&p, cx.doc, erased, &mut selection, &mut out)
        }
        (Mode::Erasing { .. }, Event::Up(_)) => Mode::Idle,
        (Mode::Idle, Event::Down(Button::Primary, p)) => {
            let placed = match tool {
                Tool::Text => Some(Placed::Text),
                Tool::Note => Some(Placed::Note),
                _ => None,
            };
            match placed {
                Some(what) => {
                    plane = work_plane(&p, cx);
                    if let Some((_, at)) = on_plane(&p.ray, &plane) {
                        out.push(Command::Doc(place(what, plane.normal, at)));
                        out.push(Command::UseTool(Tool::Select));
                    }
                    Mode::Idle
                }
                None => press(tool, p, cx, &mut selection, &mut plane),
            }
        }

        (Mode::Orbiting { last }, Event::Move(p)) => {
            out.push(Command::Camera(CamOp::Orbit {
                yaw: -(p.px[0] - last[0]) * ORBIT_PER_PX,
                pitch: (p.px[1] - last[1]) * ORBIT_PER_PX,
            }));
            Mode::Orbiting { last: p.px }
        }
        (Mode::Panning { last }, Event::Move(p)) => {
            out.push(Command::Camera(CamOp::Pan([
                p.px[0] - last[0],
                p.px[1] - last[1],
            ])));
            Mode::Panning { last: p.px }
        }
        (Mode::Orbiting { .. } | Mode::Panning { .. }, Event::Up(_)) => Mode::Idle,

        (
            Mode::Drawing {
                profile,
                plane: on,
                from,
                ..
            },
            Event::Move(p),
        ) => {
            let to = on_plane(&p.ray, &on).map_or(from, |(_, c)| c);
            Mode::Drawing {
                profile,
                plane: on,
                from,
                to,
            }
        }
        (
            Mode::Drawing {
                profile,
                plane: on,
                from,
                to,
            },
            Event::Up(p),
        ) => {
            let to = on_plane(&p.ray, &on).map_or(to, |(_, c)| c);
            out.push(Command::Doc(DocOp::Create {
                profile,
                axis: normal_axis(on.normal),
                bounds: match profile {
                    Profile::Sphere => ball(on.normal, drawn(on.normal, from, to)),
                    _ => drawn(on.normal, from, to),
                },
            }));
            out.push(Command::UseTool(Tool::Select));
            Mode::Idle
        }

        (
            Mode::PushPull {
                node,
                face,
                start,
                at,
                delta,
            },
            Event::Move(p),
        ) => {
            let dir = face_dir(face);
            let now = along(&p.ray, at, dir).map_or(delta, |s| s.round() as i32);
            let now = now.max(-(extent(start, face_axis(face)) as i32));
            if now != delta {
                out.push(Command::Doc(DocOp::Set(pulled(node, face, start, now))));
            }
            Mode::PushPull {
                node,
                face,
                start,
                at,
                delta: now,
            }
        }

        (
            Mode::Dragging {
                grab,
                out_of,
                toggle,
            },
            Event::Move(p),
        ) => {
            let now = if let Some(face) = out_of {
                let n = face_dir(face);
                along(&p.ray, grab.at, n).map_or(grab.delta, |s| scaled(n, s))
            } else {
                let on = cx.sight.facing().unwrap_or(plane.normal);
                slide(&p.ray, grab.at, on).unwrap_or(grab.delta)
            };
            let toggle = toggle.filter(|_| now == CellVec::default());
            Mode::Dragging {
                grab: moved(grab, now, &mut out),
                out_of,
                toggle,
            }
        }
        (Mode::GizmoDrag { axis, grab }, Event::Move(p)) => {
            let dir = axis_dir(axis);
            let now = along(&p.ray, grab.at, dir).map_or(grab.delta, |s| scaled(dir, s));
            Mode::GizmoDrag {
                axis,
                grab: moved(grab, now, &mut out),
            }
        }
        (Mode::Dragging { toggle, .. }, Event::Up(_)) => {
            if let Some(n) = toggle {
                selection.retain(|s| *s != n);
            }
            Mode::Idle
        }
        (
            Mode::Resizing {
                handle,
                start,
                delta,
            },
            Event::Move(p),
        ) => {
            let now = corner_offset(&p.ray, handle, start).unwrap_or(delta);
            if now != delta {
                out.push(Command::Doc(DocOp::Set(resized(handle, start, now))));
            }
            Mode::Resizing {
                handle,
                start,
                delta: now,
            }
        }
        (Mode::PushPull { .. } | Mode::GizmoDrag { .. } | Mode::Resizing { .. }, Event::Up(_)) => {
            Mode::Idle
        }

        (
            Mode::Connecting {
                tip, from, start, ..
            },
            Event::Move(p),
        ) => {
            let (to, end) = endpoint(&p, cx, &plane);
            Mode::Connecting {
                tip,
                from,
                start,
                to,
                end,
            }
        }
        (Mode::Connecting { tip, from, .. }, Event::Up(p)) => {
            let (to, _) = endpoint(&p, cx, &plane);
            if to != from {
                out.push(Command::Doc(DocOp::Connect { from, to, tip }));
                out.push(Command::UseTool(Tool::Select));
            }
            Mode::Idle
        }

        (Mode::Idle, Event::DoubleClick(p)) => match editable(&p, cx) {
            Some((node, face)) => {
                selection = vec![node];
                Mode::EditingText { node, face }
            }
            None => Mode::Idle,
        },
        (Mode::EditingText { node, face }, Event::Text(text)) => {
            out.push(Command::Doc(DocOp::Set(text_changes(node, face, text))));
            Mode::EditingText { node, face }
        }
        (Mode::EditingText { .. }, Event::TextDone | Event::Key(Key::Escape)) => Mode::Idle,

        (Mode::Idle, Event::Key(Key::Escape)) => {
            selection.clear();
            if tool == Tool::Erase {
                out.push(Command::UseTool(Tool::Select));
            }
            Mode::Idle
        }
        (Mode::Idle, Event::Key(Key::Delete)) => {
            if !selection.is_empty() {
                out.push(Command::Doc(DocOp::Delete(std::mem::take(&mut selection))));
            }
            Mode::Idle
        }
        (Mode::Idle, Event::Key(Key::Undo)) => {
            out.push(Command::Undo);
            Mode::Idle
        }
        (Mode::Idle, Event::Key(Key::Redo)) => {
            out.push(Command::Redo);
            Mode::Idle
        }
        (mode, Event::Key(Key::View(v)))
            if cx.sight == Sight::Orbit && !matches!(mode, Mode::EditingText { .. }) =>
        {
            out.push(Command::Camera(CamOp::Snap(v)));
            mode
        }

        (mode, Event::Key(Key::Escape)) => {
            if wrote(&mode) {
                out.push(Command::Abort);
            }
            Mode::Idle
        }

        (mode, _) => mode,
    };
    (
        State {
            mode,
            selection,
            plane,
        },
        out,
    )
}

/// A primary press in `Idle`.
fn press(
    tool: Tool,
    p: Pointer,
    cx: Ctx,
    selection: &mut Vec<NodeId>,
    plane: &mut WorkPlane,
) -> Mode {
    match tool {
        Tool::Draw(profile) => {
            *plane = work_plane(&p, cx);
            match on_plane(&p.ray, plane) {
                Some((_, from)) => Mode::Drawing {
                    profile,
                    plane: *plane,
                    from,
                    to: from,
                },
                None => Mode::Idle,
            }
        }
        Tool::PushPull => {
            let Some(hit) = p.hit.filter(|_| cx.sight == Sight::Orbit) else {
                return Mode::Idle;
            };
            let node = hit.id.selects();
            let (Some(face), Some(start)) = (hit.face(), sized_box(cx.doc, node)) else {
                return Mode::Idle;
            };
            *selection = vec![node];
            Mode::PushPull {
                node,
                face,
                start,
                at: hit.point,
                delta: 0,
            }
        }
        Tool::Connect(tip) => {
            let (from, start) = endpoint(&p, cx, plane);
            Mode::Connecting {
                tip,
                from,
                start,
                to: from,
                end: start,
            }
        }
        Tool::Select => {
            if let Some(handle) = p.handle.filter(|h| selection[..] == [h.node])
                && let Some(start) = sized_box(cx.doc, handle.node)
            {
                return Mode::Resizing {
                    handle,
                    start,
                    delta: [0, 0],
                };
            }
            if let Some((axis, origin)) = p.gizmo.filter(|_| !selection.is_empty()) {
                let dir = axis_dir(axis);
                let at = origin + dir * along(&p.ray, origin, dir).unwrap_or(0.0);
                return Mode::GizmoDrag {
                    axis,
                    grab: grab(cx.doc, selection, at),
                };
            }
            if let Some(hit) = &p.hit {
                let node = hit.id.selects();
                let was = selection.contains(&node);
                if !was {
                    if !p.mods.shift {
                        selection.clear();
                    }
                    selection.push(node);
                }
                if let Some(locked) = cx.locked {
                    *plane = locked;
                }
                return Mode::Dragging {
                    grab: grab(cx.doc, selection, hit.point),
                    // The face pressed, not the work plane: that plane is
                    // wherever the last shape was drawn. A hit with no flat
                    // face (a curved side) lifts.
                    out_of: (p.mods.shift && cx.sight == Sight::Orbit)
                        .then(|| hit.face().unwrap_or(Face::PosZ)),
                    toggle: (was && p.mods.shift).then_some(node),
                };
            }
            if let Some(link) = p.link {
                if !p.mods.shift {
                    selection.clear();
                }
                if !selection.contains(&link) {
                    selection.push(link);
                }
                return Mode::Idle;
            }
            if !p.mods.shift {
                selection.clear();
            }
            Mode::Idle
        }
        // Handled before `press`.
        Tool::Text | Tool::Note | Tool::Erase => Mode::Idle,
    }
}

/// The plane a new shape lands on: the floor lock, else the face under the
/// pointer, else the sight's own plane.
fn work_plane(p: &Pointer, cx: Ctx) -> WorkPlane {
    plane_from(
        cx.sight,
        cx.locked
            .into_iter()
            .chain(p.hit.as_ref().and_then(face_plane)),
    )
}

/// The first of `candidates` that `sight` can draw on, else its own plane:
/// a flat view only draws on planes facing the viewer, through the origin
/// when nothing else fits; the 3D view takes any plane, else the ground.
pub fn plane_from(sight: Sight, candidates: impl IntoIterator<Item = WorkPlane>) -> WorkPlane {
    let fits = |w: &WorkPlane| sight.facing().is_none_or(|f| w.normal == f);
    candidates
        .into_iter()
        .find(fits)
        .or(sight.plane())
        .unwrap_or(GROUND)
}

fn place(what: Placed, normal: Face, at: CellVec) -> DocOp {
    let (across, down) = what.size();
    let corner = match face_axis(normal) {
        0 => CellVec::new(0, across - 1, down - 1),
        1 => CellVec::new(across - 1, 0, down - 1),
        _ => CellVec::new(across - 1, down - 1, 0),
    };
    DocOp::Place {
        what,
        bounds: drawn(normal, at, at.offset(corner)),
        face: normal,
    }
}

fn wrote(mode: &Mode) -> bool {
    match mode {
        Mode::PushPull { delta, .. } => *delta != 0,
        Mode::Resizing { delta, .. } => *delta != [0, 0],
        Mode::Dragging { grab, .. } | Mode::GizmoDrag { grab, .. } => {
            grab.delta != CellVec::default()
        }
        Mode::Erasing { erased } => !erased.is_empty(),
        _ => false,
    }
}

/// Deletes what the pointer is over, unless this gesture already did. An
/// instance part erases its whole instance, as selecting it would. A hit on
/// a container itself (empty space inside a frame, component, or instance)
/// erases nothing, so sweeping between shapes cannot take their frame.
fn erase(
    p: &Pointer,
    doc: &Doc,
    mut erased: Vec<NodeId>,
    selection: &mut Vec<NodeId>,
    out: &mut Vec<Command>,
) -> Mode {
    let solid = p.hit.as_ref().filter(|h| {
        !matches!(
            doc.kind(h.id.node),
            Some(Kind::Frame | Kind::Component | Kind::Instance)
        )
    });
    if let Some(node) = p.link.or(solid.map(|h| h.id.selects()))
        && !erased.contains(&node)
    {
        out.push(Command::Doc(DocOp::Delete(vec![node])));
        selection.retain(|n| *n != node);
        erased.push(node);
    }
    Mode::Erasing { erased }
}

/// Emits the writes for a new offset, if it differs from the last one.
fn moved(grab: Grab, now: CellVec, out: &mut Vec<Command>) -> Grab {
    if now != grab.delta {
        let changes = grab
            .start
            .iter()
            .flat_map(|(n, b)| {
                let at = b.min.offset(now);
                [
                    Change::set(*n, Attr::X(at.x)),
                    Change::set(*n, Attr::Y(at.y)),
                    Change::set(*n, Attr::Z(at.z)),
                ]
            })
            .collect();
        out.push(Command::Doc(DocOp::Set(changes)));
    }
    Grab { delta: now, ..grab }
}

fn grab(doc: &Doc, selection: &[NodeId], at: DVec3) -> Grab {
    Grab {
        start: selection
            .iter()
            .filter_map(|n| local_box(doc, *n).map(|b| (*n, b)))
            .collect(),
        at,
        delta: CellVec::default(),
    }
}

/// Parent-relative box of anything that can be moved. An instance's own
/// size registers are ignored, so it reports zero size.
pub fn local_box(doc: &Doc, node: NodeId) -> Option<CellBox> {
    match doc.node(node)? {
        Node::Instance { origin, .. } => Some(CellBox {
            min: origin,
            ..CellBox::default()
        }),
        _ => sized_box(doc, node),
    }
}

/// Parent-relative box of a node whose size is its own to change.
pub fn sized_box(doc: &Doc, node: NodeId) -> Option<CellBox> {
    match doc.node(node)? {
        Node::Frame(b) | Node::Text(b) | Node::Component(b) | Node::Shape { body: b, .. } => {
            Some(b.bounds)
        }
        _ => None,
    }
}

/// The plane of the face `hit` entered, through the face itself.
fn face_plane(hit: &Hit) -> Option<WorkPlane> {
    let face = hit.face()?;
    let k = face_axis(face);
    let mut origin = engine::pick::world_to_cell(hit.point);
    let level = Cell(hit.point[k].round() as i32);
    match k {
        0 => origin.x = level,
        1 => origin.y = level,
        _ => origin.z = level,
    }
    Some(WorkPlane {
        origin,
        normal: face,
    })
}

/// Where a connector end lands: on the shape under the pointer, else on the
/// lattice point of the work plane.
fn endpoint(p: &Pointer, cx: Ctx, plane: &WorkPlane) -> (Endpoint, DVec3) {
    if let Some(hit) = &p.hit {
        let node = hit.id.selects();
        if let Some(b) = cx.doc.world_box(&OccId {
            via: Vec::new(),
            node,
        }) {
            return (Endpoint::Node(node), center(b));
        }
    }
    let on = plane_from(cx.sight, cx.locked.into_iter().chain([*plane]));
    match on_plane(&p.ray, &on) {
        Some((pt, _)) => (Endpoint::Free(cells(pt)), pt.round()),
        None => (Endpoint::Free(CellVec::default()), DVec3::ZERO),
    }
}

fn editable(p: &Pointer, cx: Ctx) -> Option<(NodeId, Option<Face>)> {
    if let Some(hit) = &p.hit {
        let node = hit.id.selects();
        return sized_box(cx.doc, node).map(|_| (node, Some(hit.face().unwrap_or(Face::PosZ))));
    }
    p.link.map(|l| (l, None))
}

fn text_changes(node: NodeId, face: Option<Face>, text: String) -> Vec<Change> {
    let mut out = vec![if text.is_empty() {
        Change::clear(node, doc::AttrKey::Text)
    } else {
        Change::set(node, Attr::Text(text))
    }];
    if let Some(f) = face {
        out.push(Change::set(node, Attr::TextFace(f)));
    }
    out
}

pub fn center(b: CellBox) -> DVec3 {
    DVec3::new(
        f64::from(b.min.x.0) + f64::from(b.w.0) / 2.0,
        f64::from(b.min.y.0) + f64::from(b.h.0) / 2.0,
        f64::from(b.min.z.0) + f64::from(b.d.0) / 2.0,
    )
}

/// The box a drag from cell `a` to cell `b` covers on a plane with `normal`:
/// both cells inclusive in the plane, zero thick along the normal.
pub fn drawn(normal: Face, a: CellVec, b: CellVec) -> CellBox {
    let k = face_axis(normal);
    let span = |i: usize, lo: i32, hi: i32| {
        if i == k {
            (lo, 0)
        } else {
            (lo.min(hi), lo.abs_diff(hi) + 1)
        }
    };
    let (x, w) = span(0, a.x.0, b.x.0);
    let (y, h) = span(1, a.y.0, b.y.0);
    let (z, d) = span(2, a.z.0, b.z.0);
    CellBox {
        min: CellVec::new(x, y, z),
        w: Extent(w),
        h: Extent(h),
        d: Extent(d),
    }
}

/// A sphere drawn as `flat`: as deep along `normal` as the lesser of its two
/// drawn extents, sitting on the plane and growing out along `normal`.
pub fn ball(normal: Face, flat: CellBox) -> CellBox {
    let k = face_axis(normal);
    let [u, v] = in_plane(normal);
    let n = extent(flat, u).min(extent(flat, v));
    let mut out = flat;
    let min = [out.min.x, out.min.y, out.min.z][k];
    let min = if face_sign(normal) < 0.0 {
        Cell(min.0 - n as i32)
    } else {
        min
    };
    match k {
        0 => (out.min.x, out.w) = (min, Extent(n)),
        1 => (out.min.y, out.h) = (min, Extent(n)),
        _ => (out.min.z, out.d) = (min, Extent(n)),
    }
    out
}

/// Push/pull writes: the extent along the face's axis grows by `delta`, and
/// a negative face also moves the min the other way.
fn pulled(node: NodeId, face: Face, start: CellBox, delta: i32) -> Vec<Change> {
    let k = face_axis(face);
    let size = Extent(extent(start, k).saturating_add_signed(delta));
    let mut out = vec![Change::set(node, extent_attr(k, size))];
    if face_sign(face) < 0.0 {
        let min = [start.min.x, start.min.y, start.min.z][k];
        out.push(Change::set(
            node,
            min_attr(k, Cell(min.0.saturating_sub(delta))),
        ));
    }
    out
}

/// Whole cells the pointer has carried `handle`'s corner across the view
/// plane through it, along the plane's two axes, held so neither side
/// shrinks below a cell. An axis with no extent is free either way.
fn corner_offset(ray: &Ray, handle: Handle, start: CellBox) -> Option<[i32; 2]> {
    let n = face_dir(handle.facing);
    let denom = ray.dir.dot(n);
    if denom.abs() < 1e-9 {
        return None;
    }
    let t = (handle.at - ray.origin).dot(n) / denom;
    let d = ray.at(t) - handle.at;
    let clamp = |k: usize, high: bool| {
        let v = d[k].round() as i32;
        let room = extent(start, k) as i32 - 1;
        match (room, high) {
            (-1, _) => v,
            (_, true) => v.max(-room),
            (_, false) => v.min(room),
        }
    };
    let [u, v] = in_plane(handle.facing);
    Some([
        clamp(u, handle.corner.high_u),
        clamp(v, handle.corner.high_v),
    ])
}

/// Resize writes on the view plane's two axes: a high corner grows the
/// extent; a low corner moves the min and shrinks the extent, so the
/// opposite corner stays put. On an axis with no extent the two corners
/// coincide, so the drag's sign picks the side to grow.
fn resized(handle: Handle, start: CellBox, [du, dv]: [i32; 2]) -> Vec<Change> {
    let node = handle.node;
    let side = |k: usize, d: i32, high: bool| {
        let (min, size) = ([start.min.x, start.min.y, start.min.z][k], extent(start, k));
        if size == 0 {
            return (Cell(min.0 + d.min(0)), Extent(d.unsigned_abs()));
        }
        if high {
            (min, Extent(size.saturating_add_signed(d)))
        } else {
            (Cell(min.0 + d), Extent(size.saturating_add_signed(-d)))
        }
    };
    let [u, v] = in_plane(handle.facing);
    let (umin, uext) = side(u, du, handle.corner.high_u);
    let (vmin, vext) = side(v, dv, handle.corner.high_v);
    vec![
        Change::set(node, min_attr(u, umin)),
        Change::set(node, min_attr(v, vmin)),
        Change::set(node, extent_attr(u, uext)),
        Change::set(node, extent_attr(v, vext)),
    ]
}

fn min_attr(k: usize, c: Cell) -> Attr {
    match k {
        0 => Attr::X(c),
        1 => Attr::Y(c),
        _ => Attr::Z(c),
    }
}

fn extent_attr(k: usize, e: Extent) -> Attr {
    match k {
        0 => Attr::W(e),
        1 => Attr::H(e),
        _ => Attr::D(e),
    }
}

fn extent(b: CellBox, k: usize) -> u32 {
    [b.w.0, b.h.0, b.d.0][k]
}

pub fn face_axis(face: Face) -> usize {
    match face {
        Face::NegX | Face::PosX => 0,
        Face::NegY | Face::PosY => 1,
        Face::NegZ | Face::PosZ => 2,
    }
}

fn face_sign(face: Face) -> f64 {
    match face {
        Face::NegX | Face::NegY | Face::NegZ => -1.0,
        _ => 1.0,
    }
}

fn face_dir(face: Face) -> DVec3 {
    let mut d = DVec3::ZERO;
    d[face_axis(face)] = face_sign(face);
    d
}

fn normal_axis(face: Face) -> Axis {
    [Axis::X, Axis::Y, Axis::Z][face_axis(face)]
}

pub fn axis_dir(axis: Axis) -> DVec3 {
    match axis {
        Axis::X => DVec3::X,
        Axis::Y => DVec3::Y,
        Axis::Z => DVec3::Z,
    }
}

/// `s` cells along the unit axis `dir`, rounded to whole cells.
fn scaled(dir: DVec3, s: f64) -> CellVec {
    cells(dir * s)
}

/// Rounded offset from `at` to where the ray meets the plane through `at`
/// with normal `face`.
fn slide(ray: &Ray, at: DVec3, face: Face) -> Option<CellVec> {
    let n = face_dir(face);
    let denom = ray.dir.dot(n);
    if denom.abs() < 1e-9 {
        return None;
    }
    let t = (at - ray.origin).dot(n) / denom;
    if t <= 0.0 {
        return None;
    }
    let mut d = ray.at(t) - at;
    d[face_axis(face)] = 0.0;
    Some(cells(d))
}

fn cells(v: DVec3) -> CellVec {
    let r = v.round();
    CellVec::new(r.x as i32, r.y as i32, r.z as i32)
}

/// Parameter along the line `at + s * dir` (unit `dir`) of the point closest
/// to the ray. None when the ray runs parallel to the line.
fn along(ray: &Ray, at: DVec3, dir: DVec3) -> Option<f64> {
    let w = at - ray.origin;
    let b = dir.dot(ray.dir);
    let denom = 1.0 - b * b;
    if denom < 1e-6 {
        return None;
    }
    Some((b * ray.dir.dot(w) - dir.dot(w)) / denom)
}

/// Every change a `DocOp` makes. `page` receives new nodes; `mint` hands out
/// fresh ids.
pub fn changes(
    op: DocOp,
    doc: &Doc,
    page: NodeId,
    mint: &mut impl FnMut() -> NodeId,
) -> Vec<Change> {
    match op {
        DocOp::Create {
            profile,
            axis,
            bounds,
        } => {
            let id = mint();
            vec![
                Change::kind(id, Kind::Shape),
                Change::place(id, doc.slot(page, Position::Last)),
                Change::set(id, Attr::X(bounds.min.x)),
                Change::set(id, Attr::Y(bounds.min.y)),
                Change::set(id, Attr::Z(bounds.min.z)),
                Change::set(id, Attr::W(bounds.w)),
                Change::set(id, Attr::H(bounds.h)),
                Change::set(id, Attr::D(bounds.d)),
                Change::set(id, Attr::Profile(profile)),
                Change::set(id, Attr::Axis(axis)),
            ]
        }
        DocOp::Connect { from, to, tip } => {
            let id = mint();
            vec![
                Change::kind(id, Kind::Connector),
                Change::place(id, doc.slot(page, Position::Last)),
                Change::intrinsic(id, Intrinsic::From(from)),
                Change::intrinsic(id, Intrinsic::To(to)),
                Change::set(id, Attr::Tip(tip)),
            ]
        }
        DocOp::Place { what, bounds, face } => {
            let id = mint();
            let mut out = vec![
                Change::kind(
                    id,
                    match what {
                        Placed::Text => Kind::Text,
                        Placed::Note => Kind::Shape,
                    },
                ),
                Change::place(id, doc.slot(page, Position::Last)),
                Change::set(id, Attr::X(bounds.min.x)),
                Change::set(id, Attr::Y(bounds.min.y)),
                Change::set(id, Attr::Z(bounds.min.z)),
                Change::set(id, Attr::W(bounds.w)),
                Change::set(id, Attr::H(bounds.h)),
                Change::set(id, Attr::D(bounds.d)),
                Change::set(id, Attr::TextFace(face)),
            ];
            if what == Placed::Note {
                out.extend([
                    Change::set(id, Attr::Profile(Profile::Rect)),
                    Change::set(id, Attr::Axis(normal_axis(face))),
                    Change::set(id, Attr::Fill(NOTE_FILL)),
                ]);
            }
            out
        }
        DocOp::Set(c) => c,
        DocOp::Delete(nodes) => nodes.into_iter().map(Change::detach).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use doc::{Prop, PropKey, Write};
    use engine::demo::Builder;

    const TOP: Sight = Sight::Flat(View::Top);

    fn ray(from: [f64; 3], to: [f64; 3]) -> Ray {
        let (o, t) = (DVec3::from(from), DVec3::from(to));
        Ray {
            origin: o,
            dir: (t - o).normalize(),
        }
    }

    /// A pointer looking straight down onto ground point (x, y).
    fn above(x: f64, y: f64) -> Pointer {
        Pointer {
            px: [x * 10.0, y * 10.0],
            ray: ray([x, y, 50.0], [x, y, 0.0]),
            hit: None,
            gizmo: None,
            link: None,
            handle: None,
            mods: Mods::default(),
        }
    }

    fn hitting(mut p: Pointer, node: NodeId, normal: DVec3, point: [f64; 3]) -> Pointer {
        p.hit = Some(Hit {
            id: OccId {
                via: Vec::new(),
                node,
            },
            normal,
            point: DVec3::from(point),
            t: 1.0,
        });
        p
    }

    fn run(b: &Builder, tool: Tool, state: State, events: Vec<Event>) -> (State, Vec<Command>) {
        run_in(Sight::Orbit, b, tool, state, events)
    }

    fn run_in(
        sight: Sight,
        b: &Builder,
        tool: Tool,
        state: State,
        events: Vec<Event>,
    ) -> (State, Vec<Command>) {
        let cx = Ctx {
            doc: b.doc(),
            locked: None,
            sight,
        };
        events
            .into_iter()
            .fold((state, Vec::new()), |(s, mut all), e| {
                let (s, out) = step(s, e, tool, cx);
                all.extend(out);
                (s, all)
            })
    }

    fn sets(cmds: &[Command]) -> Vec<Vec<Change>> {
        cmds.iter()
            .filter_map(|c| match c {
                Command::Doc(DocOp::Set(ch)) => Some(ch.clone()),
                _ => None,
            })
            .collect()
    }

    fn boxed(b: &mut Builder, at: [i32; 3], size: [u32; 3]) -> NodeId {
        let page = b.page();
        b.shape(page, Profile::Rect, Axis::Z, at, size, [0, 0, 0, 255])
    }

    #[test]
    fn dragging_a_rect_on_the_ground_creates_one_shape_batch_on_release() {
        let b = Builder::new();
        let (s, cmds) = run(
            &b,
            Tool::Draw(Profile::Rect),
            State::default(),
            vec![
                Event::Down(Button::Primary, above(1.5, 2.5)),
                Event::Move(above(2.5, 3.5)),
                Event::Move(above(4.5, 5.5)),
                Event::Up(above(4.5, 5.5)),
            ],
        );
        assert_eq!(s.mode, Mode::Idle);
        assert_eq!(
            cmds,
            vec![
                Command::Doc(DocOp::Create {
                    profile: Profile::Rect,
                    axis: Axis::Z,
                    bounds: CellBox {
                        min: CellVec::new(1, 2, 0),
                        w: Extent(4),
                        h: Extent(4),
                        d: Extent(0),
                    },
                }),
                Command::UseTool(Tool::Select)
            ]
        );

        let mut b = Builder::new();
        let page = b.page();
        let mut n = 0;
        let mut mint = || {
            n += 1;
            b.doc().ids()[0]
        };
        let Command::Doc(op) = cmds[0].clone() else {
            unreachable!()
        };
        let ch = changes(op, b.doc(), page, &mut mint);
        assert_eq!(n, 1, "one id minted");
        assert!(ch.contains(&Change::kind(ch[0].node, Kind::Shape)));
        assert!(ch.contains(&Change::set(ch[0].node, Attr::W(Extent(4)))));
    }

    #[test]
    fn drawing_on_a_side_face_lays_the_tile_on_that_face() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [0, 0, 0], [3, 3, 3]);
        // From +X looking back at the block's +X face at x = 3.
        let p = |y: f64, z: f64| {
            hitting(
                Pointer {
                    ray: ray([20.0, y, z], [0.0, y, z]),
                    ..above(0.0, 0.0)
                },
                block,
                DVec3::X,
                [3.0, y, z],
            )
        };
        let (s, cmds) = run(
            &b,
            Tool::Draw(Profile::Ellipse),
            State::default(),
            vec![
                Event::Down(Button::Primary, p(0.5, 0.5)),
                Event::Up(p(1.5, 2.5)),
            ],
        );
        assert_eq!(s.plane.normal, Face::PosX);
        assert_eq!(
            cmds,
            vec![
                Command::Doc(DocOp::Create {
                    profile: Profile::Ellipse,
                    axis: Axis::X,
                    bounds: CellBox {
                        min: CellVec::new(3, 0, 0),
                        w: Extent(0),
                        h: Extent(2),
                        d: Extent(3),
                    },
                }),
                Command::UseTool(Tool::Select)
            ]
        );
    }

    #[test]
    fn push_pull_on_the_top_face_writes_depth_once_per_cell() {
        let mut b = Builder::new();
        let tile = boxed(&mut b, [0, 0, 0], [2, 2, 0]);
        // Looking along +Y at the tile, so vertical pointer motion maps to Z.
        let side = |z: f64| Pointer {
            ray: ray([1.0, -20.0, z], [1.0, 0.0, z]),
            ..above(0.0, 0.0)
        };
        let down = hitting(side(0.0), tile, DVec3::Z, [1.0, 1.0, 0.0]);
        let (s, cmds) = run(
            &b,
            Tool::PushPull,
            State::default(),
            vec![
                Event::Down(Button::Primary, down),
                Event::Move(side(1.2)),
                Event::Move(side(1.4)),
                Event::Move(side(3.1)),
                Event::Up(side(3.1)),
            ],
        );
        assert_eq!(s.mode, Mode::Idle);
        assert_eq!(
            sets(&cmds),
            vec![
                vec![Change::set(tile, Attr::D(Extent(1)))],
                vec![Change::set(tile, Attr::D(Extent(3)))],
            ],
            "1.2 and 1.4 snap to the same cell, so only one write for them"
        );
    }

    #[test]
    fn push_pull_on_a_bottom_face_moves_the_min_and_grows_the_extent() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [0, 0, 5], [2, 2, 2]);
        let side = |z: f64| Pointer {
            ray: ray([1.0, -20.0, z], [1.0, 0.0, z]),
            ..above(0.0, 0.0)
        };
        let down = hitting(side(5.0), block, DVec3::NEG_Z, [1.0, 1.0, 5.0]);
        let (_, cmds) = run(
            &b,
            Tool::PushPull,
            State::default(),
            vec![Event::Down(Button::Primary, down), Event::Move(side(3.0))],
        );
        assert_eq!(
            sets(&cmds),
            vec![vec![
                Change::set(block, Attr::D(Extent(4))),
                Change::set(block, Attr::Z(Cell(3))),
            ]]
        );
    }

    fn shifted(mut p: Pointer) -> Pointer {
        p.mods.shift = true;
        p
    }

    #[test]
    fn shift_drag_on_the_top_face_moves_only_up_and_down() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [4, 4, 0], [2, 2, 2]);
        let side = |x: f64, z: f64| {
            shifted(Pointer {
                ray: ray([x, -20.0, z], [x, 0.0, z]),
                ..above(0.0, 0.0)
            })
        };
        // The work plane was left on a wall by an earlier draw. The pressed
        // face decides, not that plane.
        let wall = State {
            plane: WorkPlane {
                origin: CellVec::new(4, 4, 0),
                normal: Face::NegY,
            },
            ..State::default()
        };
        let down = hitting(side(5.0, 2.0), block, DVec3::Z, [5.0, 5.0, 2.0]);
        let (s, cmds) = run(
            &b,
            Tool::Select,
            wall,
            vec![
                Event::Down(Button::Primary, down),
                Event::Move(side(9.0, 5.2)),
                Event::Up(side(9.0, 5.2)),
            ],
        );
        assert_eq!(s.selection, vec![block]);
        assert_eq!(
            sets(&cmds),
            vec![vec![
                Change::set(block, Attr::X(Cell(4))),
                Change::set(block, Attr::Y(Cell(4))),
                Change::set(block, Attr::Z(Cell(3))),
            ]],
            "the 4-cell sideways motion is ignored, the 3-cell rise is kept"
        );
    }

    #[test]
    fn shift_drag_on_a_side_face_moves_out_of_that_face() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [4, 4, 0], [2, 2, 2]);
        let down = hitting(
            shifted(above(5.0, 4.0)),
            block,
            DVec3::NEG_Y,
            [5.0, 4.0, 1.0],
        );
        let (_, cmds) = run(
            &b,
            Tool::Select,
            State::default(),
            vec![
                Event::Down(Button::Primary, down),
                Event::Move(shifted(above(7.0, 1.0))),
                Event::Up(shifted(above(7.0, 1.0))),
            ],
        );
        assert_eq!(
            sets(&cmds),
            vec![vec![
                Change::set(block, Attr::X(Cell(4))),
                Change::set(block, Attr::Y(Cell(1))),
                Change::set(block, Attr::Z(Cell(0))),
            ]],
            "the 2-cell motion along X is ignored, the 3 cells out of the -Y face are kept"
        );
    }

    #[test]
    fn plain_drag_slides_on_the_ground_and_keeps_height() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [0, 0, 2], [2, 2, 2]);
        let down = hitting(above(1.0, 1.0), block, DVec3::Z, [1.0, 1.0, 4.0]);
        let (_, cmds) = run(
            &b,
            Tool::Select,
            State::default(),
            vec![
                Event::Down(Button::Primary, down),
                Event::Move(above(3.2, 0.9)),
            ],
        );
        assert_eq!(
            sets(&cmds),
            vec![vec![
                Change::set(block, Attr::X(Cell(2))),
                Change::set(block, Attr::Y(Cell(0))),
                Change::set(block, Attr::Z(Cell(2))),
            ]]
        );
    }

    #[test]
    fn gizmo_drag_is_constrained_to_its_axis() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [0, 0, 0], [2, 2, 2]);
        let at = |x: f64, y: f64| {
            let mut p = above(x, y);
            p.gizmo = Some((Axis::Y, DVec3::new(1.0, 1.0, 1.0)));
            p
        };
        let state = State {
            selection: vec![block],
            ..State::default()
        };
        let (_, cmds) = run(
            &b,
            Tool::Select,
            state,
            vec![
                Event::Down(Button::Primary, at(1.0, 1.0)),
                Event::Move(at(6.0, 4.0)),
            ],
        );
        let moved = sets(&cmds);
        assert_eq!(moved.len(), 1);
        assert!(moved[0].contains(&Change::set(block, Attr::X(Cell(0)))));
        assert!(moved[0].contains(&Change::set(block, Attr::Y(Cell(3)))));
    }

    #[test]
    fn a_gizmo_drag_under_perspective_follows_the_pointer_at_gizmo_depth() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [0, 0, 0], [2, 2, 2]);
        let cam = engine::Camera::default();
        let size = [1000, 800];
        let origin = DVec3::new(1.0, 1.0, 1.0);
        let at = |w: DVec3| {
            let px = cam.project(w, size).expect("in view");
            Pointer {
                px,
                ray: cam.ray(px, size),
                gizmo: Some((Axis::X, origin)),
                ..above(0.0, 0.0)
            }
        };
        let state = State {
            selection: vec![block],
            ..State::default()
        };
        let (_, cmds) = run(
            &b,
            Tool::Select,
            state,
            vec![
                Event::Down(Button::Primary, at(origin + DVec3::X * 2.0)),
                Event::Move(at(origin + DVec3::X * 7.0)),
            ],
        );
        assert_eq!(
            sets(&cmds),
            vec![vec![
                Change::set(block, Attr::X(Cell(5))),
                Change::set(block, Attr::Y(Cell(0))),
                Change::set(block, Attr::Z(Cell(0))),
            ]],
            "five cells of pointer travel along the arrow move five cells"
        );
    }

    #[test]
    fn connecting_two_shapes_binds_both_ends() {
        let mut b = Builder::new();
        let page = b.page();
        let a = b.shape(page, Profile::Rect, Axis::Z, [0, 0, 0], [2, 2, 2], [0; 4]);
        let c = b.shape(page, Profile::Rect, Axis::Z, [6, 0, 0], [2, 2, 2], [0; 4]);
        let (s, cmds) = run(
            &b,
            Tool::Connect(Tip::Arrow),
            State::default(),
            vec![
                Event::Down(
                    Button::Primary,
                    hitting(above(1.0, 1.0), a, DVec3::Z, [1.0, 1.0, 2.0]),
                ),
                Event::Move(above(4.0, 1.0)),
                Event::Up(hitting(above(7.0, 1.0), c, DVec3::Z, [7.0, 1.0, 2.0])),
            ],
        );
        assert_eq!(s.mode, Mode::Idle);
        assert_eq!(
            cmds,
            vec![
                Command::Doc(DocOp::Connect {
                    from: Endpoint::Node(a),
                    to: Endpoint::Node(c),
                    tip: Tip::Arrow,
                }),
                Command::UseTool(Tool::Select)
            ]
        );
    }

    #[test]
    fn a_free_connector_end_snaps_to_a_lattice_point() {
        let mut b = Builder::new();
        let a = boxed(&mut b, [0, 0, 0], [2, 2, 2]);
        let (_, cmds) = run(
            &b,
            Tool::Connect(Tip::Arrow),
            State::default(),
            vec![
                Event::Down(
                    Button::Primary,
                    hitting(above(1.0, 1.0), a, DVec3::Z, [1.0, 1.0, 2.0]),
                ),
                Event::Up(above(7.4, 2.6)),
            ],
        );
        assert_eq!(
            cmds,
            vec![
                Command::Doc(DocOp::Connect {
                    from: Endpoint::Node(a),
                    to: Endpoint::Free(CellVec::new(7, 3, 0)),
                    tip: Tip::Arrow,
                }),
                Command::UseTool(Tool::Select)
            ]
        );
    }

    #[test]
    fn the_line_tool_draws_a_connector_without_a_tip() {
        let b = Builder::new();
        let (_, cmds) = run(
            &b,
            Tool::Connect(Tip::None),
            State::default(),
            vec![
                Event::Down(Button::Primary, above(0.0, 0.0)),
                Event::Up(above(5.0, 0.0)),
            ],
        );
        assert_eq!(
            cmds,
            vec![
                Command::Doc(DocOp::Connect {
                    from: Endpoint::Free(CellVec::new(0, 0, 0)),
                    to: Endpoint::Free(CellVec::new(5, 0, 0)),
                    tip: Tip::None,
                }),
                Command::UseTool(Tool::Select)
            ]
        );
    }

    #[test]
    fn a_click_places_text_and_a_note_on_the_ground_and_they_open_for_typing() {
        let b = Builder::new();
        for (tool, what, (w, h)) in [
            (Tool::Text, Placed::Text, (6, 1)),
            (Tool::Note, Placed::Note, (4, 4)),
        ] {
            let (s, cmds) = run(
                &b,
                tool,
                State::default(),
                vec![Event::Down(Button::Primary, above(2.0, 3.0))],
            );
            assert_eq!(
                s.mode,
                Mode::Idle,
                "the shell opens the editor once it has the id"
            );
            assert_eq!(
                cmds,
                vec![
                    Command::Doc(DocOp::Place {
                        what,
                        bounds: CellBox {
                            min: CellVec::new(2, 3, 0),
                            w: Extent(w),
                            h: Extent(h),
                            d: Extent(0),
                        },
                        face: Face::PosZ,
                    }),
                    Command::UseTool(Tool::Select)
                ]
            );
        }
    }

    #[test]
    fn a_note_is_a_yellow_flat_rectangle_facing_its_plane() {
        let b = Builder::new();
        let op = place(Placed::Note, Face::PosZ, CellVec::new(0, 0, 0));
        let id = NodeId::ROOT;
        let changes = changes(op, b.doc(), NodeId::ROOT, &mut || id);
        for want in [
            Change::kind(id, Kind::Shape),
            Change::set(id, Attr::Profile(Profile::Rect)),
            Change::set(id, Attr::Fill(NOTE_FILL)),
            Change::set(id, Attr::TextFace(Face::PosZ)),
            Change::set(id, Attr::D(Extent(0))),
        ] {
            assert!(changes.contains(&want), "missing {want:?}");
        }
    }

    #[test]
    fn escape_cancels_a_draft_with_no_writes() {
        let b = Builder::new();
        for tool in [Tool::Draw(Profile::Hexagon), Tool::Connect(Tip::Arrow)] {
            let (s, cmds) = run(
                &b,
                tool,
                State::default(),
                vec![
                    Event::Down(Button::Primary, above(1.0, 1.0)),
                    Event::Move(above(5.0, 5.0)),
                    Event::Key(Key::Escape),
                    Event::Up(above(5.0, 5.0)),
                ],
            );
            assert_eq!(s.mode, Mode::Idle, "{tool:?}");
            assert_eq!(cmds, vec![], "{tool:?}");
        }
    }

    #[test]
    fn escape_mid_move_aborts_only_after_a_write() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [0, 0, 0], [2, 2, 2]);
        let down = || hitting(above(1.0, 1.0), block, DVec3::Z, [1.0, 1.0, 2.0]);
        let (_, still) = run(
            &b,
            Tool::Select,
            State::default(),
            vec![
                Event::Down(Button::Primary, down()),
                Event::Move(above(1.2, 1.1)),
                Event::Key(Key::Escape),
            ],
        );
        assert_eq!(still, vec![], "no cell change, nothing to revert");

        let (s, moved) = run(
            &b,
            Tool::Select,
            State::default(),
            vec![
                Event::Down(Button::Primary, down()),
                Event::Move(above(4.0, 1.0)),
                Event::Key(Key::Escape),
                Event::Move(above(8.0, 1.0)),
            ],
        );
        assert_eq!(s.mode, Mode::Idle);
        assert_eq!(moved.len(), 2);
        assert_eq!(moved[1], Command::Abort);
    }

    #[test]
    fn shift_click_on_a_selected_shape_deselects_it() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [0, 0, 0], [2, 2, 2]);
        let mut p = hitting(above(1.0, 1.0), block, DVec3::Z, [1.0, 1.0, 2.0]);
        p.mods.shift = true;
        let state = State {
            selection: vec![block],
            ..State::default()
        };
        let (s, cmds) = run(
            &b,
            Tool::Select,
            state,
            vec![Event::Down(Button::Primary, p.clone()), Event::Up(p)],
        );
        assert!(s.selection.is_empty());
        assert_eq!(cmds, vec![]);
    }

    #[test]
    fn delete_detaches_the_selection() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [0, 0, 0], [1, 1, 1]);
        let state = State {
            selection: vec![block],
            ..State::default()
        };
        let (s, cmds) = run(&b, Tool::Select, state, vec![Event::Key(Key::Delete)]);
        assert!(s.selection.is_empty());
        let Command::Doc(op) = cmds[0].clone() else {
            unreachable!()
        };
        let ch = changes(op, b.doc(), NodeId::ROOT, &mut || unreachable!());
        assert_eq!(
            ch,
            vec![Change {
                node: block,
                write: Write::Clear(PropKey::PLACE)
            }]
        );
    }

    #[test]
    fn typing_writes_text_and_its_face() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [0, 0, 0], [2, 2, 2]);
        let p = hitting(above(1.0, 1.0), block, DVec3::NEG_Y, [1.0, 0.0, 1.0]);
        let (s, cmds) = run(
            &b,
            Tool::Select,
            State::default(),
            vec![
                Event::DoubleClick(p),
                Event::Text("hi".into()),
                Event::TextDone,
            ],
        );
        assert_eq!(s.mode, Mode::Idle);
        assert_eq!(
            sets(&cmds),
            vec![vec![
                Change {
                    node: block,
                    write: Write::Set(Prop::Attr(Attr::Text("hi".into())))
                },
                Change::set(block, Attr::TextFace(Face::NegY)),
            ]]
        );
    }

    #[test]
    fn right_drag_orbits_and_releases_to_idle() {
        let b = Builder::new();
        let (s, cmds) = run(
            &b,
            Tool::Select,
            State::default(),
            vec![
                Event::Down(Button::Secondary, above(0.0, 0.0)),
                Event::Move(above(1.0, 0.0)),
                Event::Up(above(1.0, 0.0)),
            ],
        );
        assert_eq!(s.mode, Mode::Idle);
        assert!(matches!(
            cmds[..],
            [Command::Camera(CamOp::Orbit { yaw, pitch })] if yaw < 0.0 && pitch == 0.0
        ));
    }

    #[test]
    fn in_top_view_right_drag_pans_and_the_axis_views_do_nothing() {
        let b = Builder::new();
        let (s, cmds) = run_in(
            TOP,
            &b,
            Tool::Select,
            State::default(),
            vec![
                Event::Down(Button::Secondary, above(0.0, 0.0)),
                Event::Move(above(1.0, 0.0)),
                Event::Up(above(1.0, 0.0)),
                Event::Key(Key::View(View::Front)),
            ],
        );
        assert_eq!(s.mode, Mode::Idle);
        assert!(
            matches!(cmds[..], [Command::Camera(CamOp::Pan(_))]),
            "{cmds:?}"
        );
    }

    #[test]
    fn in_top_view_push_pull_writes_nothing() {
        let mut b = Builder::new();
        let tile = boxed(&mut b, [0, 0, 0], [2, 2, 0]);
        let down = hitting(above(1.0, 1.0), tile, DVec3::Z, [1.0, 1.0, 0.0]);
        let (s, cmds) = run_in(
            TOP,
            &b,
            Tool::PushPull,
            State::default(),
            vec![
                Event::Down(Button::Primary, down),
                Event::Move(above(1.0, 4.0)),
                Event::Up(above(1.0, 4.0)),
            ],
        );
        assert_eq!(s.mode, Mode::Idle);
        assert!(cmds.is_empty(), "{cmds:?}");
    }

    #[test]
    fn in_top_view_shift_drag_slides_on_the_ground() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [4, 4, 0], [2, 2, 2]);
        let shifted = |x: f64, y: f64| Pointer {
            mods: Mods {
                shift: true,
                space: false,
            },
            ..above(x, y)
        };
        let down = hitting(shifted(5.0, 5.0), block, DVec3::Z, [5.0, 5.0, 2.0]);
        let (_, cmds) = run_in(
            TOP,
            &b,
            Tool::Select,
            State::default(),
            vec![
                Event::Down(Button::Primary, down),
                Event::Move(shifted(8.0, 5.0)),
                Event::Up(shifted(8.0, 5.0)),
            ],
        );
        assert_eq!(
            sets(&cmds),
            vec![vec![
                Change::set(block, Attr::X(Cell(7))),
                Change::set(block, Attr::Y(Cell(4))),
                Change::set(block, Attr::Z(Cell(0))),
            ]]
        );
    }

    #[test]
    fn in_top_view_drawing_on_a_side_face_lands_on_the_ground() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [0, 0, 0], [3, 3, 3]);
        let down = hitting(above(3.0, 1.0), block, DVec3::X, [3.0, 1.0, 1.0]);
        let (s, _) = run_in(
            TOP,
            &b,
            Tool::Draw(Profile::Rect),
            State::default(),
            vec![Event::Down(Button::Primary, down)],
        );
        assert_eq!(s.plane, GROUND);
    }

    fn resize(
        b: &Builder,
        node: NodeId,
        corner: Corner,
        at: [f64; 2],
        to: [f64; 2],
    ) -> Vec<Command> {
        let handle = Handle {
            node,
            corner,
            facing: Face::PosZ,
            at: DVec3::new(at[0], at[1], 0.0),
        };
        let down = Pointer {
            handle: Some(handle),
            ..above(at[0], at[1])
        };
        let state = State {
            selection: vec![node],
            ..State::default()
        };
        let (s, cmds) = run_in(
            TOP,
            b,
            Tool::Select,
            state,
            vec![
                Event::Down(Button::Primary, down),
                Event::Move(above(to[0], to[1])),
                Event::Up(above(to[0], to[1])),
            ],
        );
        assert_eq!(s.mode, Mode::Idle);
        cmds
    }

    fn footprint(x: i32, y: i32, w: u32, h: u32, node: NodeId) -> Vec<Change> {
        vec![
            Change::set(node, Attr::X(Cell(x))),
            Change::set(node, Attr::Y(Cell(y))),
            Change::set(node, Attr::W(Extent(w))),
            Change::set(node, Attr::H(Extent(h))),
        ]
    }

    #[test]
    fn dragging_the_high_corner_grows_the_shape_and_keeps_its_origin() {
        let mut b = Builder::new();
        let n = boxed(&mut b, [2, 2, 0], [4, 3, 0]);
        let high = Corner {
            high_u: true,
            high_v: true,
        };
        let cmds = resize(&b, n, high, [6.0, 5.0], [8.2, 6.9]);
        assert_eq!(sets(&cmds), vec![footprint(2, 2, 6, 5, n)]);
    }

    #[test]
    fn dragging_the_low_corner_moves_the_origin_and_keeps_the_far_corner() {
        let mut b = Builder::new();
        let n = boxed(&mut b, [2, 2, 0], [4, 3, 0]);
        let low = Corner {
            high_u: false,
            high_v: false,
        };
        let cmds = resize(&b, n, low, [2.0, 2.0], [0.9, 3.1]);
        assert_eq!(sets(&cmds), vec![footprint(1, 3, 5, 2, n)]);
    }

    #[test]
    fn a_corner_dragged_past_the_far_side_stops_at_one_cell() {
        let mut b = Builder::new();
        let n = boxed(&mut b, [2, 2, 0], [4, 3, 0]);
        let mixed = Corner {
            high_u: true,
            high_v: false,
        };
        let cmds = resize(&b, n, mixed, [6.0, 2.0], [-10.0, 20.0]);
        assert_eq!(sets(&cmds), vec![footprint(2, 4, 1, 1, n)]);
    }

    #[test]
    fn escape_mid_resize_aborts_the_written_size() {
        let mut b = Builder::new();
        let n = boxed(&mut b, [0, 0, 0], [2, 2, 0]);
        let corner = Corner {
            high_u: true,
            high_v: true,
        };
        let down = Pointer {
            handle: Some(Handle {
                node: n,
                corner,
                facing: Face::PosZ,
                at: DVec3::new(2.0, 2.0, 0.0),
            }),
            ..above(2.0, 2.0)
        };
        let state = State {
            selection: vec![n],
            ..State::default()
        };
        let (s, cmds) = run_in(
            TOP,
            &b,
            Tool::Select,
            state,
            vec![
                Event::Down(Button::Primary, down),
                Event::Move(above(4.0, 4.0)),
                Event::Key(Key::Escape),
            ],
        );
        assert_eq!(s.mode, Mode::Idle);
        assert_eq!(cmds.last(), Some(&Command::Abort));
    }

    const FRONT: Sight = Sight::Flat(View::Front);

    /// A pointer looking along +Y from the front onto point (x, _, z).
    fn ahead(x: f64, z: f64) -> Pointer {
        Pointer {
            ray: ray([x, -50.0, z], [x, 0.0, z]),
            ..above(x, z)
        }
    }

    #[test]
    fn in_a_front_view_dragging_on_empty_space_draws_on_the_y0_plane() {
        let b = Builder::new();
        let (s, cmds) = run_in(
            FRONT,
            &b,
            Tool::Draw(Profile::Rect),
            State::default(),
            vec![
                Event::Down(Button::Primary, ahead(1.5, 2.5)),
                Event::Move(ahead(4.5, 5.5)),
                Event::Up(ahead(4.5, 5.5)),
            ],
        );
        assert_eq!(s.plane, FRONT.plane().unwrap());
        assert_eq!(
            cmds[0],
            Command::Doc(DocOp::Create {
                profile: Profile::Rect,
                axis: Axis::Y,
                bounds: CellBox {
                    min: CellVec::new(1, 0, 2),
                    w: Extent(4),
                    h: Extent(0),
                    d: Extent(4),
                },
            })
        );
    }

    #[test]
    fn in_a_front_view_a_front_face_takes_the_drawing_and_a_top_face_does_not() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [0, 3, 0], [4, 2, 4]);
        let front = hitting(ahead(1.5, 1.5), block, -DVec3::Y, [1.5, 3.0, 1.5]);
        let (s, cmds) = run_in(
            FRONT,
            &b,
            Tool::Draw(Profile::Rect),
            State::default(),
            vec![
                Event::Down(Button::Primary, front),
                Event::Up(ahead(2.5, 2.5)),
            ],
        );
        assert_eq!(s.plane.normal, Face::NegY);
        assert!(
            matches!(&cmds[0], Command::Doc(DocOp::Create { bounds, .. }) if bounds.min.y == Cell(3)),
            "drawn on the face at y = 3: {cmds:?}"
        );

        let top = hitting(ahead(1.5, 4.0), block, DVec3::Z, [1.5, 4.0, 4.0]);
        let (s, _) = run_in(
            FRONT,
            &b,
            Tool::Draw(Profile::Rect),
            State::default(),
            vec![Event::Down(Button::Primary, top)],
        );
        assert_eq!(s.plane, FRONT.plane().unwrap(), "the top face is edge-on");
    }

    #[test]
    fn in_a_front_view_a_plain_drag_moves_in_x_and_z_only() {
        let mut b = Builder::new();
        let block = boxed(&mut b, [4, 4, 0], [2, 2, 2]);
        let down = hitting(ahead(5.0, 1.0), block, -DVec3::Y, [5.0, 4.0, 1.0]);
        let (_, cmds) = run_in(
            FRONT,
            &b,
            Tool::Select,
            State::default(),
            vec![
                Event::Down(Button::Primary, down),
                Event::Move(ahead(8.0, 3.0)),
                Event::Up(ahead(8.0, 3.0)),
            ],
        );
        assert_eq!(
            sets(&cmds),
            vec![vec![
                Change::set(block, Attr::X(Cell(7))),
                Change::set(block, Attr::Y(Cell(4))),
                Change::set(block, Attr::Z(Cell(2))),
            ]]
        );
    }

    #[test]
    fn in_a_front_view_a_corner_handle_resizes_x_and_z() {
        let mut b = Builder::new();
        let n = boxed(&mut b, [2, 0, 2], [4, 1, 3]);
        let handle = Handle {
            node: n,
            corner: Corner {
                high_u: true,
                high_v: true,
            },
            facing: Face::NegY,
            at: DVec3::new(6.0, 0.0, 5.0),
        };
        let down = Pointer {
            handle: Some(handle),
            ..ahead(6.0, 5.0)
        };
        let state = State {
            selection: vec![n],
            ..State::default()
        };
        let (_, cmds) = run_in(
            FRONT,
            &b,
            Tool::Select,
            state,
            vec![
                Event::Down(Button::Primary, down),
                Event::Move(ahead(8.2, 6.9)),
                Event::Up(ahead(8.2, 6.9)),
            ],
        );
        assert_eq!(
            sets(&cmds),
            vec![vec![
                Change::set(n, Attr::X(Cell(2))),
                Change::set(n, Attr::Z(Cell(2))),
                Change::set(n, Attr::W(Extent(6))),
                Change::set(n, Attr::D(Extent(5))),
            ]]
        );
    }

    /// Drags the handle at `at` on the Front view of a 4x3 ground tile at
    /// (2, 0, 0) through each of `path` (x, z).
    fn thicken(high_v: bool, at: [f64; 2], path: &[[f64; 2]]) -> (NodeId, Vec<Vec<Change>>) {
        let mut b = Builder::new();
        let n = boxed(&mut b, [2, 0, 0], [4, 3, 0]);
        let handle = Handle {
            node: n,
            corner: Corner {
                high_u: true,
                high_v,
            },
            facing: Face::NegY,
            at: DVec3::new(at[0], 0.0, at[1]),
        };
        let down = Pointer {
            handle: Some(handle),
            ..ahead(at[0], at[1])
        };
        let state = State {
            selection: vec![n],
            ..State::default()
        };
        let mut events = vec![Event::Down(Button::Primary, down)];
        events.extend(path.iter().map(|p| Event::Move(ahead(p[0], p[1]))));
        let (_, cmds) = run_in(FRONT, &b, Tool::Select, state, events);
        (n, sets(&cmds))
    }

    #[test]
    fn in_a_front_view_dragging_an_edge_on_tiles_handle_up_gives_it_height() {
        let (n, writes) = thicken(false, [6.0, 0.0], &[[6.1, 3.2]]);
        assert_eq!(
            writes,
            vec![vec![
                Change::set(n, Attr::X(Cell(2))),
                Change::set(n, Attr::Z(Cell(0))),
                Change::set(n, Attr::W(Extent(4))),
                Change::set(n, Attr::D(Extent(3))),
            ]]
        );
    }

    #[test]
    fn in_a_front_view_dragging_an_edge_on_tiles_handle_down_grows_it_below() {
        let (n, writes) = thicken(true, [6.0, 0.0], &[[5.9, -2.1]]);
        assert_eq!(
            writes,
            vec![vec![
                Change::set(n, Attr::X(Cell(2))),
                Change::set(n, Attr::Z(Cell(-2))),
                Change::set(n, Attr::W(Extent(4))),
                Change::set(n, Attr::D(Extent(2))),
            ]]
        );
    }

    #[test]
    fn dragging_an_edge_on_tiles_handle_back_to_its_plane_flattens_it_again() {
        let (n, writes) = thicken(true, [6.0, 0.0], &[[6.0, 2.0], [6.0, 0.2]]);
        assert_eq!(
            writes.last(),
            Some(&vec![
                Change::set(n, Attr::X(Cell(2))),
                Change::set(n, Attr::Z(Cell(0))),
                Change::set(n, Attr::W(Extent(4))),
                Change::set(n, Attr::D(Extent(0))),
            ])
        );
    }

    fn sphere_from(sight: Sight, down: Pointer, up: Pointer) -> CellBox {
        let (_, cmds) = run_in(
            sight,
            &Builder::new(),
            Tool::Draw(Profile::Sphere),
            State::default(),
            vec![Event::Down(Button::Primary, down), Event::Up(up)],
        );
        match &cmds[0] {
            Command::Doc(DocOp::Create {
                profile: Profile::Sphere,
                bounds,
                ..
            }) => *bounds,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_sphere_drawn_on_the_ground_rises_as_deep_as_its_lesser_side() {
        let b = sphere_from(TOP, above(1.5, 2.5), above(6.5, 4.5));
        assert_eq!(
            b,
            CellBox {
                min: CellVec::new(1, 2, 0),
                w: Extent(6),
                h: Extent(3),
                d: Extent(3),
            }
        );
    }

    #[test]
    fn a_sphere_drawn_in_a_front_view_grows_toward_the_viewer() {
        let b = sphere_from(FRONT, ahead(0.5, 0.5), ahead(3.5, 3.5));
        assert_eq!(
            b,
            CellBox {
                min: CellVec::new(0, -4, 0),
                w: Extent(4),
                h: Extent(4),
                d: Extent(4),
            }
        );
    }

    fn deletes(cmds: &[Command]) -> Vec<Vec<NodeId>> {
        cmds.iter()
            .filter_map(|c| match c {
                Command::Doc(DocOp::Delete(n)) => Some(n.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn pressing_a_shape_with_the_eraser_deletes_just_it_and_keeps_erasing() {
        let mut b = Builder::new();
        let a = boxed(&mut b, [0, 0, 0], [2, 2, 1]);
        boxed(&mut b, [5, 0, 0], [2, 2, 1]);
        let on_a = hitting(above(1.0, 1.0), a, DVec3::Z, [1.0, 1.0, 1.0]);
        let (s, cmds) = run(
            &b,
            Tool::Erase,
            State::default(),
            vec![Event::Down(Button::Primary, on_a.clone()), Event::Up(on_a)],
        );
        assert_eq!(deletes(&cmds), vec![vec![a]]);
        assert_eq!(cmds.len(), 1, "no tool change: {cmds:?}");
        assert_eq!(s.mode, Mode::Idle);
    }

    #[test]
    fn dragging_the_eraser_across_two_shapes_deletes_both_in_one_gesture() {
        let mut b = Builder::new();
        let a = boxed(&mut b, [0, 0, 0], [2, 2, 1]);
        let c = boxed(&mut b, [5, 0, 0], [2, 2, 1]);
        let on_a = hitting(above(1.0, 1.0), a, DVec3::Z, [1.0, 1.0, 1.0]);
        let on_c = hitting(above(6.0, 1.0), c, DVec3::Z, [6.0, 1.0, 1.0]);
        let cx = Ctx {
            doc: b.doc(),
            locked: None,
            sight: Sight::Orbit,
        };
        let mut state = State::default();
        let mut all = Vec::new();
        for (i, e) in [
            Event::Down(Button::Primary, above(-2.0, 1.0)),
            Event::Move(on_a.clone()),
            Event::Move(on_a),
            Event::Move(above(3.5, 1.0)),
            Event::Move(on_c.clone()),
            Event::Up(on_c),
        ]
        .into_iter()
        .enumerate()
        {
            let (s, out) = step(state, e, Tool::Erase, cx);
            // The editor keeps one undo entry open while the mode is busy.
            assert_eq!(s.mode == Mode::Idle, i == 5, "step {i}: {:?}", s.mode);
            all.extend(out);
            state = s;
        }
        assert_eq!(deletes(&all), vec![vec![a], vec![c]]);
    }

    #[test]
    fn erasing_empty_space_deletes_nothing() {
        let mut b = Builder::new();
        boxed(&mut b, [0, 0, 0], [2, 2, 1]);
        let (_, cmds) = run(
            &b,
            Tool::Erase,
            State::default(),
            vec![
                Event::Down(Button::Primary, above(-3.0, -3.0)),
                Event::Up(above(-3.0, -3.0)),
            ],
        );
        assert!(cmds.is_empty(), "{cmds:?}");
    }

    #[test]
    fn erasing_empty_space_inside_a_frame_keeps_the_frame() {
        let mut b = Builder::new();
        let page = b.page();
        let frame = b.frame(page, [0, 0, 0], [10, 10, 0]);
        let down = hitting(above(5.0, 5.0), frame, DVec3::Z, [5.0, 5.0, 0.0]);
        let (_, cmds) = run(
            &b,
            Tool::Erase,
            State::default(),
            vec![Event::Down(Button::Primary, down.clone()), Event::Up(down)],
        );
        assert!(cmds.is_empty(), "{cmds:?}");
    }

    #[test]
    fn escape_puts_the_eraser_down() {
        let b = Builder::new();
        let (_, cmds) = run(
            &b,
            Tool::Erase,
            State::default(),
            vec![Event::Key(Key::Escape)],
        );
        assert_eq!(cmds, vec![Command::UseTool(Tool::Select)]);
    }
}
