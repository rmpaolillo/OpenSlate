//! Il sigillo di ceralacca della firma digitale visibile: un disco di cera
//! rossa dal bordo ondulato, con due nastri e il segno di spunta impresso.
//! Disegnato qui (tiny-skia), nessuna immagine presa da fuori.

use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, PathBuilder, Pixmap,
    Point, RadialGradient, SpreadMode, Stroke, Transform,
};

fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color::from_rgba8(r, g, b, a)
}

fn paint_solid(c: Color) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(c);
    p.anti_alias = true;
    p
}

/// Il bordo ondulato della cera: raggio `r` attorno a (cx, cy).
fn blob(cx: f32, cy: f32, r: f32) -> tiny_skia::Path {
    let mut pb = PathBuilder::new();
    let n = 240;
    for i in 0..=n {
        let t = i as f32 / n as f32 * std::f32::consts::TAU;
        let k = 1.0
            + 0.055 * (9.0 * t).sin()
            + 0.02 * (5.0 * t + 1.3).sin()
            + 0.012 * (13.0 * t + 0.4).sin();
        let (x, y) = (cx + r * k * t.cos(), cy + r * k * t.sin());
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.close();
    pb.finish().expect("bordo della cera")
}

/// Una vernice sfumata.
fn shaded(shader: tiny_skia::Shader<'static>) -> Paint<'static> {
    Paint {
        shader,
        anti_alias: true,
        ..Default::default()
    }
}

fn circle(cx: f32, cy: f32, r: f32) -> tiny_skia::Path {
    PathBuilder::from_circle(cx, cy, r).expect("cerchio")
}

/// Un nastro: dal centro del sigillo giù fino alla coda tagliata a V.
fn ribbon(top: (f32, f32), bottom: (f32, f32), half: f32) -> tiny_skia::Path {
    let (dx, dy) = (bottom.0 - top.0, bottom.1 - top.1);
    let len = (dx * dx + dy * dy).sqrt().max(1.0);
    let (nx, ny) = (-dy / len * half, dx / len * half);
    // la V della coda: rientra di un nastro e mezzo
    let notch = (
        bottom.0 - dx / len * half * 1.6,
        bottom.1 - dy / len * half * 1.6,
    );
    let mut pb = PathBuilder::new();
    pb.move_to(top.0 + nx, top.1 + ny);
    pb.line_to(bottom.0 + nx, bottom.1 + ny);
    pb.line_to(notch.0, notch.1);
    pb.line_to(bottom.0 - nx, bottom.1 - ny);
    pb.line_to(top.0 - nx, top.1 - ny);
    pb.close();
    pb.finish().expect("nastro")
}

/// Il sigillo largo `size` pixel (alto un po' di più, per i nastri): RGBA non
/// premoltiplicato, righe dall'alto, come lo vuole `pdfcraft_sign::Graphic::Image`.
pub fn seal_rgba(size: u32) -> (u32, u32, Vec<u8>) {
    let s = size.max(32) as f32;
    let (w, h) = (s as u32, (s * 1.18) as u32);
    let mut pm = Pixmap::new(w, h).expect("immagine del sigillo");
    let (cx, cy, r) = (s * 0.5, s * 0.43, s * 0.36);
    let id = Transform::identity();

    // i nastri, dietro la cera
    let ribbon_paint = |from: (f32, f32), to: (f32, f32)| {
        shaded(
            LinearGradient::new(
                Point::from_xy(from.0, from.1),
                Point::from_xy(to.0, to.1),
                vec![
                    GradientStop::new(0.0, rgba(150, 12, 20, 255)),
                    GradientStop::new(1.0, rgba(105, 6, 12, 255)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            )
            .expect("sfumatura del nastro"),
        )
    };
    let bottom_y = h as f32 - s * 0.02;
    for (top, bottom) in [
        ((cx - s * 0.04, cy), (cx - s * 0.30, bottom_y)),
        ((cx + s * 0.04, cy), (cx + s * 0.30, bottom_y)),
    ] {
        pm.fill_path(
            &ribbon(top, bottom, s * 0.085),
            &ribbon_paint(top, bottom),
            FillRule::Winding,
            id,
            None,
        );
    }

    // ombra della cera
    pm.fill_path(
        &blob(cx + s * 0.012, cy + s * 0.022, r),
        &paint_solid(rgba(60, 0, 0, 70)),
        FillRule::Winding,
        id,
        None,
    );

    // la cera: rossa, più chiara in alto a sinistra
    let wax = shaded(
        RadialGradient::new(
            Point::from_xy(cx - r * 0.35, cy - r * 0.4),
            Point::from_xy(cx, cy),
            r * 1.25,
            vec![
                GradientStop::new(0.0, rgba(232, 64, 66, 255)),
                GradientStop::new(0.55, rgba(190, 22, 30, 255)),
                GradientStop::new(1.0, rgba(118, 8, 14, 255)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .expect("sfumatura della cera"),
    );
    pm.fill_path(&blob(cx, cy, r), &wax, FillRule::Winding, id, None);

    // l'impronta: un disco un po' più scuro con l'orlo in rilievo
    let ri = r * 0.66;
    let face = shaded(
        LinearGradient::new(
            Point::from_xy(cx, cy - ri),
            Point::from_xy(cx, cy + ri),
            vec![
                GradientStop::new(0.0, rgba(172, 18, 26, 255)),
                GradientStop::new(1.0, rgba(204, 42, 46, 255)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .expect("sfumatura dell'impronta"),
    );
    pm.fill_path(&circle(cx, cy, ri), &face, FillRule::Winding, id, None);
    let rim = Stroke {
        width: r * 0.05,
        ..Default::default()
    };
    pm.stroke_path(
        &circle(cx, cy, ri),
        &paint_solid(rgba(110, 6, 12, 255)),
        &rim,
        id,
        None,
    );
    let hl = Stroke {
        width: r * 0.025,
        ..Default::default()
    };
    pm.stroke_path(
        &circle(cx + r * 0.012, cy + r * 0.02, ri + r * 0.045),
        &paint_solid(rgba(245, 120, 120, 150)),
        &hl,
        id,
        None,
    );

    // la spunta impressa: scura sotto, chiara sopra (rilievo)
    let mut pb = PathBuilder::new();
    pb.move_to(cx - ri * 0.45, cy + ri * 0.02);
    pb.line_to(cx - ri * 0.12, cy + ri * 0.36);
    pb.line_to(cx + ri * 0.48, cy - ri * 0.34);
    let tick = pb.finish().expect("spunta");
    let st = Stroke {
        width: ri * 0.2,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    pm.stroke_path(
        &tick,
        &paint_solid(rgba(95, 4, 10, 220)),
        &st,
        Transform::from_translate(r * 0.02, r * 0.03),
        None,
    );
    pm.stroke_path(&tick, &paint_solid(rgba(250, 190, 188, 235)), &st, id, None);

    // riflesso lucido della cera
    let gloss = shaded(
        RadialGradient::new(
            Point::from_xy(cx - r * 0.5, cy - r * 0.55),
            Point::from_xy(cx - r * 0.5, cy - r * 0.55),
            r * 0.4,
            vec![
                GradientStop::new(0.0, rgba(255, 255, 255, 120)),
                GradientStop::new(1.0, rgba(255, 255, 255, 0)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .expect("riflesso"),
    );
    pm.fill_path(
        &circle(cx - r * 0.5, cy - r * 0.55, r * 0.4),
        &gloss,
        FillRule::Winding,
        id,
        None,
    );

    let rgba: Vec<u8> = pm
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    (w, h, rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sigillo_rosso_con_lo_sfondo_trasparente() {
        let (w, h, px) = seal_rgba(128);
        assert_eq!(px.len(), (w * h * 4) as usize);
        let at = |x: u32, y: u32| &px[((y * w + x) * 4) as usize..][..4];
        assert_eq!(at(0, 0)[3], 0, "angolo trasparente");
        let c = at(w / 2 + w / 5, (h as f32 * 0.43 / 1.18) as u32);
        assert!(c[3] == 255 && c[0] > 120 && c[1] < 80, "cera rossa: {c:?}");
        if let Ok(dir) = std::env::var("CERALACCA_PNG") {
            let mut pm = Pixmap::new(w, h).unwrap();
            for (d, s) in pm.pixels_mut().iter_mut().zip(px.as_chunks::<4>().0) {
                *d = tiny_skia::ColorU8::from_rgba(s[0], s[1], s[2], s[3]).premultiply();
            }
            pm.save_png(std::path::Path::new(&dir).join("ceralacca.png"))
                .unwrap();
        }
    }
}
