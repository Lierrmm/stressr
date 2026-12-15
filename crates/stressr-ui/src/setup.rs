//! The "New test" page: quick test builder and scenario file mode.

use gpui::{Anchor, Context, Div, Entity, FontWeight, Stateful, anchored, deferred, div, prelude::*, px, rgb};

use crate::input::TextInput;
use crate::spec::{self, Method};
use crate::theme::*;
use crate::ui::*;
use crate::{Mode, Root, Tone};

fn field(e: &Entity<TextInput>) -> Div {
    row().w_full().child(e.clone())
}

fn small_field(e: &Entity<TextInput>, width: f32) -> Div {
    row().w(px(width)).flex_none().child(e.clone())
}

fn method_color(m: Method) -> (u32, u32) {
    match m {
        Method::Get => (GOOD, GOOD_DIM),
        Method::Post => (ACCENT, ACCENT_DIM),
        Method::Put | Method::Patch => (WARN, WARN_DIM),
        Method::Delete => (BAD, BAD_DIM),
    }
}

fn checkbox(id: &'static str, checked: bool, text: &str) -> Stateful<Div> {
    let mut b = div().size(px(18.)).flex_none().rounded(px(3.)).border_1().flex().items_center().justify_center();
    b = if checked {
        b.bg(rgb(ACCENT)).border_color(rgb(ACCENT)).child(div().size(px(8.)).rounded(px(2.)).bg(rgb(0x0a1018)))
    } else {
        b.bg(rgb(FIELD)).border_color(rgb(BORDER_HI))
    };
    row().id(id).gap(px(10.)).items_start().cursor_pointer().child(b).child(
        div().flex_1().min_w_0().text_size(px(12.)).text_color(rgb(DIM)).line_height(px(18.)).child(text.to_string()),
    )
}

fn note_banner(tone: Tone, text: &str) -> Div {
    let (fg, bg) = match tone {
        Tone::Info => (TEXT, SURFACE_HI),
        Tone::Good => (GOOD, GOOD_DIM),
        Tone::Bad => (BAD, BAD_DIM),
        Tone::Warn => (WARN, WARN_DIM),
    };
    div()
        .px(px(12.))
        .py(px(9.))
        .rounded(px(3.))
        .bg(rgb(bg))
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(rgb(fg))
        .child(text.to_string())
}

