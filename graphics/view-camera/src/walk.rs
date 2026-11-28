//! A first-person camera on foot, z up.
//!
//! ## The model
//!
//! The walker stands at an **eye** (its height is held: walking does not
//! climb), faces a **heading** (radians clockwise from +y seen from above, so
//! 0 looks north — `ground`'s sense) and looks up or down by a **pitch**
//! (radians above the horizon). It walks inside a rectangle of floor and
//! around round **obstacles** (a vat's cradle, a console's foot), sliding
//! along whatever it walks into rather than stopping dead.
//!
//! ## Moving it
//!
//! [`Walker::drive`] takes held keys ([`Drive`]: `ahead` walks, `right`
//! steps sideways, `turn` turns, `tilt` pitches), eased in and out like every
//! camera here. [`Walker::look`] turns and pitches by a pointer's motion,
//! immediately. [`Walker::update`] moves it by a frame.

use crate::motion::{ease, Drive, EASE};
use glam::{Vec2, Vec3};
use std::f32::consts::{FRAC_PI_2, TAU};

/// Where the walker is and which way it looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub eye: Vec3,
    /// Radians clockwise from +y, seen from above.
    pub heading: f32,
    /// Radians above the horizon.
    pub pitch: f32,
}

impl Pose {
    /// The pose at `eye` looking toward `target`.
    pub fn looking_at(eye: Vec3, target: Vec3) -> Self {
        let d = target - eye;
        let flat = Vec2::new(d.x, d.y).length();
        Self {
            eye,
            heading: d.x.atan2(d.y).rem_euclid(TAU),
            pitch: d.z.atan2(flat.max(1e-6)),
        }
    }

    /// Unit vector the walker looks along.
    pub fn forward(&self) -> Vec3 {
        let (sh, ch) = self.heading.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        Vec3::new(sh * cp, ch * cp, sp)
    }

    /// Unit vector ahead along the floor.
    pub fn ahead(&self) -> Vec2 {
        let (sh, ch) = self.heading.sin_cos();
        Vec2::new(sh, ch)
    }

    /// Unit vector to the walker's right along the floor.
    pub fn right(&self) -> Vec2 {
        let a = self.ahead();
        Vec2::new(a.y, -a.x)
    }

    /// A point one metre ahead: a look-at camera's target.
    pub fn target(&self) -> Vec3 {
        self.eye + self.forward()
    }
}

/// A round thing on the floor the walker goes around.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Obstacle {
    pub at: Vec2,
    pub radius: f32,
}

/// Where the walker may stand: a rectangle of floor less the obstacles.
#[derive(Clone, Debug, PartialEq)]
pub struct Floor {
    pub min: Vec2,
    pub max: Vec2,
    pub obstacles: Vec<Obstacle>,
}

impl Floor {
    /// Anywhere, with nothing in the way.
    pub fn open() -> Self {
        Self {
            min: Vec2::splat(f32::NEG_INFINITY),
            max: Vec2::splat(f32::INFINITY),
            obstacles: Vec::new(),
        }
    }

    /// The nearest place to `p` a body of `radius` fits: inside the
    /// rectangle and out of every obstacle. Pushing out of one obstacle can
    /// push into another, so it settles over a few rounds.
    pub fn settle(&self, p: Vec2, radius: f32) -> Vec2 {
        let mut p = p;
        for _ in 0..4 {
            for o in &self.obstacles {
                let reach = o.radius + radius;
                let off = p - o.at;
                let d = off.length();
                if d < reach {
                    // Dead centre has no way out; pick one.
                    let out = if d > 1e-6 { off / d } else { Vec2::Y };
                    p = o.at + out * reach;
                }
            }
            p = p.clamp(self.min + radius, self.max - radius);
        }
        p
    }
}

/// How the walker moves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config {
    /// Walking speed, metres a second.
    pub speed: f32,
    /// Turning speed under a held key, radians a second.
    pub turn_speed: f32,
    /// The body's radius: how close it comes to a wall or an obstacle.
    pub radius: f32,
    /// How far the pitch may go either way of the horizon, radians.
    pub max_pitch: f32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            speed: 1.6,
            turn_speed: 1.4,
            radius: 0.30,
            max_pitch: 80f32.to_radians(),
        }
    }
}

