//! The offscreen path draws the hologram look: one hue family, light that
//! adds where faces overlap, a rim, bloom, and motion only through `time`.

use doc::library::ComponentDef;
use doc::{Axis, Profile};
use engine::demo::{self, Builder};
use engine::{Camera, HoloParams, Projection, render_rgba};
use glam::DVec3;

const SIZE: [u32; 2] = [640, 400];

/// The default look with everything that varies by row or frame turned
/// off, so pixels can be compared across positions and renders.
fn still() -> HoloParams {
    HoloParams {
        scanline_strength: 0.0,
        flicker: 0.0,
        noise: 0.0,
        chroma_aberration: 0.0,
        ..HoloParams::default()
    }
}

struct Shot {
    px: Vec<u8>,
    camera: Camera,
}

impl Shot {
    fn take(b: &Builder, camera: Camera, holo: &HoloParams) -> Shot {
        Shot {
            px: render_rgba(b.doc(), &camera, SIZE, holo).unwrap(),
            camera,
        }
    }

    fn rgb(&self, p: DVec3) -> [u8; 3] {
        let [x, y] = self
            .camera
            .project(p, SIZE)
            .expect("in front of the camera");
        let i = (y as usize * SIZE[0] as usize + x as usize) * 4;
        [self.px[i], self.px[i + 1], self.px[i + 2]]
    }

    /// Mean of the 3x3 pixels around where `p` lands.
    fn luma(&self, p: DVec3) -> f64 {
        let [x, y] = self
            .camera
            .project(p, SIZE)
            .expect("in front of the camera");
        let mut sum = 0.0;
        for dy in -1..=1 {
            for dx in -1..=1 {
                let (x, y) = ((x as i64 + dx) as usize, (y as i64 + dy) as usize);
                let i = (y * SIZE[0] as usize + x) * 4;
                sum += self.px[i..i + 3].iter().map(|&c| f64::from(c)).sum::<f64>() / 3.0;
            }
        }
        sum / 9.0
    }
}

/// Looking along +X, a little from above, at `target`. +Y is screen right.
fn side_camera(target: DVec3) -> Camera {
    Camera {
        target,
        yaw: 0.0,
        pitch: 0.15,
        distance: 24.0,
        fov_y: 50f64.to_radians(),
        projection: Projection::Perspective,
    }
}

fn one_shape(profile: Profile, at: [i32; 3], size: [u32; 3]) -> Builder {
    let mut b = Builder::new();
    let page = b.page();
    b.shape(page, profile, Axis::Z, at, size, [40, 200, 255, 255]);
    b
}

#[test]
fn every_demo_shape_draws_in_the_cyan_family() {
    let rack = ComponentDef::from_ron(include_str!("../../../library/server_rack.ron")).unwrap();
    let (b, ids) = demo::showcase(&rack);
    let shot = Shot::take(&b, demo::showcase_camera(), &still());

    let luma: Vec<f64> = shot
        .px
        .chunks(4)
        .map(|p| (f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])) / 3.0)
        .collect();
    let mean = luma.iter().sum::<f64>() / luma.len() as f64;
    let var = luma.iter().map(|l| (l - mean).powi(2)).sum::<f64>() / luma.len() as f64;
    assert!(var > 100.0, "flat image: variance {var}");

    // Fills of every hue, red and amber included, stay cyan to green-blue.
    let scene = engine::Scene::build(b.doc(), ids.canvas);
    for (name, node) in [
        ("crate", ids.crate_box),
        ("cylinder", ids.cylinder),
        ("hexagon", ids.hex),
        ("pipe", ids.pipe),
        ("tower", ids.tower),
    ] {
        let e = scene.get(&doc::OccId { via: vec![], node }).unwrap();
        let top = DVec3::new(
            (e.min.x + e.max.x) / 2.0,
            (e.min.y + e.max.y) / 2.0,
            e.max.z,
        );
        let [r, g, bl] = shot.rgb(top);
        assert!(
            g > r + 30 && bl > r + 30,
            "{name} is in the cyan family: {:?}",
            [r, g, bl]
        );
    }
}

