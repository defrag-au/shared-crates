//! Several lists drawn as one frame, each lit on its own.
//!
//! A look lights a list with a fixed handful of lamps, so one list cannot
//! hold a building: its rooms would share eight points between them and each
//! lamp would shine through the walls. Here each room is its own list, with
//! its own lamps, shadow atlas, haze, floor and reflection, drawn into one
//! scene target and finished by one post chain. A room's light cannot reach
//! its neighbour because the neighbour's program never hears of it.
//!
//! Rooms are placed by their cameras: every room's list keeps its own
//! coordinates, and its camera stands where the frame's eye is *in them*
//! (the eye and target less the room's place). Their depths then agree, so
//! long as no room is scaled.

use macroquad::math::{vec3, Mat4 as GMat4};
use macroquad::miniquad::RenderingBackend;
use macroquad::texture::{RenderTarget, Texture2D};

use scenegraph::{DrawList, Projection, Vec3};

use super::{resident, view_proj_glam};
use super::{FrameGeometry, Lights, Look, ShadowAtlas, ShadowBake, TargetState};

/// One room of a frame ([`super::Renderer::draw_rooms_look`]).
#[derive(Clone, Copy)]
pub struct Room<'a> {
    /// Which room this is from frame to frame: its uploaded geometry and
    /// shadows are kept under it, and dropped when a frame leaves it out.
    pub id: u64,
    /// What stands still, with the room's lamps and camera.
    pub list: &'a DrawList,
    /// What moves.
    pub dynamic: Option<&'a DrawList>,
    /// How the room is lit: its ambient, fog, haze, mirror, shadows, finish.
    /// The frame's own look decides what is one per frame — the tone, bloom,
    /// grade, multisampling and whether light is worked out per pixel.
    pub look: &'a Look,
    /// The opening the room is seen through, as its corners in the room's
    /// coordinates: nothing of it is drawn outside the rectangle they cover
    /// on screen, and a room whose opening is off screen costs nothing.
    /// `None` draws it wherever it falls.
    pub portal: Option<[Vec3; 4]>,
}

/// The depths a frame can see, metres from the eye. A list's own camera sees
/// [`scenegraph::NEAR`] to [`scenegraph::FAR`], which suits standing in a
/// room; from outside a building that spends nearly all of a 16-bit depth
/// buffer on the empty air before it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clip {
    pub near: f32,
    pub far: f32,
}

/// What the renderer keeps for one room between frames.
#[derive(Default)]
pub(crate) struct RoomCache {
    /// The last fragment-lit plan, uploaded.
    pub resident: Option<resident::Resident>,
    /// The last dynamic list's fragment-lit plan, in streamed buffers.
    pub streamed: Option<resident::Streamed>,
    /// The sorted translucent draws, and whether they are this frame's yet:
    /// the frame's first pass writes them.
    pub sorted: resident::Sorted,
    pub sorted_fresh: bool,
    pub shadows: Option<ShadowAtlas>,
    pub shadow_bake: Option<ShadowBake>,
    /// The mirror's target and the frame size it was made for.
    pub reflection: Option<(RenderTarget, (u32, u32))>,
}

impl RoomCache {
    pub fn release(self, ctx: &mut dyn RenderingBackend) {
        if let Some(resident) = self.resident {
            resident.release(ctx);
        }
        if let Some(streamed) = self.streamed {
            streamed.release(ctx);
        }
        self.sorted.release(ctx);
    }
}

/// Where on the frame a room may draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Window {
    Whole,
    /// Pixels from the bottom left: x, y, width, height.
    Rect([i32; 4]),
    /// Its opening is off screen.
    Hidden,
}

impl Window {
    /// The rectangle `portal` covers of a `size` frame under `matrix`,
    /// rounded outwards. An opening reaching behind the eye has no such
    /// rectangle and draws unclipped.
    pub fn of(portal: Option<[Vec3; 4]>, matrix: &GMat4, size: (u32, u32)) -> Window {
        let Some(corners) = portal else {
            return Window::Whole;
        };
        let (w, h) = (size.0 as f32, size.1 as f32);
        let (mut lo, mut hi) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
        for corner in corners {
            let c = *matrix * vec3(corner.x, corner.y, corner.z).extend(1.0);
            if c.w <= 1e-4 {
                return Window::Whole;
            }
            let at = [(c.x / c.w + 1.0) * 0.5 * w, (c.y / c.w + 1.0) * 0.5 * h];
            for axis in 0..2 {
                lo[axis] = lo[axis].min(at[axis]);
                hi[axis] = hi[axis].max(at[axis]);
            }
        }
        let x0 = lo[0].floor().clamp(0.0, w) as i32;
        let y0 = lo[1].floor().clamp(0.0, h) as i32;
        let x1 = hi[0].ceil().clamp(0.0, w) as i32;
        let y1 = hi[1].ceil().clamp(0.0, h) as i32;
        if x1 <= x0 || y1 <= y0 {
            Window::Hidden
        } else {
            Window::Rect([x0, y0, x1 - x0, y1 - y0])
        }
    }