impl Root {
    pub fn setup_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.running();
        let header = row()
            .justify_between()
            .items_end()
            .child(
                col()
                    .gap(px(4.))
                    .child(div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).child("New test"))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(DIM))
                            .child("Describe the traffic, run it, read the verdict."),
                    ),
            )
            .child(segmented(vec![
                segment("mode-quick", "Quick test", self.mode == Mode::Quick)
                    .on_click(cx.listener(|t, _, _, cx| {
                        t.mode = Mode::Quick;
                        t.notes.clear();
                        t.consent = false;
                        cx.notify();
                    }))
                    .into_any_element(),
                segment("mode-file", "Scenario file", self.mode == Mode::File)
                    .on_click(cx.listener(|t, _, _, cx| {
                        t.mode = Mode::File;
                        t.notes.clear();
                        t.consent = false;
                        cx.notify();
                    }))
                    .into_any_element(),
            ]));
        let _ = running;
        let body = match self.mode {
            Mode::Quick => self.quick_form(cx).into_any_element(),
            Mode::File => self.file_form(cx).into_any_element(),
        };
        col().gap(px(24.)).child(header).child(body)
    }

    fn consent_row(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let remote = match self.mode {
            Mode::Quick => self.needs_consent(cx),
            Mode::File => {
                let o = self.target_override.read(cx).text().to_string();
                if o.trim().is_empty() {
                    self.file_summary.as_ref().is_some_and(|s| !spec::is_local(&s.target))
                } else {
                    !spec::is_local(&o)
                }
            }
        };
        remote.then(|| {
            checkbox(
                "consent",
                self.consent,
                "I own this site or have permission to load test it. Load tests can disrupt services and trigger abuse protection.",
            )
            .on_click(cx.listener(|t, _, _, cx| {
                t.consent = !t.consent;
                cx.notify();
            }))
        })
    }

    fn notes_view(&self) -> Div {
        let mut d = col().gap(px(8.));
        for n in &self.notes {
            d = d.child(note_banner(n.tone, &n.text));
        }
        d
    }

    fn quick_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rate_text = self.rate.read(cx).text().trim().to_string();
        let dur_text = self.duration.read(cx).text().trim().to_string();
        let ramp_text = self.ramp.read(cx).text().trim().to_string();

        // --- target
        let target = card("Target", Some("The site to load. https:// is assumed when you leave it out."))
            .child(label_over("Site", None, field(&self.site)));

        // --- requests
        let mut reqs = card("Requests", Some("Every simulated user runs these in order."));
        let n = self.requests.len();
        for (i, r) in self.requests.iter().enumerate() {
            let (fg, bg) = method_color(r.method);
            let menu_open = self.method_menu == Some(i);
            let mut method_btn = div().relative().flex_none().child(
                div()
                    .id(("method", i))
                    .w(px(86.))
                    .h(px(34.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .rounded(px(3.))
                    .bg(rgb(bg))
                    .border_1()
                    .border_color(rgb(if menu_open { fg } else { bg }))
                    .text_color(rgb(fg))
                    .text_size(px(12.))
                    .font_weight(FontWeight::BOLD)
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.85))
                    .child(r.method.label())
                    .child(div().text_size(px(9.)).child("▾"))
                    .on_click(cx.listener(move |t, _, _, cx| {
                        t.method_menu = if t.method_menu == Some(i) { None } else { Some(i) };
                        cx.notify();
                    })),
            );
            if menu_open {
                let mut menu = col()
                    .mt(px(38.))
                    .w(px(120.))
                    .p(px(4.))
                    .gap(px(2.))
                    .bg(rgb(SURFACE_HI))
                    .border_1()
                    .border_color(rgb(BORDER_HI))
                    .rounded(px(3.))
                    .shadow_lg()
                    .occlude()
                    .on_mouse_down_out(cx.listener(|t, _, _, cx| {
                        t.method_menu = None;
                        cx.notify();
                    }));
                for (k, m) in Method::ALL.iter().enumerate() {
                    let m = *m;
                    let (mfg, _) = method_color(m);
                    menu = menu.child(
                        row()
                            .id(("method-opt", i * 10 + k))
                            .h(px(30.))
                            .px(px(10.))
                            .rounded(px(3.))
                            .cursor_pointer()
                            .text_size(px(12.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(mfg))
                            .bg(rgb(if m == r.method { ACCENT_DIM } else { SURFACE_HI }))
                            .hover(|s| s.bg(rgb(0x272a30)))
                            .child(m.label())
                            .on_click(cx.listener(move |t, _, _, cx| {
                                t.requests[i].method = m;
                                t.method_menu = None;
                                cx.notify();
                            })),
                    );
                }
                method_btn = method_btn.child(deferred(anchored().anchor(Anchor::TopLeft).child(menu)));
            }
            let mut line = row().gap(px(8.)).child(method_btn);
            line = line.child(field(&r.path));
            line =
                line.child(button(("rm-req", i), "×", Kind::Ghost, n > 1).on_click(cx.listener(move |t, _, _, cx| {
                    if t.requests.len() > 1 {
                        t.requests.remove(i);
                        cx.notify();
                    }
                })));
            let mut block = col().gap(px(8.)).child(line);
            if r.method.has_body() {
                block = block.child(row().pl(px(86.)).child(field(&r.body)));
            }
            reqs = reqs.child(block);
        }
        reqs = reqs.child(
            row()
                .justify_between()
                .child(button("add-req", "+ Add request", Kind::Secondary, true).on_click(cx.listener(
                    |t, _, w, cx| {
                        t.add_request(Method::Get, "/", w, cx);
                        cx.notify();
                    },
                )))
                .child(
                    row()
                        .gap(px(8.))
                        .child(div().text_size(px(12.)).text_color(rgb(DIM)).child("Think time between requests"))
                        .child(small_field(&self.think, 64.))
                        .child(div().text_size(px(12.)).text_color(rgb(FAINT)).child("s")),
                ),
        );

        // --- headers
        let mut hdrs = card("Headers", Some("Sent with every request. Use this for authentication."));
        for (i, h) in self.headers.iter().enumerate() {
            hdrs = hdrs.child(
                row()
                    .gap(px(8.))
                    .child(row().w(px(200.)).flex_none().child(h.name.clone()))
                    .child(field(&h.value))
                    .child(button(("rm-hdr", i), "×", Kind::Ghost, true).on_click(cx.listener(move |t, _, _, cx| {
                        t.headers.remove(i);
                        cx.notify();
                    }))),
            );
        }
        hdrs = hdrs.child(
            row()
                .gap(px(8.))
                .child(button("add-hdr", "+ Add header", Kind::Secondary, true).on_click(cx.listener(|t, _, w, cx| {
                    t.add_header("", w, cx);
                    cx.notify();
                })))
                .child(button("add-auth", "+ Authorization", Kind::Ghost, true).on_click(cx.listener(
                    |t, _, w, cx| {
                        t.add_header("Authorization", w, cx);
                        cx.notify();
                    },
                ))),
        );

        // --- load
        let preset_row = |title: &'static str,
                          values: &'static [&'static str],
                          current: String,
                          field_e: Entity<TextInput>,
                          cx: &mut Context<Self>| {
            let mut chips = row().gap(px(6.)).flex_wrap();
            for (i, v) in values.iter().enumerate() {
                let value = *v;
                let selected = current == value || (value == "none" && current.is_empty());
                let fe = field_e.clone();
                chips = chips.child(chip((title, i), value, selected).on_click(cx.listener(move |t, _, w, cx| {
                    let text = if value == "none" { "" } else { value };
                    t.set_field(&fe, text, w, cx);
                })));
            }
            chips
        };
        let load = card("Load", Some("How many new users arrive each second, and for how long."))
            .child(label_over(
                "Arrival rate",
                Some("new users per second"),
                col().gap(px(8.)).child(field(&self.rate)).child(preset_row(
                    "rate",
                    &["1", "5", "10", "25", "50", "100"],
                    rate_text,
                    self.rate.clone(),
                    cx,
                )),
            ))
            .child(label_over(
                "Duration",
                Some("e.g. 30s, 5m, 1h"),
                col().gap(px(8.)).child(field(&self.duration)).child(preset_row(
                    "dur",
                    &["30s", "1m", "5m", "15m", "30m"],
                    dur_text,
                    self.duration.clone(),
                    cx,
                )),
            ))
            .child(label_over(
                "Ramp-up",
                Some("grow from 1 user/s to the rate first"),
                col().gap(px(8.)).child(field(&self.ramp)).child(preset_row(
                    "ramp",
                    &["none", "10s", "30s", "1m", "5m"],
                    ramp_text,
                    self.ramp.clone(),
                    cx,
                )),
            ));

        // --- criteria
        let criteria =
            card("Pass criteria", Some("The test fails when a limit is exceeded. Leave a field empty to skip it."))
                .child(
                    row()
                        .gap(px(12.))
                        .child(label_over("Max error rate", Some("%"), field(&self.max_error)).flex_1())
                        .child(label_over("Max p99 latency", Some("ms"), field(&self.p99)).flex_1()),
                );

        row()
            .gap(px(20.))
            .items_start()
            .child(col().flex_1().min_w_0().gap(px(20.)).child(target).child(reqs).child(hdrs))
            .child(col().w(px(360.)).flex_none().gap(px(20.)).child(load).child(criteria))
    }

    fn file_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.running();
        let src =
            card("Scenario file", Some("A YAML scenario: phases, scenarios, checks. See the README for the format."))
                .child(label_over(
                    "File",
                    None,
                    row().gap(px(8.)).child(field(&self.path)).child(
                        button("open", "Open…", Kind::Secondary, !running)
                            .on_click(cx.listener(|t, _, w, cx| t.open_file(w, cx))),
                    ),
                ))
                .child(
                    row()
                        .gap(px(12.))
                        .child(
                            label_over("Environment", Some("config.environments name"), field(&self.environment))
                                .flex_1(),
                        )
                        .child(
                            label_over("Override target", Some("replaces config.target"), field(&self.target_override))
                                .flex_1(),
                        ),
                )
                .child(
                    row()
                        .gap(px(8.))
                        .child(
                            button("validate", "Validate", Kind::Secondary, !running)
                                .on_click(cx.listener(|t, _, _, cx| t.validate_file(cx))),
                        )
                        .child(
                            button("edit", "Edit in editor", Kind::Ghost, true)
                                .on_click(cx.listener(|t, _, _, cx| t.open_in_editor(cx))),
                        )
                        .child(
                            button("har", "Import HAR…", Kind::Ghost, !running)
                                .on_click(cx.listener(|t, _, w, cx| t.import_har(w, cx))),
                        ),
                );

        let mut plan = card("Plan", Some("What this file will do."));
        match &self.file_summary {
            None => {
                plan = plan.child(
                    div().text_size(px(13.)).text_color(rgb(FAINT)).child("Open or validate a file to see its plan."),
                );
            }
            Some(s) => {
                plan = plan
                    .child(
                        row()
                            .gap(px(24.))
                            .child(
                                col()
                                    .gap(px(2.))
                                    .child(caption("Target"))
                                    .child(div().text_size(px(13.)).font_family(MONO).child(s.target.clone())),
                            )
                            .child(
                                col()
                                    .gap(px(2.))
                                    .child(caption("Duration"))
                                    .child(div().text_size(px(13.)).font_family(MONO).child(theme_duration(s.seconds))),
                            )
                            .child(
                                col().gap(px(2.)).child(caption("Users")).child(
                                    div()
                                        .text_size(px(13.))
                                        .font_family(MONO)
                                        .child(format!("≈ {}", count(s.users.round() as u64))),
                                ),
                            ),
                    )
                    .child(divider())
                    .child(caption("Phases"));
                for p in &s.phases {
                    plan = plan.child(div().text_size(px(12.)).font_family(MONO).text_color(rgb(DIM)).child(p.clone()));
                }
                plan = plan.child(divider()).child(caption("Scenarios"));
                for (name, weight, steps) in &s.scenarios {
                    plan = plan.child(
                        row().justify_between().child(div().text_size(px(13.)).child(name.clone())).child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(DIM))
                                .child(format!("weight {weight} · {steps} step{}", if *steps == 1 { "" } else { "s" })),
                        ),
                    );
                }
                for w in &s.warnings {
                    plan = plan.child(note_banner(Tone::Warn, w));
                }
            }
        }

        row()
            .gap(px(20.))
            .items_start()
            .child(col().flex_1().min_w_0().gap(px(20.)).child(src))
            .child(col().w(px(420.)).flex_none().gap(px(20.)).child(plan))
    }
}

