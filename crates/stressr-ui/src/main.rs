mod compare;
mod history;
mod input;
mod results;
mod runner;
mod setup;
mod spec;
mod store;
mod theme;
mod ui;

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{
    App, Bounds, ClipboardItem, Context, Entity, FocusHandle, Focusable, FontWeight, PathPromptOptions,
    TitlebarOptions, Window, WindowBounds, WindowControlArea, WindowOptions, div, prelude::*, px, rgb, size,
};
use input::{Submitted, TextInput};
use runner::{Polled, Run, Source};
use spec::{Method, QuickSpec, ReqSpec};
use store::{Meta, Sample, Saved};
use stressr_engine::result::{RunResult, ScriptReport};
use stressr_engine::scenario::Progress;
use theme::*;
use ui::*;

#[derive(Clone, Copy, PartialEq)]
pub enum Page {
    Setup,
    Results,
    History,
    Compare,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Quick,
    File,
}

pub struct ReqRow {
    pub method: Method,
    pub path: Entity<TextInput>,
    pub body: Entity<TextInput>,
}

pub struct HdrRow {
    pub name: Entity<TextInput>,
    pub value: Entity<TextInput>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    Info,
    Good,
    Bad,
    Warn,
}

pub struct Line {
    pub tone: Tone,
    pub text: String,
}

/// A finished (or reopened) run, ready to display.
pub struct Finished {
    pub saved: Saved,
    pub report: Box<ScriptReport>,
}

pub struct FileSummary {
    pub target: String,
    pub seconds: f64,
    pub users: f64,
    pub phases: Vec<String>,
    pub scenarios: Vec<(String, u32, usize)>,
    pub warnings: Vec<String>,
}

pub struct Root {
    pub page: Page,
    pub mode: Mode,
    // quick test
    pub site: Entity<TextInput>,
    pub rate: Entity<TextInput>,
    pub duration: Entity<TextInput>,
    pub ramp: Entity<TextInput>,
    pub think: Entity<TextInput>,
    pub max_error: Entity<TextInput>,
    pub p99: Entity<TextInput>,
    pub requests: Vec<ReqRow>,
    pub headers: Vec<HdrRow>,
    pub consent: bool,
    pub method_menu: Option<usize>,
    // scenario file
    pub path: Entity<TextInput>,
    pub target_override: Entity<TextInput>,
    pub environment: Entity<TextInput>,
    pub file_summary: Option<FileSummary>,
    // state
    pub notes: Vec<Line>,
    pub run: Option<Run>,
    pub run_label: String,
    pub run_started: Option<SystemTime>,
    pub progress: Option<Progress>,
    pub samples: Vec<Sample>,
    pub finished: Option<Finished>,
    pub history: Vec<Meta>,
    pub compare_sel: Vec<String>,
    pub compare: Option<(Finished, Finished)>,
    pub toast: Option<String>,
    pub focus: FocusHandle,
}

