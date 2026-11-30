use std::time::SystemTime;

use gpui::{Div, FontWeight, div, prelude::*, px, relative};
use morpheus::{
    types::now_ms,
    usage::{SpendSummary, UsagePeriod, UsageStore, format_usd, summarize, total_tokens_iter},
};

use super::{empty, segment};
use crate::{app::Desktop, theme::Theme};

#[derive(Default)]
pub(crate) struct Dashboard {
    pub(crate) period: UsagePeriod,
    pub(crate) snapshot: Option<Snapshot>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Key {
    revision: Option<(SystemTime, u64)>,
    date: chrono::NaiveDate,
    session_id: String,
    period: UsagePeriod,
}

pub(crate) struct Snapshot {
    pub(crate) key: Key,
    session_tokens: u64,
    session_cost: Option<f64>,
    period: SpendSummary,
}

impl Snapshot {
    pub(crate) fn load(
        session_id: String,
        period: UsagePeriod,
        previous: Option<&Key>,
    ) -> Option<Self> {
        let store = UsageStore::new();
        let key = Key {
            revision: store.revision(),
            date: chrono::Local::now().date_naive(),
            session_id,
            period,
        };
        if previous == Some(&key) {
            return None;
        }
        let records = store.load();
        let session = records
            .iter()
            .filter(|record| record.session_id == key.session_id);
        let session_tokens = total_tokens_iter(session.clone());
        let session_cost = session
            .filter_map(|record| record.cost_usd)
            .reduce(|a, b| a + b);
        Some(Self {
            key,
            session_tokens,
            session_cost,
            period: summarize(&records, period, now_ms()),
        })
    }
}

impl Dashboard {
    pub(crate) fn render(&self, theme: Theme, active: &str, cx: &mut Context<Desktop>) -> Div {
        let periods = [
            (UsagePeriod::Day, "Day"),
            (UsagePeriod::Week, "Week"),
            (UsagePeriod::Month, "Month"),
            (UsagePeriod::Year, "Year"),
            (UsagePeriod::All, "All"),
        ];
        let body = div().flex().flex_col().flex_1().min_h_0().child(
            div()
                .flex()
                .flex_wrap()
                .flex_shrink_0()
                .gap(px(2.))
                .mx(px(8.))
                .p(px(3.))
                .rounded(px(7.))
                .bg(theme.menu)
                .children(periods.map(|(period, label)| {
                    segment(
                        theme,
                        ("usage-period", period as usize),
                        label,
                        self.period == period,
                    )
                    .flex_basis(px(40.))
                    .min_w(px(40.))
                    .px(px(3.))
                    .on_click(cx.listener(move |desktop, _, _, cx| {
                        desktop.select_usage_period(period, cx);
                    }))
                })),
        );

        let Some(snapshot) = self.snapshot.as_ref().filter(|snapshot| {
            snapshot.key.session_id == active && snapshot.key.period == self.period
        }) else {
            return body.child(empty(theme, "Loading usage…"));
        };
        let providers = &snapshot.period.by_provider;
        body.child(
            div()
                .id("usage-scroll")
                .min_h_0()
                .flex_1()
                .overflow_y_scroll()
                .px(px(8.))
                .py(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(metric(
                            theme,
                            "Current session",
                            format!("{} tokens", format_tokens(snapshot.session_tokens)),
                            snapshot.session_cost.map(format_usd),
                        ))
                        .child(metric(
                            theme,
                            "Period total",
                            providers
                                .first()
                                .map_or_else(|| "—".into(), |_| format_usd(snapshot.period.total)),
                            Some(format!("{} tokens", format_tokens(snapshot.period.tokens))),
                        ))
                        .child(
                            div()
                                .pt(px(4.))
                                .px(px(3.))
                                .text_size(px(11.))
                                .text_color(theme.muted)
                                .child("Reported spend by provider"),
                        )
                        .when(providers.is_empty(), |body| {
                            body.child(empty(theme, "No reported costs in this period.").px(px(3.)))
                        })
                        .children(providers.iter().map(|(provider, amount)| {
                            let proportion = if snapshot.period.total > 0. {
                                (amount / snapshot.period.total).clamp(0., 1.) as f32
                            } else {
                                0.
                            };
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .px(px(3.))
                                .child(
                                    div()
                                        .flex()
                                        .justify_between()
                                        .gap(px(6.))
                                        .text_size(px(11.))
                                        .child(div().min_w_0().truncate().child(provider.clone()))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(theme.muted)
                                                .child(format_usd(*amount)),
                                        ),
                                )
                                .child(
                                    div().h(px(3.)).rounded(px(2.)).bg(theme.hover).child(
                                        div()
                                            .h_full()
                                            .w(relative(proportion))
                                            .rounded(px(2.))
                                            .bg(theme.muted),
                                    ),
                                )
                        })),
                ),
        )
    }
}

fn metric(theme: Theme, title: &'static str, value: String, detail: Option<String>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .p(px(8.))
        .rounded(px(7.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.surface)
        .child(
            div()
                .text_size(px(11.))
                .text_color(theme.muted)
                .child(title),
        )
        .child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(value),
        )
        .children(detail.map(|text| div().text_size(px(11.)).text_color(theme.muted).child(text)))
}

fn format_tokens(tokens: u64) -> String {
    let digits = tokens.to_string();
    let mut display = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            display.push(',');
        }
        display.push(digit);
    }
    display
}
