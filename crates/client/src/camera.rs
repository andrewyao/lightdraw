//! What each pane shows and the cameras behind it. The engine's camera
//! allows any pose; the editor keeps flat views square to their axis and the
//! 3D view above the floor.

use doc::{CellVec, Dimension, Face, WorkPlane};
use engine::{Camera, Projection, Style, View};
use glam::DVec3;
use std::f64::consts::FRAC_PI_2;

use crate::interaction::CamOp;

/// What one pane shows: a flat drawing view square to one axis, or the
/// hologram with orbit and push/pull.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Sight {
    Flat(View),
    Orbit,
}

impl Sight {
    pub fn style(self) -> Style {
        match self {
            Sight::Flat(_) => Style::Flat,
            Sight::Orbit => Style::Hologram,
        }
    }

    /// The face that looks at the viewer. None for the 3D view.
    pub fn facing(self) -> Option<Face> {
        match self {
            Sight::Flat(View::Top) => Some(Face::PosZ),
            Sight::Flat(View::Front) => Some(Face::NegY),
            Sight::Flat(View::Right) => Some(Face::PosX),
            Sight::Flat(View::Back) => Some(Face::PosY),
            Sight::Flat(View::Left) => Some(Face::NegX),
            Sight::Orbit => None,
        }
    }

    /// The plane through the origin that faces the viewer.
    pub fn plane(self) -> Option<WorkPlane> {
        self.facing().map(|normal| WorkPlane {
            origin: CellVec::new(0, 0, 0),
            normal,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Sight::Flat(v) => view_label(v),
            Sight::Orbit => "3D",
        }
    }
}

pub fn view_label(v: View) -> &'static str {
    match v {
        View::Top => "Top",
        View::Front => "Front",
        View::Right => "Right",
        View::Back => "Back",
        View::Left => "Left",
    }
}

/// Which panes show. The document's type picks the variant.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Layout {
    /// A 2D document: the ground from above, and nothing else.
    #[default]
    Sheet,
    /// A 3D document in third-angle order: Top over Front on the left, 3D
    /// over Right on the right. Or one of those panes filling the canvas.
    Quad { enlarged: Option<Sight> },
}

/// Quad's panes: top row then bottom row, left to right.
pub const QUAD: [Sight; 4] = [
    Sight::Flat(View::Top),
    Sight::Orbit,
    Sight::Flat(View::Front),
    Sight::Flat(View::Right),
];

impl Layout {
    pub fn of(d: Option<Dimension>) -> Layout {
        match d {
            Some(Dimension::Three) => Layout::Quad { enlarged: None },
            Some(Dimension::Two) | None => Layout::Sheet,
        }
    }

    /// Each pane's sight and rect (x, y, width, height in device pixels).
    /// Quad leaves a one pixel gap between panes.
    pub fn panes(self, size: [u32; 2]) -> Vec<(Sight, [u32; 4])> {
        let [w, h] = size.map(|v| v.max(1));
        let one = match self {
            Layout::Sheet => Some(Sight::Flat(View::Top)),
            Layout::Quad { enlarged } => enlarged,
        };
        if let Some(sight) = one {
            return vec![(sight, [0, 0, w, h])];
        }
        let (lw, th) = ((w / 2).max(1), (h / 2).max(1));
        let (rx, by) = (lw + 1, th + 1);
        let (rw, bh) = (w.saturating_sub(rx).max(1), h.saturating_sub(by).max(1));
        let rects = [
            [0, 0, lw, th],
            [rx, 0, rw, th],
            [0, by, lw, bh],
            [rx, by, rw, bh],
        ];
        QUAD.into_iter().zip(rects).collect()
    }

    /// The layout of a 3D document.
    pub fn deep(self) -> bool {
        self != Layout::Sheet
    }

    /// True if a pane shows the 3D view.
    pub fn has_orbit(self) -> bool {
        matches!(
            self,
            Layout::Quad {
                enlarged: None | Some(Sight::Orbit)
            }
        )
    }
}

/// The flat views' shared framing: every flat view looks at `target` from
/// its own axis, `distance` sets the zoom.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Flat {
    pub target: DVec3,
    pub distance: f64,
}

