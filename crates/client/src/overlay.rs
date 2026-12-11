//! Screen-space marks the engine does not draw: selection and hover boxes,
//! the axis gizmo, drafts, the Shift-drag guide line, remote cursors, and the
//! active floor. Everything is projected from 3D with `Camera::project` into
//! one SVG per pane whose units are the pane's device pixels.
//!
//! The gizmo, resize handle, and connector hit tests live here too, so what
//! the pointer hits is exactly what was drawn.

use std::fmt::Write as _;

use doc::{Axis, CellBox, Doc, Face, NodeId, OccId, Presence, Rgba};
use engine::pick::Hit;
use engine::scene::Look;
use engine::{Camera, Scene};
use glam::DVec3;

use crate::camera::Sight;
use crate::floors::Floors;
use crate::interaction::{
    Corner, Handle, Mode, State, Tool, axis_dir, drawn, face_axis, in_plane, sized_box,
};

/// Everything one pane's overlay reads.
#[derive(Debug)]
pub struct Frame<'a> {
    pub doc: &'a Doc,
    pub scene: &'a Scene,
    pub camera: &'a Camera,
    /// The pane's size in device pixels.
    pub size: [u32; 2],
    pub dpr: f64,
    pub state: &'a State,
    pub tool: Tool,
    /// The node under the pointer.
    pub hover: Option<NodeId>,
    pub peers: Vec<(u32, &'a Presence)>,
    pub floors: Option<Floors>,
    pub sight: Sight,
    /// CSS pixels of the pane's left edge under page chrome. Labels start
    /// past it.
    pub inset: f64,
}

pub fn world(doc: &Doc, node: NodeId) -> Option<CellBox> {
    doc.world_box(&OccId {
        via: Vec::new(),
        node,
    })
}

fn corners(b: CellBox) -> (DVec3, DVec3) {
    let lo = DVec3::new(
        f64::from(b.min.x.0),
        f64::from(b.min.y.0),
        f64::from(b.min.z.0),
    );
    (
        lo,
        lo + DVec3::new(f64::from(b.w.0), f64::from(b.h.0), f64::from(b.d.0)),
    )
}

/// Golden-ratio hue spacing, so neighbors in id order differ most.
pub fn peer_hue(client: u32) -> f64 {
    (f64::from(client) * 0.618_033_988_75).fract() * 360.0
}

/// A peer's color for the engine's cursor markers: hue `peer_hue`, full
/// saturation, light.
pub fn peer_rgba(client: u32) -> Rgba {
    let h = peer_hue(client) / 60.0;
    let x = 1.0 - (h % 2.0 - 1.0).abs();
    let (r, g, b) = match h as u32 {
        0 => (1.0, x, 0.0),
        1 => (x, 1.0, 0.0),
        2 => (0.0, 1.0, x),
        3 => (0.0, x, 1.0),
        4 => (x, 0.0, 1.0),
        _ => (1.0, 0.0, x),
    };
    let c = |v: f64| (80.0 + v * 175.0) as u8;
    Rgba([c(r), c(g), c(b), 255])
}

/// The gizmo's origin and arrow length for the selection, if any.
pub fn gizmo(doc: &Doc, selection: &[NodeId]) -> Option<(DVec3, f64)> {
    let boxes: Vec<(DVec3, DVec3)> = selection
        .iter()
        .filter_map(|n| world(doc, *n))
        .map(corners)
        .collect();
    let lo = boxes.iter().map(|b| b.0).reduce(DVec3::min)?;
    let hi = boxes.iter().map(|b| b.1).reduce(DVec3::max)?;
    let len = (hi - lo).max_element() / 2.0 + 2.0;
    Some(((lo + hi) / 2.0, len))
}

fn seg_dist(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 {
        0.0
    } else {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0)
    };
    let (x, y) = (a[0] + t * dx - p[0], a[1] + t * dy - p[1]);
    (x * x + y * y).sqrt()
}

/// Half a resize handle's side, in CSS pixels.
const HANDLE_PX: f64 = 5.0;

