//! Paint only generated coordinates. No authored strings enter SVG.
//! Keep tall routes in small tiles so a large chart is never one image.
use super::*;
use nsh_core::element::ImageSrc;
use std::fmt::Write;

#[derive(Default, Clone, PartialEq)]
struct Paths {
    taken: String,
    ahead: String,
    skipped: String,
    unknown: String,
    arrows: String,
}
fn distance(a: map::Point, b: map::Point) -> f32 {
    (b.x - a.x).abs() + (b.y - a.y).abs()
}
fn toward(a: map::Point, b: map::Point, d: f32) -> map::Point {
    let fraction = d / distance(a, b).max(0.1);
    map::Point {
        x: a.x + (b.x - a.x) * fraction,
        y: a.y + (b.y - a.y) * fraction,
    }
}
fn path(points: &[map::Point], out: &mut String) {
    let Some(start) = points.first() else { return };
    write!(out, "M{} {} ", start.x, start.y).unwrap();
    for w in points.windows(3) {
        let (a, b, c) = (w[0], w[1], w[2]);
        let radius = (0.4 * distance(a, b).min(distance(b, c))).min(17.);
        let (p, q) = (toward(b, a, radius), toward(b, c, radius));
        write!(out, "L{} {} Q{} {} {} {} ", p.x, p.y, b.x, b.y, q.x, q.y).unwrap();
    }
    if let Some(p) = points.last() {
        write!(out, "L{} {} ", p.x, p.y).unwrap();
    }
}
fn arrow(points: &[map::Point], out: &mut String) {
    let Some(w) = points
        .windows(2)
        .max_by(|a, b| distance(a[0], a[1]).total_cmp(&distance(b[0], b[1])))
    else {
        return;
    };
    let (a, b) = (w[0], w[1]);
    if distance(a, b) < 46. {
        return;
    }
    let center = toward(a, b, distance(a, b) / 2.);
    let tip = toward(center, b, 5.);
    let base = toward(center, a, 5.);
    let (dx, dy) = (0.65 * (base.y - tip.y), 0.65 * (base.x - tip.x));
    write!(
        out,
        "M{} {} L{} {} L{} {} ",
        base.x + dx,
        base.y + dy,
        tip.x,
        tip.y,
        base.x - dx,
        base.y - dy
    )
    .unwrap();
}
impl Paths {
    fn draw(p: &Plan, l: &Layout) -> Self {
        let mut ink = Self::default();
        for t in &l.tracks {
            let curve = match p.track_state(t.source) {
                Travel::Taken => &mut ink.taken,
                Travel::Ahead => &mut ink.ahead,
                Travel::Bypassed => &mut ink.skipped,
                Travel::Unknown => &mut ink.unknown,
            };
            path(&t.points, curve);
            if t.arrow {
                arrow(&t.points, &mut ink.arrows);
            }
        }
        ink
    }
    fn tile(&self, w: f32, y: f32, h: f32) -> View {
        let mut tile = view()
            .absolute()
            .left(px(0.))
            .top(px(y))
            .w(px(w))
            .h(px(h))
            .accessibility_elements_hidden(true)
            .pointer_events(nsh_core::PointerEvents::None);
        for (d, width, dash, tone) in [
            (&self.unknown, 3, "8 6", palette::text_secondary()),
            (&self.ahead, 9, "none", palette::accent_text()),
            (&self.ahead, 5, "none", palette::subtle_surface_bg()),
            (&self.skipped, 4, "1 9", palette::text_secondary()),
            (&self.taken, 10, "none", palette::accent_text()),
            (&self.arrows, 3, "none", palette::text_primary()),
        ] {
            if d.is_empty() {
                continue;
            }
            let xml = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 {y} {w} {h}"><path d="{d}" stroke="currentColor" stroke-width="{width}" stroke-linecap="round" stroke-linejoin="round" stroke-dasharray="{dash}" fill="none"/></svg>"#
            );
            tile = tile.child(
                svg(ImageSrc::svg_markup(&xml))
                    .absolute()
                    .left(px(0.))
                    .top(px(0.))
                    .w(px(w))
                    .h(px(h))
                    .text_color(tone)
                    .accessibility_elements_hidden(true)
                    .pointer_events(nsh_core::PointerEvents::None),
            );
        }
        tile
    }
}
pub(super) fn tracks(page: Page, layout: Memo<Arc<Layout>>) -> impl IntoElement {
    let drawing = computed(move || {
        layout.with(|l| page.route.with(|p| (l.width, l.height, Paths::draw(p, l))))
    });
    dynamic(move || {
        drawing.with(|(width, height, paths)| {
            let mut layers = view()
                .test_id("rp-tracks")
                .absolute()
                .left(px(0.))
                .top(px(0.))
                .w(px(*width))
                .h(px(*height))
                .pointer_events(nsh_core::PointerEvents::None)
                .accessibility_elements_hidden(true);
            let mut y = 0.;
            while y < *height {
                let h = (*height - y).min(720.);
                layers = layers.child(paths.tile(*width, y, h));
                y += h;
            }
            layers
        })
    })
}

pub(super) fn legend(page: Page) -> View {
    let mut key = view().flex_row().flex_wrap().gap(px(14.)).ml(px(4.));
    for (state, words) in [
        (Travel::Taken, "Traveled"),
        (Travel::Ahead, "Ahead"),
        (Travel::Bypassed, "Not needed"),
        (Travel::Unknown, "Route not recorded"),
    ] {
        let mut paths = Paths::default();
        let line = "M 3 9 H 37".to_string();
        match state {
            Travel::Taken => paths.taken = line,
            Travel::Ahead => paths.ahead = line,
            Travel::Bypassed => paths.skipped = line,
            Travel::Unknown => paths.unknown = line,
        };
        key = key.child(
            view()
                .flex_row()
                .gap(px(6.))
                .items_center()
                .child(view().w(px(40.)).h(px(18.)).child(paths.tile(40., 0., 18.)))
                .child(inspector::body(words)),
        );
    }
    let note = computed(move || {
        page.route.with(|p| {
            let failed = p
                .connections
                .iter()
                .any(|e| matches!(e.to, Destination::Failure(_)));
            let handled = p.connections.iter().enumerate().any(|(i, c)| {
                p.progress.travel[i] == Travel::Taken
                    && matches!(c.to, Destination::Stop(_))
                    && c.decisions
                        .iter()
                        .any(|&d| p.decisions[d].trigger == "onError")
            });
            let mut lines = vec![];
            if handled {
                lines.push("The workflow handled an error and continued.")
            }
            if failed {
                lines.push("Some errors can end the run directly. Select a stop to see its routes.")
            }
            lines.join(" ")
        })
    });
    view()
        .gap(px(9.))
        .p(px(6.))
        .child(key)
        .child(dynamic(move || {
            let text = note.get();
            (!text.is_empty()).then(|| inspector::body(text).test_id("rp-route-note"))
        }))
}
