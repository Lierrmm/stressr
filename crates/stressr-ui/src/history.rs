//! The "History" page: every finished run, newest first.

use gpui::{Context, FontWeight, div, prelude::*, px, rgb};

use crate::Root;
use crate::theme::*;
use crate::ui::*;

impl Root {
    pub fn history_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let header =
            col().gap(px(4.)).child(div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).child("History")).child(
                div()
                    .text_size(px(13.))
                    .text_color(rgb(DIM))
                    .child("Every finished run is kept on this computer. Open one to see its full report."),
            );

        if self.history.is_empty() {
            return col().gap(px(24.)).child(header).child(
                surface()
                    .items_center()
                    .gap(px(10.))
                    .py(px(48.))
                    .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child("Nothing here yet"))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(DIM))
                            .child("Runs show up here as soon as they finish."),
                    ),
            );
        }

        let mut list = col().bg(rgb(SURFACE)).border_1().border_color(rgb(BORDER)).rounded(px(3.)).child(
            row()
                .gap(px(12.))
                .px(px(18.))
                .h(px(36.))
                .border_b_1()
                .border_color(rgb(BORDER))
                .child(div().w(px(70.)).flex_none().text_size(px(11.)).text_color(rgb(FAINT)).child("RESULT"))
                .child(div().flex_1().text_size(px(11.)).text_color(rgb(FAINT)).child("RUN"))
                .child(div().w(px(120.)).flex_none().text_size(px(11.)).text_color(rgb(FAINT)).child("WHEN"))
                .child(
                    div()
                        .w(px(90.))
                        .flex_none()
                        .text_right()
                        .text_size(px(11.))
                        .text_color(rgb(FAINT))
                        .child("REQUESTS"),
                )
                .child(div().w(px(80.)).flex_none().text_right().text_size(px(11.)).text_color(rgb(FAINT)).child("P99"))
                .child(
                    div().w(px(70.)).flex_none().text_right().text_size(px(11.)).text_color(rgb(FAINT)).child("ERRORS"),
                )
                .child(div().w(px(150.)).flex_none()),
        );
        for (i, m) in self.history.iter().enumerate() {
            let verdict = if !m.has_checks {
                pill("NO CHECKS", DIM, SURFACE_HI)
            } else if m.passed {
                pill("PASS", GOOD, GOOD_DIM)
            } else {
                pill("FAIL", BAD, BAD_DIM)
            };
            let selected = self.compare_sel.contains(&m.id);
            let open_id = m.id.clone();
            let del_id = m.id.clone();
            list = list.child(
                row()
                    .id(("run", i))
                    .gap(px(12.))
                    .px(px(18.))
                    .h(px(52.))
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(SURFACE_HI)))
                    .on_click(cx.listener({
                        let id = m.id.clone();
                        move |t, _, _, cx| t.open_run(&id, cx)
                    }))
                    .child(
                        div()
                            .id(("sel", i))
                            .size(px(18.))
                            .flex_none()
                            .rounded(px(3.))
                            .border_1()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .bg(rgb(if selected { ACCENT } else { FIELD }))
                            .border_color(rgb(if selected { ACCENT } else { BORDER_HI }))
                            .children(selected.then(|| div().size(px(8.)).rounded(px(2.)).bg(rgb(0x0a1018))))
                            .on_click(cx.listener({
                                let id = m.id.clone();
                                move |t, _, _, cx| {
                                    cx.stop_propagation();
                                    t.toggle_select(&id, cx)
                                }
                            })),
                    )
                    .child(row().w(px(70.)).flex_none().child(verdict))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_size(px(13.)).child(m.label.clone()))
                            .children(
                                m.stopped_early
                                    .then(|| div().text_size(px(11.)).text_color(rgb(WARN)).child("stopped early")),
                            ),
                    )
                    .child(
                        div()
                            .w(px(120.))
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(rgb(DIM))
                            .child(when(m.started_unix_ms)),
                    )
                    .child(
                        div()
                            .w(px(90.))
                            .flex_none()
                            .text_right()
                            .text_size(px(12.))
                            .font_family(MONO)
                            .child(count(m.requests)),
                    )
                    .child(
                        div()
                            .w(px(80.))
                            .flex_none()
                            .text_right()
                            .text_size(px(12.))
                            .font_family(MONO)
                            .child(ms_us(m.p99_us)),
                    )
                    .child(
                        div()
                            .w(px(70.))
                            .flex_none()
                            .text_right()
                            .text_size(px(12.))
                            .font_family(MONO)
                            .text_color(rgb(if m.error_pct > 0.0 { BAD } else { DIM }))
                            .child(format!("{:.2}%", m.error_pct)),
                    )
                    .child(
                        row()
                            .w(px(150.))
                            .flex_none()
                            .gap(px(6.))
                            .justify_end()
                            .child(button(("open-run", i), "Open", Kind::Secondary, true).h(px(28.)).on_click(
                                cx.listener(move |t, _, _, cx| {
                                    cx.stop_propagation();
                                    t.open_run(&open_id, cx)
                                }),
                            ))
                            .child(button(("del-run", i), "Delete", Kind::Ghost, true).h(px(28.)).on_click(
                                cx.listener(move |t, _, _, cx| {
                                    cx.stop_propagation();
                                    t.delete_run(&del_id, cx)
                                }),
                            )),
                    ),
            );
        }
        let n = self.compare_sel.len();
        let hint = match n {
            0 => "Tick two runs to compare them.".to_string(),
            1 => "Tick one more run to compare.".to_string(),
            _ => "Two runs selected.".to_string(),
        };
        let bar = row()
            .gap(px(12.))
            .child(div().text_size(px(13.)).text_color(rgb(DIM)).child(hint))
            .child(div().flex_1())
            .children((n > 0).then(|| {
                button("clear-sel", "Clear", Kind::Ghost, true).on_click(cx.listener(|t, _, _, cx| {
                    t.compare_sel.clear();
                    cx.notify();
                }))
            }))
            .child(
                button("compare", "Compare runs", Kind::Primary, n == 2)
                    .on_click(cx.listener(|t, _, _, cx| t.start_compare(cx))),
            );
        col().gap(px(20.)).child(header).child(bar).child(list)
    }
}