/// The resize handles: in a flat view, the corners of the one selected
/// node's outline on its side nearest the viewer, when its size is its own
/// and it spans at least a cell along one of the view plane's axes. A tile
/// seen edge-on gets them in coincident pairs, so it can be given depth.
pub fn handles(doc: &Doc, selection: &[NodeId], sight: Sight) -> Vec<Handle> {
    let ([node], Some(facing)) = (selection, sight.facing()) else {
        return Vec::new();
    };
    let (Some(own), Some(b)) = (sized_box(doc, *node), world(doc, *node)) else {
        return Vec::new();
    };
    let [u, v] = in_plane(facing);
    let size = [own.w.0, own.h.0, own.d.0];
    if size[u] == 0 && size[v] == 0 {
        return Vec::new();
    }
    let (lo, hi) = corners(b);
    let toward = matches!(facing, Face::PosX | Face::PosY | Face::PosZ);
    Corner::ALL
        .into_iter()
        .map(|corner| {
            let mut at = if toward { hi } else { lo };
            at[u] = if corner.high_u { hi[u] } else { lo[u] };
            at[v] = if corner.high_v { hi[v] } else { lo[v] };
            Handle {
                node: *node,
                corner,
                facing,
                at,
            }
        })
        .collect()
}

/// The resize handle within `tol` device pixels of `px`, by square distance.
pub fn handle_at(
    handles: &[Handle],
    cam: &Camera,
    size: [u32; 2],
    px: [f64; 2],
    tol: f64,
) -> Option<Handle> {
    handles
        .iter()
        .filter_map(|h| {
            let [x, y] = cam.project(h.at, size)?;
            let d = (x - px[0]).abs().max((y - px[1]).abs());
            (d <= tol).then_some((d, *h))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, h)| h)
}

/// Arrows shorter than this on screen point at the viewer and are left out.
const MIN_ARROW_PX: f64 = 12.0;

/// The gizmo's arrows that read on screen: each axis with its start and tip
/// in pixels.
fn arrows(
    c: DVec3,
    len: f64,
    cam: &Camera,
    size: [u32; 2],
) -> impl Iterator<Item = (Axis, [f64; 2], [f64; 2])> {
    let a = cam.project(c, size);
    [Axis::X, Axis::Y, Axis::Z]
        .into_iter()
        .filter_map(move |ax| {
            let (a, b) = (a?, cam.project(c + axis_dir(ax) * len, size)?);
            (seg_dist(a, b, b) >= MIN_ARROW_PX).then_some((ax, a, b))
        })
}

/// The gizmo arrow within `tol` device pixels of `px`.
pub fn gizmo_at(
    doc: &Doc,
    selection: &[NodeId],
    cam: &Camera,
    size: [u32; 2],
    px: [f64; 2],
    tol: f64,
) -> Option<(Axis, DVec3)> {
    let (c, len) = gizmo(doc, selection)?;
    arrows(c, len, cam, size)
        .map(|(ax, a, b)| (seg_dist(px, a, b), ax))
        .filter(|(d, _)| *d <= tol)
        .min_by(|x, y| x.0.total_cmp(&y.0))
        .map(|(_, ax)| (ax, c))
}