impl Focusable for Root {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

pub fn opt(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

fn new_input(cx: &mut Context<Root>, placeholder: &str, text: &str, window: &Window) -> Entity<TextInput> {
    let e = cx.new(|cx| TextInput::new(placeholder, cx));
    if !text.is_empty() {
        e.update(cx, |i, cx| i.set_text(text, window, cx));
    }
    e
}

impl Root {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let s = store::load_settings().unwrap_or_default();
        let or = |v: &str, d: &'static str| if v.is_empty() { d.to_string() } else { v.to_string() };
        let site = new_input(cx, "https://example.com", &s.site, window);
        let rate = new_input(cx, "5", &or(&s.rate, "5"), window);
        let duration = new_input(cx, "30s", &or(&s.duration, "30s"), window);
        let ramp = new_input(cx, "none", &s.ramp, window);
        let think = new_input(cx, "1", &or(&s.think, "1"), window);
        let max_error = new_input(cx, "off", &or(&s.max_error, "1"), window);
        let p99 = new_input(cx, "off", &s.p99, window);
        let path = new_input(cx, "C:\\path\\to\\scenario.yml", &s.scenario_path, window);
        let target_override = new_input(cx, "keep the file's target", "", window);
        let environment = new_input(cx, "none", "", window);
        let mut root = Root {
            page: Page::Setup,
            mode: Mode::Quick,
            site,
            rate,
            duration,
            ramp,
            think,
            max_error,
            p99,
            requests: Vec::new(),
            headers: Vec::new(),
            consent: false,
            method_menu: None,
            path,
            target_override,
            environment,
            file_summary: None,
            notes: Vec::new(),
            run: None,
            run_label: String::new(),
            run_started: None,
            progress: None,
            samples: Vec::new(),
            finished: None,
            history: store::list(),
            compare_sel: Vec::new(),
            compare: None,
            toast: None,
            focus: cx.focus_handle(),
        };
        root.add_request(Method::Get, "/", window, cx);
        cx.subscribe(&root.site, |this: &mut Self, _, _: &Submitted, cx| this.start_quick(cx)).detach();
        cx.subscribe(&root.path, |this: &mut Self, _, _: &Submitted, cx| this.validate_file(cx)).detach();
        window.focus(&root.site.read(cx).focus_handle(cx), cx);
        root
    }

    pub fn add_request(&mut self, method: Method, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let p = new_input(cx, "/path", path, window);
        let b = new_input(cx, "JSON body, e.g. {\"name\": \"test\"}", "", window);
        self.requests.push(ReqRow { method, path: p, body: b });
    }

    pub fn add_header(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let n = new_input(cx, "Header-Name", name, window);
        let v = new_input(cx, "value", "", window);
        if !name.is_empty() {
            window.focus(&v.read(cx).focus_handle(cx), cx);
        }
        self.headers.push(HdrRow { name: n, value: v });
    }

    pub fn say(&mut self, tone: Tone, text: impl Into<String>) {
        self.notes.push(Line { tone, text: text.into() });
    }

    pub fn set_field(&self, field: &Entity<TextInput>, text: &str, window: &Window, cx: &mut Context<Self>) {
        field.update(cx, |i, cx| i.set_text(text, window, cx));
    }

    pub fn running(&self) -> bool {
        self.run.is_some()
    }

    pub fn toast(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.toast = Some(text.into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            this.update(cx, |t, cx| {
                t.toast = None;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- quick test ------------------------------------------------------------------

    pub fn spec(&self, cx: &App) -> QuickSpec {
        let num = |e: &Entity<TextInput>| e.read(cx).text().trim().parse::<f64>().ok();
        QuickSpec {
            site: self.site.read(cx).text().to_string(),
            requests: self
                .requests
                .iter()
                .map(|r| ReqSpec {
                    method: r.method,
                    path: r.path.read(cx).text().to_string(),
                    body: r.body.read(cx).text().to_string(),
                })
                .collect(),
            headers: self
                .headers
                .iter()
                .map(|h| (h.name.read(cx).text().trim().to_string(), h.value.read(cx).text().trim().to_string()))
                .filter(|(n, _)| !n.is_empty())
                .collect(),
            rate: num(&self.rate).unwrap_or(f64::NAN),
            duration: self.duration.read(cx).text().to_string(),
            ramp: self.ramp.read(cx).text().to_string(),
            think: num(&self.think).unwrap_or(0.0),
            max_error_pct: num(&self.max_error),
            p99_ms: num(&self.p99),
        }
    }

    pub fn needs_consent(&self, cx: &App) -> bool {
        let site = match self.mode {
            Mode::Quick => self.site.read(cx).text().to_string(),
            Mode::File => self.target_override.read(cx).text().to_string(),
        };
        !site.trim().is_empty() && !spec::is_local(&site)
    }

    fn remember(&self, cx: &App) {
        store::save_settings(&store::Settings {
            site: self.site.read(cx).text().to_string(),
            rate: self.rate.read(cx).text().to_string(),
            duration: self.duration.read(cx).text().to_string(),
            ramp: self.ramp.read(cx).text().to_string(),
            think: self.think.read(cx).text().to_string(),
            max_error: self.max_error.read(cx).text().to_string(),
            p99: self.p99.read(cx).text().to_string(),
            scenario_path: self.path.read(cx).text().to_string(),
        });
    }

    pub fn start_quick(&mut self, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        self.notes.clear();
        let spec = self.spec(cx);
        let yaml = match spec.to_yaml() {
            Ok(y) => y,
            Err(e) => {
                self.say(Tone::Warn, e);
                cx.notify();
                return;
            }
        };
        if self.needs_consent(cx) && !self.consent {
            self.say(Tone::Warn, "Confirm that you own this site or have permission to load test it.");
            cx.notify();
            return;
        }
        self.remember(cx);
        let label = format!("{} · {}/s for {}", spec::normalise_site(&spec.site), spec.rate, spec.duration.trim());
        self.launch(Source::Text(yaml), label, None, cx);
    }

    // ---- scenario file ----------------------------------------------------------------

    pub fn scenario_path(&self, cx: &App) -> Option<PathBuf> {
        let p = self.path.read(cx).text().trim().trim_matches('"').to_string();
        (!p.is_empty()).then(|| PathBuf::from(p))
    }

    pub fn open_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open a scenario".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                this.update_in(cx, |this, window, cx| {
                    this.path.update(cx, |i, cx| i.set_text(&p.to_string_lossy(), window, cx));
                    this.validate_file(cx);
                })
                .ok();
            }
        })
        .detach();
    }

    pub fn validate_file(&mut self, cx: &mut Context<Self>) {
        self.notes.clear();
        self.file_summary = None;
        let Some(path) = self.scenario_path(cx) else {
            self.say(Tone::Warn, "Choose a scenario file first.");
            cx.notify();
            return;
        };
        let env = opt(self.environment.read(cx).text());
        match runner::load(&Source::File(path.clone()), env.as_deref()) {
            Err(e) => self.say(Tone::Bad, e),
            Ok((s, warnings)) => {
                use stressr_script::PhaseKind;
                let phases = s
                    .config
                    .phases
                    .iter()
                    .map(|p| {
                        let what = match &p.kind {
                            PhaseKind::Constant { rate } => format!("{rate}/s"),
                            PhaseKind::Ramp { from, to } => format!("{from}/s to {to}/s"),
                            PhaseKind::Count { count } => format!("{count} arrivals"),
                            PhaseKind::Pause => "no new users".to_string(),
                        };
                        let default_name = if matches!(p.kind, PhaseKind::Pause) { "pause" } else { "phase" };
                        format!(
                            "{}  ·  {}  ·  {}",
                            p.name.clone().unwrap_or_else(|| default_name.into()),
                            theme::duration(p.duration.as_secs_f64()),
                            what
                        )
                    })
                    .collect();
                self.file_summary = Some(FileSummary {
                    target: s.config.target.clone(),
                    seconds: s.total_duration().as_secs_f64(),
                    users: s.expected_arrivals(),
                    phases,
                    scenarios: s
                        .scenarios
                        .iter()
                        .enumerate()
                        .map(|(i, sc)| {
                            (sc.name.clone().unwrap_or_else(|| format!("scenario {}", i + 1)), sc.weight, sc.flow.len())
                        })
                        .collect(),
                    warnings,
                });
                self.remember(cx);
            }
        }
        cx.notify();
    }

    pub fn start_file(&mut self, cx: &mut Context<Self>) {
        if self.running() {
            return;
        }
        self.notes.clear();
        let Some(path) = self.scenario_path(cx) else {
            self.say(Tone::Warn, "Choose a scenario file first.");
            cx.notify();
            return;
        };
        let target_text = self.target_override.read(cx).text().to_string();
        let remote = if target_text.trim().is_empty() {
            self.file_summary.as_ref().is_some_and(|s| !spec::is_local(&s.target))
        } else {
            !spec::is_local(&target_text)
        };
        if remote && !self.consent {
            self.say(Tone::Warn, "Confirm that you own this site or have permission to load test it.");
            cx.notify();
            return;
        }
        self.remember(cx);
        let target = opt(&target_text);
        let label = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        self.launch(Source::File(path), label, target, cx);
    }

    pub fn open_in_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.scenario_path(cx) {
            cx.open_url(&format!("file:///{}", p.to_string_lossy().replace('\\', "/")));
        }
    }

    pub fn import_har(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose a browser recording (.har)".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(har_path) = paths.into_iter().next() else { return };
            this.update_in(cx, |this, window, cx| {
                this.notes.clear();
                let opts = stressr_script::har::Options {
                    target: opt(this.target_override.read(cx).text()),
                    rate: 1.0,
                    duration_secs: 60,
                    think: false,
                    max_think_secs: 10,
                    keep_assets: false,
                    keep_third_party: false,
                };
                let outcome = std::fs::read_to_string(&har_path)
                    .map_err(|e| format!("cannot read {}: {e}", har_path.display()))
                    .and_then(|s| stressr_script::har::convert(&s, &opts));
                match outcome {
                    Err(e) => this.say(Tone::Bad, format!("Import failed: {e}")),
                    Ok(imp) => {
                        let out = har_path.with_extension("stressr.yml");
                        match std::fs::write(&out, &imp.yaml) {
                            Err(e) => this.say(Tone::Bad, format!("Cannot write {}: {e}", out.display())),
                            Ok(()) => {
                                this.mode = Mode::File;
                                this.path.update(cx, |i, cx| i.set_text(&out.to_string_lossy(), window, cx));
                                this.validate_file(cx);
                                let mut keep = vec![Line {
                                    tone: Tone::Good,
                                    text: format!("Imported {} requests into {}", imp.requests, out.display()),
                                }];
                                keep.extend(imp.notes.into_iter().map(|n| Line { tone: Tone::Warn, text: n }));
                                this.notes.splice(0..0, keep);
                            }
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- running ---------------------------------------------------------------------

    fn launch(&mut self, source: Source, label: String, target: Option<String>, cx: &mut Context<Self>) {
        let env = if self.mode == Mode::File { opt(self.environment.read(cx).text()) } else { None };
        if let Err(e) = runner::load(&source, env.as_deref()) {
            self.say(Tone::Bad, e);
            cx.notify();
            return;
        }
        self.notes.clear();
        self.finished = None;
        self.progress = None;
        self.samples.clear();
        self.run_label = label;
        self.run_started = Some(SystemTime::now());
        self.page = Page::Results;
        self.run = Some(Run::start(source, target, env));
        cx.notify();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                match this.update(cx, |this, cx| this.tick(cx)) {
                    Ok(true) => {}
                    _ => break,
                }
            }
        })
        .detach();
    }

    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(run) = &self.run else { return false };
        match run.poll() {
            Polled::Running(p, samples) => {
                if p.is_some() {
                    self.progress = p;
                }
                self.samples = samples;
                cx.notify();
                true
            }
            Polled::Done(res, samples) => {
                self.run = None;
                self.samples = samples.clone();
                match res {
                    Err(e) => {
                        self.page = Page::Setup;
                        self.say(Tone::Bad, format!("Run failed: {e}"));
                    }
                    Ok(raw) => self.finish(*raw, samples),
                }
                cx.notify();
                false
            }
        }
    }

    fn finish(&mut self, raw: RunResult, samples: Vec<Sample>) {
        let report = Box::new(raw.report());
        let started = self.run_started.unwrap_or_else(SystemTime::now);
        let ms = started.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let meta = Meta {
            id: format!("{ms}"),
            label: self.run_label.clone(),
            started_unix_ms: ms,
            wall_secs: report.wall.as_secs_f64(),
            requests: report.requests,
            rps: report.overall.rps,
            p99_us: report.overall.corrected.p99_us,
            error_pct: report.error_rate_pct,
            passed: report.passed(),
            has_checks: !report.checks.is_empty(),
            stopped_early: report.stopped_early,
        };
        let saved = Saved { meta, samples, result: raw };
        let _ = store::save(&saved);
        self.history = store::list();
        self.finished = Some(Finished { saved, report });
        self.page = Page::Results;
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = &self.run {
            r.stop();
            cx.notify();
        }
    }

    pub fn open_run(&mut self, id: &str, cx: &mut Context<Self>) {
        match store::load(id) {
            Ok(saved) => {
                let report = Box::new(saved.result.report());
                self.samples = saved.samples.clone();
                self.run_label = saved.meta.label.clone();
                self.finished = Some(Finished { saved, report });
                self.page = Page::Results;
            }
            Err(e) => self.toast = Some(format!("Could not open that run: {e}")),
        }
        cx.notify();
    }

    pub fn toggle_select(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(i) = self.compare_sel.iter().position(|s| s == id) {
            self.compare_sel.remove(i);
        } else {
            if self.compare_sel.len() == 2 {
                self.compare_sel.remove(0);
            }
            self.compare_sel.push(id.to_string());
        }
        cx.notify();
    }

    pub fn start_compare(&mut self, cx: &mut Context<Self>) {
        if self.compare_sel.len() != 2 {
            return;
        }
        let mut runs = Vec::new();
        for id in &self.compare_sel {
            match store::load(id) {
                Ok(saved) => {
                    let report = Box::new(saved.result.report());
                    runs.push(Finished { saved, report });
                }
                Err(e) => {
                    self.toast(format!("Could not open a run: {e}"), cx);
                    return;
                }
            }
        }
        runs.sort_by_key(|f| f.saved.meta.started_unix_ms);
        let b = runs.pop().unwrap();
        let a = runs.pop().unwrap();
        self.compare = Some((a, b));
        self.page = Page::Compare;
        cx.notify();
    }

    pub fn delete_run(&mut self, id: &str, cx: &mut Context<Self>) {
        store::delete(id);
        self.history = store::list();
        self.compare_sel.retain(|s| s != id);
        if self.finished.as_ref().is_some_and(|f| f.saved.meta.id == id) {
            self.finished = None;
        }
        cx.notify();
    }

    // ---- export ----------------------------------------------------------------------

    pub fn summary_text(&self) -> Option<String> {
        let f = self.finished.as_ref()?;
        let r = &f.report;
        let mut t = format!(
            "stressr: {}\n{} requests in {}, {:.0} req/s, {:.2}% errors\np50 {}  p90 {}  p99 {}  max {}\n",
            f.saved.meta.label,
            count(r.requests),
            theme::duration(r.wall.as_secs_f64()),
            r.overall.rps,
            r.error_rate_pct,
            ms_us(r.overall.corrected.p50_us),
            ms_us(r.overall.corrected.p90_us),
            ms_us(r.overall.corrected.p99_us),
            ms_us(r.overall.corrected.max_us),
        );
        for c in &r.checks {
            t.push_str(&format!(
                "{} {} (limit {}, actual {:.2})\n",
                if c.passed { "PASS" } else { "FAIL" },
                c.name,
                c.limit,
                c.actual
            ));
        }
        Some(t)
    }

    pub fn copy_summary(&mut self, cx: &mut Context<Self>) {
        if let Some(t) = self.summary_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(t));
            self.toast("Summary copied to the clipboard", cx);
        }
    }

    fn csv(&self) -> Option<String> {
        let f = self.finished.as_ref()?;
        let mut out = String::from("request,count,errors,rps,p50_ms,p90_ms,p99_ms,p999_ms,max_ms\n");
        let mut line = |name: &str, s: &stressr_metrics::Summary| {
            let c = &s.corrected;
            out.push_str(&format!(
                "\"{}\",{},{},{:.2},{:.3},{:.3},{:.3},{:.3},{:.3}\n",
                name.replace('"', "\"\""),
                s.requests,
                s.errors,
                s.rps,
                c.p50_us as f64 / 1000.0,
                c.p90_us as f64 / 1000.0,
                c.p99_us as f64 / 1000.0,
                c.p999_us as f64 / 1000.0,
                c.max_us as f64 / 1000.0
            ));
        };
        line("all requests", &f.report.overall);
        for (n, s) in &f.report.by_label {
            line(n, s);
        }
        Some(out)
    }

    pub fn save_as(&mut self, json: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(f) = &self.finished else { return };
        let body = if json {
            serde_json::to_string_pretty(&f.saved).unwrap_or_default()
        } else {
            self.csv().unwrap_or_default()
        };
        let name = format!("stressr-{}.{}", f.saved.meta.id, if json { "json" } else { "csv" });
        let dir = downloads_dir();
        let rx = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = rx.await {
                let res = std::fs::write(&path, body);
                this.update(cx, |t, cx| match res {
                    Ok(()) => t.toast(format!("Saved {}", path.display()), cx),
                    Err(e) => t.toast(format!("Could not save: {e}"), cx),
                })
                .ok();
            }
        })
        .detach();
    }
}