/// The walker, and whatever is moving it.
#[derive(Clone, Debug)]
pub struct Walker {
    pose: Pose,
    config: Config,
    floor: Floor,
    drive: Drive,
    speed: Drive,
}

impl Walker {
    /// A walker at `pose`, moved onto free floor if it starts inside
    /// something.
    pub fn new(pose: Pose, config: Config, floor: Floor) -> Self {
        let mut walker = Self {
            pose,
            config,
            floor,
            drive: Drive::default(),
            speed: Drive::default(),
        };
        walker.pose.pitch = walker.limited_pitch(walker.pose.pitch);
        walker.place_eye(Vec2::new(pose.eye.x, pose.eye.y));
        walker
    }

    pub fn pose(&self) -> Pose {
        self.pose
    }

    pub fn floor(&self) -> &Floor {
        &self.floor
    }

    /// Jump to `pose`, nothing under way.
    pub fn set_pose(&mut self, pose: Pose) {
        self.pose = pose;
        self.pose.pitch = self.limited_pitch(pose.pitch);
        self.place_eye(Vec2::new(pose.eye.x, pose.eye.y));
        self.drive = Drive::default();
        self.speed = Drive::default();
    }

    /// Whether anything is moving the walker.
    pub fn moving(&self) -> bool {
        !self.speed.is_still() || !self.drive.is_still()
    }

    /// The keys held this frame.
    pub fn drive(&mut self, drive: Drive) {
        self.drive = drive;
    }

    /// Turn right by `turn` and look up by `tilt`, radians, at once: a
    /// pointer's motion.
    pub fn look(&mut self, turn: f32, tilt: f32) {
        self.pose.heading = (self.pose.heading + turn).rem_euclid(TAU);
        self.pose.pitch = self.limited_pitch(self.pose.pitch + tilt);
    }

    /// Move everything under way by `dt` seconds.
    pub fn update(&mut self, dt: f32) {
        let dt = dt.clamp(0.0, 0.1);
        self.speed = self.speed.toward(self.drive, ease(dt, EASE));
        let s = self.speed;
        if s.turn != 0.0 || s.tilt != 0.0 {
            let rate = self.config.turn_speed * dt;
            self.look(s.turn * rate, s.tilt * rate);
        }
        let step = (self.pose.ahead() * s.ahead + self.pose.right() * s.right)
            .clamp_length_max(1.0)
            * self.config.speed
            * dt;
        if step != Vec2::ZERO {
            let at = Vec2::new(self.pose.eye.x, self.pose.eye.y);
            self.place_eye(at + step);
        }
    }

    fn place_eye(&mut self, want: Vec2) {
        let at = self.floor.settle(want, self.config.radius);
        self.pose.eye.x = at.x;
        self.pose.eye.y = at.y;
    }

