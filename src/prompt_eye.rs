//! A printed eye with a moving pupil, shared by both prompt renderers.

use std::{
    f32::consts::{FRAC_PI_2, TAU},
    time::{Duration, Instant},
};

use crate::harness::Mode;

pub const PERIOD: Duration = Duration::from_secs(6);
const PAPER: [u32; 5] = [0x181513, 0x4c4338, 0x958675, 0xdfd1b4, 0xf6ebcf];
const LID_INK: [u32; 5] = [0x181513, 0x603d39, 0xa26861, 0xcf9286, 0xe8b3a1];
const RADIUS: f32 = 0.715;
const SHADOW_COLOR: [u8; 3] = [84, 82, 88];
const DUST_COLOR: [u8; 3] = [193, 144, 88];
const DUST_GRAINS: usize = 36;
const FALL_ASLEEP: f32 = 1.75;
const WAKE_UP: f32 = 0.48;

pub const fn pupil_color(mode: Mode) -> u32 {
    match mode {
        Mode::Build => 0x7187d1,
        Mode::Ask => 0x44c6bf,
        Mode::Yolo => 0xe88039,
        Mode::Manager => 0xa077cf,
        Mode::Command => 0x70b982,
    }
}

#[derive(Clone, Copy, Default)]
pub struct Paint {
    pub tone: f32,
    pub opacity: f32,
    pub pigment: f32,
    pub shadow: bool,
    pub dust: f32,
    pub eyelid: f32,
}

impl Paint {
    pub fn color(self, pupil: u32) -> [u8; 3] {
        if self.shadow {
            return SHADOW_COLOR;
        }
        let step = self.tone * (PAPER.len() - 1) as f32;
        let index = (step as usize).min(PAPER.len() - 2);
        let weight = step - index as f32;
        [16, 8, 0].map(|shift| {
            let channel = |rgb: u32| ((rgb >> shift) & 0xff) as f32;
            let paper = mix(channel(PAPER[index]), channel(PAPER[index + 1]), weight);
            let lid = mix(channel(LID_INK[index]), channel(LID_INK[index + 1]), weight);
            let surface = mix(paper, lid, self.eyelid * 0.83);
            let pigment = 7. + channel(pupil) * (0.075 + 0.88 * self.tone);
            let color = mix(surface, pigment, self.pigment);
            let dust = DUST_COLOR[(16 - shift) as usize / 8];
            mix(color, f32::from(dust), self.dust).round() as u8
        })
    }
}

#[derive(Default)]
pub struct EyeMotion {
    started_at: Option<Instant>,
    last_frame_at: Option<Instant>,
    tracked_gaze: (f32, f32),
    tracking: f32,
    sleep: Option<Sleep>,
    dust_started_at: Option<Instant>,
}

struct Sleep {
    started_at: Instant,
    from: f32,
    closing: bool,
}

impl Sleep {
    fn progress(&self, now: Instant) -> f32 {
        let age = now.saturating_duration_since(self.started_at).as_secs_f32();
        if self.closing {
            (self.from + age / FALL_ASLEEP).min(1.)
        } else {
            (self.from - age / WAKE_UP).max(0.)
        }
    }
}

impl EyeMotion {
    /// The pointer delta is measured from the avatar in units of half its width.
    pub fn frame(&mut self, now: Instant, pointer: Option<(f32, f32)>, closing: bool) -> Eye {
        let started_at = *self.started_at.get_or_insert(now);
        let age = now.saturating_duration_since(started_at).as_secs_f32();
        let phase = (age / PERIOD.as_secs_f32()).fract();
        let dt = self
            .last_frame_at
            .replace(now)
            .map_or(0.016, |last| {
                now.saturating_duration_since(last).as_secs_f32()
            })
            .min(0.25);

        if self.sleep.as_ref().is_some_and(|sleep| sleep.closing) != closing {
            let from = self.sleep.as_ref().map_or(0., |sleep| sleep.progress(now));
            self.sleep = Some(Sleep {
                started_at: now,
                from,
                closing,
            });
            if closing {
                self.dust_started_at = Some(now);
            }
        }
        let sleepy = self.sleep.as_ref().map_or(0., |sleep| sleep.progress(now));

        let mut eye = Eye::new(phase);
        let target = pointer.filter(|_| !closing);
        if let Some((x, y)) = target {
            let gain = 0.30 / (0.57 + x.hypot(y));
            if self.tracking < 0.015 {
                self.tracked_gaze = eye.gaze;
            }
            let follow = 1. - (-dt * 20.).exp();
            self.tracked_gaze.0 = mix(self.tracked_gaze.0, x * gain, follow);
            self.tracked_gaze.1 = mix(self.tracked_gaze.1, y * gain, follow);
        }
        let response = if target.is_some() { 13. } else { 5.8 };
        self.tracking = mix(
            self.tracking,
            f32::from(target.is_some()),
            1. - (-dt * response).exp(),
        );
        eye.gaze = (
            mix(eye.gaze.0, self.tracked_gaze.0, self.tracking),
            mix(eye.gaze.1, self.tracked_gaze.1, self.tracking),
        );
        eye.lid = smooth(0.30, 0.93, sleepy);
        eye.gaze.0 = mix(eye.gaze.0, 0., eye.lid);
        eye.gaze.1 = mix(eye.gaze.1, 0.105, eye.lid);
        let rest = (phase * TAU).cos() * 0.012;
        eye.lift = mix(eye.lift, rest, smooth(0.16, 1., sleepy));

        if let Some(started_at) = self.dust_started_at {
            let dust_age = now.saturating_duration_since(started_at).as_secs_f32();
            if dust_age >= FALL_ASLEEP {
                self.dust_started_at = None;
            } else {
                let fade = if closing {
                    1.
                } else {
                    1. - smooth(
                        0.,
                        0.24,
                        now.saturating_duration_since(
                            self.sleep.as_ref().expect("waking transition").started_at,
                        )
                        .as_secs_f32(),
                    )
                };
                eye.dust = Dust::fall(dust_age, fade);
            }
        }
        eye
    }

