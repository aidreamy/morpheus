//! A printed eye with a moving pupil, shared by both prompt renderers.

use std::{f32::consts::TAU, time::Duration};

use crate::harness::Mode;

pub const PERIOD: Duration = Duration::from_secs(6);
const PAPER: [u32; 5] = [0x181513, 0x4c4338, 0x958675, 0xdfd1b4, 0xf6ebcf];
const RADIUS: f32 = 0.715;
const SHADOW_COLOR: [u8; 3] = [84, 82, 88];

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
            let pigment = 7. + channel(pupil) * (0.075 + 0.88 * self.tone);
            mix(paper, pigment, self.pigment).round() as u8
        })
    }
}

pub struct Eye {
    gaze: (f32, f32),
    lift: f32,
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
        }
    }

    pub fn sample(&self, x: f32, y: f32, pixel: f32) -> Paint {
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
        let iris = 1. - smooth(0.350 - edge, 0.350 + edge, d + ragged);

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
        let tone = mix(paper, ink, iris);
        Paint {
            tone: tone.clamp(0., 1.),
            opacity,
            pigment: iris * (1. - paper_in_ink),
            shadow: false,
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