    fn limited_pitch(&self, pitch: f32) -> f32 {
        let max = self.config.max_pitch.min(FRAC_PI_2 - 1e-3);
        pitch.clamp(-max, max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walk(walker: &mut Walker, drive: Drive, seconds: f32) {
        walker.drive(drive);
        let frames = (seconds * 60.0) as usize;
        for _ in 0..frames {
            walker.update(1.0 / 60.0);
        }
        walker.drive(Drive::default());
    }

    fn ahead(by: f32) -> Drive {
        Drive {
            ahead: by,
            ..Drive::default()
        }
    }

    #[test]
    fn a_pose_looks_where_it_was_aimed() {
        let eye = Vec3::new(1.0, 2.0, 1.6);
        let target = Vec3::new(4.0, 6.0, 1.6);
        let pose = Pose::looking_at(eye, target);
        let along = (target - eye).normalize();
        assert!(pose.forward().distance(along) < 1e-5, "{pose:?}");
        assert!(pose.pitch.abs() < 1e-6);
        // Right is clockwise of ahead, seen from above.
        let r = pose.right();
        let a = pose.ahead();
        assert!((a.x * r.y - a.y * r.x) < 0.0, "a={a} r={r}");
    }

    #[test]
    fn walking_ahead_goes_the_way_it_faces_at_its_height() {
        let pose = Pose::looking_at(Vec3::new(0.0, 0.0, 1.5), Vec3::new(1.0, 0.0, 1.5));
        let mut walker = Walker::new(pose, Config::default(), Floor::open());
        walk(&mut walker, ahead(1.0), 2.0);
        let eye = walker.pose().eye;
        assert!(eye.x > 2.0, "walked {eye}");
        assert!(eye.y.abs() < 1e-4 && (eye.z - 1.5).abs() < 1e-6, "{eye}");
    }

    #[test]
    fn it_stays_on_the_floor_and_out_of_obstacles() {
        let floor = Floor {
            min: Vec2::new(-5.0, -5.0),
            max: Vec2::new(5.0, 5.0),
            obstacles: vec![Obstacle {
                at: Vec2::new(0.0, 3.0),
                radius: 1.0,
            }],
        };
        let config = Config::default();
        // Straight at the obstacle, from the south.
        let pose = Pose::looking_at(Vec3::new(0.0, 0.0, 1.6), Vec3::new(0.0, 1.0, 1.6));
        let mut walker = Walker::new(pose, config, floor.clone());
        walk(&mut walker, ahead(1.0), 5.0);
        let at = walker.pose().eye.truncate();
        assert!(
            at.distance(Vec2::new(0.0, 3.0)) >= 1.0 + config.radius - 1e-4,
            "inside the obstacle at {at}"
        );
        // Then off the east edge of the floor.
        walker.look(FRAC_PI_2, 0.0);
        walk(&mut walker, ahead(1.0), 10.0);
        let at = walker.pose().eye.truncate();
        assert!(at.x <= 5.0 - config.radius + 1e-4, "off the floor at {at}");
    }

    #[test]
    fn a_glancing_walk_slides_round_an_obstacle() {
        let floor = Floor {
            min: Vec2::splat(-20.0),
            max: Vec2::splat(20.0),
            obstacles: vec![Obstacle {
                at: Vec2::new(0.3, 3.0),
                radius: 1.0,
            }],
        };
        let pose = Pose::looking_at(Vec3::new(0.0, 0.0, 1.6), Vec3::new(0.0, 1.0, 1.6));
        let mut walker = Walker::new(pose, Config::default(), floor);
        walk(&mut walker, ahead(1.0), 8.0);
        assert!(walker.pose().eye.y > 5.0, "stuck at {}", walker.pose().eye);
    }

    #[test]
    fn a_walker_starting_inside_something_is_put_outside_it() {
        let floor = Floor {
            min: Vec2::splat(-5.0),
            max: Vec2::splat(5.0),
            obstacles: vec![Obstacle {
                at: Vec2::ZERO,
                radius: 1.0,
            }],
        };
        let pose = Pose::looking_at(Vec3::new(0.2, 0.0, 1.6), Vec3::new(1.0, 0.0, 1.6));
        let walker = Walker::new(pose, Config::default(), floor);
        assert!(walker.pose().eye.truncate().length() >= 1.3 - 1e-4);
    }

    #[test]
    fn the_pitch_stops_short_of_straight_up_and_down() {
        let pose = Pose::looking_at(Vec3::ZERO, Vec3::Y);
        let mut walker = Walker::new(pose, Config::default(), Floor::open());
        walker.look(0.0, 10.0);
        assert!(walker.pose().pitch <= Config::default().max_pitch + 1e-6);
        walker.look(0.0, -20.0);
        assert!(walker.pose().pitch >= -Config::default().max_pitch - 1e-6);
    }

    #[test]
    fn a_released_key_comes_to_rest() {
        let pose = Pose::looking_at(Vec3::ZERO, Vec3::Y);
        let mut walker = Walker::new(pose, Config::default(), Floor::open());
        walk(&mut walker, ahead(1.0), 1.0);
        for _ in 0..120 {
            walker.update(1.0 / 60.0);
        }
        assert!(!walker.moving());
    }
}