    pub fn changing(&self, now: Instant) -> bool {
        self.tracking > 0.035
            || self
                .sleep
                .as_ref()
                .is_some_and(|sleep| sleep.progress(now) != f32::from(sleep.closing))
    }
}

pub struct Eye {
    gaze: (f32, f32),
    lift: f32,
    lid: f32,
    dust: Dust,
}

impl Eye {
    pub fn new(phase: f32) -> Self {
        // The gaze holds at each point, then settles into the next one.
        const LOOKS: [(f32, f32, f32); 7] = [
            (0.00, -0.18, -0.16),
            (0.15, -0.18, -0.16),
            (0.31, 0.22, -0.10),
            (0.48, 0.22, -0.10),
            (0.59, 0.07, 0.15),
            (0.73, 0.07, 0.15),
            (0.90, -0.18, -0.16),
        ];
        let mut gaze = (LOOKS[0].1, LOOKS[0].2);
        for window in LOOKS.windows(2) {
            let [(from, x0, y0), (to, x1, y1)] = [window[0], window[1]];
            if phase <= to {
                let t = smooth(from, to, phase);
                gaze = (mix(x0, x1, t), mix(y0, y1, t));
                break;
            }
        }
        Self {
            gaze,
            lift: 0.064 + (phase * TAU).cos() * 0.064,
            lid: 0.,
            dust: Dust::default(),
        }
    }

    pub fn sample(&self, x: f32, y: f32, pixel: f32) -> Paint {
        let mut paint = self.sample_eye(x, y, pixel);
        let dust = self.dust.coverage(x, y, pixel);
        if dust > 0. {
            paint.opacity = dust + paint.opacity * (1. - dust);
            paint.dust = dust / paint.opacity;
        }
        paint
    }

    fn sample_eye(&self, x: f32, y: f32, pixel: f32) -> Paint {
        let ground_y = y;
        let y = y + self.lift;
        let edge = pixel * 0.56;
        let radius = if pixel < 0.04 {
            RADIUS + 0.004 * (x * 85. + y * 70.).sin() + 0.003 * (y * 99.).cos()
        } else {
            RADIUS
        };

        let dist = x.hypot(y);
        let opacity = 1. - smooth(radius - edge, radius + edge, dist);
        if opacity <= 0. {
            return self.shadow(x, ground_y);
        }

        // A tilted screen gives the paper eye a printed shadow. At half-block
        // scale the same shadow is rendered as a continuous band.
        let shade = smooth(0.06, 0.67, y + x * 0.35 + dist * 0.39);
        let grain = (x * 136. + y * 103.).sin() * (x * 107. - y * 127.).cos();
        let paper = if pixel < 0.04 {
            let dots = ink_dots(x, y, 0.045 + shade * 0.38, pixel);
            mix(0.96 - 0.065 * shade + grain * 0.018, 0.05, dots)
        } else {
            0.99 - 0.45 * shade
        };

        let (u, v) = (x - self.gaze.0, y - self.gaze.1);
        let d = u.hypot(v);
        let print = pixel < 0.04;
        let ragged = if print {
            0.009 * (u * 92. + (v * 70.).sin()).sin() + 0.005 * (v * 113. - u * 41.).cos()
        } else {
            0.
        };
        let lid = self.lid_at(x, y, radius, pixel);
        let iris = (1. - smooth(0.350 - edge, 0.350 + edge, d + ragged)) * lid.opening;

        // Leave paper between ink marks around the outer collar. The inner
        // pupil is almost solid, with just a little grain in the pigment.
        let collar = smooth(0.204, 0.289, d + ragged) * (1. - smooth(0.322, 0.357, d));
        let flecks = if print {
            ink_dots(u + 0.019, v - 0.011, 0.18 + 0.16 * collar, pixel) * collar
        } else {
            0.
        };

        let paper_in_ink = flecks * 0.92;

        let core = 0.035 + grain * 0.018;
        let tinted_ink = core + 0.24 * smooth(0.13, 0.315, d) * (0.72 + u * 0.65);
        let ink = mix(tinted_ink, 0.91 + grain * 0.016, paper_in_ink);
        let tone = mix(paper * (1. - lid.shade), ink, iris);
        Paint {
            tone: mix(tone, 0.045, lid.seam).clamp(0., 1.),
            opacity,
            pigment: iris * (1. - paper_in_ink) * (1. - lid.seam),
            shadow: false,
            dust: 0.,
            eyelid: lid.coverage,
        }
    }