#[test]
fn a_face_seen_through_another_is_brighter() {
    let front = [-1, 0, 2];
    let mut b = one_shape(Profile::Rect, front, [3, 3, 3]);
    let centre = DVec3::new(0.5, 1.5, 3.5);
    let camera = side_camera(centre);
    let alone = Shot::take(&b, camera, &still()).luma(centre);

    // A second box directly behind the first along the view ray.
    let behind = centre + (centre - camera.eye()).normalize() * 9.0;
    let at = (behind - DVec3::splat(1.5)).round().as_ivec3().to_array();
    let page = b.doc().children(doc::NodeId::ROOT).next().unwrap();
    b.shape(
        page,
        Profile::Rect,
        Axis::Z,
        at,
        [3, 3, 3],
        [40, 200, 255, 255],
    );
    let both = Shot::take(&b, camera, &still()).luma(centre);
    assert!(
        both > alone + 25.0,
        "overlap adds light: {alone} then {both}"
    );
}

#[test]
fn a_cylinder_glows_at_its_rim_more_than_at_its_centre() {
    let b = one_shape(Profile::Ellipse, [-3, -3, 0], [6, 6, 6]);
    let mid = DVec3::new(0.0, 0.0, 3.0);
    let shot = Shot::take(
        &b,
        side_camera(mid),
        &HoloParams {
            bloom_intensity: 0.0,
            ..still()
        },
    );
    // The camera looks along +X, so the silhouette is at +-Y.
    let centre = shot.luma(mid);
    let rim = shot.luma(mid + DVec3::new(0.0, 2.85, 0.0));
    assert!(rim > centre + 30.0, "rim {rim}, centre {centre}");
}

#[test]
fn bloom_lights_the_dark_beside_a_bright_edge() {
    let b = one_shape(Profile::Rect, [-2, -2, 0], [4, 4, 4]);
    let camera = side_camera(DVec3::new(0.0, 0.0, 2.0));
    // Just outside the box's right side, in empty space.
    let beside = DVec3::new(-2.0, 2.6, 2.0);
    let off = Shot::take(
        &b,
        camera,
        &HoloParams {
            bloom_intensity: 0.0,
            ..still()
        },
    );
    let on = Shot::take(&b, camera, &still());
    let (off, on) = (off.luma(beside), on.luma(beside));
    assert!(
        on > off + 20.0,
        "bloom spills past the edge: {off} then {on}"
    );
}

#[test]
fn time_alone_animates_the_frame() {
    let b = one_shape(Profile::Hexagon, [-2, -2, 0], [4, 4, 3]);
    let camera = side_camera(DVec3::new(0.0, 0.0, 1.5));
    let at = |time| {
        render_rgba(
            b.doc(),
            &camera,
            SIZE,
            &HoloParams {
                time,
                ..HoloParams::default()
            },
        )
        .unwrap()
    };
    let first = at(1.25);
    assert!(first == at(1.25), "a fixed time renders the same frame");
    assert!(first != at(1.5), "scanlines and flicker move with time");
}

#[test]
fn the_hologram_throws_no_projector_light_round_a_shape() {
    let b = one_shape(Profile::Rect, [-2, -2, 0], [4, 4, 4]);
    let camera = side_camera(DVec3::new(0.0, 0.0, 2.0));
    let shot = Shot::take(
        &b,
        camera,
        &HoloParams {
            bloom_intensity: 0.0,
            ..still()
        },
    );
    let sky = shot.luma(DVec3::new(0.0, 6.0, 1.0));
    // Where the light cone rose on either side of the box.
    for at in [DVec3::new(0.0, 3.3, 1.0), DVec3::new(0.0, -3.5, 2.0)] {
        let l = shot.luma(at);
        assert!((l - sky).abs() < 2.0, "background at {at}: {l} by {sky}");
    }
}

#[test]
fn a_marker_draws_a_glowing_point_in_its_own_colour() {
    let mut b = Builder::new();
    let page = b.page();
    let scene = engine::Scene::build(b.doc(), page);
    let camera = side_camera(DVec3::new(0.0, 0.0, 3.0));
    let at = DVec3::new(0.0, -4.0, 5.0);
    let mut off = engine::Offscreen::new(SIZE).unwrap();
    let mut list = engine::DrawList::default();
    list.encode(&scene, &camera, SIZE);
    let mut shoot = |markers: &[engine::Marker]| {
        off.set_markers(markers);
        off.draw(&list, &camera, engine::Style::Hologram, &still());
        Shot {
            px: off.read(),
            camera,
        }
    };
    let none = shoot(&[]);
    let red = engine::Marker {
        pos: at.as_vec3(),
        color: doc::Rgba([255, 40, 40, 255]),
    };
    let one = shoot(&[red]);
    assert!(
        one.luma(at) > none.luma(at) + 100.0,
        "the marker lights its point: {} then {}",
        none.luma(at),
        one.luma(at)
    );
    let [r, g, bl] = one.rgb(at + DVec3::new(0.0, 0.0, 0.25));
    assert!(
        r > g + 40 && r > bl + 40,
        "the glow keeps its red: {:?}",
        [r, g, bl]
    );
    let away = at + DVec3::new(0.0, 6.0, 0.0);
    assert!(
        (one.luma(away) - none.luma(away)).abs() < 3.0,
        "a point, not a wash"
    );
}

