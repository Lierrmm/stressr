//! Side-by-side comparison of two saved runs.

use gpui::{Context, Div, FontWeight, div, prelude::*, px, rgb};

use crate::theme::*;
use crate::ui::*;
use crate::{Finished, Page, Root};

/// Colours a change: green when it moved the good way by more than 2%, red when it got worse.
fn change(base: f64, cand: f64, lower_is_better: bool) -> Div {
    if base <= 0.0 && cand <= 0.0 {
        return div().text_size(px(12.)).font_family(MONO).text_color(rgb(FAINT)).child("–");
    }
    if base <= 0.0 {
        return div().text_size(px(12.)).font_family(MONO).text_color(rgb(WARN)).child("new");
    }
    let pct = (cand - base) / base * 100.0;
    let better = if lower_is_better { pct < 0.0 } else { pct > 0.0 };
    let color = if pct.abs() < 2.0 {
        DIM
    } else if better {
        GOOD
    } else {
        BAD
    };
    let arrow = if pct.abs() < 0.05 {
        ""
    } else if pct > 0.0 {
        "▲ "
    } else {
        "▼ "
    };
    div()
        .text_size(px(12.))
        .font_family(MONO)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(color))
        .child(format!("{arrow}{:+.1}%", pct))
}

/// Change in a percentage (error rate), shown in points because a % of 0 is meaningless.
fn change_points(base: f64, cand: f64) -> Div {
    let d = cand - base;
    let color = if d.abs() < 0.05 {
        DIM
    } else if d < 0.0 {
        GOOD
    } else {
        BAD
    };
    let arrow = if d.abs() < 0.05 {
        ""
    } else if d > 0.0 {
        "▲ "
    } else {
        "▼ "
    };
    div()
        .text_size(px(12.))
        .font_family(MONO)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(color))
        .child(format!("{arrow}{d:+.2} pts"))
}

fn cell(text: String, w: f32, color: u32) -> Div {
    div().w(px(w)).flex_none().text_right().text_size(px(12.)).font_family(MONO).text_color(rgb(color)).child(text)
}

fn head(text: &str, w: f32) -> Div {
    div().w(px(w)).flex_none().text_right().text_size(px(11.)).text_color(rgb(FAINT)).child(text.to_uppercase())
}

fn run_card(role: &str, f: &Finished) -> Div {
    let m = &f.saved.meta;
    let verdict = if !m.has_checks {
        pill("NO CHECKS", DIM, SURFACE_HI)
    } else if m.passed {
        pill("PASS", GOOD, GOOD_DIM)
    } else {
        pill("FAIL", BAD, BAD_DIM)
    };
    surface()
        .flex_1()
        .gap(px(8.))
        .child(row().justify_between().child(caption(role)).child(verdict))
        .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).truncate().child(m.label.clone()))
        .child(div().text_size(px(12.)).text_color(rgb(DIM)).child(format!(
            "{}  ·  {} requests  ·  {}",
            when(m.started_unix_ms),
            count(m.requests),
            duration(m.wall_secs)
        )))
}