fn downloads_dir() -> PathBuf {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(|h| PathBuf::from(h).join("Downloads"))
        .unwrap_or_else(|_| PathBuf::from("."))
}

// ---- shell: sidebar, title bar, window ------------------------------------------------

impl Root {
    fn nav_item(
        &self,
        id: &'static str,
        text: &str,
        page: Page,
        badge: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.page == page || (page == Page::History && self.page == Page::Compare);
        let mut item = row()
            .id(id)
            .gap(px(10.))
            .h(px(36.))
            .px(px(12.))
            .rounded(px(3.))
            .cursor_pointer()
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .on_click(cx.listener(move |t, _, _, cx| {
                t.page = page;
                if page == Page::History {
                    t.history = store::list();
                }
                cx.notify();
            }))
            .child(div().w(px(3.)).h(px(16.)).rounded(px(1.)).bg(rgb(if active { ACCENT } else { 0x0d0e10 })))
            .child(div().flex_1().child(text.to_string()));
        item = if active {
            item.bg(rgb(SURFACE_HI)).text_color(rgb(TEXT))
        } else {
            item.text_color(rgb(DIM)).hover(|s| s.bg(rgb(SURFACE)).text_color(rgb(TEXT)))
        };
        if let Some(b) = badge {
            item = item.child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(b));
        }
        item
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let status = if self.running() {
            row()
                .gap(px(8.))
                .child(dot(ACCENT))
                .child(div().text_size(px(12.)).text_color(rgb(DIM)).child("Test running"))
        } else {
            row()
                .gap(px(8.))
                .child(dot(GOOD))
                .child(div().text_size(px(12.)).text_color(rgb(DIM)).child("Engine ready"))
        };
        let results_badge = self.running().then(|| "live".to_string());
        col()
            .w(px(214.))
            .flex_none()
            .h_full()
            .bg(rgb(SIDEBAR))
            .border_r_1()
            .border_color(rgb(BORDER))
            .p(px(14.))
            .gap(px(4.))
            .child(div().px(px(12.)).py(px(10.)).text_size(px(11.)).text_color(rgb(FAINT)).child("WORKSPACE"))
            .child(self.nav_item("nav-setup", "New test", Page::Setup, None, cx))
            .child(self.nav_item("nav-results", "Results", Page::Results, results_badge, cx))
            .child(self.nav_item("nav-history", "History", Page::History, Some(self.history.len().to_string()), cx))
            .child(div().flex_1())
            .child(
                col()
                    .gap(px(8.))
                    .p(px(12.))
                    .rounded(px(3.))
                    .bg(rgb(SURFACE))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .child(status)
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(FAINT))
                            .child(format!("stressr {}", env!("CARGO_PKG_VERSION"))),
                    ),
            )
    }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = match self.page {
            Page::Setup => self.setup_page(cx).into_any_element(),
            Page::Results => self.results_page(cx).into_any_element(),
            Page::History => self.history_page(cx).into_any_element(),
            Page::Compare => self.compare_page(cx).into_any_element(),
        };
        let footer = if self.page == Page::Setup { Some(self.setup_footer(cx).into_any_element()) } else { None };
        let sidebar = self.sidebar(cx).into_any_element();
        let mut body = row().flex_1().min_h_0().w_full().items_start().child(sidebar).child(
            col()
                .flex_1()
                .h_full()
                .min_w_0()
                .child(
                    div()
                        .id("page")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scroll()
                        .child(div().w_full().max_w(px(1180.)).mx_auto().p(px(28.)).child(page)),
                )
                .children(footer),
        );
        if let Some(t) = &self.toast {
            body = body.child(
                div()
                    .absolute()
                    .bottom(px(20.))
                    .right(px(24.))
                    .px(px(16.))
                    .py(px(10.))
                    .rounded(px(3.))
                    .bg(rgb(SURFACE_HI))
                    .border_1()
                    .border_color(rgb(BORDER_HI))
                    .text_size(px(13.))
                    .text_color(rgb(TEXT))
                    .child(t.clone()),
            );
        }
        col()
            .size_full()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .text_size(px(14.))
            .track_focus(&self.focus)
            .child(titlebar(window, self.running()))
            .child(body)
    }
}