/// Summed brightness inside `face`'s screen rect of the one shape on the
/// page, with and without `label` on it.
fn text_light(label: Option<doc::Face>, face: doc::Face, camera: Camera) -> f64 {
    let mut b = Builder::new();
    let page = b.page();
    let id = b.shape(
        page,
        Profile::Rect,
        Axis::Z,
        [-2, -2, 0],
        [4, 4, 2],
        [40, 200, 255, 255],
    );
    if let Some(on) = label {
        b.label(id, "Label", on);
    }
    let scene = engine::Scene::build(b.doc(), page);
    let occ = doc::OccId {
        via: vec![],
        node: id,
    };
    let r = scene.face_screen_rect(&occ, face, &camera, SIZE).unwrap();
    let px = render_rgba(b.doc(), &camera, SIZE, &still()).unwrap();
    let mut sum = 0.0;
    for y in r.min[1].max(0.0) as usize..r.max[1].min(f64::from(SIZE[1])) as usize {
        for x in r.min[0].max(0.0) as usize..r.max[0].min(f64::from(SIZE[0])) as usize {
            let i = (y * SIZE[0] as usize + x) * 4;
            sum += px[i..i + 3].iter().map(|&c| f64::from(c)).sum::<f64>();
        }
    }
    sum
}

fn above(distance: f64) -> Camera {
    Camera {
        target: DVec3::new(0.0, 0.0, 1.0),
        yaw: -1.2,
        pitch: 0.9,
        distance,
        fov_y: 50f64.to_radians(),
        projection: Projection::Perspective,
    }
}

#[test]
fn a_label_lights_its_face() {
    use doc::Face::PosZ;
    let bare = text_light(None, PosZ, above(12.0));
    let lit = text_light(Some(PosZ), PosZ, above(12.0));
    assert!(
        lit > bare * 1.02,
        "text adds light to the top: {bare} then {lit}"
    );
}

#[test]
fn a_label_on_the_far_side_shows_dimmer_than_on_the_near_side() {
    use doc::Face::{NegZ, PosZ};
    let bare = text_light(None, PosZ, above(12.0));
    let near = text_light(Some(PosZ), PosZ, above(12.0)) - bare;
    let far = text_light(Some(NegZ), PosZ, above(12.0)) - bare;
    assert!(far > 0.0, "seen through the volume, not hidden: {far}");
    assert!(far < near * 0.4, "far side {far} against near side {near}");
}

#[test]
fn a_label_too_small_to_read_is_not_drawn() {
    use doc::Face::PosZ;
    let far = above(400.0);
    assert_eq!(
        text_light(None, PosZ, far),
        text_light(Some(PosZ), PosZ, far)
    );
}

/// Straight down onto the ground, orthographic, in the flat style.
fn flat_shot(b: &Builder, distance: f64) -> Shot {
    let page = b.doc().children(doc::NodeId::ROOT).next().unwrap();
    let scene = engine::Scene::build(b.doc(), page);
    let camera = Camera {
        target: DVec3::ZERO,
        yaw: -std::f64::consts::FRAC_PI_2,
        pitch: std::f64::consts::FRAC_PI_2,
        distance,
        projection: Projection::Orthographic,
        ..Camera::default()
    };
    let mut off = engine::Offscreen::new(SIZE).unwrap();
    let mut list = engine::DrawList::default();
    list.encode(&scene, &camera, SIZE);
    off.draw(&list, &camera, engine::Style::Flat, &HoloParams::default());
    Shot {
        px: off.read(),
        camera,
    }
}