/// In a flat view whose viewer-facing face is `facing`, the solid seen
/// edge-on (zero thick along a screen axis) whose line passes within `tol`
/// device pixels of `px`, as a hit on its side toward the viewer. A ray
/// almost never meets a zero-thickness slab exactly, so `pick` misses it.
pub fn edge_at(
    scene: &Scene,
    cam: &Camera,
    size: [u32; 2],
    px: [f64; 2],
    tol: f64,
    facing: Face,
) -> Option<Hit> {
    let k = face_axis(facing);
    let toward = matches!(facing, Face::PosX | Face::PosY | Face::PosZ);
    let mut best: Option<(f64, f64, &engine::scene::Entry)> = None;
    for e in scene.entries() {
        if !matches!(e.look, Look::Solid { .. }) {
            continue;
        }
        let span = e.max - e.min;
        if !(0..3).any(|i| i != k && span[i] == 0.0) {
            continue;
        }
        let Some(pts) = box_points(e.min, e.max)
            .into_iter()
            .map(|p| cam.project(p, size))
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        let (lo, hi) = pts.iter().fold(
            ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]),
            |(lo, hi), p| {
                (
                    [lo[0].min(p[0]), lo[1].min(p[1])],
                    [hi[0].max(p[0]), hi[1].max(p[1])],
                )
            },
        );
        let gap = |i: usize| (lo[i] - px[i]).max(px[i] - hi[i]).max(0.0);
        let d = gap(0).max(gap(1));
        let near = if toward { e.max[k] } else { -e.min[k] };
        if d <= tol && best.is_none_or(|(bd, bn, _)| (d, -near) < (bd, -bn)) {
            best = Some((d, near, e));
        }
    }
    let (_, _, e) = best?;
    let ray = cam.ray(px, size);
    let mut normal = DVec3::ZERO;
    normal[k] = if toward { 1.0 } else { -1.0 };
    let plane = if toward { e.max[k] } else { e.min[k] };
    let t = (plane - ray.origin[k]) / ray.dir[k];
    let mut point = ray.at(t);
    for i in 0..3 {
        point[i] = point[i].clamp(e.min[i], e.max[i]);
    }
    Some(Hit {
        id: e.id.clone(),
        normal,
        point,
        t,
    })
}

/// The connector whose path passes within `tol` device pixels of `px`.
pub fn link_at(
    scene: &Scene,
    cam: &Camera,
    size: [u32; 2],
    px: [f64; 2],
    tol: f64,
) -> Option<NodeId> {
    let mut best: Option<(f64, NodeId)> = None;
    for e in scene.entries() {
        let Look::Connector { path, .. } = &e.look else {
            continue;
        };
        let pts: Vec<[f64; 2]> = path.iter().filter_map(|p| cam.project(*p, size)).collect();
        for w in pts.windows(2) {
            let d = seg_dist(px, w[0], w[1]);
            if d <= tol && best.is_none_or(|(b, _)| d < b) {
                best = Some((d, e.id.selects()));
            }
        }
    }
    best.map(|(_, n)| n)
}

/// Device-pixel rect (left, top, width, height) the text overlay covers.
pub fn text_rect(
    scene: &Scene,
    cam: &Camera,
    size: [u32; 2],
    node: NodeId,
    face: Option<Face>,
) -> Option<[f64; 4]> {
    let id = OccId {
        via: Vec::new(),
        node,
    };
    let (min, max) = match face {
        Some(f) => {
            let r = scene.face_screen_rect(&id, f, cam, size)?;
            (r.min, r.max)
        }
        None => {
            let e = scene.get(&id)?;
            let mid = cam.project((e.min + e.max) / 2.0, size)?;
            (
                [mid[0] - 90.0, mid[1] - 16.0],
                [mid[0] + 90.0, mid[1] + 16.0],
            )
        }
    };
    Some([
        min[0],
        min[1],
        (max[0] - min[0]).max(120.0),
        (max[1] - min[1]).max(28.0),
    ])
}

fn box_points(lo: DVec3, hi: DVec3) -> [DVec3; 8] {
    std::array::from_fn(|i| {
        DVec3::new(
            if i & 1 == 0 { lo.x } else { hi.x },
            if i & 2 == 0 { lo.y } else { hi.y },
            if i & 4 == 0 { lo.z } else { hi.z },
        )
    })
}

struct Svg<'a> {
    out: String,
    cam: &'a Camera,
    size: [u32; 2],
    /// Stroke widths scale with the device pixel ratio.
    px: f64,
}