impl Root {
    /// Sticky bar under the form: estimate, confirmation, messages and the Start button.
    pub fn setup_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.running();
        let spec = self.spec(cx);
        let summary = match self.mode {
            Mode::Quick => {
                let est = spec.estimate().filter(|_| spec.validate().is_ok());
                match est {
                    Some(e) => col().gap(px(2.)).child(caption("This run will send about")).child(
                        row()
                            .gap(px(10.))
                            .items_baseline()
                            .child(
                                div()
                                    .text_size(px(20.))
                                    .font_family(MONO)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("{} requests", count(e.requests.round() as u64))),
                            )
                            .child(div().text_size(px(12.)).text_color(rgb(DIM)).child(format!(
                                "from ~{} users over {}",
                                count(e.users.round() as u64),
                                theme_duration(e.seconds)
                            ))),
                    ),
                    None => col().gap(px(2.)).child(caption("Estimate")).child(
                        div().text_size(px(13.)).text_color(rgb(FAINT)).child("Fill in the site, rate and duration."),
                    ),
                }
            }
            Mode::File => match &self.file_summary {
                Some(s) => col().gap(px(2.)).child(caption("This file will run for")).child(
                    row()
                        .gap(px(10.))
                        .items_baseline()
                        .child(
                            div()
                                .text_size(px(20.))
                                .font_family(MONO)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(theme_duration(s.seconds)),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(DIM))
                                .child(format!("about {} users", count(s.users.round() as u64))),
                        ),
                ),
                None => col()
                    .gap(px(2.))
                    .child(caption("Estimate"))
                    .child(div().text_size(px(13.)).text_color(rgb(FAINT)).child("Open a scenario file first.")),
            },
        };
        let mut middle = col().flex_1().min_w_0().gap(px(8.));
        if self.mode == Mode::Quick && spec.rate >= 100.0 && !spec::is_local(&spec.site) {
            middle = middle.child(note_banner(
                Tone::Warn,
                "100+ users per second against a public site can look like an attack. Check your host's rules first.",
            ));
        }
        if let Some(c) = self.consent_row(cx) {
            middle = middle.child(c);
        }
        middle = middle.child(self.notes_view());
        let start_id = if self.mode == Mode::Quick { "start-quick" } else { "start-file" };
        let go = button(start_id, if running { "A test is running…" } else { "Start test" }, Kind::Primary, !running)
            .h(px(44.))
            .px(px(28.))
            .on_click(cx.listener(|t, _, _, cx| match t.mode {
                Mode::Quick => t.start_quick(cx),
                Mode::File => t.start_file(cx),
            }));
        row()
            .flex_none()
            .w_full()
            .gap(px(24.))
            .px(px(28.))
            .py(px(14.))
            .items_center()
            .bg(rgb(SIDEBAR))
            .border_t_1()
            .border_color(rgb(BORDER))
            .child(summary.w(px(300.)).flex_none())
            .child(middle)
            .child(go)
    }
}

fn theme_duration(secs: f64) -> String {
    crate::theme::duration(secs)
}
