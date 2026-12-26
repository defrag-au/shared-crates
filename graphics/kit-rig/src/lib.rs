//! A rigid rig for a `kit-parts` model, as data.
//!
//! A model made of hard pieces poses by moving each piece whole: nothing
//! bends. A [`Skeleton`] says how: named bones, each turning or sliding on
//! the one above it, worked by named channels with stops. A [`Pose`] is
//! every channel's value, all zero as the model is built, and
//! [`Skeleton::moves`] turns one into a rigid move for each bone, for a
//! live renderer's placements or Blender's objects alike.
//!
//! Beyond joints: a strut stays pinned between two bones (a ram), a mirror
//! gives a left side its right, a chain of three hinges reaches for where
//! its foot should be ([`Skeleton::reach`]), and a [`Gait`] walks chains on
//! planted feet. [`Skeleton::faults`] is what a pose may not do: pass a
//! stop, sink a sole, or put a guarded point inside what it is kept out of.
//!
//! A rig is written in a small text language ([`script`]) and checked as it
//! is read. The model supplies its own geometry by name ([`Anchors`]), so a
//! rig file holds no coordinates it could get wrong.

pub mod moves;
pub mod script;
pub mod skeleton;
pub mod solid;

pub use script::{Anchors, Partial, Rig, ScriptError, Words};
pub use skeleton::{
    Bend, Bone, Carry, Chain, Channel, Drive, Fault, Gait, Guard, Joint, Pose, Skeleton, Sole,
    Step, Sway, Wave,
};
pub use solid::{Body, BodyError, Remedy, Search};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moves::rigid;

    /// A two-legged thing: a body on two three-hinged legs, an arm a side.
    const BIPED: &str = "
        bone   body
          slide  x along x
          slide  z along z stop -0.5..0.5
        bone   head on body
          turn   look about 0,0,1.6 axis z stop -1..1
        bone   arm.left on body
          turn   swing.left about 0,0.3,1.4 axis -y stop -2..2
        bone   thigh.left on body
          turn   hip.left about 0,0.2,1.0 axis -y stop -1.5..1.5
        bone   shin.left on thigh.left
          turn   knee.left about -0.1,0.2,0.55 axis -y stop -2..2
        bone   foot.left on shin.left
          turn   ankle.left about 0,0.2,0.1 axis -y stop -2..2
        bone   toe.left on foot.left
          turn   toes.left about 0.2,0.2,0.05 axis -y stop -0.2..1
        strut  ram.left pin thigh.left 0,0.2,0.9 aim shin.left 0.05,0.2,0.4
        sole   foot.left -0.1,0.2,0
        sole   toe.left 0.3,0.2,0
        guard  hand.left arm.left 0,0.3,0.9 margin 0.05 out of head centre 0,0,1.6 radii 0.2,0.2,0.2,0.2
        chain  leg.left hip.left knee.left ankle.left toes toes.left 0.2,0.2,0.05
        sink   0.01
        mirror .left .right

        gait   walk stride 0.8 period 1 duty 0.6 lift 0.15 rolloff 0.4 0.3 crouch 0.05 bob 0.02 forward x up z
          step   leg.left 0
          step   leg.right 0.5
          sway   swing.left 0.3 lead 0.5
          sway   swing.right 0.3

        pose   wave   swing.left 1.5 look 0.4
        pose   both   swing 0.5
        pose   mixed  both wave.left
    ";

    fn biped() -> Rig {
        Rig::parse(BIPED, &Anchors::default()).expect("the rig reads")
    }

    /// A box from one corner to the other, as a mesh.
    fn block(name: &str, low: [f32; 3], high: [f32; 3]) -> (String, Vec<[f32; 3]>, Vec<[u32; 3]>) {
        let corners = (0..8)
            .map(|k| {
                [0, 1, 2].map(|axis| {
                    if k >> axis & 1 == 0 {
                        low[axis]
                    } else {
                        high[axis]
                    }
                })
            })
            .collect();
        let faces = [
            [0, 2, 1],
            [1, 2, 3],
            [4, 5, 6],
            [5, 7, 6],
            [0, 1, 4],
            [1, 5, 4],
            [2, 6, 3],
            [3, 6, 7],
            [0, 4, 2],
            [2, 4, 6],
            [1, 3, 5],
            [3, 7, 5],
        ];
        (name.to_string(), corners, faces.to_vec())
    }

    /// An arm swung into the chest plate passes through it; one hanging
    /// beside it does not; and a thigh whose top is built inside the body
    /// is spared however it turns.
    #[test]
    fn a_bone_through_another_is_a_fault() {
        let rig = biped();
        let sk = &rig.skeleton;
        let body = Body::new(
            sk,
            [
                block("body", [-0.15, -0.2, 0.95], [0.15, 0.2, 1.5]),
                // A plate out in front of the left shoulder.
                block("body", [0.2, 0.2, 1.3], [0.4, 0.4, 1.5]),
                block("arm.left", [-0.05, 0.32, 0.9], [0.05, 0.42, 1.4]),
                block("thigh.left", [-0.06, 0.1, 0.55], [0.06, 0.3, 1.05]),
            ],
        )
        .expect("the body is made");
        assert_eq!(body.spared(), 1, "the thigh's top is in the body as built");
        assert_eq!(body.through(sk, &sk.moves(&sk.rest())), Vec::new());

        let posed = |name: &str, value: f32| {
            let mut pose = sk.rest();
            pose.0[sk.channel(name).unwrap()] = value;
            body.through(sk, &sk.moves(&pose))
        };
        assert_eq!(
            posed("swing.left", std::f32::consts::FRAC_PI_2),
            vec![Fault::Through {
                a: "body".to_string(),
                b: "arm.left".to_string(),
            }]
        );
        // Back, away from the plate.
        assert_eq!(posed("swing.left", -1.0), Vec::new());
        assert_eq!(posed("hip.left", 0.8), Vec::new());

        assert_eq!(
            Body::new(sk, [block("tail", [0.0; 3], [1.0; 3])]).err(),
            Some(BodyError::NoBone("tail".to_string()))
        );
    }

    /// An arm swung into the chest plate is told the nearest swing that
    /// clears it, and that swing does; a channel that is held is not
    /// offered, nor one that moves both bones.
    #[test]
    fn a_clash_is_told_what_would_clear_it() {
        let rig = biped();
        let sk = &rig.skeleton;
        let body = Body::new(
            sk,
            [
                block("body", [-0.15, -0.2, 0.95], [0.15, 0.2, 1.5]),
                block("body", [0.2, 0.2, 1.3], [0.4, 0.4, 1.5]),
                block("arm.left", [-0.05, 0.32, 0.9], [0.05, 0.42, 1.4]),
            ],
        )
        .expect("the body is made");
        let swing = sk.channel("swing.left").unwrap();
        let pair = (sk.bone("body").unwrap(), sk.bone("arm.left").unwrap());
        let mut pose = sk.rest();
        pose.0[swing] = 1.2;
        assert_eq!(body.through(sk, &sk.moves(&pose)).len(), 1);

        let none = std::collections::BTreeSet::new();
        let remedy = body
            .remedy(sk, &pose, pair, &none, Search::FINE)
            .expect("one channel parts them");
        assert_eq!((remedy.channel, remedy.from), (swing, 1.2));
        // The nearer way out is back down, not on up past the plate.
        assert!(remedy.to < 1.2 && remedy.to > 0.0, "{remedy:?}");
        let hundredths = remedy.to * 100.0;
        assert!((hundredths - hundredths.round()).abs() < 1e-3, "{remedy:?}");
        let mut cleared = pose.clone();
        cleared.0[swing] = remedy.to;
        assert_eq!(body.through(sk, &sk.moves(&cleared)), Vec::new());
        // It is the nearest: a twentieth of a radian short still clashes.
        cleared.0[swing] = remedy.to + 0.05;
        assert_eq!(body.through(sk, &sk.moves(&cleared)).len(), 1);

        let held = std::collections::BTreeSet::from([swing]);
        assert_eq!(body.remedy(sk, &pose, pair, &held, Search::FINE), None);
    }

    /// Both arms swung into a plate each: no one swing clears both, and the
    /// two moved together do.
    #[test]
    fn both_sides_of_a_clash_are_cleared_together() {
        let rig = biped();
        let sk = &rig.skeleton;
        let body = Body::new(
            sk,
            [
                block("body", [0.2, 0.2, 1.3], [0.4, 0.4, 1.5]),
                block("body", [0.2, -0.4, 1.3], [0.4, -0.2, 1.5]),
                block("arm.left", [-0.05, 0.32, 0.9], [0.05, 0.42, 1.4]),
                block("arm.right", [-0.05, -0.42, 0.9], [0.05, -0.32, 1.4]),
            ],
        )
        .expect("the body is made");
        let (left, right) = (
            sk.channel("swing.left").unwrap(),
            sk.channel("swing.right").unwrap(),
        );
        let mut pose = sk.rest();
        (pose.0[left], pose.0[right]) = (1.2, 1.2);
        assert_eq!(body.through(sk, &sk.moves(&pose)).len(), 2);

        let none = std::collections::BTreeSet::new();
        let alone = std::collections::BTreeMap::new();
        assert_eq!(
            body.remedy_all(sk, &pose, &none, &alone, Search::FINE),
            None
        );
        let twins = std::collections::BTreeMap::from([(left, right), (right, left)]);
        let remedy = body
            .remedy_all(sk, &pose, &none, &twins, Search::FINE)
            .expect("the two swings together part them");
        assert_eq!(
            remedy.twin,
            Some(if remedy.channel == left { right } else { left })
        );
        (pose.0[left], pose.0[right]) = (remedy.to, remedy.to);
        assert_eq!(body.through(sk, &sk.moves(&pose)), Vec::new());
    }

    /// What a `touch` line names may pass through each other, on both
    /// sides, and nothing else may.
    #[test]
    fn what_may_touch_is_written_down() {
        let touching = |line: &str| {
            let src = BIPED.replace("mirror .left", &format!("{line}\nmirror .left"));
            Rig::parse(&src, &Anchors::default())
        };
        let rig = touching("touch arm.left body").expect("the rig reads");
        let sk = &rig.skeleton;
        let pair = |a: &str, b: &str| (sk.bone(a).unwrap(), sk.bone(b).unwrap());
        assert_eq!(
            sk.touches,
            vec![pair("body", "arm.left"), pair("body", "arm.right")]
        );
        let body = Body::new(
            sk,
            [
                block("body", [-0.15, -0.2, 0.95], [0.15, 0.2, 1.5]),
                block("body", [0.2, 0.2, 1.3], [0.4, 0.4, 1.5]),
                block("arm.left", [-0.05, 0.32, 0.9], [0.05, 0.42, 1.4]),
                // In the arm's way once it is swung back.
                block("head", [-0.5, 0.3, 1.0], [-0.3, 0.45, 1.2]),
            ],
        )
        .expect("the body is made");
        let posed = |name: &str, value: f32| {
            let mut pose = sk.rest();
            pose.0[sk.channel(name).unwrap()] = value;
            body.through(sk, &sk.moves(&pose))
        };
        // Into the plate on the body: allowed.
        assert_eq!(posed("swing.left", std::f32::consts::FRAC_PI_2), Vec::new());
        // Into the head's block: not.
        assert_eq!(
            posed("swing.left", -1.0),
            vec![Fault::Through {
                a: "head".to_string(),
                b: "arm.left".to_string(),
            }]
        );

        for (line, why) in [
            ("touch body body", "a bone cannot touch itself"),
            ("touch body tail", "tail"),
            (
                "touch body arm.left\ntouch arm.left body",
                "already allowed",
            ),
        ] {
            let error = touching(line).expect_err(line);
            assert!(error.message.contains(why), "{line}: {}", error.message);
        }
    }

    #[test]
    fn a_rig_reads_and_mirrors() {
        let rig = biped();
        let sk = &rig.skeleton;
        assert!(sk.bone("shin.right").is_some());
        assert!(sk.channel("knee.right").is_some());
        assert_eq!(sk.chains.len(), 2);
        assert_eq!(sk.soles.len(), 4);
        assert_eq!(sk.guards.len(), 2);
        // Built: nothing moves.
        for m in sk.moves(&sk.rest()) {
            assert!(rigid(&m));
            assert!(m
                .apply([0.3, -0.7, 1.9])
                .iter()
                .zip([0.3, -0.7, 1.9])
                .all(|(a, b)| (a - b).abs() < 1e-5));
        }
        assert_eq!(sk.faults(&sk.rest()), Vec::new());
    }

    /// The same value poses both sides alike: the right is the left in a
    /// mirror.
    #[test]
    fn the_right_mirrors_the_left() {
        let rig = biped();
        let sk = &rig.skeleton;
        let mut pose = sk.rest();
        for name in ["swing", "hip", "knee", "ankle", "toes"] {
            for side in [".left", ".right"] {
                pose.0[sk.channel(&format!("{name}{side}")).unwrap()] = 0.37;
            }
        }
        let moves = sk.moves(&pose);
        for (k, bone) in sk.bones.iter().enumerate() {
            let Some(stem) = bone.name.strip_suffix(".left") else {
                continue;
            };
            let twin = sk.bone(&format!("{stem}.right")).unwrap();
            let p = [0.3, 0.4, 0.5];
            let (a, b) = (moves[k].apply(p), moves[twin].apply([p[0], -p[1], p[2]]));
            assert!(
                (a[0] - b[0]).abs() < 1e-5
                    && (a[1] + b[1]).abs() < 1e-5
                    && (a[2] - b[2]).abs() < 1e-5,
                "{} and its twin part: {a:?} {b:?}",
                bone.name
            );
            assert!(rigid(&moves[k]) && rigid(&moves[twin]));
        }
    }

    #[test]
    fn a_strut_stays_pinned() {
        let rig = biped();
        let sk = &rig.skeleton;
        let mut pose = sk.rest();
        pose.0[sk.channel("hip.left").unwrap()] = 0.5;
        pose.0[sk.channel("knee.left").unwrap()] = -0.8;
        let moves = sk.moves(&pose);
        let (ram, thigh, shin) = (
            sk.bone("ram.left").unwrap(),
            sk.bone("thigh.left").unwrap(),
            sk.bone("shin.left").unwrap(),
        );
        let (pin, aim) = ([0.0, 0.2, 0.9], [0.05, 0.2, 0.4]);
        let near = |a: [f32; 3], b: [f32; 3]| moves::length(moves::sub(a, b)) < 1e-4;
        assert!(near(moves[ram].apply(pin), moves[thigh].apply(pin)));
        // Its far end lies on the line to where it aims.
        let (from, to) = (moves[ram].apply(pin), moves[shin].apply(aim));
        let along = moves::unit(moves::sub(moves[ram].apply(aim), from));
        assert!(moves::length(moves::cross(along, moves::sub(to, from))) < 1e-4);
    }

    #[test]
    fn a_leg_reaches_where_it_is_asked() {
        let rig = biped();
        let sk = &rig.skeleton;
        for chain in 0..2 {
            let mut pose = sk.rest();
            sk.plant(&mut pose, chain, [0.12, 0.2], 0.3, 0.0).unwrap();
            let c = &sk.chains[chain];
            let foot = sk
                .bone(if chain == 0 {
                    "foot.left"
                } else {
                    "foot.right"
                })
                .unwrap();
            let at = sk.moves(&pose)[foot].apply(c.pivots[2]);
            let want = moves::add(c.pivots[2], [0.12, 0.0, 0.2]);
            assert!(
                moves::length(moves::sub(at, want)) < 1e-4,
                "{at:?} {want:?}"
            );
        }
        assert!(matches!(
            sk.reach(0, [0.0, -1.0], 0.0),
            Err(Fault::OutOfReach { .. })
        ));
    }

    /// A foot on the ground stays where it landed, and no sole sinks.
    #[test]
    fn it_walks_on_planted_feet() {
        let rig = biped();
        let sk = &rig.skeleton;
        let gait = &rig.gaits["walk"];
        let foot = sk.bone("foot.left").unwrap();
        let ankle = sk.chains[0].pivots[2];
        let mut planted: Option<[f32; 3]> = None;
        for k in 0..400 {
            let cycles = k as f32 / 100.0;
            let pose = gait.after(sk, cycles).expect("in reach");
            assert_eq!(sk.faults(&pose), Vec::new(), "at {cycles}");
            // Flat on the ground for the first part of its time down.
            let phase = cycles.rem_euclid(1.0);
            if phase < gait.duty * (1.0 - gait.roll_off[1]) - 0.02 {
                let at = sk.moves(&pose)[foot].apply(ankle);
                if let Some(was) = planted {
                    assert!(
                        moves::length(moves::sub(at, was)) < 2e-3,
                        "slid at {cycles}"
                    );
                } else {
                    planted = Some(at);
                }
            } else {
                planted = None;
            }
        }
    }

    #[test]
    fn it_starts_to_walk_without_sliding() {
        let rig = biped();
        let sk = &rig.skeleton;
        let gait = &rig.gaits["walk"];
        let ready = gait.ready(sk, 1.0).unwrap();
        let poised = gait.after(sk, gait.poised()).unwrap();
        for (k, (a, b)) in ready.0.iter().zip(&poised.0).enumerate() {
            if k != gait.forward {
                assert!((a - b).abs() < 1e-4, "{} differs", sk.channels[k].name);
            }
        }
        let standing = gait.ready(sk, 0.0).unwrap();
        assert!(standing.0.iter().all(|v| v.abs() < 1e-4), "{standing:?}");
        // A chain built bent the other way from what it says is refused.
        let wrong = BIPED.replace("toes toes.left 0.2,0.2,0.05", "bend ahead");
        let e = Rig::parse(&wrong, &Anchors::default()).unwrap_err();
        assert!(e.message.contains("bent the other way"), "{e}");
    }

    #[test]
    fn poses_layer_and_take_sides() {
        let rig = biped();
        let sk = &rig.skeleton;
        let mixed = rig.pose(&rig.poses["mixed"]);
        assert_eq!(mixed.0[sk.channel("swing.left").unwrap()], 1.5);
        assert_eq!(mixed.0[sk.channel("swing.right").unwrap()], 0.5);
        // `wave.left` leaves the unsided `look` behind.
        assert_eq!(mixed.0[sk.channel("look").unwrap()], 0.0);
    }

    #[test]
    fn faults_are_found() {
        let rig = biped();
        let sk = &rig.skeleton;
        let mut pose = sk.rest();
        pose.0[sk.channel("z").unwrap()] = -0.3;
        assert!(sk
            .faults(&pose)
            .iter()
            .any(|f| matches!(f, Fault::Sunk { .. })));
        let mut pose = sk.rest();
        pose.0[sk.channel("look").unwrap()] = 1.4;
        assert!(sk
            .faults(&pose)
            .iter()
            .any(|f| matches!(f, Fault::Beyond { .. })));
        // An arm swung up puts its hand in the head.
        let mut pose = sk.rest();
        pose.0[sk.channel("swing.left").unwrap()] = 2.0;
        let inside = (0..40).any(|k| {
            pose.0[sk.channel("swing.left").unwrap()] = k as f32 * 0.05;
            sk.faults(&pose)
                .iter()
                .any(|f| matches!(f, Fault::Inside { .. }))
        });
        assert!(!inside, "the hand swings beside the head, not through it");
    }

    /// What is wrong with a script is found as it is read, with its line.
    #[test]
    fn mistakes_are_caught_as_it_reads() {
        let line = |src: &str| Rig::parse(src, &Anchors::default()).unwrap_err();
        let e = line("bone a\n  turn t about 0,0,0 axis z stop 1..-1");
        assert_eq!(e.line, 2);
        assert!(e.message.contains("backwards"), "{e}");
        let e = line("bone a\nbone b on c");
        assert!(e.message.contains("no bone `c`"), "{e}");
        let e = line("turn t about 0,0,0 axis z");
        assert!(e.message.contains("under a `bone`"), "{e}");
        let e = line("bone a\n  turn t about hip axis z");
        assert!(e.message.contains("no point `hip`"), "{e}");
        let with_pose = format!("{BIPED}\npose bad swing.lefft 0.2");
        let e = line(&with_pose);
        assert!(e.message.contains("did you mean `swing.left`"), "{e}");
        let past = format!("{BIPED}\npose bad look 3");
        assert!(line(&past).message.contains("past its stops"));
        let nobody = format!("{BIPED}\npose bad nobody");
        assert!(line(&nobody).message.contains("no pose `nobody`"));
    }
}
