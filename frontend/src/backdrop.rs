// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The window's backdrop: a dark gradient with five soft lights drifting
//! over it.
//!
//! What an animated backdrop costs is how often it makes the compositor
//! redraw the window, far more than what it draws. So the lights are worked
//! out here, as a picture under a hundred texels wide that the compositor
//! stretches over the window, and only about twelve times a second. They
//! are soft and slow enough for that to read as smooth: from one frame to
//! the next no texel changes by more than [`STEP`] (a test holds it to
//! that), which the shell's dimmer, at a fifth, leaves as a single step of
//! the screen's brightness. The compositor is left nothing to blur, blend
//! or animate.
//!
//! The lights stand still while another window has the focus, under reduced
//! motion and on a software renderer, and the loop waits on an animation
//! frame, which a hidden window never gets.

use std::f64::consts::TAU;
use std::time::Duration;

use infinity_ui::prelude::*;
use leptos::ev;
use leptos::html::Canvas;
use wasm_bindgen::{Clamped, JsCast};
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement, ImageData};

use crate::state::use_app;
use crate::theme::{self, BackdropColours, Rgb};

/// The gradient's angle as CSS counts it: from the bottom left, up and to
/// the right.
const SLOPE_DEGREES: f32 = 40.0;
/// Texels across the field. The lights are hundreds of pixels wide, so the
/// stretch shows nothing.
const FIELD_WIDTH: u32 = 96;
/// The wait between frames.
const FRAME: Duration = Duration::from_millis(80);
/// The most a texel may change in one frame, in steps of 256. Slower frames,
/// or faster or sharper lights, have to keep within it.
#[cfg(test)]
const STEP: u8 = 5;
/// The most a frame moves the lights on, in seconds, so they pick up where
/// they stood after a pause instead of jumping.
const LONGEST_STEP: f64 = 0.25;
/// How far the field is bent, as a fraction of the window, so the lights
/// are not plain discs.
const WARP: f32 = 0.035;

/// One light. Places are fractions of the window; the radius is in units of
/// the square root of its area, so a light is round whatever the window's
/// shape. Periods are seconds, chosen to share no short common multiple:
/// the picture does not come round again.
#[derive(Debug)]
struct Light {
    centre: (f32, f32),
    /// How far from the centre it drifts, each way.
    reach: (f32, f32),
    period: (f32, f32),
    phase: (f32, f32),
    radius: f32,
    /// Period and phase of the radius swelling and shrinking by a twelfth.
    breath: (f32, f32),
    /// How much of its colour shows at its middle.
    strength: f32,
}

const LIGHTS: [Light; 5] = [
    Light {
        centre: (0.26, 0.66),
        reach: (0.20, 0.20),
        period: (53.0, 37.0),
        phase: (0.0, 1.3),
        radius: 0.51,
        breath: (29.0, 0.0),
        strength: 0.54,
    },
    Light {
        centre: (0.60, 0.30),
        reach: (0.26, 0.16),
        period: (41.0, 59.0),
        phase: (2.1, 0.4),
        radius: 0.30,
        breath: (36.0, 1.0),
        strength: 0.23,
    },
    Light {
        centre: (0.74, 0.72),
        reach: (0.22, 0.18),
        period: (67.0, 43.0),
        phase: (4.0, 2.6),
        radius: 0.61,
        breath: (43.0, 2.0),
        strength: 0.56,
    },
    Light {
        centre: (0.44, 0.26),
        reach: (0.30, 0.16),
        period: (47.0, 71.0),
        phase: (1.1, 5.0),
        radius: 0.41,
        breath: (50.0, 3.0),
        strength: 0.41,
    },
    Light {
        centre: (0.80, 0.40),
        reach: (0.16, 0.26),
        period: (61.0, 33.0),
        phase: (3.3, 0.9),
        radius: 0.34,
        breath: (57.0, 4.0),
        strength: 0.36,
    },
];

/// A light at one moment, in the field's own units.
struct Spot {
    x: f32,
    y: f32,
    /// One over the radius squared.
    falloff: f32,
    /// The colour, already scaled by the light's strength.
    colour: [f32; 3],
}

