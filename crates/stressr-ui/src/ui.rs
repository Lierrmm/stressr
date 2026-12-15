//! Reusable building blocks: buttons, cards, chips, stat tiles, charts.

use gpui::{AnyElement, Div, ElementId, FontWeight, SharedString, Stateful, div, prelude::*, px, relative, rgb, rgba};

use crate::theme::*;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

pub fn button(id: impl Into<ElementId>, text: &str, kind: Kind, enabled: bool) -> Stateful<Div> {
    let (bg, fg, border) = match kind {
        Kind::Primary => (ACCENT, 0x0a1018, ACCENT),
        Kind::Secondary => (SURFACE, TEXT, BORDER_HI),
        Kind::Ghost => (BG, DIM, BG),
        Kind::Danger => (SURFACE, BAD, BORDER_HI),
    };
    let b = div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .px(px(12.))
        .h(px(30.))
        .rounded(px(3.))
        .border_1()
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .child(text.to_string());
    if enabled {
        let hover_bg = match kind {
            Kind::Primary => 0x5b9de2,
            Kind::Secondary => SURFACE_HI,
            Kind::Ghost => SURFACE_HI,
            Kind::Danger => SURFACE_HI,
        };
        let b = if kind == Kind::Ghost { b } else { b.bg(rgb(bg)) };
        b.text_color(rgb(fg)).border_color(rgb(border)).cursor_pointer().hover(move |s| s.bg(rgb(hover_bg)))
    } else {
        let b = if kind == Kind::Ghost { b } else { b.bg(rgb(SURFACE)) };
        b.text_color(rgb(FAINT)).border_color(if kind == Kind::Ghost { rgb(BG) } else { rgb(BORDER) })
    }
}

/// A titled card. Children are added by the caller.
pub fn card(title: &str, subtitle: Option<&str>) -> Div {
    let mut head = col().gap(px(2.)).child(
        div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child(title.to_string()),
    );
    if let Some(s) = subtitle {
        head = head.child(div().text_size(px(12.)).text_color(rgb(DIM)).child(s.to_string()));
    }
    col().gap(px(14.)).p(px(18.)).bg(rgb(SURFACE)).border_1().border_color(rgb(BORDER)).rounded(px(3.)).child(head)
}

/// A bare surface without a heading.
pub fn surface() -> Div {
    col().p(px(18.)).bg(rgb(SURFACE)).border_1().border_color(rgb(BORDER)).rounded(px(3.))
}

pub fn label_over(text: &str, hint: Option<&str>, field: impl IntoElement) -> Div {
    let mut l = row().gap(px(8.)).child(div().text_size(px(12.)).text_color(rgb(DIM)).child(text.to_string()));
    if let Some(h) = hint {
        l = l.child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(h.to_string()));
    }
    col().gap(px(6.)).child(l).child(field)
}

pub fn pill(text: &str, fg: u32, bg: u32) -> Div {
    div()
        .px(px(7.))
        .py(px(1.))
        .rounded(px(2.))
        .bg(rgb(bg))
        .border_1()
        .border_color(rgba((fg << 8) | 0x55))
        .text_color(rgb(fg))
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .whitespace_nowrap()
        .child(text.to_string())
}

/// A flat message panel with a coloured edge on the left. Add the content as children.
pub fn banner_shell(color: u32) -> Div {
    row()
        .items_stretch()
        .bg(rgb(SURFACE))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded(px(3.))
        .overflow_hidden()
        .child(div().w(px(3.)).flex_none().bg(rgb(color)))
}

pub fn dot(color: u32) -> Div {
    div().size(px(7.)).rounded_full().bg(rgb(color)).flex_none()
}

/// Selectable chip (presets such as `10` or `1m`).
pub fn chip(id: impl Into<ElementId>, text: &str, selected: bool) -> Stateful<Div> {
    let c = div()
        .id(id)
        .px(px(10.))
        .h(px(26.))
        .flex()
        .items_center()
        .rounded(px(3.))
        .border_1()
        .text_size(px(12.))
        .cursor_pointer()
        .child(text.to_string());
    if selected {
        c.bg(rgb(ACCENT_DIM)).border_color(rgb(ACCENT)).text_color(rgb(ACCENT))
    } else {
        c.bg(rgb(FIELD))
            .border_color(rgb(BORDER))
            .text_color(rgb(DIM))
            .hover(|s| s.border_color(rgb(BORDER_HI)).text_color(rgb(TEXT)))
    }
}

/// Segmented control entry.
pub fn segment(id: impl Into<ElementId>, text: &str, selected: bool) -> Stateful<Div> {
    let s = div()
        .id(id)
        .px(px(16.))
        .h(px(30.))
        .flex()
        .items_center()
        .rounded(px(3.))
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .child(text.to_string());
    if selected {
        s.bg(rgb(SURFACE_HI)).text_color(rgb(TEXT)).border_1().border_color(rgb(BORDER_HI))
    } else {
        s.text_color(rgb(DIM)).hover(|s| s.text_color(rgb(TEXT)))
    }
}

pub fn segmented(children: Vec<AnyElement>) -> Div {
    let mut d = row().gap(px(2.)).p(px(3.)).bg(rgb(FIELD)).border_1().border_color(rgb(BORDER)).rounded(px(3.));
    for c in children {
        d = d.child(c);
    }
    d
}