#[test]
fn the_flat_style_draws_own_colours_without_glow() {
    let mut b = Builder::new();
    let page = b.page();
    let yellow = [255, 210, 40, 40];
    b.shape(page, Profile::Rect, Axis::Z, [-4, -1, 0], [2, 2, 1], yellow);
    b.shape(
        page,
        Profile::Rect,
        Axis::Z,
        [1, -1, 0],
        [2, 2, 1],
        [40, 200, 255, 40],
    );
    let shot = flat_shot(&b, 12.0);

    let [r, g, bl] = shot.rgb(DVec3::new(-3.0, 0.0, 1.0));
    assert!(
        r > bl + 40 && g > bl + 30,
        "a yellow fill stays yellow: {:?}",
        [r, g, bl]
    );
    let luma = |p: DVec3| shot.rgb(p).iter().map(|&c| f64::from(c)).sum::<f64>() / 3.0;
    let edge = luma(DVec3::new(1.02, 0.0, 1.0));
    let fill = luma(DVec3::new(2.0, 0.0, 1.0));
    assert!(edge > fill + 60.0, "a crisp outline: {edge} over {fill}");
    let ground = shot.luma(DVec3::new(-0.5, 4.5, 0.0));
    assert!(ground < 20.0, "a dark ground: {ground}");
    let beside = shot.luma(DVec3::new(0.6, 0.5, 0.0));
    assert!(
        (beside - ground).abs() < 2.0,
        "no bloom or halo past the edge: {beside} by {ground}"
    );
}

#[test]
fn a_flat_view_zoomed_in_still_draws_shapes_taller_than_the_zoom() {
    let mut b = Builder::new();
    let page = b.page();
    b.shape(
        page,
        Profile::Rect,
        Axis::Z,
        [-1, -1, 0],
        [2, 2, 40],
        [40, 200, 255, 255],
    );
    let shot = flat_shot(&b, 3.0);
    let [r, g, bl] = shot.rgb(DVec3::new(-0.99, 0.0, 40.0));
    assert!(
        bl > 150 && g > 100 && r < 100,
        "the roof's outline shows: {:?}",
        [r, g, bl]
    );
}

#[test]
fn a_styled_shape_paints_its_fill_border_and_text_over_what_is_below() {
    use doc::{Attr, Change, Face, Rgba};
    let mut b = Builder::new();
    let page = b.page();
    let below = b.shape(
        page,
        Profile::Rect,
        Axis::Z,
        [-5, -2, 0],
        [6, 4, 0],
        [40, 200, 255, 60],
    );
    b.label(below, "UNDER", Face::PosZ);
    let above = b.shape(
        page,
        Profile::Rect,
        Axis::Z,
        [-2, -3, 0],
        [8, 6, 0],
        [255, 255, 255, 255],
    );
    b.edit(vec![
        Change::set(above, Attr::Stroke(Rgba([0, 0, 0, 255]))),
        Change::set(above, Attr::StrokeWidth(5)),
        Change::set(above, Attr::TextColor(Rgba([200, 20, 20, 255]))),
    ]);
    b.label(above, "OVER", Face::PosZ);
    let shot = flat_shot(&b, 8.0);

    let [r, g, bl] = shot.rgb(DVec3::new(0.0, -2.0, 0.0));
    assert!(
        r > 230 && g > 230 && bl > 230,
        "an opaque white fill hides the shape below: {:?}",
        [r, g, bl]
    );
    let [r, g, bl] = shot.rgb(DVec3::new(-1.96, -2.0, 0.0));
    assert!(
        r < 40 && g < 40 && bl < 40,
        "a thick black border inside the edge: {:?}",
        [r, g, bl]
    );

    let [lo, hi] = [
        shot.camera
            .project(DVec3::new(-1.0, -1.0, 0.0), SIZE)
            .unwrap(),
        shot.camera
            .project(DVec3::new(5.0, 2.0, 0.0), SIZE)
            .unwrap(),
    ];
    let mut red = 0;
    for y in hi[1] as usize..lo[1] as usize {
        for x in lo[0] as usize..hi[0] as usize {
            let i = (y * SIZE[0] as usize + x) * 4;
            let [r, g, b] = [shot.px[i], shot.px[i + 1], shot.px[i + 2]];
            if r > 120 && g < 90 && b < 90 {
                red += 1;
            }
        }
    }
    assert!(
        red > 40,
        "the label draws in its red text colour: {red} pixels"
    );
}