fn caption_button(id: &'static str, area: WindowControlArea, hover: u32, glyph: impl IntoElement) -> impl IntoElement {
    div()
        .id(id)
        .window_control_area(area)
        .w(px(46.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .text_color(rgb(TEXT))
        .hover(move |s| s.bg(rgb(hover)))
        .child(glyph)
}

/// The app's own title bar: drag to move, double-click to maximize, caption buttons on the right.
fn titlebar(window: &Window, running: bool) -> impl IntoElement {
    let line = div().w(px(10.)).h(px(1.)).bg(rgb(TEXT));
    let side = if window.is_maximized() { 8. } else { 10. };
    let max_glyph = div().w(px(side)).h(px(side)).border_1().border_color(rgb(TEXT)).rounded(px(1.));
    row()
        .flex_none()
        .h(px(36.))
        .w_full()
        .bg(rgb(SIDEBAR))
        .border_b_1()
        .border_color(rgb(BORDER))
        .child(
            row()
                .id("titlebar-drag")
                .window_control_area(WindowControlArea::Drag)
                .flex_1()
                .h_full()
                .gap(px(10.))
                .px(px(14.))
                .on_click(|e, window, _| {
                    if e.click_count() == 2 {
                        window.zoom_window();
                    }
                })
                .child(div().size(px(14.)).rounded(px(3.)).bg(rgb(ACCENT)))
                .child(
                    div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child("stressr"),
                )
                .child(div().text_size(px(12.)).text_color(rgb(FAINT)).child("load testing"))
                .child(div().flex_1())
                .children(running.then(|| pill("RUNNING", ACCENT, ACCENT_DIM))),
        )
        .child(caption_button("min", WindowControlArea::Min, 0x212328, line))
        .child(caption_button("max", WindowControlArea::Max, 0x212328, max_glyph))
        .child(caption_button("close", WindowControlArea::Close, 0xe81123, div().text_size(px(16.)).child("×")))
}

fn arg_value(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn main() {
    gpui_platform::application().run(|cx: &mut App| {
        input::bind_keys(cx);
        let dims = arg_value("--size")
            .and_then(|s| {
                s.split_once('x').map(|(w, h)| (w.parse::<f32>().unwrap_or(1240.), h.parse::<f32>().unwrap_or(800.)))
            })
            .unwrap_or((1240., 800.));
        let bounds = Bounds::centered(None, size(px(dims.0), px(dims.1)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("stressr".into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                window_min_size: Some(size(px(980.), px(620.))),
                ..Default::default()
            },
            |window, cx| {
                let root = cx.new(|cx| Root::new(window, cx));
                let args: Vec<String> = std::env::args().collect();
                let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
                // Startup flags used for smoke tests and screenshots.
                root.update(cx, |t, cx| {
                    if let Some(site) = arg("--site") {
                        t.site.update(cx, |i, cx| i.set_text(&site, window, cx));
                    }
                    if let Some(v) = arg("--rate") {
                        t.rate.update(cx, |i, cx| i.set_text(&v, window, cx));
                    }
                    if let Some(v) = arg("--duration") {
                        t.duration.update(cx, |i, cx| i.set_text(&v, window, cx));
                    }
                    if let Some(v) = arg("--p99") {
                        t.p99.update(cx, |i, cx| i.set_text(&v, window, cx));
                    }
                    if let Some(v) = arg("--method") {
                        let method = spec::Method::ALL.iter().find(|m| m.label().eq_ignore_ascii_case(&v)).copied();
                        if let (Some(method), Some(r)) = (method, t.requests.first_mut()) {
                            r.method = method;
                        }
                    }
                    if let Some(v) = arg("--body")
                        && let Some(r) = t.requests.first()
                    {
                        r.body.update(cx, |i, cx| i.set_text(&v, window, cx));
                    }
                    if let Some(file) = arg("--scenario") {
                        t.mode = Mode::File;
                        t.path.update(cx, |i, cx| i.set_text(&file, window, cx));
                        t.validate_file(cx);
                        if args.iter().any(|a| a == "--autorun") {
                            t.consent = true;
                            t.start_file(cx);
                        }
                    }
                    if args.iter().any(|a| a == "--quick") {
                        t.consent = true;
                        t.start_quick(cx);
                    }
                    match arg("--page").as_deref() {
                        Some("history") => t.page = Page::History,
                        Some("setup") => t.page = Page::Setup,
                        Some("file") => t.mode = Mode::File,
                        _ => {}
                    }
                    if let Some(ids) = arg("--compare") {
                        t.compare_sel = ids.split(',').map(str::to_string).collect();
                        t.start_compare(cx);
                    }
                    if let Some(ids) = arg("--select") {
                        t.compare_sel = ids.split(',').map(str::to_string).collect();
                    }
                    if args.iter().any(|a| a == "--menu") {
                        t.method_menu = Some(0);
                    }
                    if let Some(id) = arg("--open-run") {
                        t.open_run(&id, cx);
                    }
                });
                root
            },
        )
        .detach();
        cx.activate(true);
    });
}