/// A KPI tile: caption, large value, optional sub line.
pub fn tile(title: &str, value: &str, sub: Option<String>, color: u32) -> Div {
    let mut t = col()
        .flex_1()
        .min_w(px(150.))
        .gap(px(6.))
        .p(px(16.))
        .bg(rgb(SURFACE))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded(px(3.))
        .child(caption(title))
        .child(
            div()
                .text_size(px(26.))
                .font_weight(FontWeight::SEMIBOLD)
                .font_family(MONO)
                .text_color(rgb(color))
                .child(value.to_string()),
        );
    if let Some(s) = sub {
        t = t.child(div().text_size(px(12.)).text_color(rgb(DIM)).child(s));
    }
    t
}

/// Shrinks a series to at most `n` points (max for latency-like data, mean for rates).
pub fn downsample(v: &[f64], n: usize, use_max: bool) -> Vec<f64> {
    if v.len() <= n || n == 0 {
        return v.to_vec();
    }
    let size = v.len() as f64 / n as f64;
    (0..n)
        .map(|i| {
            let a = (i as f64 * size) as usize;
            let b = (((i + 1) as f64 * size) as usize).clamp(a + 1, v.len());
            let s = &v[a..b];
            if use_max { s.iter().cloned().fold(0.0, f64::max) } else { s.iter().sum::<f64>() / s.len() as f64 }
        })
        .collect()
}

/// Bar chart drawn with plain elements. `fmt` formats the axis maximum.
pub fn bar_chart(
    title: &str,
    values: &[f64],
    color: u32,
    height: f32,
    fmt: fn(f64) -> String,
    x_total_secs: Option<f64>,
    use_max: bool,
) -> Div {
    let data = downsample(values, 90, use_max);
    let max = data.iter().cloned().fold(0.0, f64::max).max(f64::MIN_POSITIVE);
    let nice = nice_max(max);
    let mut bars = row().items_end().gap(px(2.)).size_full().absolute().top_0().left_0();
    let last = data.len().saturating_sub(1);
    let n = data.len().max(1) as f64;
    for (i, v) in data.iter().enumerate() {
        let frac = (v / nice).clamp(0.0, 1.0) as f32;
        let at = x_total_secs.map(|t| format!("{:.0}s", i as f64 * t / n)).unwrap_or_else(|| format!("#{}", i + 1));
        let text: SharedString = format!("{at}   {}", fmt(*v)).into();
        // The whole column is the hover target, not just the filled part of the bar.
        // A label that only shows while this column is hovered. It does not depend on tooltip timing.
        let label = div()
            .absolute()
            .top(px(-30.))
            .when(i * 2 < data.len(), |d| d.left_0())
            .when(i * 2 >= data.len(), |d| d.right_0())
            .px(px(10.))
            .py(px(5.))
            .rounded(px(3.))
            .bg(rgb(SURFACE_HI))
            .border_1()
            .border_color(rgb(BORDER_HI))
            .text_size(px(12.))
            .font_family(MONO)
            .text_color(rgb(TEXT))
            .whitespace_nowrap()
            .invisible()
            .group_hover("col", |s| s.visible())
            .child(text.clone());
        bars = bars.child(
            div()
                .id(("bar", i))
                .group("col")
                .relative()
                .flex_1()
                .h_full()
                .flex()
                .items_end()
                .rounded_t(px(1.))
                .hover(|s| s.bg(rgb(0x23262c)))
                .child(label)
                .child(
                    div().w_full().h(relative(frac.max(0.01))).rounded_t(px(1.)).bg(rgb(color)).opacity(if i == last {
                        1.0
                    } else {
                        0.8
                    }),
                ),
        );
    }
    let mut plot = div().relative().w_full().h(px(height)).border_b_1().border_color(rgb(BORDER_HI));
    for k in 1..4 {
        plot = plot.child(
            div().absolute().left_0().w_full().h(px(1.)).top(px(height * k as f32 / 4.0)).bg(rgb(BORDER)).opacity(0.7),
        );
    }
    let bars = plot.child(bars);
    let mut axis = row().justify_between().text_size(px(11.)).text_color(rgb(FAINT)).child("0s");
    if let Some(t) = x_total_secs {
        axis = axis.child(duration(t));
    } else {
        axis = axis.child("");
    }
    surface()
        .flex_1()
        .min_w(px(280.))
        .gap(px(10.))
        .child(
            row()
                .justify_between()
                .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(title.to_string()))
                .child(
                    div().text_size(px(12.)).font_family(MONO).text_color(rgb(DIM)).child(format!("max {}", fmt(nice))),
                ),
        )
        .child(bars)
        .child(axis)
}

fn nice_max(v: f64) -> f64 {
    if v <= 0.0 {
        return 1.0;
    }
    let p = 10f64.powf(v.log10().floor());
    for m in [1.0, 1.5, 2.0, 3.0, 5.0, 7.5, 10.0] {
        if v <= m * p {
            return m * p;
        }
    }
    10.0 * p
}

/// Horizontal share bar (0..=1) with a label on the left and a value on the right.
pub fn share_row(label: &str, value: &str, frac: f32, color: u32) -> Div {
    col()
        .gap(px(5.))
        .child(
            row()
                .justify_between()
                .child(div().text_size(px(12.)).text_color(rgb(TEXT)).child(label.to_string()))
                .child(div().text_size(px(12.)).font_family(MONO).text_color(rgb(DIM)).child(value.to_string())),
        )
        .child(
            div()
                .h(px(6.))
                .w_full()
                .rounded(px(1.))
                .bg(rgb(FIELD))
                .child(div().h_full().w(relative(frac.clamp(0.0, 1.0).max(0.004))).rounded(px(1.)).bg(rgb(color))),
        )
}

pub fn divider() -> Div {
    div().h(px(1.)).w_full().bg(rgb(BORDER))
}