    /// The same part of a half-size target, rounded outwards.
    pub fn halved(self) -> Window {
        match self {
            Window::Rect([x, y, w, h]) => {
                let (x0, y0) = (x / 2, y / 2);
                Window::Rect([x0, y0, (x + w + 1) / 2 - x0, (y + h + 1) / 2 - y0])
            }
            other => other,
        }
    }
}

/// One room while its frame is drawn.
pub(crate) struct View<'a> {
    pub room: Room<'a>,
    pub cache: RoomCache,
    /// The fragment program's lights; `None` under vertex lighting.
    pub lights: Option<Lights>,
    pub geometry: FrameGeometry,
    pub matrix: GMat4,
    pub window: Window,
    pub target: TargetState,
    /// What the main pass samples as the room's reflection.
    pub seen: Option<Texture2D>,
}

/// A list's view-projection, seeing only the depths in `clip`.
pub(crate) fn view_proj(list: &DrawList, aspect: f32, clip: Option<Clip>) -> GMat4 {
    let Some(Clip { near, far }) = clip else {
        return view_proj_glam(list, aspect);
    };
    let camera = &list.camera;
    let g = |v: Vec3| vec3(v.x, v.y, v.z);
    let projection = match camera.projection {
        Projection::Perspective { fov } => GMat4::perspective_rh_gl(fov, aspect, near, far),
        Projection::Ortho { span } => {
            let wide = span * aspect;
            GMat4::orthographic_rh_gl(-wide, wide, -span, span, near, far)
        }
    };
    projection * GMat4::look_at_rh(g(camera.eye), g(camera.at), g(camera.up))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Straight on, an opening is its own rectangle; off to the side it is
    /// hidden; and one reaching behind the eye is not guessed at.
    #[test]
    fn a_portal_is_the_rectangle_it_covers() {
        let m = GMat4::perspective_rh_gl(std::f32::consts::FRAC_PI_2, 1.0, 1.0, 100.0)
            * GMat4::look_at_rh(
                vec3(0.0, -10.0, 0.0),
                vec3(0.0, 0.0, 0.0),
                vec3(0.0, 0.0, 1.0),
            );
        let opening = |x0: f32, x1: f32, y: f32| {
            Some([
                Vec3::new(x0, y, -5.0),
                Vec3::new(x1, y, -5.0),
                Vec3::new(x1, y, 5.0),
                Vec3::new(x0, y, 5.0),
            ])
        };
        // At 10 m a right-angled view is 20 m across: 5 m is a quarter of it.
        let Window::Rect([x, y, w, h]) = Window::of(opening(0.0, 5.0, 0.0), &m, (400, 400)) else {
            panic!("the opening is in view");
        };
        assert!(
            (199..=200).contains(&x) && (100..=102).contains(&w),
            "{x} {w}"
        );
        assert!(
            (99..=100).contains(&y) && (200..=202).contains(&h),
            "{y} {h}"
        );
        assert_eq!(
            Window::of(opening(30.0, 35.0, 0.0), &m, (400, 400)),
            Window::Hidden
        );
        assert_eq!(
            Window::of(opening(0.0, 5.0, -20.0), &m, (400, 400)),
            Window::Whole
        );
        assert_eq!(Window::of(None, &m, (400, 400)), Window::Whole);
    }

    #[test]
    fn a_halved_window_covers_the_whole_one() {
        assert_eq!(
            Window::Rect([3, 5, 4, 5]).halved(),
            Window::Rect([1, 2, 3, 3])
        );
    }

    /// Over the list's own depths, [`view_proj`] is the list's own matrix —
    /// the one picking uses — for both projections.
    #[test]
    fn a_clipped_view_is_the_lists_own() {
        for projection in [
            Projection::Perspective { fov: 0.7 },
            Projection::Ortho { span: 4.0 },
        ] {
            let (geometry, materials) = (scenegraph::Geometry::new(), scenegraph::Materials::new());
            let mut scene = scenegraph::Scene::new();
            scene
                .insert(scenegraph::Node::camera("eye", Vec3::ZERO, Vec3::ONE))
                .expect("the scene's first node");
            let mut list = scene
                .draw_list_with(&geometry, &materials, &mut scenegraph::Fonts::new())
                .expect("a scene with a camera draws");
            list.camera.eye = Vec3::new(3.0, -9.0, 4.0);
            list.camera.at = Vec3::new(0.5, 0.0, 1.0);
            list.camera.up = Vec3::new(0.0, 0.0, 1.0);
            list.camera.projection = projection;
            let whole = Clip {
                near: scenegraph::NEAR,
                far: scenegraph::FAR,
            };
            let (a, b) = (
                view_proj(&list, 1.6, None).to_cols_array(),
                view_proj(&list, 1.6, Some(whole)).to_cols_array(),
            );
            for (a, b) in a.iter().zip(b) {
                assert!((a - b).abs() < 1e-4, "{projection:?}: {a} is not {b}");
            }
        }
    }
}
