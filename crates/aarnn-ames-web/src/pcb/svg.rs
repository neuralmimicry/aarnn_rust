// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! SVG rendering of a layout: board outline, bottom copper (blue), top
//! copper (red), pads, vias, silkscreen references and outlines, and dashed
//! ratsnest lines for anything unrouted. Groups carry ids (`layer-top`,
//! `layer-bottom`, `pads`, `vias`, `silkscreen`, `outline`, `ratsnest`) so a
//! viewer can toggle them. Presentation attributes only (no `<style>`), so
//! the SVG can be inlined under a strict Content-Security-Policy.

use std::fmt::Write;

use super::Layout;

pub const TOP: &str = "#d64541";
pub const BOTTOM: &str = "#3d7be0";
const TOP_PAD: &str = "#e8a33c";
const BOARD: &str = "#0e2a22";
const SILK: &str = "#f2efe6";
const EDGE: &str = "#e0c050";

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn f(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-" {
        "0".into()
    } else {
        s.to_string()
    }
}

pub fn render(layout: &Layout) -> String {
    let (w, h) = (layout.board.w_mm, layout.board.h_mm);
    let m = 1.5;
    let mut s = String::new();
    let _ = write!(
        s,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{} {} {} {}" width="{}mm" height="{}mm" role="img" aria-labelledby="pcb-title pcb-desc">"#,
        f(-m),
        f(-m),
        f(w + 2.0 * m),
        f(h + 2.0 * m),
        f(w + 2.0 * m),
        f(h + 2.0 * m)
    );
    let _ = write!(
        s,
        r#"<title id="pcb-title">PCB for {}</title><desc id="pcb-desc">{} x {} mm, two layers: top copper red, bottom copper blue; {} of {} connections routed ({} %), {} vias, DRC {}.</desc>"#,
        escape(&layout.circuit),
        f(w),
        f(h),
        layout.stats.connections_routed,
        layout.stats.connections_total,
        f(layout.stats.routed_pct),
        layout.stats.vias,
        if layout.drc.ok {
            "clean"
        } else {
            "has violations"
        }
    );
    let _ = write!(
        s,
        r#"<rect x="0" y="0" width="{}" height="{}" fill="{BOARD}"/>"#,
        f(w),
        f(h)
    );
    for (id, layer, colour) in [
        ("layer-bottom", "bottom", BOTTOM),
        ("layer-top", "top", TOP),
    ] {
        let _ = write!(
            s,
            r#"<g id="{id}" fill="none" stroke="{colour}" stroke-linecap="round" stroke-linejoin="round" opacity="0.92">"#
        );
        for t in layout.tracks.iter().filter(|t| t.layer == layer) {
            let pts: Vec<String> = t
                .points
                .iter()
                .map(|p| format!("{},{}", f(p[0]), f(p[1])))
                .collect();
            let _ = write!(
                s,
                r#"<polyline points="{}" fill="none" stroke-width="{}"><title>{}</title></polyline>"#,
                pts.join(" "),
                f(t.width),
                escape(&t.net)
            );
        }
        s.push_str("</g>");
    }
    let _ = write!(
        s,
        r#"<g id="silkscreen" fill="none" stroke="{SILK}" stroke-width="0.12">"#
    );
    for c in &layout.components {
        // Packages whose pads lie outside the body show the body; chips
        // and diodes show the courtyard so the outline clears the pads.
        let shows_body = matches!(c.footprint.as_str(), "SOIC-14" | "SOIC-8")
            || c.footprint.starts_with("PinHeader_2x");
        let (bw, bh) = if shows_body {
            (c.body[0], c.body[1])
        } else {
            (c.courtyard[0] - 0.3, c.courtyard[1] - 0.3)
        };
        let _ = write!(
            s,
            r#"<rect x="{}" y="{}" width="{}" height="{}" fill="none"/>"#,
            f(c.x - bw / 2.0),
            f(c.y - bh / 2.0),
            f(bw),
            f(bh)
        );
        // Pin 1 / cathode marker.
        if let Some(p1) = c.pads.iter().find(|p| p.name == "1")
            && shows_body
        {
            let _ = write!(
                s,
                r#"<circle cx="{}" cy="{}" r="0.25" fill="{SILK}" stroke="none"/>"#,
                f(p1.x - if c.rot == 90 { 0.0 } else { 1.3 }),
                f(p1.y - if c.rot == 90 { 1.3 } else { 0.0 })
            );
        }
        if c.footprint == "SOD-123"
            && let Some(k) = c.pads.iter().find(|p| p.name == "1")
        {
            let (x0, y0, x1, y1) = if c.rot == 90 {
                (c.x - bw / 2.0, k.y + 0.7, c.x + bw / 2.0, k.y + 0.7)
            } else {
                (k.x + 0.7, c.y - bh / 2.0, k.x + 0.7, c.y + bh / 2.0)
            };
            let _ = write!(
                s,
                r#"<line x1="{}" y1="{}" x2="{}" y2="{}" stroke-width="0.25"/>"#,
                f(x0),
                f(y0),
                f(x1),
                f(y1)
            );
        }
        let label_y = c.y - bh / 2.0 - 0.35;
        let _ = write!(
            s,
            r#"<text x="{}" y="{}" font-family="monospace" font-size="0.9" text-anchor="middle" fill="{SILK}" stroke="none">{}</text>"#,
            f(c.x),
            f(label_y),
            escape(&c.reference)
        );
    }
    s.push_str("</g>");
    s.push_str(r#"<g id="pads">"#);
    for c in &layout.components {
        for p in &c.pads {
            let title = format!(
                "{}.{} {}",
                c.reference,
                p.name,
                p.net.as_deref().unwrap_or("(no net)")
            );
            let through = p.layer == "both";
            let fill = if through { BOTTOM } else { TOP_PAD };
            if p.shape == "circle" {
                let _ = write!(
                    s,
                    r#"<circle cx="{}" cy="{}" r="{}" fill="{fill}" stroke="{TOP}" stroke-width="0.12"><title>{}</title></circle>"#,
                    f(p.x),
                    f(p.y),
                    f(p.w.min(p.h) / 2.0),
                    escape(&title)
                );
            } else {
                let stroke = if through {
                    format!(r#" stroke="{TOP}" stroke-width="0.12""#)
                } else {
                    String::new()
                };
                let _ = write!(
                    s,
                    r#"<rect x="{}" y="{}" width="{}" height="{}" rx="0.08" fill="{fill}"{stroke}><title>{}</title></rect>"#,
                    f(p.x - p.w / 2.0),
                    f(p.y - p.h / 2.0),
                    f(p.w),
                    f(p.h),
                    escape(&title)
                );
            }
            if let Some(d) = p.drill {
                let _ = write!(
                    s,
                    r##"<circle cx="{}" cy="{}" r="{}" fill="#05080b"/>"##,
                    f(p.x),
                    f(p.y),
                    f(d / 2.0)
                );
            }
        }
    }
    s.push_str("</g>");
    s.push_str(r#"<g id="vias">"#);
    for v in &layout.vias {
        let _ = write!(
            s,
            r##"<circle cx="{}" cy="{}" r="{}" fill="#b8bec6"><title>via {}</title></circle><circle cx="{}" cy="{}" r="{}" fill="#05080b"/>"##,
            f(v.x),
            f(v.y),
            f(v.d / 2.0),
            escape(&v.net),
            f(v.x),
            f(v.y),
            f(v.drill / 2.0)
        );
    }
    s.push_str("</g>");
    // Ratsnest for unrouted pads: dashed lines to the nearest pad of the net.
    s.push_str(
        r##"<g id="ratsnest" stroke="#f5bf58" stroke-width="0.1" stroke-dasharray="0.4 0.3">"##,
    );
    for u in &layout.unrouted {
        let pads: Vec<(f64, f64, String)> = layout
            .components
            .iter()
            .flat_map(|c| {
                c.pads
                    .iter()
                    .filter(|p| p.net.as_deref() == Some(u.net.as_str()))
                    .map(move |p| (p.x, p.y, format!("{}.{}", c.reference, p.name)))
            })
            .collect();
        for label in &u.pads {
            let Some(a) = pads.iter().find(|p| &p.2 == label) else {
                continue;
            };
            if let Some(b) = pads
                .iter()
                .filter(|p| !u.pads.contains(&p.2))
                .min_by(|p, q| {
                    let dp = (p.0 - a.0).hypot(p.1 - a.1);
                    let dq = (q.0 - a.0).hypot(q.1 - a.1);
                    dp.total_cmp(&dq)
                })
            {
                let _ = write!(
                    s,
                    r#"<line x1="{}" y1="{}" x2="{}" y2="{}"><title>unrouted {}</title></line>"#,
                    f(a.0),
                    f(a.1),
                    f(b.0),
                    f(b.1),
                    escape(&u.net)
                );
            }
        }
    }
    s.push_str("</g>");
    let _ = write!(
        s,
        r#"<g id="outline"><rect x="0" y="0" width="{}" height="{}" fill="none" stroke="{EDGE}" stroke-width="0.15"/></g>"#,
        f(w),
        f(h)
    );
    s.push_str("</svg>\n");
    s
}