impl Light {
    fn at(&self, colour: Rgb, clock: f64, scale: (f32, f32)) -> Spot {
        #[allow(clippy::cast_possible_truncation)]
        let swing = |period: f32, phase: f32| {
            (TAU * clock / f64::from(period) + f64::from(phase)).sin() as f32
        };
        let radius = self.radius * (1.0 + 0.08 * swing(self.breath.0, self.breath.1));
        Spot {
            x: (self.centre.0 + self.reach.0 * swing(self.period.0, self.phase.0)) * scale.0,
            y: (self.centre.1 + self.reach.1 * swing(self.period.1, self.phase.1)) * scale.1,
            falloff: (radius * radius).recip(),
            colour: unit(colour).map(|c| c * self.strength),
        }
    }
}

fn unit(Rgb(r, g, b): Rgb) -> [f32; 3] {
    [r, g, b].map(|c| f32::from(c) / 255.0)
}

/// The picture: RGBA, rows from the top.
#[derive(Debug, Default)]
struct Field {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    /// The sideways bend of each row and the downward bend of each column.
    bend: (Vec<f32>, Vec<f32>),
}

impl Field {
    /// Paints the backdrop as it stands `clock` seconds in, for a window
    /// `aspect` times as wide as it is high.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn render(&mut self, colours: &BackdropColours, clock: f64, aspect: f32) {
        let width = FIELD_WIDTH;
        let height = ((width as f32 / aspect).round() as u32).clamp(8, 2 * width);
        self.width = width;
        self.height = height;
        self.pixels.resize((width * height * 4) as usize, 255);

        // The window in the lights' units: as wide as the root of its
        // aspect, and one over that high.
        let scale = (aspect.sqrt(), aspect.sqrt().recip());
        let spots: [Spot; 5] =
            std::array::from_fn(|i| LIGHTS[i].at(colours.lights[i], clock, scale));

        // How far along the gradient the window's width and its height each
        // reach, as CSS lays a `linear-gradient` out: corner to corner.
        let (sin, cos) = SLOPE_DEGREES.to_radians().sin_cos();
        let across = aspect * sin / (aspect * sin + cos);
        let up = 1.0 - across;
        let start = unit(colours.start);

        let wave = |turns: f32, at: f32, period: f64| {
            WARP * (TAU * (f64::from(turns * at) + clock / period)).sin() as f32
        };
        let (rows, columns) = &mut self.bend;
        rows.clear();
        rows.extend((0..height).map(|j| wave(1.3, (j as f32 + 0.5) / height as f32, 23.0)));
        columns.clear();
        columns.extend((0..width).map(|i| wave(1.1, (i as f32 + 0.5) / width as f32, -31.0)));

        let mut texels = self.pixels.chunks_exact_mut(4);
        for (j, bend_x) in rows.iter().enumerate() {
            let v = (j as f32 + 0.5) / height as f32;
            for (i, bend_y) in columns.iter().enumerate() {
                let u = (i as f32 + 0.5) / width as f32;
                // The gradient runs from the start colour, bottom left, to
                // black.
                let left = 0.5 - (u - 0.5) * across + (v - 0.5) * up;
                let mut colour = start.map(|c| c * left);

                let (x, y) = ((u + bend_x) * scale.0, (v + bend_y) * scale.1);
                for spot in &spots {
                    let (dx, dy) = (x - spot.x, y - spot.y);
                    let near = 1.0 - (dx * dx + dy * dy) * spot.falloff;
                    if near > 0.0 {
                        // Each light screens over what is there, so where
                        // they cross they glow instead of going muddy.
                        let glow = near * near * near;
                        for (c, light) in colour.iter_mut().zip(spot.colour) {
                            *c += glow * light * (1.0 - *c);
                        }
                    }
                }

                if let Some(texel) = texels.next() {
                    for (out, c) in texel.iter_mut().zip(colour) {
                        *out = (c * 255.0 + 0.5) as u8;
                    }
                }
            }
        }
    }
}

/// The still gradient, as an inline style: what is under the lights, and
/// what shows before their first frame.
fn gradient(colours: BackdropColours) -> String {
    let Rgb(r, g, b) = colours.start;
    format!("background: linear-gradient({SLOPE_DEGREES}deg, rgb({r}, {g}, {b}), rgb(0, 0, 0));")
}