/// Every camera the editor owns. A pane's camera is derived from its sight,
/// never stored per pane, so the flat panes stay aligned.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Cameras {
    pub flat: Flat,
    pub orbit: Camera,
}

impl Cameras {
    pub fn new(orbit: Camera) -> Cameras {
        Cameras {
            flat: Flat {
                target: orbit.target,
                distance: orbit.distance,
            },
            orbit,
        }
    }

    pub fn camera(&self, sight: Sight) -> Camera {
        match sight {
            Sight::Flat(v) => {
                let mut c = Camera {
                    target: self.flat.target,
                    distance: self.flat.distance,
                    fov_y: self.orbit.fov_y,
                    projection: Projection::Orthographic,
                    ..self.orbit
                };
                c.snap(v);
                c
            }
            Sight::Orbit => self.orbit,
        }
    }

    /// Applies `op` as seen from `sight`. Flat views pan and zoom in their
    /// own plane and ignore orbit and snaps. The 3D view stays perspective,
    /// with pitch in [0, pi/2] and its target never below the ground.
    pub fn apply(&mut self, sight: Sight, op: CamOp, size: [u32; 2]) {
        match sight {
            Sight::Flat(_) => {
                let mut c = self.camera(sight);
                match op {
                    CamOp::Pan(d) => c.pan(d, size),
                    CamOp::Dolly { factor, px } => c.dolly_to_cursor(factor, px, size),
                    CamOp::Orbit { .. } | CamOp::Snap(_) => return,
                }
                self.flat = Flat {
                    target: c.target,
                    distance: c.distance,
                };
            }
            Sight::Orbit => {
                let c = &mut self.orbit;
                match op {
                    CamOp::Orbit { yaw, pitch } => c.orbit(yaw, pitch),
                    CamOp::Pan(d) => c.pan(d, size),
                    CamOp::Dolly { factor, px } => c.dolly_to_cursor(factor, px, size),
                    CamOp::Snap(v) => c.snap(v),
                }
                settle(c);
            }
        }
    }

    /// The 3D view keeps its angle and takes up where the flat views look.
    pub fn orbit_from_flat(&mut self) {
        self.orbit.target = self.flat.target;
        self.orbit.distance = self.flat.distance;
        settle(&mut self.orbit);
    }
}