    fn lid_at(&self, x: f32, y: f32, radius: f32, pixel: f32) -> LidSample {
        if self.lid == 0. {
            return LidSample {
                opening: 1.,
                shade: 0.,
                seam: 0.,
                coverage: 0.,
            };
        }

        // Each latitude projects to an arc on the round globe. The globe's
        // coverage is independent of the latitude reached by either lid.
        let cross_section = (radius * radius - x * x).max(0.).sqrt();
        let top = cross_section * mix(-FRAC_PI_2, 0.16, self.lid.powf(0.69)).sin();
        let bottom = cross_section * mix(FRAC_PI_2, 0.16, self.lid.powf(1.75)).sin();
        let edge = pixel * 0.56;
        let top_open = smooth(top - edge, top + edge, y);
        let bottom_closed = smooth(bottom - edge, bottom + edge, y);
        let reveal = smooth(0.06, 0.30, self.lid);

        let width = if pixel < 0.04 {
            0.013 + pixel * 0.76
        } else {
            0.024 + pixel * 0.92
        };
        let taper = 1. - smooth(0.48, radius * 0.99, x.abs());
        let line = 1. - smooth(width * 0.29, width, (y - top).abs());

        // The fold is lighter than the lid's edge and hugs its upper side.
        let fold = 1. - smooth(0.012, 0.048, (y - top + 0.092).abs());
        LidSample {
            opening: top_open * (1. - bottom_closed) * (1. - smooth(0.91, 1., self.lid)),
            shade: reveal * ((1. - top_open) * 0.095 + bottom_closed * 0.043 + fold * taper * 0.14),
            seam: line * taper * reveal,
            coverage: reveal * (1. - top_open + bottom_closed).min(1.),
        }
    }

    fn shadow(&self, x: f32, y: f32) -> Paint {
        // The shadow stays on the ground. Its penumbra opens and lightens
        // as the eye rises, so the eye never reads as a stamped circle.
        let width = 0.247 + 0.72 * self.lift;
        let height = 0.044 + 0.10 * self.lift;
        let distance = (x / width).hypot((y - 0.792) / height);
        let opacity = (0.38 - self.lift * 1.15) * (1. - smooth(0.17, 1., distance));
        Paint {
            opacity,
            shadow: opacity > 0.,
            ..Paint::default()
        }
    }
}

struct LidSample {
    opening: f32,
    shade: f32,
    seam: f32,
    coverage: f32,
}

#[derive(Clone, Copy, Default)]
struct Grain {
    x: f32,
    y: f32,
    radius: f32,
    opacity: f32,
}

struct Dust {
    grains: [Grain; DUST_GRAINS],
    visible: bool,
}

impl Default for Dust {
    fn default() -> Self {
        Self {
            grains: [Grain::default(); DUST_GRAINS],
            visible: false,
        }
    }
}

impl Dust {
    fn fall(age: f32, fade: f32) -> Self {
        let grains = std::array::from_fn(|i| {
            // Stagger the specks in time and spread them across lanes. Each
            // fleck keeps its own speed and size for the whole fall.
            let lane = ((i * 17) % (DUST_GRAINS + 1)) as f32 / DUST_GRAINS as f32 - 0.50;
            let drift = ((i * 29 + 11) % 43) as f32 / 42.;
            let delay = 0.018 + i as f32 * 0.018 + drift * 0.043;
            let t = (age - delay) / (0.72 + drift * 0.22);
            if !(0. ..1.).contains(&t) {
                return Grain::default();
            }
            Grain {
                x: lane * (0.83 + 0.13 * t) + t * 0.12 + (t * 4. + i as f32).sin() * 0.027,
                y: -0.96 + drift * 0.10 + t * (0.62 + 0.31 * drift) + t * t * 0.30,
                radius: 0.0058 + 0.0108 * drift * drift,
                opacity: fade
                    * (0.48 + drift * 0.45)
                    * smooth(0.02, 0.17, t)
                    * (1. - smooth(0.64, 1., t)),
            }
        });
        Self {
            grains,
            visible: fade > 0.,
        }
    }