#[test]
fn two_panes_each_draw_their_own_view_into_their_half() {
    let mut b = Builder::new();
    let page = b.page();
    b.shape(
        page,
        Profile::Rect,
        Axis::Z,
        [-1, -1, 0],
        [2, 2, 2],
        [255, 0, 0, 255],
    );
    b.shape(
        page,
        Profile::Rect,
        Axis::Z,
        [19, -1, 0],
        [2, 2, 2],
        [0, 255, 0, 255],
    );
    let scene = engine::Scene::build(b.doc(), page);
    let flat = |target, view| {
        let mut c = Camera {
            target,
            distance: 10.0,
            projection: Projection::Orthographic,
            ..Camera::default()
        };
        c.snap(view);
        c
    };
    let top = flat(DVec3::new(0.0, 0.0, 0.0), engine::View::Top);
    let front = flat(DVec3::new(20.0, 0.0, 1.0), engine::View::Front);
    let half = [SIZE[0] / 2, SIZE[1]];
    let panes = [
        engine::Pane {
            rect: [0, 0, half[0], half[1]],
            camera: &top,
            style: engine::Style::Flat,
        },
        engine::Pane {
            rect: [half[0], 0, half[0], half[1]],
            camera: &front,
            style: engine::Style::Flat,
        },
    ];
    let mut off = engine::Offscreen::new(SIZE).unwrap();
    off.draw_panes(&mut engine::DrawList::default(), &scene, &panes, &still());
    let px = off.read();
    let rgb = |pane: &engine::Pane<'_>, p: DVec3| {
        let [x, y] = pane.camera.project(p, half).unwrap();
        let i = (y as usize * SIZE[0] as usize + pane.rect[0] as usize + x as usize) * 4;
        [px[i], px[i + 1], px[i + 2]]
    };
    let [r, g, _] = rgb(&panes[0], DVec3::new(0.0, 0.0, 2.0));
    assert!(
        r > 200 && g < 60,
        "the left half looks down on the red box: {r} {g}"
    );
    let [r, g, _] = rgb(&panes[1], DVec3::new(20.0, -1.0, 1.0));
    assert!(
        g > 200 && r < 60,
        "the right half faces the green box: {r} {g}"
    );
}

#[test]
fn a_flat_front_view_draws_a_ground_tile_as_a_line_in_its_stroke_colour() {
    let mut b = Builder::new();
    let page = b.page();
    b.shape(
        page,
        Profile::Rect,
        Axis::Z,
        [-3, -3, 2],
        [6, 6, 0],
        [255, 40, 40, 255],
    );
    let scene = engine::Scene::build(b.doc(), page);
    let mut camera = Camera {
        target: DVec3::new(0.0, 0.0, 2.0),
        distance: 12.0,
        projection: Projection::Orthographic,
        ..Camera::default()
    };
    camera.snap(engine::View::Front);
    let mut off = engine::Offscreen::new(SIZE).unwrap();
    let mut list = engine::DrawList::default();
    list.encode(&scene, &camera, SIZE);
    off.draw(&list, &camera, engine::Style::Flat, &HoloParams::default());
    let shot = Shot {
        px: off.read(),
        camera,
    };
    for x in [-2.5, 0.0, 2.5] {
        let [r, g, bl] = shot.rgb(DVec3::new(x, -3.0, 2.0));
        assert!(
            r > 200 && g < 90 && bl < 90,
            "red line at x = {x}: {:?}",
            [r, g, bl]
        );
    }
    let [r, ..] = shot.rgb(DVec3::new(0.0, -3.0, 2.5));
    assert!(r < 60, "a line, not a wash: {r}");
    let [r, ..] = shot.rgb(DVec3::new(4.0, -3.0, 2.0));
    assert!(r < 60, "it stops at the tile's end: {r}");
}

#[test]
fn a_flat_front_view_shows_shapes_behind_the_plane_through_the_origin() {
    let mut b = Builder::new();
    let page = b.page();
    b.shape(
        page,
        Profile::Rect,
        Axis::Y,
        [-2, 5, 0],
        [4, 0, 4],
        [255, 40, 40, 255],
    );
    let scene = engine::Scene::build(b.doc(), page);
    let mut camera = Camera {
        target: DVec3::new(0.0, 0.0, 2.0),
        distance: 12.0,
        projection: Projection::Orthographic,
        ..Camera::default()
    };
    camera.snap(engine::View::Front);
    let mut off = engine::Offscreen::new(SIZE).unwrap();
    let mut list = engine::DrawList::default();
    list.encode(&scene, &camera, SIZE);
    off.draw(&list, &camera, engine::Style::Flat, &HoloParams::default());
    let shot = Shot {
        px: off.read(),
        camera,
    };
    let [r, g, bl] = shot.rgb(DVec3::new(0.0, 5.0, 2.0));
    assert!(
        r > 200 && g < 90,
        "the grid does not hide it: {:?}",
        [r, g, bl]
    );
}