fn settle(cam: &mut Camera) {
    cam.projection = Projection::Perspective;
    cam.pitch = cam.pitch.clamp(0.0, FRAC_PI_2);
    cam.target.z = cam.target.z.max(0.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: [u32; 2] = [800, 600];

    #[test]
    fn orbiting_down_stops_at_the_floor() {
        let mut cams = Cameras::new(Camera::default());
        let op = CamOp::Orbit {
            yaw: 0.0,
            pitch: -3.0,
        };
        cams.apply(Sight::Orbit, op, SIZE);
        assert_eq!(cams.orbit.pitch, 0.0);
        assert!(cams.orbit.eye().z >= 0.0);
    }

    #[test]
    fn panning_down_cannot_sink_the_eye() {
        let mut cams = Cameras::new(Camera::default());
        for _ in 0..50 {
            cams.apply(Sight::Orbit, CamOp::Pan([0.0, -400.0]), SIZE);
        }
        assert!(cams.orbit.eye().z >= 0.0, "eye at {}", cams.orbit.eye().z);
    }

    #[test]
    fn no_camera_op_tilts_a_flat_view() {
        let mut cams = Cameras::new(Camera::default());
        let top = Sight::Flat(View::Top);
        let pose = |c: Camera| (c.yaw, c.pitch, c.projection);
        let before = pose(cams.camera(top));
        for op in [
            CamOp::Orbit {
                yaw: 0.4,
                pitch: -0.7,
            },
            CamOp::Snap(View::Front),
            CamOp::Pan([30.0, -20.0]),
            CamOp::Dolly {
                factor: 0.5,
                px: [100.0, 80.0],
            },
        ] {
            cams.apply(top, op, SIZE);
            assert_eq!(pose(cams.camera(top)), before, "after {op:?}");
        }
        assert_eq!(before.2, Projection::Orthographic);
    }

    #[test]
    fn converting_opens_the_3d_view_where_the_sheet_looked() {
        let mut cams = Cameras::new(Camera {
            yaw: 0.9,
            pitch: 0.4,
            ..Camera::default()
        });
        cams.apply(Sight::Flat(View::Top), CamOp::Pan([50.0, 0.0]), SIZE);
        let target = cams.flat.target;
        cams.orbit_from_flat();
        assert_eq!((cams.orbit.yaw, cams.orbit.pitch), (0.9, 0.4));
        assert_eq!(cams.orbit.projection, Projection::Perspective);
        assert_eq!(cams.orbit.target, target, "the pan carries over");
    }

    #[test]
    fn panning_front_sideways_moves_the_shared_target_and_top_follows() {
        let mut cams = Cameras::new(Camera {
            target: DVec3::new(4.0, 4.0, 0.0),
            ..Camera::default()
        });
        let front = Sight::Flat(View::Front);
        let before = cams.flat.target;
        cams.apply(front, CamOp::Pan([-100.0, 60.0]), SIZE);
        let moved = cams.flat.target - before;
        assert!(moved.x > 0.5, "dragging left looks further right: {moved}");
        assert!(moved.z > 0.5, "dragging down looks higher: {moved}");
        assert!(moved.y.abs() < 1e-9, "no motion toward the viewer: {moved}");
        let top = cams.camera(Sight::Flat(View::Top));
        let mid = [400.0, 300.0];
        let seen = top.ray(mid, SIZE).origin.x;
        assert!(
            (seen - (before.x + moved.x)).abs() < 1e-9,
            "Top's centre column moved with Front: {seen}"
        );
        assert_eq!(cams.orbit.target, DVec3::new(4.0, 4.0, 0.0), "3D stays");
    }

    #[test]
    fn quad_tiles_the_canvas_in_third_angle_order() {
        let panes = Layout::of(Some(Dimension::Three)).panes([801, 601]);
        let sights: Vec<Sight> = panes.iter().map(|p| p.0).collect();
        assert_eq!(
            sights,
            [
                Sight::Flat(View::Top),
                Sight::Orbit,
                Sight::Flat(View::Front),
                Sight::Flat(View::Right)
            ]
        );
        let rects: Vec<[u32; 4]> = panes.iter().map(|p| p.1).collect();
        assert_eq!(
            rects,
            [
                [0, 0, 400, 300],
                [401, 0, 400, 300],
                [0, 301, 400, 300],
                [401, 301, 400, 300]
            ]
        );
    }

    #[test]
    fn a_2d_document_shows_only_the_top_view() {
        for d in [None, Some(Dimension::Two)] {
            let layout = Layout::of(d);
            let whole = [0, 0, 801, 601];
            assert_eq!(layout.panes([801, 601]), [(Sight::Flat(View::Top), whole)]);
            assert!(!layout.has_orbit() && !layout.deep());
        }
    }

    #[test]
    fn an_enlarged_pane_fills_the_canvas() {
        for sight in QUAD {
            let layout = Layout::Quad {
                enlarged: Some(sight),
            };
            assert_eq!(layout.panes([801, 601]), [(sight, [0, 0, 801, 601])]);
            assert_eq!(layout.has_orbit(), sight == Sight::Orbit);
            assert!(layout.deep());
        }
    }

    #[test]
    fn each_flat_view_faces_the_viewer_with_its_plane_through_the_origin() {
        for v in View::ALL {
            let sight = Sight::Flat(v);
            let face = sight.facing().unwrap();
            let toward = -Cameras::new(Camera::default())
                .camera(sight)
                .basis()
                .forward;
            let k = crate::interaction::face_axis(face);
            let sign = if matches!(face, Face::PosX | Face::PosY | Face::PosZ) {
                1.0
            } else {
                -1.0
            };
            assert!((toward[k] - sign).abs() < 1e-9, "{v:?}: {toward}");
            assert_eq!(sight.plane().unwrap().origin, CellVec::new(0, 0, 0));
        }
        assert_eq!(Sight::Orbit.facing(), None);
    }
}