impl Svg<'_> {
    fn p(&self, w: DVec3) -> Option<[f64; 2]> {
        self.cam.project(w, self.size)
    }

    fn line(&mut self, a: DVec3, b: DVec3, style: &str) {
        if let (Some(a), Some(b)) = (self.p(a), self.p(b)) {
            let _ = write!(
                self.out,
                r#"<line x1="{:.1}" y1="{:.1}" x2="{:.1}" y2="{:.1}" style="{style}"/>"#,
                a[0], a[1], b[0], b[1]
            );
        }
    }

    fn poly(&mut self, pts: &[DVec3], closed: bool, style: &str) {
        let Some(xy) = pts.iter().map(|p| self.p(*p)).collect::<Option<Vec<_>>>() else {
            return;
        };
        let tag = if closed { "polygon" } else { "polyline" };
        let _ = write!(self.out, r#"<{tag} points=""#);
        for [x, y] in xy {
            let _ = write!(self.out, "{x:.1},{y:.1} ");
        }
        let _ = write!(self.out, r#"" style="{style}"/>"#);
    }

    fn cube(&mut self, b: CellBox, style: &str) {
        let (lo, hi) = corners(b);
        let c = box_points(lo, hi);
        for (i, j) in [
            (0, 1),
            (2, 3),
            (4, 5),
            (6, 7),
            (0, 2),
            (1, 3),
            (4, 6),
            (5, 7),
            (0, 4),
            (1, 5),
            (2, 6),
            (3, 7),
        ] {
            self.line(c[i], c[j], style);
        }
    }

    fn text(&mut self, at: DVec3, dy: f64, s: &str, style: &str) {
        if let Some([x, y]) = self.p(at) {
            let _ = write!(
                self.out,
                r#"<text x="{:.1}" y="{:.1}" style="{style}">{}</text>"#,
                x + 8.0 * self.px,
                y + dy * self.px,
                escape(s)
            );
        }
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The overlay's inner SVG markup.
pub fn svg(f: &Frame) -> String {
    let mut s = Svg {
        out: String::new(),
        cam: f.camera,
        size: f.size,
        px: f.dpr,
    };
    let w = f.dpr;
    let font = format!("font: {}px system-ui, sans-serif", 12.0 * w);

    if let Some(Face::NegX | Face::PosX | Face::NegY | Face::PosY) = f.sight.facing() {
        let t = f.camera.target;
        if let Some([_, y]) = s.p(DVec3::new(t.x, t.y, 0.0)) {
            let _ = write!(
                s.out,
                r#"<line class="ground" x1="0" y1="{y:.1}" x2="{}" y2="{y:.1}" style="stroke: rgba(170,235,255,0.75); stroke-width: {}"/><text x="{:.1}" y="{:.1}" style="fill: rgba(170,235,255,0.85); {font}">ground</text>"#,
                f.size[0],
                1.5 * w,
                (f.inset + 8.0) * w,
                y - 5.0 * w,
            );
        }
    }

    if let Some(fl) = f.floors {
        let quad = fl.outline(f.camera.target, 12.0);
        s.poly(
            &quad,
            true,
            &format!("fill: rgba(80,200,255,0.05); stroke: rgba(120,220,255,0.6); stroke-width: {w}; stroke-dasharray: {} {}", 6.0 * w, 4.0 * w),
        );
        s.text(
            quad[0],
            0.0,
            &format!("floor {} (z = {})", fl.level, fl.z()),
            &format!("fill: #9ef; {font}"),
        );
    }

    for (id, p) in &f.peers {
        let hue = peer_hue(*id);
        for n in &p.selection {
            if let Some(b) = world(f.doc, *n) {
                s.cube(
                    b,
                    &format!("stroke: hsla({hue:.0},90%,65%,0.7); stroke-width: {w}"),
                );
            }
        }
    }

    if f.tool == Tool::Erase
        && let Some(h) = f.hover
    {
        let red = format!("fill: none; stroke: #ff4d4d; stroke-width: {}", 2.0 * w);
        match world(f.doc, h) {
            Some(b) => s.cube(b, &red),
            None => {
                for e in f.scene.entries().filter(|e| e.id.selects() == h) {
                    if let Look::Connector { path, .. } = &e.look {
                        s.poly(path, false, &red);
                    }
                }
            }
        }
    } else if let Some(h) = f.hover.filter(|h| !f.state.selection.contains(h))
        && let Some(b) = world(f.doc, h)
    {
        let style = if matches!(f.tool, Tool::Connect(_)) {
            format!("stroke: #ffd75a; stroke-width: {}", 2.0 * w)
        } else {
            format!("stroke: rgba(180,240,255,0.45); stroke-width: {w}")
        };
        s.cube(b, &style);
    }

    for n in &f.state.selection {
        match world(f.doc, *n) {
            Some(b) => s.cube(b, &format!("stroke: #fff; stroke-width: {}", 1.5 * w)),
            None => {
                for e in f.scene.entries().filter(|e| e.id.selects() == *n) {
                    if let Look::Connector { path, .. } = &e.look {
                        s.poly(
                            path,
                            false,
                            &format!("fill: none; stroke: #fff; stroke-width: {}", 3.0 * w),
                        );
                    }
                }
            }
        }
    }

    match &f.state.mode {
        Mode::Drawing {
            plane, from, to, ..
        } => {
            s.cube(
                drawn(plane.normal, *from, *to),
                &format!(
                    "stroke: #7ff; stroke-width: {}; stroke-dasharray: {} {}",
                    1.5 * w,
                    4.0 * w,
                    3.0 * w
                ),
            );
        }
        Mode::Connecting { start, end, .. } => {
            s.line(
                *start,
                *end,
                &format!(
                    "stroke: #ffd75a; stroke-width: {}; stroke-dasharray: {} {}",
                    2.0 * w,
                    6.0 * w,
                    4.0 * w
                ),
            );
        }
        Mode::Dragging {
            out_of: Some(Face::PosZ | Face::NegZ),
            ..
        } => {
            if let Some((c, _)) = gizmo(f.doc, &f.state.selection) {
                let lo = f
                    .state
                    .selection
                    .iter()
                    .filter_map(|n| world(f.doc, *n))
                    .map(|b| b.min.z.0)
                    .min()
                    .unwrap_or(0);
                let foot = DVec3::new(c.x, c.y, f64::from(lo));
                let floor = DVec3::new(c.x, c.y, 0.0);
                s.line(
                    foot,
                    floor,
                    &format!(
                        "stroke: #ffd75a; stroke-width: {w}; stroke-dasharray: {} {}",
                        3.0 * w,
                        3.0 * w
                    ),
                );
                s.poly(
                    &[floor - DVec3::X * 0.5, floor + DVec3::X * 0.5],
                    false,
                    &format!("stroke: #ffd75a; stroke-width: {w}"),
                );
                s.text(
                    foot,
                    0.0,
                    &format!("z = {lo}"),
                    &format!("fill: #ffd75a; {font}"),
                );
            }
        }
        _ => {}
    }

    let gizmo_on =
        f.tool == Tool::Select && matches!(f.state.mode, Mode::Idle | Mode::GizmoDrag { .. });
    if gizmo_on && let Some((c, len)) = gizmo(f.doc, &f.state.selection) {
        for (ax, ..) in arrows(c, len, f.camera, f.size) {
            let color = match ax {
                Axis::X => "#ff5a6e",
                Axis::Y => "#6eff8a",
                Axis::Z => "#5aa8ff",
            };
            let tip = c + axis_dir(ax) * len;
            s.line(
                c,
                tip,
                &format!(
                    "stroke: {color}; stroke-width: {}; stroke-linecap: round",
                    3.0 * w
                ),
            );
            if let Some([x, y]) = s.p(tip) {
                let _ = write!(
                    s.out,
                    r#"<circle cx="{x:.1}" cy="{y:.1}" r="{:.1}" style="fill: {color}"/>"#,
                    5.0 * w
                );
            }
        }
    }

    let handles_on =
        f.tool == Tool::Select && matches!(f.state.mode, Mode::Idle | Mode::Resizing { .. });
    if handles_on {
        let r = HANDLE_PX * w;
        for h in handles(f.doc, &f.state.selection, f.sight) {
            if let Some([x, y]) = s.p(h.at) {
                let _ = write!(
                    s.out,
                    r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" style="fill: #0b1016; stroke: #7fd8ff; stroke-width: {:.1}"/>"#,
                    x - r,
                    y - r,
                    2.0 * r,
                    2.0 * r,
                    1.5 * w
                );
            }
        }
    }

    for (id, p) in &f.peers {
        let Some(c) = p.cursor else { continue };
        let [x, y, z] = c.get();
        let at = DVec3::new(f64::from(x), f64::from(y), f64::from(z));
        let hue = peer_hue(*id);
        s.text(
            at,
            -8.0,
            &format!("peer {id}"),
            &format!("fill: hsl({hue:.0},95%,75%); {font}"),
        );
    }
    s.out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::Cameras;
    use engine::View;
    use engine::demo::Builder;

    #[test]
    fn the_gizmo_hit_test_finds_the_arrow_it_draws() {
        let mut b = Builder::new();
        let page = b.page();
        let n = b.shape(
            page,
            doc::Profile::Rect,
            Axis::Z,
            [0, 0, 0],
            [2, 2, 2],
            [0; 4],
        );
        let cam = Camera::default();
        let size = [800, 600];
        let (c, len) = gizmo(b.doc(), &[n]).expect("selection has a box");
        for ax in [Axis::X, Axis::Y, Axis::Z] {
            let near_tip = cam
                .project(c + axis_dir(ax) * len * 0.9, size)
                .expect("visible");
            assert_eq!(
                gizmo_at(b.doc(), &[n], &cam, size, near_tip, 4.0),
                Some((ax, c))
            );
        }
        assert_eq!(gizmo_at(b.doc(), &[n], &cam, size, [0.0, 0.0], 4.0), None);
    }

    #[test]
    fn looking_down_an_axis_leaves_its_arrow_out() {
        let mut b = Builder::new();
        let page = b.page();
        let n = b.shape(
            page,
            doc::Profile::Rect,
            Axis::Z,
            [0, 0, 0],
            [2, 2, 2],
            [0; 4],
        );
        let cam = Cameras::new(Camera::default()).camera(Sight::Flat(View::Top));
        let size = [800, 600];
        let (c, len) = gizmo(b.doc(), &[n]).expect("selection has a box");
        let axes: Vec<Axis> = arrows(c, len, &cam, size).map(|a| a.0).collect();
        assert_eq!(axes, [Axis::X, Axis::Y]);
    }

    #[test]
    fn a_tile_seen_end_on_as_a_point_gets_no_corner_handles() {
        let mut b = Builder::new();
        let page = b.page();
        let post = b.shape(
            page,
            doc::Profile::Ellipse,
            Axis::Z,
            [0, 0, 0],
            [0, 0, 2],
            [0; 4],
        );
        assert!(handles(b.doc(), &[post], Sight::Flat(View::Top)).is_empty());
    }

    #[test]
    fn a_front_view_gives_an_edge_on_ground_tile_corner_handles() {
        let mut b = Builder::new();
        let page = b.page();
        let n = b.shape(
            page,
            doc::Profile::Rect,
            Axis::Z,
            [1, 2, 0],
            [3, 4, 0],
            [0; 4],
        );
        let hs = handles(b.doc(), &[n], Sight::Flat(View::Front));
        let at: Vec<[f64; 3]> = hs.iter().map(|h| h.at.to_array()).collect();
        assert_eq!(
            at,
            [
                [1.0, 2.0, 0.0],
                [4.0, 2.0, 0.0],
                [4.0, 2.0, 0.0],
                [1.0, 2.0, 0.0]
            ]
        );
    }

    #[test]
    fn a_press_near_an_edge_on_tiles_line_hits_its_side_toward_the_viewer() {
        let mut b = Builder::new();
        let page = b.page();
        let n = b.shape(
            page,
            doc::Profile::Rect,
            Axis::Z,
            [-2, 1, 3],
            [4, 4, 0],
            [0; 4],
        );
        let scene = Scene::build(b.doc(), page);
        let sight = Sight::Flat(View::Front);
        let mut cams = Cameras::new(Camera::default());
        cams.flat.target = DVec3::new(0.0, 0.0, 3.0);
        let cam = cams.camera(sight);
        let size = [800, 600];
        let on = cam.project(DVec3::new(0.5, 1.0, 3.0), size).unwrap();
        let ray = cam.ray([on[0], on[1] + 3.0], size);
        assert_eq!(
            engine::pick::pick(&scene, &ray),
            None,
            "the ray pick misses"
        );
        let hit = edge_at(&scene, &cam, size, [on[0], on[1] + 3.0], 6.0, Face::NegY)
            .expect("within six pixels of the line");
        assert_eq!(hit.id.node, n);
        assert_eq!(hit.face(), Some(Face::NegY));
        assert!((hit.point.y - 1.0).abs() < 1e-9 && (hit.point.z - 3.0).abs() < 1e-9);
        assert!(
            (hit.point.x - 0.5).abs() < 0.1,
            "under the pointer: {}",
            hit.point
        );
        let far = [on[0], on[1] + 30.0];
        assert_eq!(edge_at(&scene, &cam, size, far, 6.0, Face::NegY), None);
    }

    #[test]
    fn only_a_single_selection_in_a_top_view_gets_corner_handles_at_its_top() {
        let mut b = Builder::new();
        let page = b.page();
        let mut shape = |at| b.shape(page, doc::Profile::Rect, Axis::Z, at, [3, 2, 1], [0; 4]);
        let (n, m) = (shape([1, 1, 0]), shape([9, 9, 0]));
        let top = Sight::Flat(View::Top);
        assert!(handles(b.doc(), &[n], Sight::Orbit).is_empty());
        assert!(handles(b.doc(), &[n, m], top).is_empty());
        let hs = handles(b.doc(), &[n], top);
        let at: Vec<[f64; 3]> = hs.iter().map(|h| h.at.to_array()).collect();
        assert_eq!(
            at,
            [
                [1.0, 1.0, 1.0],
                [4.0, 1.0, 1.0],
                [4.0, 3.0, 1.0],
                [1.0, 3.0, 1.0]
            ]
        );

        let cam = Cameras::new(Camera::default()).camera(top);
        let size = [800, 600];
        let far = cam.project(hs[2].at, size).unwrap();
        let near = [far[0] + 3.0, far[1] - 2.0];
        assert_eq!(handle_at(&hs, &cam, size, near, 6.0), Some(hs[2]));
        assert_eq!(
            handle_at(&hs, &cam, size, [far[0] + 30.0, far[1]], 6.0),
            None
        );
    }

    #[test]
    fn a_front_view_puts_corner_handles_on_the_near_side_in_x_and_z() {
        let mut b = Builder::new();
        let page = b.page();
        let n = b.shape(
            page,
            doc::Profile::Rect,
            Axis::Z,
            [1, 2, 0],
            [3, 4, 2],
            [0; 4],
        );
        let hs = handles(b.doc(), &[n], Sight::Flat(View::Front));
        let at: Vec<[f64; 3]> = hs.iter().map(|h| h.at.to_array()).collect();
        assert_eq!(
            at,
            [
                [1.0, 2.0, 0.0],
                [4.0, 2.0, 0.0],
                [4.0, 2.0, 2.0],
                [1.0, 2.0, 2.0]
            ]
        );
        assert!(hs.iter().all(|h| h.facing == Face::NegY));
    }

    fn pane_svg(sight: Sight) -> String {
        let b = Builder::new();
        let mut cams = Cameras::new(Camera::default());
        cams.flat.target = DVec3::new(0.0, 0.0, 3.0);
        let camera = cams.camera(sight);
        let size = [800, 600];
        let state = State::default();
        let out = svg(&Frame {
            doc: b.doc(),
            scene: &Scene::default(),
            camera: &camera,
            size,
            dpr: 1.0,
            state: &state,
            tool: Tool::Select,
            hover: None,
            peers: Vec::new(),
            floors: None,
            sight,
            inset: 0.0,
        });
        let ground = camera.project(DVec3::new(0.0, 0.0, 0.0), size).unwrap()[1];
        out.replace(&format!("{ground:.1}"), "GROUND_Y")
    }

    #[test]
    fn side_views_draw_a_labelled_ground_line_across_the_pane_and_top_and_3d_do_not() {
        for v in [View::Front, View::Right, View::Back, View::Left] {
            let out = pane_svg(Sight::Flat(v));
            assert!(
                out.contains(r#"<line class="ground" x1="0" y1="GROUND_Y" x2="800" y2="GROUND_Y""#),
                "{v:?}: {out}"
            );
            assert!(out.contains(">ground</text>"), "{v:?} label");
        }
        for sight in [Sight::Flat(View::Top), Sight::Orbit] {
            assert!(!pane_svg(sight).contains("ground"), "{sight:?}");
        }
    }
}