impl Root {
    pub fn compare_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let header = row()
            .justify_between()
            .items_end()
            .child(
                col()
                    .gap(px(4.))
                    .child(div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).child("Compare runs"))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(DIM))
                            .child("Baseline is the older run. Green means the candidate is better."),
                    ),
            )
            .child(button("back-history", "Back to history", Kind::Secondary, true).on_click(cx.listener(
                |t, _, _, cx| {
                    t.page = Page::History;
                    cx.notify();
                },
            )));
        let Some((a, b)) = &self.compare else {
            return col().gap(px(24.)).child(header);
        };
        let (ra, rb) = (&a.report, &b.report);
        let (ca, cb) = (&ra.overall.corrected, &rb.overall.corrected);

        let metric = |name: &str, va: String, vb: String, base: f64, cand: f64, lower: bool| {
            row()
                .gap(px(10.))
                .h(px(32.))
                .child(div().flex_1().text_size(px(13.)).child(name.to_string()))
                .child(cell(va, 110., DIM))
                .child(cell(vb, 110., TEXT))
                .child(row().w(px(100.)).flex_none().justify_end().child(change(base, cand, lower)))
        };
        let us = |v: u64| v as f64;
        let overview = card("Overview", Some("Corrected latency, from the intended start of each request."))
            .child(
                row()
                    .gap(px(10.))
                    .child(div().flex_1())
                    .child(head("Baseline", 110.))
                    .child(head("Candidate", 110.))
                    .child(head("Change", 100.)),
            )
            .child(divider())
            .child(metric(
                "Requests",
                count(ra.requests),
                count(rb.requests),
                ra.requests as f64,
                rb.requests as f64,
                false,
            ))
            .child(metric(
                "Throughput",
                format!("{:.0}/s", ra.overall.rps),
                format!("{:.0}/s", rb.overall.rps),
                ra.overall.rps,
                rb.overall.rps,
                false,
            ))
            .child(
                row()
                    .gap(px(10.))
                    .h(px(32.))
                    .child(div().flex_1().text_size(px(13.)).child("Error rate"))
                    .child(cell(format!("{:.2}%", ra.error_rate_pct), 110., DIM))
                    .child(cell(format!("{:.2}%", rb.error_rate_pct), 110., TEXT))
                    .child(
                        row()
                            .w(px(100.))
                            .flex_none()
                            .justify_end()
                            .child(change_points(ra.error_rate_pct, rb.error_rate_pct)),
                    ),
            )
            .child(metric("p50", ms_us(ca.p50_us), ms_us(cb.p50_us), us(ca.p50_us), us(cb.p50_us), true))
            .child(metric("p90", ms_us(ca.p90_us), ms_us(cb.p90_us), us(ca.p90_us), us(cb.p90_us), true))
            .child(metric("p99", ms_us(ca.p99_us), ms_us(cb.p99_us), us(ca.p99_us), us(cb.p99_us), true))
            .child(metric("p99.9", ms_us(ca.p999_us), ms_us(cb.p999_us), us(ca.p999_us), us(cb.p999_us), true))
            .child(metric("max", ms_us(ca.max_us), ms_us(cb.max_us), us(ca.max_us), us(cb.max_us), true));

        // per-request p99
        let mut names: Vec<&String> = ra.by_label.iter().map(|(n, _)| n).collect();
        for (n, _) in &rb.by_label {
            if !names.contains(&n) {
                names.push(n);
            }
        }
        let mut per = card("Requests", Some("p99 for each request."))
            .child(
                row()
                    .gap(px(10.))
                    .child(div().flex_1())
                    .child(head("Baseline", 110.))
                    .child(head("Candidate", 110.))
                    .child(head("Change", 100.)),
            )
            .child(divider());
        for n in names {
            let pa = ra.label(n).map(|s| s.corrected.p99_us);
            let pb = rb.label(n).map(|s| s.corrected.p99_us);
            per = per.child(
                row()
                    .gap(px(10.))
                    .h(px(30.))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).child(n.clone()))
                    .child(cell(pa.map(ms_us).unwrap_or_else(|| "–".into()), 110., DIM))
                    .child(cell(pb.map(ms_us).unwrap_or_else(|| "–".into()), 110., TEXT))
                    .child(row().w(px(100.)).flex_none().justify_end().child(match (pa, pb) {
                        (Some(x), Some(y)) => change(x as f64, y as f64, true),
                        _ => div().text_size(px(12.)).text_color(rgb(FAINT)).child("–"),
                    })),
            );
        }

        let series = |f: &Finished| -> Vec<f64> { f.saved.samples.iter().map(|s| s.p99_ms).collect() };
        let charts = row()
            .gap(px(14.))
            .items_start()
            .child(bar_chart(
                "Baseline p99 over time",
                &series(a),
                0x7d86a0,
                120.,
                ms,
                Some(ra.wall.as_secs_f64()),
                true,
            ))
            .child(bar_chart("Candidate p99 over time", &series(b), WARN, 120., ms, Some(rb.wall.as_secs_f64()), true));

        col()
            .gap(px(20.))
            .child(header)
            .child(row().gap(px(14.)).child(run_card("Baseline", a)).child(run_card("Candidate", b)))
            .child(overview)
            .child(charts)
            .child(per)
    }
}