/// The field and where its lights have got to.
#[derive(Debug)]
struct Painter {
    colours: BackdropColours,
    field: Field,
    /// Seconds the lights have been moving for.
    clock: f64,
    /// When the last frame was painted, in milliseconds.
    seen: f64,
}

impl Painter {
    /// Starts somewhere in the hour, so a launch does not always open on
    /// the same picture.
    fn new(colours: BackdropColours) -> Self {
        let now = js_sys::Date::now();
        Self {
            colours,
            field: Field::default(),
            clock: (now / 1000.0).rem_euclid(3600.0),
            seen: now,
        }
    }

    /// Paints a frame, the lights moved on by the time since the last one
    /// if they are `moving`.
    #[allow(clippy::cast_precision_loss)]
    fn paint(&mut self, canvas: &HtmlCanvasElement, moving: bool) -> Option<()> {
        let (width, height) = (canvas.client_width(), canvas.client_height());
        if width <= 0 || height <= 0 {
            return None;
        }
        let now = js_sys::Date::now();
        if moving {
            self.clock += ((now - self.seen) / 1000.0).clamp(0.0, LONGEST_STEP);
        }
        self.seen = now;

        self.field
            .render(&self.colours, self.clock, width as f32 / height as f32);
        let (w, h) = (self.field.width, self.field.height);
        if canvas.width() != w || canvas.height() != h {
            canvas.set_width(w);
            canvas.set_height(h);
        }
        let context = canvas
            .get_context("2d")
            .ok()??
            .dyn_into::<CanvasRenderingContext2d>()
            .ok()?;
        let image =
            ImageData::new_with_u8_clamped_array_and_sh(Clamped(&self.field.pixels), w, h).ok()?;
        context.put_image_data(&image, 0.0, 0.0).ok()
    }
}

#[derive(Debug)]
struct Stage {
    painter: Painter,
    /// Reduced motion, or a renderer that should not be asked to animate.
    still: bool,
    focused: bool,
    /// Whether a frame is on its way, so that only one loop ever runs.
    running: bool,
}

/// Paints a frame, and starts the loop if the lights should be moving and
/// it is not already going.
fn wake(canvas: NodeRef<Canvas>, stage: StoredValue<Stage>) {
    let idle = stage.try_update_value(|s| !std::mem::replace(&mut s.running, true));
    if idle == Some(true) {
        frame(canvas, stage);
    }
}

/// One frame, and the next one booked while the lights are moving. The
/// last may come after the backdrop was left.
fn frame(canvas: NodeRef<Canvas>, stage: StoredValue<Stage>) {
    let canvas_el = canvas.try_get_untracked().flatten();
    let moving = stage.try_update_value(|s| {
        let moving = s.focused && !s.still;
        s.running = moving && canvas_el.is_some();
        if let Some(el) = &canvas_el {
            s.painter.paint(el, moving);
        }
        s.running
    });
    if moving == Some(true) {
        set_timeout(
            move || request_animation_frame(move || frame(canvas, stage)),
            FRAME,
        );
    }
}

#[component]
fn Lights(colours: BackdropColours, #[prop(into)] still: Signal<bool>) -> impl IntoView {
    let canvas = NodeRef::<Canvas>::new();
    let stage = StoredValue::new(Stage {
        painter: Painter::new(colours),
        still: still.get_untracked(),
        focused: true,
        running: false,
    });

    Effect::new(move |_| {
        let still = still.get();
        if canvas.get().is_some() {
            stage.update_value(|s| s.still = still);
            wake(canvas, stage);
        }
    });
    let blur = window_event_listener(ev::blur, move |_| {
        stage.try_update_value(|s| s.focused = false);
    });
    let focus = window_event_listener(ev::focus, move |_| {
        stage.try_update_value(|s| s.focused = true);
        wake(canvas, stage);
    });
    on_cleanup(move || {
        blur.remove();
        focus.remove();
    });

    view! { <canvas node_ref=canvas class="absolute inset-0 h-full w-full"></canvas> }
}