    fn coverage(&self, x: f32, y: f32, pixel: f32) -> f32 {
        if !self.visible {
            return 0.;
        }
        let coarse = pixel >= 0.04;
        self.grains
            .iter()
            // Half blocks can't carry a fine spray. Pick a sparse, stable
            // subset so the terminal gives the same impression of falling grit.
            .step_by(if coarse { 3 } else { 1 })
            .filter(|grain| grain.opacity > 0.)
            .fold(0_f32, |a, grain| {
                let radius = grain.radius + (pixel - 0.026).max(0.) * 0.68;
                let outer = radius + pixel * 0.41;
                let dx = x - grain.x;
                let dy = (y - grain.y) * 0.62;
                if dx.abs() >= outer || dy.abs() >= outer {
                    return a;
                }
                let dot = 1. - smooth(radius * 0.38, outer, dx.hypot(dy));
                a.max(dot * grain.opacity)
            })
    }
}

fn ink_dots(x: f32, y: f32, radius: f32, pixel: f32) -> f32 {
    let h = (x * 0.94 - y * 0.342) / 0.066;
    let v = (x * 0.342 + y * 0.94) / 0.066;
    let cell = (h.floor(), v.floor());
    let drift = (cell.0 * 13.21 + cell.1 * 7.73).sin();
    let dot = (h - cell.0 - 0.5 + drift * 0.065).hypot(v - cell.1 - 0.5 - drift * 0.043);
    let radius = radius * (1. + 0.13 * drift);
    let feather = pixel / 0.066 * 0.57;
    1. - smooth(radius - feather, radius + feather, dot)
}

fn mix(a: f32, b: f32, weight: f32) -> f32 {
    a + (b - a) * weight
}

fn smooth(left: f32, right: f32, x: f32) -> f32 {
    let t = ((x - left) / (right - left)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_exit_blends_back_to_the_idle_gaze() {
        let now = Instant::now();
        let mut motion = EyeMotion::default();
        motion.frame(now, Some((4., 1.)), false);
        let tracked = motion.frame(now + Duration::from_millis(230), Some((4., 1.)), false);
        let leaving = motion.frame(now + Duration::from_millis(280), None, false);
        let idle = Eye::new(0.28 / PERIOD.as_secs_f32());
        assert!(tracked.gaze.0 > 0.20);
        assert!(idle.gaze.0 < leaving.gaze.0 && leaving.gaze.0 < tracked.gaze.0);

        for tick in 3..=16 {
            motion.frame(now + Duration::from_millis(tick * 100), None, false);
        }
        assert!(motion.tracking < 0.01);
    }

    #[test]
    fn command_grains_fall_before_the_eyelid_settles_and_clears_on_wake() {
        let now = Instant::now();
        let mut motion = EyeMotion::default();
        let entering = motion.frame(now, None, true);
        let dust_top = motion.frame(now + Duration::from_millis(280), None, true);
        let dust_lower = motion.frame(now + Duration::from_millis(610), None, true);
        assert_eq!(entering.lid, 0.);
        assert!(dust_top.dust.grains[0].opacity > 0.);
        assert!(dust_lower.dust.grains[0].y > dust_top.dust.grains[0].y);

        let sleeping = motion.frame(now + Duration::from_secs(2), Some((1., 0.)), true);
        assert_eq!(sleeping.lid, 1.);
        assert!(!sleeping.dust.visible);
        assert_eq!(sleeping.sample(0.05, 0.05, 0.025).pigment, 0.);
        let switching = motion.frame(now + Duration::from_secs(3), None, false);
        assert_eq!(switching.lid, sleeping.lid);
        let waking = motion.frame(now + Duration::from_millis(3_200), None, false);
        assert!((0. ..1.).contains(&waking.lid) && waking.lid > 0.);
        let awake = motion.frame(now + Duration::from_millis(3_550), None, false);
        assert_eq!(awake.lid, 0.);
        for (x, y) in [(0., -0.70), (0., 0.70), (0.30, 0.62), (-0.55, -0.38)] {
            let outline = |eye: &Eye| eye.sample_eye(x, y - eye.lift, 0.025).opacity;
            assert!((outline(&awake) - outline(&waking)).abs() < 0.001);
            assert!((outline(&awake) - outline(&sleeping)).abs() < 0.001);
        }
    }
}
