//! Pixel-accurate preview of a Hyprland look.
//!
//! Paints three tiled windows (one focused) over the wallpaper at 1:1 pixel
//! scale — gaps, border, rounding, shadow, opacity and blur use the real pixel
//! values, so a 3 px border looks like a 3 px border. The result is shown with
//! the terminal's graphics protocol (kitty) like the wallpaper preview.

use image::{imageops, DynamicImage, Rgba as Px, RgbaImage};

use crate::hypr::Rgba;
use crate::kitty::ThemePreview;
use crate::look::{Field, Look};

/// Desktop color when there's no wallpaper to show.
const DESKTOP: (u8, u8, u8) = (0x16, 0x16, 0x1e);
/// Window fill when no kitty theme is known.
const WINDOW_BG: (u8, u8, u8) = (0x1e, 0x1e, 0x2e);

/// An axis-aligned rectangle in pixels.
#[derive(Clone, Copy)]
struct Rect {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl Rect {
    fn shrink(self, by: f32) -> Rect {
        Rect { x0: self.x0 + by, y0: self.y0 + by, x1: self.x1 - by, y1: self.y1 - by }
    }

    fn valid(self) -> bool {
        self.x1 - self.x0 >= 4.0 && self.y1 - self.y0 >= 4.0
    }
}

/// Scale a wallpaper to cover `w`×`h` (crop the overflow), like hyprpaper's `cover`.
pub fn cover(img: &DynamicImage, w: u32, h: u32) -> RgbaImage {
    img.resize_to_fill(w, h, imageops::FilterType::Triangle).to_rgba8()
}

/// Render `look` at `w`×`h` over `wallpaper` (already sized by [`cover`]).
pub fn render(look: &Look, wallpaper: Option<&RgbaImage>, theme: Option<&ThemePreview>, w: u32, h: u32) -> RgbaImage {
    let mut canvas = match wallpaper {
        Some(img) if img.dimensions() == (w, h) => img.clone(),
        _ => RgbaImage::from_pixel(w, h, Px([DESKTOP.0, DESKTOP.1, DESKTOP.2, 255])),
    };

    // What translucent windows show through: the desktop, blurred if enabled.
    let behind = if look.flag(Field::BlurEnabled) {
        let size = look.num(Field::BlurSize).unwrap_or(3.0) as f32;
        let passes = look.num(Field::BlurPasses).unwrap_or(1.0) as f32;
        imageops::fast_blur(&canvas, size * passes.sqrt() * 1.5)
    } else {
        canvas.clone()
    };

    let g = &look.general;
    let gaps_out = g.gaps_out as f32;
    let gaps_in = g.gaps_in as f32;
    let (wf, hf) = (w as f32, h as f32);
    let mid_x = wf / 2.0;
    let mid_y = hf / 2.0;
    // Dwindle-style: focused window left, two stacked on the right.
    let windows = [
        (Rect { x0: gaps_out, y0: gaps_out, x1: mid_x - gaps_in, y1: hf - gaps_out }, true),
        (Rect { x0: mid_x + gaps_in, y0: gaps_out, x1: wf - gaps_out, y1: mid_y - gaps_in }, false),
        (Rect { x0: mid_x + gaps_in, y0: mid_y + gaps_in, x1: wf - gaps_out, y1: hf - gaps_out }, false),
    ];

    let border = g.border_size as f32;
    let rounding = look.num(Field::Rounding).unwrap_or(0.0) as f32;
    let power = look.num(Field::RoundingPower).unwrap_or(2.0).max(1.0) as f32;
    let outer_radius = if rounding > 0.0 { rounding + border } else { 0.0 };

    // Shadows first, so every window sits on top of all shadows.
    if look.flag(Field::ShadowEnabled) {
        let range = look.num(Field::ShadowRange).unwrap_or(0.0) as f32;
        let falloff = look.num(Field::ShadowPower).unwrap_or(3.0) as f32;
        let color = look.color(Field::ShadowColor).unwrap_or(Rgba { r: 0, g: 0, b: 0, a: 0xaa });
        if range > 0.0 {
            for (r, _) in windows.iter().filter(|(r, _)| r.valid()) {
                paint_shadow(&mut canvas, *r, outer_radius, power, range, falloff, color);
            }
        }
    }

    let fill = theme.map(|t| t.background).unwrap_or(WINDOW_BG);
    for (i, (r, focused)) in windows.iter().enumerate() {
        if !r.valid() {
            continue;
        }
        let opacity = look
            .num(if *focused { Field::ActiveOpacity } else { Field::InactiveOpacity })
            .unwrap_or(1.0) as f32;
        let win = Window {
            outer: *r,
            inner: r.shrink(border),
            outer_radius,
            inner_radius: rounding,
            power,
            opacity,
            fill,
            focused: *focused,
            seed: i as u32,
        };
        paint_window(&mut canvas, &behind, &win, look, theme);
    }
    canvas
}

/// Signed distance from a point to a rounded rectangle whose corners are
/// superellipses of exponent `power` (2 = circular, like `rounding_power`).
fn sdf(x: f32, y: f32, r: Rect, radius: f32, power: f32) -> f32 {
    let (cx, cy) = ((r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0);
    let (hw, hh) = ((r.x1 - r.x0) / 2.0, (r.y1 - r.y0) / 2.0);
    let rad = radius.min(hw).min(hh).max(0.0);
    let qx = (x - cx).abs() - (hw - rad);
    let qy = (y - cy).abs() - (hh - rad);
    let (ox, oy) = (qx.max(0.0), qy.max(0.0));
    let outside = if (power - 2.0).abs() < 0.01 {
        ox.hypot(oy)
    } else {
        (ox.powf(power) + oy.powf(power)).powf(1.0 / power)
    };
    outside + qx.max(qy).min(0.0) - rad
}

/// Anti-aliased coverage for a signed distance.
fn coverage(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

/// Blend `src` (alpha `a`) over the pixel.
fn over(dst: &mut Px<u8>, src: (u8, u8, u8), a: f32) {
    let mix = |d: u8, s: u8| (d as f32 + (s as f32 - d as f32) * a).round() as u8;
    dst.0 = [mix(dst.0[0], src.0), mix(dst.0[1], src.1), mix(dst.0[2], src.2), 255];
}

fn paint_shadow(canvas: &mut RgbaImage, r: Rect, radius: f32, power: f32, range: f32, falloff: f32, c: Rgba) {
    let (w, h) = canvas.dimensions();
    let x0 = (r.x0 - range).floor().max(0.0) as u32;
    let y0 = (r.y0 - range).floor().max(0.0) as u32;
    let x1 = ((r.x1 + range).ceil() as u32).min(w);
    let y1 = ((r.y1 + range).ceil() as u32).min(h);
    let strength = c.a as f32 / 255.0;
    for y in y0..y1 {
        for x in x0..x1 {
            let d = sdf(x as f32 + 0.5, y as f32 + 0.5, r, radius, power);
            if d <= 0.0 || d >= range {
                continue;
            }
            let a = strength * (1.0 - d / range).powf(falloff);
            over(canvas.get_pixel_mut(x, y), (c.r, c.g, c.b), a);
        }
    }
}

struct Window {
    outer: Rect,
    inner: Rect,
    outer_radius: f32,
    inner_radius: f32,
    power: f32,
    opacity: f32,
    fill: (u8, u8, u8),
    focused: bool,
    seed: u32,
}

fn paint_window(canvas: &mut RgbaImage, behind: &RgbaImage, win: &Window, look: &Look, theme: Option<&ThemePreview>) {
    let (w, h) = canvas.dimensions();
    let r = win.outer;
    let x0 = r.x0.floor().max(0.0) as u32;
    let y0 = r.y0.floor().max(0.0) as u32;
    let x1 = (r.x1.ceil() as u32).min(w);
    let y1 = (r.y1.ceil() as u32).min(h);
    let g = &look.general;

    for y in y0..y1 {
        for x in x0..x1 {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let outer = coverage(sdf(px, py, win.outer, win.outer_radius, win.power));
            if outer <= 0.0 {
                continue;
            }
            let inner = if win.inner.valid() {
                coverage(sdf(px, py, win.inner, win.inner_radius, win.power))
            } else {
                0.0
            };

            // Window body: the (blurred) desktop seen through the fill.
            let mut body = *behind.get_pixel(x, y);
            over(&mut body, content(px, py, win, theme), win.opacity);

            // Border: gradient on the focused window, solid otherwise.
            let mut edge = *canvas.get_pixel(x, y);
            let bc = if win.focused {
                gradient(&g.active_colors, gradient_t(r, px, py, g.active_angle as f32))
            } else {
                g.inactive
            };
            over(&mut edge, (bc.r, bc.g, bc.b), bc.a as f32 / 255.0);

            // Desktop outside the shape, border ring, then the body inside.
            let dst = canvas.get_pixel_mut(x, y);
            let ring = outer - inner;
            for k in 0..3 {
                let v = dst.0[k] as f32 * (1.0 - outer) + edge.0[k] as f32 * ring + body.0[k] as f32 * inner;
                dst.0[k] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// The window's contents at a pixel: the fill plus a few rows of fake
/// "text" in the kitty palette, so opacity and blur read like a terminal.
fn content(px: f32, py: f32, win: &Window, theme: Option<&ThemePreview>) -> (u8, u8, u8) {
    const LINE: f32 = 18.0;
    const PAD: f32 = 14.0;
    let (lx, ly) = (px - win.inner.x0 - PAD, py - win.inner.y0 - PAD);
    if lx < 0.0 || ly < 0.0 || px > win.inner.x1 - PAD {
        return win.fill;
    }
    let row = (ly / LINE) as u32;
    if ly % LINE > 8.0 {
        return win.fill;
    }
    // Deterministic pseudo-random line lengths and word breaks per row.
    let hash = (row.wrapping_mul(2654435761) ^ win.seed.wrapping_mul(40503)) >> 7;
    let len = 60.0 + (hash % 220) as f32;
    let word = (lx / 36.0) as u32;
    if lx > len || lx % 36.0 > 28.0 {
        return win.fill;
    }
    match theme {
        Some(t) => t.colors[[2, 4, 5, 6, 7, 3][((hash + word) % 6) as usize]],
        None => (0xcd, 0xd6, 0xf4),
    }
}

/// Position 0..1 along the gradient direction for a pixel of `r`.
fn gradient_t(r: Rect, px: f32, py: f32, angle: f32) -> f32 {
    let (s, c) = angle.to_radians().sin_cos();
    let u = (px - r.x0) / (r.x1 - r.x0).max(1.0);
    let v = (py - r.y0) / (r.y1 - r.y0).max(1.0);
    let proj = u * c + v * s;
    let corners = [0.0, c, s, c + s];
    let lo = corners.iter().cloned().fold(f32::MAX, f32::min);
    let hi = corners.iter().cloned().fold(f32::MIN, f32::max);
    ((proj - lo) / (hi - lo).max(1e-3)).clamp(0.0, 1.0)
}

/// Sample a multi-stop gradient at `t`.
fn gradient(stops: &[Rgba], t: f32) -> Rgba {
    match stops.len() {
        0 => Rgba { r: 0x59, g: 0x59, b: 0x59, a: 0xff },
        1 => stops[0],
        n => {
            let seg = t * (n - 1) as f32;
            let i = (seg.floor() as usize).min(n - 2);
            let f = seg - i as f32;
            let (a, b) = (stops[i], stops[i + 1]);
            let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * f).round() as u8;
            Rgba { r: mix(a.r, b.r), g: mix(a.g, b.g), b: mix(a.b, b.b), a: mix(a.a, b.a) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hypr::General;
    use crate::look::Anim;
    use crate::settings::{self, Dialect};
    use std::path::Path;

    fn look(rounding: i64, opacity: f64) -> Look {
        let deco = format!(
            "decoration = {{\n rounding = {rounding},\n rounding_power = 2,\n active_opacity = {opacity:.1},\n inactive_opacity = 1.0,\n shadow = {{\n enabled = true,\n range = 20,\n render_power = 2,\n color = \"rgba(000000ff)\",\n }},\n blur = {{\n enabled = false,\n size = 3,\n passes = 1,\n }},\n}}\n"
        );
        Look {
            general: General {
                gaps_in: 5,
                gaps_out: 20,
                border_size: 4,
                active_angle: 0,
                active_colors: vec![Rgba { r: 255, g: 0, b: 0, a: 255 }, Rgba { r: 0, g: 0, b: 255, a: 255 }],
                inactive: Rgba { r: 0, g: 255, b: 0, a: 255 },
            },
            deco: settings::parse(Path::new("decoration.lua"), &deco, Dialect::Equals),
            anim: Anim::default(),
        }
    }

    fn rgb(img: &RgbaImage, x: u32, y: u32) -> [u8; 3] {
        let p = img.get_pixel(x, y).0;
        [p[0], p[1], p[2]]
    }

    #[test]
    fn paints_gaps_borders_and_corners_at_pixel_scale() {
        let wall = RgbaImage::from_pixel(400, 200, Px([200, 200, 200, 255]));
        let img = render(&look(10, 1.0), Some(&wall), None, 400, 200);
        if let Ok(out) = std::env::var("PREVIEW_OUT") {
            img.save(out).unwrap();
        }
        // Outer gap (gaps_out = 20) shows the wallpaper, beyond shadow range at the very edge.
        assert_eq!(rgb(&img, 0, 0), [200, 200, 200]);
        // Focused border, left edge (gradient starts red at angle 0).
        let [r, _, b] = rgb(&img, 21, 100);
        assert!(r > 240 && b < 15, "left border should be red, got {r},{b}");
        // Unfocused border is solid green: top edge of the top-right window.
        assert_eq!(rgb(&img, 300, 21), [0, 255, 0]);
        // Rounded corner: the very corner pixel of the focused window is not border.
        assert_ne!(rgb(&img, 20, 20), [255, 0, 0]);
        // Inside the focused window: the default fill.
        // (x = 185 is right of the fake text column.)
        assert_eq!(rgb(&img, 185, 150), [WINDOW_BG.0, WINDOW_BG.1, WINDOW_BG.2]);
    }

    #[test]
    fn opacity_lets_the_wallpaper_through() {
        let wall = RgbaImage::from_pixel(400, 200, Px([250, 250, 250, 255]));
        let solid = render(&look(0, 1.0), Some(&wall), None, 400, 200);
        let glass = render(&look(0, 0.5), Some(&wall), None, 400, 200);
        assert!(rgb(&glass, 185, 150)[0] as u16 > rgb(&solid, 185, 150)[0] as u16 + 80);
    }
}