#[component]
pub(crate) fn Backdrop() -> impl IntoView {
    let app = use_app();
    let reduce = app.reduce_motion();
    let low_performance = webgl_support().is_low_performance();
    let still = Signal::derive(move || low_performance || reduce.get());

    Effect::new(move |_| {
        if let Some(root) = document().document_element() {
            let _ = if reduce.get() {
                root.set_attribute("data-motion", "reduced")
            } else {
                root.remove_attribute("data-motion")
            };
        }
    });

    let colours = Memo::new(move |_| app.prefs.with(theme::backdrop));

    view! {
        <div class="absolute inset-0">
            {move || match colours.get() {
                None => view! { <div class="h-full w-full bg-black"></div> }.into_any(),
                // `app-backdrop` lays the grain over it (app.css).
                Some(colours) => {
                    view! {
                        <div class="app-backdrop relative h-full w-full overflow-hidden" style=gradient(colours)>
                            <Lights colours=colours still=still />
                        </div>
                    }
                        .into_any()
                }
            }}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brand;

    const ASPECTS: [f32; 4] = [0.6, 1.0, 1.6, 3.5];

    fn field(colours: &BackdropColours, clock: f64, aspect: f32) -> Field {
        let mut field = Field::default();
        field.render(colours, clock, aspect);
        field
    }

    #[test]
    fn field_keeps_the_windows_shape() {
        for (aspect, height) in [(1.6, 60), (1.0, 96), (0.6, 160), (0.1, 192), (40.0, 8)] {
            let f = field(&brand::BACKDROP, 0.0, aspect);
            assert_eq!(
                (f.width, f.height),
                (FIELD_WIDTH, height),
                "aspect {aspect}"
            );
            assert_eq!(f.pixels.len(), (f.width * f.height * 4) as usize);
            assert!(
                f.pixels.chunks_exact(4).all(|texel| texel[3] == 255),
                "opaque"
            );
        }
    }

    /// With the lights out the field is the CSS gradient it lies over.
    #[test]
    fn unlit_field_is_the_gradient() {
        let dark = BackdropColours {
            start: Rgb(200, 100, 50),
            lights: [Rgb(0, 0, 0); 5],
        };
        for aspect in ASPECTS {
            let f = field(&dark, 12.0, aspect);
            let texel = |x: u32, y: u32| {
                let at = ((y * f.width + x) * 4) as usize;
                [f.pixels[at], f.pixels[at + 1], f.pixels[at + 2]]
            };
            let near =
                |got: [u8; 3], want: [u8; 3]| got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 4);
            let (right, bottom) = (f.width - 1, f.height - 1);
            assert!(
                near(texel(0, bottom), [200, 100, 50]),
                "starts bottom left: {aspect}"
            );
            assert!(near(texel(right, 0), [0, 0, 0]), "ends top right: {aspect}");
            // The line through the middle at right angles to the slope is
            // the half-way colour; the centre is on it.
            assert!(
                near(texel(f.width / 2, f.height / 2), [100, 50, 25]),
                "half way: {aspect}"
            );
        }
    }

    /// What lets it run this slowly: a frame on, allowing for the wait for
    /// an animation frame, no texel has changed by more than `STEP`.
    #[test]
    fn a_frame_is_a_small_step() {
        let step = FRAME.as_secs_f64() + 1.0 / 60.0;
        for aspect in ASPECTS {
            for tick in 0..100 {
                let clock = f64::from(tick) * 13.7;
                let now = field(&brand::BACKDROP, clock, aspect);
                let next = field(&brand::BACKDROP, clock + step, aspect);
                let most = now
                    .pixels
                    .iter()
                    .zip(&next.pixels)
                    .map(|(a, b)| a.abs_diff(*b))
                    .max();
                assert!(most <= Some(STEP), "{most:?} at {clock}s, aspect {aspect}");
            }
        }
    }

    #[test]
    fn gradient_style_is_the_fields_slope() {
        assert_eq!(
            gradient(brand::BACKDROP),
            "background: linear-gradient(40deg, rgb(4, 32, 26), rgb(0, 0, 0));"
        );
    }
}
