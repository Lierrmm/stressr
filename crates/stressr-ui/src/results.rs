//! The "Results" page: live dashboard while running, full report afterwards.

use gpui::{Context, Div, FontWeight, div, prelude::*, px, relative, rgb};

use crate::theme::*;
use crate::ui::*;
use crate::{Finished, Root};

fn stat_line(label: &str, value: String) -> Div {
    row()
        .justify_between()
        .child(div().text_size(px(12.)).text_color(rgb(DIM)).child(label.to_string()))
        .child(div().text_size(px(12.)).font_family(MONO).child(value))
}

fn th(text: &str, w: Option<f32>) -> Div {
    let d = div().text_size(px(11.)).text_color(rgb(FAINT)).child(text.to_uppercase());
    match w {
        Some(w) => d.w(px(w)).flex_none().text_right(),
        None => d.flex_1(),
    }
}

fn td(text: String, w: f32, color: u32) -> Div {
    div().w(px(w)).flex_none().text_right().text_size(px(12.)).font_family(MONO).text_color(rgb(color)).child(text)
}

fn status_color(code: u16) -> u32 {
    match code {
        200..=299 => GOOD,
        300..=399 => ACCENT,
        400..=499 => WARN,
        _ => BAD,
    }
}

impl Root {
    pub fn results_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.running() {
            self.live_view(cx).into_any_element()
        } else if let Some(f) = &self.finished {
            self.report_view(f, cx).into_any_element()
        } else {
            self.empty_state(cx).into_any_element()
        }
    }

    fn empty_state(&self, cx: &mut Context<Self>) -> impl IntoElement {
        col()
            .items_center()
            .gap(px(14.))
            .pt(px(120.))
            .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).child("No results yet"))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(rgb(DIM))
                    .child("Start a test and live numbers appear here. Finished runs are kept under History."),
            )
            .child(button("go-setup", "Set up a test", Kind::Primary, true).on_click(cx.listener(|t, _, _, cx| {
                t.page = crate::Page::Setup;
                cx.notify();
            })))
    }

    fn live_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let stopping = self.run.as_ref().is_some_and(|r| r.stopping());
        let p = self.progress.as_ref();
        let (elapsed, planned) = p.map(|p| (p.elapsed.as_secs_f64(), p.planned.as_secs_f64())).unwrap_or((0.0, 0.0));
        let frac = if planned > 0.0 { (elapsed / planned).clamp(0.0, 1.0) as f32 } else { 0.0 };

        let header = row()
            .justify_between()
            .items_center()
            .child(
                col()
                    .gap(px(6.))
                    .child(
                        row()
                            .gap(px(12.))
                            .child(div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).child("Running"))
                            .child(pill(if stopping { "STOPPING" } else { "LIVE" }, ACCENT, ACCENT_DIM)),
                    )
                    .child(div().text_size(px(13.)).text_color(rgb(DIM)).child(self.run_label.clone())),
            )
            .child(
                button("stop", if stopping { "Stopping…" } else { "Stop test" }, Kind::Danger, !stopping)
                    .on_click(cx.listener(|t, _, _, cx| t.stop(cx))),
            );

        let progress = surface()
            .gap(px(10.))
            .child(
                row()
                    .justify_between()
                    .child(div().text_size(px(13.)).font_family(MONO).child(format!(
                        "{} of {}",
                        theme_dur(elapsed),
                        theme_dur(planned)
                    )))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_family(MONO)
                            .text_color(rgb(DIM))
                            .child(format!("{:.0}%", frac * 100.0)),
                    ),
            )
            .child(
                div()
                    .h(px(8.))
                    .w_full()
                    .rounded(px(1.))
                    .bg(rgb(FIELD))
                    .child(div().h_full().w(relative(frac.max(0.005))).rounded(px(1.)).bg(rgb(ACCENT))),
            );

        let (rps, p99, users, planned_users, reqs, failed, inflight) = match p {
            Some(p) => (
                p.rps,
                p.p99_ms.unwrap_or(0.0),
                p.arrivals_started,
                p.arrivals_planned,
                p.requests,
                p.failed,
                p.in_flight,
            ),
            None => (0.0, 0.0, 0, 0, 0, 0, 0),
        };
        let err_pct = if reqs > 0 { failed as f64 / reqs as f64 * 100.0 } else { 0.0 };
        let tiles = row()
            .gap(px(14.))
            .child(tile("Throughput", &format!("{rps:.0}/s"), Some(format!("{} requests so far", count(reqs))), TEXT))
            .child(tile(
                "p99 latency",
                &if p99 > 0.0 { ms(p99) } else { "–".into() },
                Some("last second, approximate".into()),
                TEXT,
            ))
            .child(tile(
                "Users",
                &count(users),
                Some(format!("of {} planned · {inflight} in flight", count(planned_users))),
                TEXT,
            ))
            .child(tile(
                "Errors",
                &count(failed),
                Some(format!("{err_pct:.2}% of requests")),
                if failed == 0 { GOOD } else { BAD },
            ));

        let rps_s: Vec<f64> = self.samples.iter().map(|s| s.rps).collect();
        let p99_s: Vec<f64> = self.samples.iter().map(|s| s.p99_ms).collect();
        let err_s: Vec<f64> = {
            let mut prev = 0u64;
            self.samples
                .iter()
                .map(|s| {
                    let d = s.failed.saturating_sub(prev);
                    prev = s.failed;
                    d as f64
                })
                .collect()
        };
        let charts = row()
            .gap(px(14.))
            .items_start()
            .child(bar_chart(
                "Throughput (requests/s)",
                &rps_s,
                ACCENT,
                150.,
                |v| format!("{v:.0}/s"),
                Some(planned),
                false,
            ))
            .child(bar_chart("p99 latency", &p99_s, WARN, 150., ms, Some(planned), true));
        let charts2 = row().gap(px(14.)).items_start().child(bar_chart(
            "Errors per second",
            &err_s,
            BAD,
            90.,
            |v| format!("{v:.0}"),
            Some(planned),
            true,
        ));

        col().gap(px(20.)).child(header).child(progress).child(tiles).child(charts).child(charts2)
    }

    fn report_view(&self, f: &Finished, cx: &mut Context<Self>) -> impl IntoElement {
        let r = &f.report;
        let m = &f.saved.meta;
        let c = &r.overall.corrected;
        let s = &r.overall.service;

        let header = row()
            .justify_between()
            .items_end()
            .child(
                col()
                    .gap(px(6.))
                    .child(div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).child("Results"))
                    .child(div().text_size(px(13.)).text_color(rgb(DIM)).child(format!(
                        "{}  ·  {}",
                        m.label,
                        when(m.started_unix_ms)
                    ))),
            )
            .child(
                row()
                    .gap(px(8.))
                    .child(
                        button("copy", "Copy summary", Kind::Secondary, true)
                            .on_click(cx.listener(|t, _, _, cx| t.copy_summary(cx))),
                    )
                    .child(
                        button("json", "Save JSON", Kind::Secondary, true)
                            .on_click(cx.listener(|t, _, w, cx| t.save_as(true, w, cx))),
                    )
                    .child(
                        button("csv", "Save CSV", Kind::Secondary, true)
                            .on_click(cx.listener(|t, _, w, cx| t.save_as(false, w, cx))),
                    )
                    .child(button("again", "New test", Kind::Primary, true).on_click(cx.listener(|t, _, _, cx| {
                        t.page = crate::Page::Setup;
                        cx.notify();
                    }))),
            );

        // verdict
        let failed_checks = r.checks.iter().filter(|c| !c.passed).count();
        let (vcolor, vbg, vtitle, vtext) = if r.checks.is_empty() {
            (ACCENT, ACCENT_DIM, "No pass criteria", "This run had no limits set, so there is nothing to pass or fail. Add a max error rate or p99 limit next time.".to_string())
        } else if failed_checks == 0 {
            (GOOD, GOOD_DIM, "Passed", format!("All {} checks are within their limits.", r.checks.len()))
        } else {
            (BAD, BAD_DIM, "Failed", format!("{failed_checks} of {} checks exceeded their limit.", r.checks.len()))
        };
        let mut verdict = banner_shell(vcolor).child(
            col()
                .gap(px(3.))
                .p(px(14.))
                .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(vcolor)).child(vtitle))
                .child(div().text_size(px(12.5)).text_color(rgb(TEXT)).child(vtext)),
        );
        let _ = vbg;
        if r.stopped_early {
            verdict =
                verdict.child(div().flex_1()).child(div().p(px(14.)).child(pill("STOPPED EARLY", WARN, WARN_DIM)));
        }
        // when nothing worked, say so plainly and say why
        let all_failed = r.requests > 0 && r.failed_requests == r.requests;
        let broken = all_failed.then(|| {
            let why = r.error_causes.first().map(|(c, _)| format!("Most common cause: {c}.")).unwrap_or_else(|| {
                "The server answered with errors every time. Check the status codes below.".to_string()
            });
            banner_shell(WARN).child(
                col()
                    .gap(px(3.))
                    .p(px(14.))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child("Every request failed"))
                    .child(div().text_size(px(12.5)).text_color(rgb(TEXT)).child(format!(
                        "{why} The latency numbers below describe the failures, not a working service."
                    ))),
            )
        });

        let tiles = row()
            .gap(px(14.))
            .child(tile("Requests", &count(r.requests), Some(format!("in {}", theme_dur(r.wall.as_secs_f64()))), TEXT))
            .child(tile("Throughput", &format!("{:.0}/s", r.overall.rps), Some("average".into()), TEXT))
            .child(tile(
                "Errors",
                &format!("{:.2}%", r.error_rate_pct),
                Some(format!("{} failed", count(r.failed_requests))),
                if r.failed_requests == 0 { GOOD } else { BAD },
            ))
            .child(tile("p50", &ms_us(c.p50_us), Some("median".into()), TEXT))
            .child(tile("p99", &ms_us(c.p99_us), Some(format!("max {}", ms_us(c.max_us))), TEXT));

        let samples = &f.saved.samples;
        let planned = r.wall.as_secs_f64();
        let rps_s: Vec<f64> = samples.iter().map(|s| s.rps).collect();
        let p99_s: Vec<f64> = samples.iter().map(|s| s.p99_ms).collect();
        let charts = (!samples.is_empty()).then(|| {
            row()
                .gap(px(14.))
                .items_start()
                .child(bar_chart(
                    "Throughput over time",
                    &rps_s,
                    ACCENT,
                    130.,
                    |v| format!("{v:.0}/s"),
                    Some(planned),
                    false,
                ))
                .child(bar_chart("p99 latency over time", &p99_s, WARN, 130., ms, Some(planned), true))
        });

        // status codes
        let total: u64 = r.overall.status.values().sum();
        let mut codes = card("Status codes", Some("How the server answered."));
        if r.overall.status.is_empty() {
            codes = codes.child(div().text_size(px(13.)).text_color(rgb(FAINT)).child("No responses were received."));
        }
        for (code, n) in &r.overall.status {
            let name = if *code == 0 { "no response".to_string() } else { code.to_string() };
            codes = codes.child(share_row(
                &name,
                &format!("{}  ({:.1}%)", count(*n), *n as f64 / total.max(1) as f64 * 100.0),
                *n as f32 / total.max(1) as f32,
                status_color(*code),
            ));
        }

        // why transport-level requests failed
        let causes = (!r.error_causes.is_empty()).then(|| {
            let mut c = card("Why requests failed", Some("Requests that got no response at all."));
            let total_f: u64 = r.error_causes.iter().map(|(_, n)| n).sum();
            for (cause, n) in &r.error_causes {
                c = c.child(share_row(cause, &count(*n), *n as f32 / total_f.max(1) as f32, BAD));
            }
            c
        });

        // latency table
        let lat_row = |name: &str, a: u64, b: u64| {
            row()
                .child(div().flex_1().text_size(px(12.)).text_color(rgb(DIM)).child(name.to_string()))
                .child(td(ms_us(a), 96., TEXT))
                .child(td(ms_us(b), 96., DIM))
        };
        let latency = card(
            "Latency",
            Some("Corrected latency counts waiting behind a slow server; service time is the request alone."),
        )
        .child(row().child(th("", None)).child(th("Corrected", Some(96.))).child(th("Service", Some(96.))))
        .child(lat_row("min", c.min_us, s.min_us))
        .child(lat_row("p50", c.p50_us, s.p50_us))
        .child(lat_row("p90", c.p90_us, s.p90_us))
        .child(lat_row("p99", c.p99_us, s.p99_us))
        .child(lat_row("p99.9", c.p999_us, s.p999_us))
        .child(lat_row("max", c.max_us, s.max_us));

        // per-request table
        let max_p99 = r.by_label.iter().map(|(_, s)| s.corrected.p99_us).max().unwrap_or(1).max(1);
        let mut table = card("Requests", Some("Latency per request, corrected."))
            .child(
                row()
                    .gap(px(10.))
                    .child(th("Request", None))
                    .child(th("Count", Some(70.)))
                    .child(th("Errors", Some(60.)))
                    .child(th("p50", Some(80.)))
                    .child(th("p90", Some(80.)))
                    .child(th("p99", Some(80.)))
                    .child(div().w(px(110.)).flex_none())
                    .child(th("Max", Some(80.))),
            )
            .child(divider());
        for (name, s) in &r.by_label {
            table = table.child(
                row()
                    .gap(px(10.))
                    .h(px(26.))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).child(name.clone()))
                    .child(td(count(s.requests), 70., TEXT))
                    .child(td(count(s.errors), 60., if s.errors > 0 { BAD } else { DIM }))
                    .child(td(ms_us(s.corrected.p50_us), 80., TEXT))
                    .child(td(ms_us(s.corrected.p90_us), 80., TEXT))
                    .child(td(ms_us(s.corrected.p99_us), 80., TEXT))
                    .child(
                        div().w(px(110.)).flex_none().h(px(6.)).rounded(px(1.)).bg(rgb(FIELD)).child(
                            div()
                                .h_full()
                                .w(relative((s.corrected.p99_us as f32 / max_p99 as f32).clamp(0.02, 1.0)))
                                .rounded(px(1.))
                                .bg(rgb(WARN)),
                        ),
                    )
                    .child(td(ms_us(s.corrected.max_us), 80., DIM)),
            );
        }

        // checks
        let checks = (!r.checks.is_empty()).then(|| {
            let mut ch = card("Pass criteria", None);
            for k in &r.checks {
                ch = ch.child(
                    row()
                        .gap(px(12.))
                        .child(if k.passed { pill("PASS", GOOD, GOOD_DIM) } else { pill("FAIL", BAD, BAD_DIM) })
                        .child(div().flex_1().text_size(px(13.)).child(k.name.clone()))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_family(MONO)
                                .text_color(rgb(DIM))
                                .child(format!("limit {}   actual {:.2}", k.limit, k.actual)),
                        ),
                );
            }
            ch
        });

        // details
        let mut details = card("Details", None)
            .child(stat_line("Users started", count(r.vus_started)))
            .child(stat_line("Users completed", count(r.vus_completed)))
            .child(stat_line("Users aborted", count(r.vus_aborted)))
            .child(stat_line("Failed checks (expect)", count(r.expect_failures)))
            .child(stat_line("Capture failures", count(r.capture_failures)));
        if r.hook_errors > 0 {
            details = details.child(stat_line("Hook errors", count(r.hook_errors)));
        }
        for (k, v) in &r.counters {
            details = details.child(stat_line(k, format!("{v}")));
        }

        col()
            .gap(px(20.))
            .child(header)
            .child(verdict)
            .children(broken)
            .child(tiles)
            .children(charts)
            .child(
                row()
                    .gap(px(20.))
                    .items_start()
                    .child(col().flex_1().gap(px(20.)).child(latency).child(codes).children(causes))
                    .child(col().flex_1().gap(px(20.)).children(checks).child(details)),
            )
            .child(table)
    }
}

fn theme_dur(secs: f64) -> String {
    duration(secs)
}