/// A flat orthographic view from `view` onto `target`, drawn headless.
fn flat_view(b: &Builder, view: engine::View, target: DVec3, distance: f64) -> Shot {
    let page = b.doc().children(doc::NodeId::ROOT).next().unwrap();
    let scene = engine::Scene::build(b.doc(), page);
    let mut camera = Camera {
        target,
        distance,
        projection: Projection::Orthographic,
        ..Camera::default()
    };
    camera.snap(view);
    let mut off = engine::Offscreen::new(SIZE).unwrap();
    let mut list = engine::DrawList::default();
    list.encode(&scene, &camera, SIZE);
    off.draw(&list, &camera, engine::Style::Flat, &HoloParams::default());
    Shot {
        px: off.read(),
        camera,
    }
}

fn is_fill(rgb: [u8; 3]) -> bool {
    rgb[0] > 200 && rgb[1] < 90 && rgb[2] < 90
}

#[test]
fn a_flat_view_fills_a_triangle_with_its_apex_up_and_its_top_corners_empty() {
    let red = [255, 40, 40, 255];
    for (view, axis, at, size, target) in [
        (
            engine::View::Top,
            Axis::Z,
            [-3, -3, 0],
            [6, 6, 0],
            DVec3::ZERO,
        ),
        (
            engine::View::Front,
            Axis::Y,
            [-3, 0, 0],
            [6, 0, 6],
            DVec3::new(0.0, 0.0, 3.0),
        ),
    ] {
        let mut b = Builder::new();
        let page = b.page();
        b.shape(page, Profile::Triangle, axis, at, size, red);
        let shot = flat_view(&b, view, target, 8.0);
        let (lo, hi) = (
            DVec3::new(at[0].into(), at[1].into(), at[2].into()),
            DVec3::new(
                f64::from(at[0]) + f64::from(size[0]),
                f64::from(at[1]) + f64::from(size[1]),
                f64::from(at[2]) + f64::from(size[2]),
            ),
        );
        let k = if axis == Axis::Z { 1 } else { 2 };
        let at_frac = |fu: f64, fv: f64| {
            let mut p = lo + (hi - lo) * 0.5;
            p.x = lo.x + (hi.x - lo.x) * fu;
            p[k] = lo[k] + (hi[k] - lo[k]) * fv;
            p
        };
        assert!(
            is_fill(shot.rgb(at_frac(0.5, 0.85))),
            "{view:?}: under the apex"
        );
        assert!(
            is_fill(shot.rgb(at_frac(0.15, 0.1))),
            "{view:?}: a base corner"
        );
        assert!(
            !is_fill(shot.rgb(at_frac(0.1, 0.9))),
            "{view:?}: beside the apex"
        );
    }
}

#[test]
fn a_flat_view_draws_a_sphere_as_its_inscribed_ellipse() {
    let mut b = Builder::new();
    let page = b.page();
    b.shape(
        page,
        Profile::Sphere,
        Axis::Z,
        [-3, -2, 0],
        [6, 4, 4],
        [255, 40, 40, 255],
    );
    for (view, target, corner, centre) in [
        (
            engine::View::Top,
            DVec3::ZERO,
            DVec3::new(-2.8, -1.8, 4.0),
            DVec3::new(0.0, 0.0, 4.0),
        ),
        (
            engine::View::Front,
            DVec3::new(0.0, 0.0, 2.0),
            DVec3::new(-2.8, -2.0, 3.8),
            DVec3::new(0.0, -2.0, 2.0),
        ),
    ] {
        let shot = flat_view(&b, view, target, 8.0);
        assert!(
            is_fill(shot.rgb(centre)),
            "{view:?}: centre {:?}",
            shot.rgb(centre)
        );
        let c = shot.rgb(corner);
        assert!(
            c.iter().all(|&v| v < 60),
            "{view:?}: box corner is background {c:?}"
        );
    }
}
