use std::borrow::Cow;

use morpheus::github::{
    ProvenanceRole, ReportAssessment, ReviewReason,
    dashboard::{Metric, Panel, RowAction},
};
use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    widgets::{Clear, Widget},
};
use unicode_width::UnicodeWidthStr;

use super::{
    Action, DetailPage, HistoryProblem, IssuesView, Job, Loaded, Problem, ReviewPage,
    palette::Palette,
};
use crate::theme::Theme;
use crate::util::draw::{draw_route_header_link, wrap_words};

const CARD_TOP_PADDING: u16 = 1;
const MIN_SECTION_HEIGHT: u16 = 7 + CARD_TOP_PADDING;
const MIN_SECTION_WIDTH: u16 = 34;
const PANEL_GAP: u16 = 1;
const COLUMN_GAP: u16 = 2;

impl IssuesView {
    pub fn render(&mut self, buf: &mut Buffer, area: Rect, header: Rect, theme: &Theme) {
        self.hits.clear();
        self.panel_rects.clear();
        let route_palette = Palette::for_theme(theme);
        let mut painter = Painter {
            buf,
            palette: route_palette.flat_actions(),
            pointer: self.pointer,
            focus: self.focus,
            source_links: self.source_links_enabled(),
            can_send_report: self.can_send_report(),
            hits: Vec::new(),
        };
        painter.header(header, theme, self.job.as_ref(), self.overlay.is_some());
        if area.width < 16 || area.height < 5 {
            self.hits = painter.hits;
            return;
        }
        let area = Rect::new(area.x + 1, area.y, area.width - 2, area.height);
        let columns = if area.width >= 2 * MIN_SECTION_WIDTH + COLUMN_GAP {
            2
        } else {
            1
        };
        let status = activity_status(self.loaded.as_ref(), self.error)
            .iter()
            .flat_map(|text| wrap_words(text, usize::from(area.width.saturating_sub(4))))
            .collect::<Vec<_>>();
        let activity_width = area.width.saturating_sub(4) / columns as u16;
        let period = Period::new(self.loaded.as_ref(), activity_width);
        let context_height =
            (if columns == 2 { 3 } else { 5 }) + period.extra_rows() + status.len() as u16;
        let card_inner_width = grid_tracks(area.width, columns, COLUMN_GAP)
            .map(|(_, width)| width.saturating_sub(4))
            .min()
            .unwrap_or_default();
        let minimum_height = MIN_SECTION_HEIGHT
            + self.loaded.as_ref().map_or(0, |data| {
                clarification_legend_rows(
                    card_inner_width,
                    &data.snapshot.panels[Metric::Clarify as usize],
                ) - 1
            });
        let total_bands = 4 / columns;
        let band_stride = usize::from(minimum_height + PANEL_GAP);
        let minimum_full_grid = total_bands * band_stride - usize::from(PANEL_GAP);
        let room = usize::from(area.height.saturating_sub(context_height));
        let visible_bands = |height: usize| {
            // A partial grid needs a navigation row. A full grid uses it for cards.
            let grid = if height >= minimum_full_grid {
                height
            } else {
                height.saturating_sub(1)
            };
            ((grid + usize::from(PANEL_GAP)) / band_stride).min(total_bands)
        };
        let context_gap = u16::from(room > 0 && visible_bands(room) == visible_bands(room - 1));
        let [context, gap, body] = Layout::vertical([
            Constraint::Length(context_height),
            Constraint::Length(context_gap),
            Constraint::Fill(1),
        ])
        .areas(area);
        painter.activity(context, self.loaded.as_ref(), columns, &status, &period);
        painter.palette = route_palette;
        let (grid, footer) = if usize::from(body.height) >= minimum_full_grid {
            (body, Rect::ZERO)
        } else {
            let [grid, footer] =
                Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(body);
            (grid, footer)
        };
        let bands = visible_bands(usize::from(body.height));
        if bands == 0 {
            self.panel_window = (columns, 0);
            painter.text(
                if gap.is_empty() { line(body, 0) } else { gap },
                "Resize to show the metrics",
                painter.caption(),
            );
        } else {
            let visible = bands * columns;
            self.panel_window = (columns, visible);
            self.panel_start = self.panel_start.min(4 - visible);
            painter.palette = route_palette.cards(theme);
            for (band, (y, height)) in grid_tracks(grid.height, bands, PANEL_GAP).enumerate() {
                for (col, (x, width)) in grid_tracks(grid.width, columns, COLUMN_GAP).enumerate() {
                    let card = Rect::new(grid.x + x, grid.y + y, width, height);
                    let index = self.panel_start + band * columns + col;
                    let page_size =
                        painter.card(card, index, self.loaded.as_ref(), self.row_offsets[index]);
                    self.panel_rects.push((card, index, page_size));
                }
            }
            painter.palette = route_palette;
            if visible < 4 {
                let compact = footer.width < 34;
                let mut nav = Vec::new();
                if self.panel_start > 0 {
                    nav.push((
                        if compact { "‹" } else { "‹ Panels" },
                        Action::PanelWindow(self.panel_start.saturating_sub(columns)),
                    ));
                }
                if self.panel_start + visible < 4 {
                    nav.push((
                        if compact { "›" } else { "Panels ›" },
                        Action::PanelWindow(self.panel_start + columns),
                    ));
                }
                let label = painter.buttons_right(footer, &nav);
                let range = format!("{}–{}", self.panel_start + 1, self.panel_start + visible);
                let label_text = if compact {
                    format!("{range} / 4")
                } else {
                    format!("Panels {range} of 4")
                };
                painter.text(label, &label_text, painter.caption());
            }
        }
        if let Some(overlay) = &self.overlay {
            painter.hits.clear();
            if let Some(data) = &self.loaded {
                let width = area.width.saturating_sub(2).min(82);
                let height = area.height.saturating_sub(1).min(25);
                let rect = Rect::new(
                    area.x + (area.width - width) / 2,
                    area.y + (area.height - height) / 2,
                    width,
                    height,
                );
                let limit = painter.overlay(
                    rect,
                    overlay,
                    data,
                    self.selected_row(),
                    self.feedback.as_deref(),
                );
                self.overlay_scroll_limit = limit;
                if let Some(overlay) = &mut self.overlay {
                    overlay.scroll = overlay.scroll.min(limit);
                }
            }
        }
        self.hits = painter.hits;
        if self
            .focus
            .is_none_or(|focus| !self.hits.iter().any(|(_, hit)| *hit == focus))
        {
            self.focus = self
                .hits
                .iter()
                .find(|(_, action)| matches!(action, Action::Detail(_, _) | Action::Back))
                .or(self.hits.first())
                .map(|(_, action)| *action);
        }
    }
}

struct Painter<'a> {
    buf: &'a mut Buffer,
    palette: Palette,
    pointer: Option<Position>,
    focus: Option<Action>,
    source_links: bool,
    can_send_report: bool,
    hits: Vec<(Rect, Action)>,
}

impl Painter<'_> {
    fn caption(&self) -> Style {
        ink(self.palette.caption)
    }

    fn header(&mut self, area: Rect, theme: &Theme, job: Option<&Job>, modal: bool) {
        let label = "Refresh";
        let width = label.len() as u16;
        if area.width < width + 9 {
            return;
        }
        if let Some(spinner) = job.and_then(|job| job.spinner.as_ref()) {
            let indicator = Rect::new(area.right() - 2, area.y, 1, area.height);
            let mut utf8 = [0; 4];
            let glyph = spinner.current_char().encode_utf8(&mut utf8);
            draw_route_header_link(self.buf, indicator, glyph, theme, false);
            return;
        }
        let refresh = Rect::new(area.right() - width - 1, area.y, width, area.height);
        let enabled = !modal;
        let hot = enabled
            && (self.focus == Some(Action::Refresh)
                || self
                    .pointer
                    .is_some_and(|pointer| refresh.contains(pointer)));
        draw_route_header_link(self.buf, refresh, label, theme, hot);
        if enabled {
            self.hits.push((refresh, Action::Refresh));
        }
    }

    fn text(&mut self, area: Rect, text: &str, style: Style) {
        if !area.is_empty() {
            let text = if text.chars().any(char::is_control) {
                Cow::Owned(
                    text.chars()
                        .filter(|character| !character.is_control())
                        .collect::<String>(),
                )
            } else {
                Cow::Borrowed(text)
            };
            self.buf
                .set_stringn(area.x, area.y, text, usize::from(area.width), style);
        }
    }

    fn action(&mut self, rect: Rect, label: &str, action: Action, style: Style) {
        if rect.is_empty() {
            return;
        }
        let active = self.focus == Some(action) || self.pointer.is_some_and(|at| rect.contains(at));
        let style = if active {
            style.patch(self.selection_style())
        } else {
            style
        };
        if active {
            self.buf.set_style(rect, style);
        }
        self.text(rect, label, style);
        self.hits.push((rect, action));
    }

    fn selection_style(&self) -> Style {
        let style = ink(self.palette.selected_text);
        if let Some(background) = self.palette.selected {
            style.bg(background)
        } else {
            style.add_modifier(Modifier::UNDERLINED)
        }
    }

    fn buttons_right(&mut self, area: Rect, buttons: &[(&str, Action)]) -> Rect {
        let padding = button_width(buttons, 2) <= usize::from(area.width);
        let mut end = area.right();
        for &(label, action) in buttons.iter().rev() {
            let label = if padding {
                Cow::Owned(format!(" {label} "))
            } else {
                Cow::Borrowed(label)
            };
            let width = label.width() as u16;
            if end - area.x < width {
                break;
            }
            let rect = Rect::new(end - width, area.y, width, area.height.min(1));
            self.action(rect, &label, action, ink(self.palette.text));
            end = rect.x.saturating_sub(1).max(area.x);
        }
        Rect::new(area.x, area.y, end - area.x, area.height)
    }

    fn activity(
        &mut self,
        rect: Rect,
        data: Option<&Loaded>,
        columns: usize,
        status: &[String],
        period: &Period,
    ) {
        let aligned = Rect::new(
            rect.x + 2,
            rect.y,
            rect.width.saturating_sub(4),
            rect.height,
        );
        let [heading, content] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(aligned);
        self.text(
            heading,
            "Issues",
            ink(self.palette.text).add_modifier(Modifier::BOLD),
        );
        let fields = if let Some(data) = data {
            if !data.history.is_empty() {
                let history = Rect::new(
                    heading.x + 6,
                    heading.y,
                    heading.width.saturating_sub(6),
                    heading.height,
                );
                let label = if history.width < 7 { "Past" } else { "History" };
                self.buttons_right(history, &[(label, Action::History)]);
            }
            let data_snapshot = &data.snapshot;
            let repo = format!(
                "{}/{}",
                data_snapshot.repository.owner(),
                data_snapshot.repository.name()
            );
            let reviews = &data_snapshot.reviews;
            let histories = &data_snapshot.histories;
            [
                ("Repository", repo, false),
                (
                    if data.cached {
                        "Saved period"
                    } else {
                        "Period"
                    },
                    String::new(),
                    false,
                ),
                (
                    "PR feedback",
                    format!("{}/{}", reviews.checked, reviews.candidates),
                    reviews.checked < reviews.candidates,
                ),
                (
                    "Issue histories",
                    format!("{}/{}", histories.checked, histories.candidates),
                    histories.checked < histories.candidates,
                ),
            ]
        } else {
            ["Repository", "Period", "PR feedback", "Issue histories"]
                .map(|label| (label, "_".into(), false))
        };
        let rows_per_column = fields.len() / columns;
        let column_width = content.width / columns as u16;
        for (index, (label, value, partial)) in fields.into_iter().enumerate() {
            let column = index / rows_per_column;
            let extra = if columns == 1 && index > 1 {
                period.extra_rows()
            } else {
                0
            };
            let offset = (index % rows_per_column) as u16 + extra;
            let row = line(content, offset);
            if row.is_empty() {
                continue;
            }
            let label_width = activity_label_width(column_width);
            let label = if label.width() > usize::from(label_width) {
                [
                    "Repo",
                    if label == "Saved period" {
                        "Saved"
                    } else {
                        "Dates"
                    },
                    "PRs",
                    "Issues",
                ][index]
            } else {
                label
            };
            let label_area = Rect::new(
                row.x + column as u16 * column_width,
                row.y,
                label_width,
                row.height,
            );
            let value_area = Rect::new(
                label_area.right(),
                row.y,
                column_width.saturating_sub(label_area.width + 1),
                row.height,
            );
            self.text(label_area, label, self.caption());
            if index == 1 {
                for (index, text) in period.lines.iter().enumerate() {
                    let row = line(
                        content,
                        offset + index as u16 + u16::from(period.full_column),
                    );
                    let field = if period.full_column {
                        Rect::new(label_area.x, row.y, column_width, row.height)
                    } else {
                        Rect::new(value_area.x, row.y, value_area.width, row.height)
                    };
                    self.text(field, text, ink(self.palette.text));
                }
                continue;
            }
            self.text(
                value_area,
                &value,
                ink(if partial {
                    self.palette.notice
                } else {
                    self.palette.text
                }),
            );
        }
        for (index, status) in status.iter().enumerate() {
            self.text(
                line(
                    content,
                    (rows_per_column + index) as u16 + period.extra_rows(),
                ),
                status,
                ink(self.palette.notice),
            );
        }
    }

    fn section(
        &mut self,
        rect: Rect,
        title: &str,
        total: &str,
        accent: Color,
        top_padding: u16,
    ) -> Rect {
        if rect.width < 5 || rect.height < top_padding + 3 {
            return Rect::ZERO;
        }
        self.buf
            .set_style(rect, Style::default().bg(self.palette.surface));
        let heading = line(rect, top_padding);
        self.buf
            .set_style(heading, Style::default().bg(self.palette.panel_heading));
        let total_width = total.width() as u16;
        let show_total = !total.is_empty() && total_width + title.width() as u16 + 7 <= rect.width;
        let available = rect.width - 4 - if show_total { total_width + 2 } else { 0 };
        self.text(
            Rect::new(rect.x + 2, heading.y, available, 1),
            title,
            ink(accent).add_modifier(Modifier::BOLD),
        );
        if show_total {
            let number = Rect::new(rect.right() - total_width - 2, heading.y, total_width, 1);
            self.text(number, total, ink(self.palette.text));
        }
        Rect::new(
            rect.x + 2,
            heading.y + 1,
            rect.width - 4,
            rect.height - top_padding - 2,
        )
    }

    fn card(&mut self, rect: Rect, index: usize, data: Option<&Loaded>, offset: usize) -> usize {
        let metric = Metric::ALL[index];
        let accent = self.palette.metrics[index];
        let panel = data.map(|data| &data.snapshot.panels[index]);
        let inner = self.section(
            rect,
            metric.title(),
            panel.map_or("_", |panel| &panel.title_count),
            accent,
            CARD_TOP_PADDING,
        );
        // Both rows of cards share the viewport. Within each card, the plot
        // grows with the terminal and the list and controls stay below it.
        let graph_minimum = panel
            .filter(|_| metric == Metric::Clarify)
            .map_or(2, |panel| 1 + clarification_legend_rows(inner.width, panel));
        let graph_height = (inner.height / 2)
            .max(graph_minimum)
            .min(inner.height.saturating_sub(3));
        let [graph, header, findings, footer] = Layout::vertical([
            Constraint::Length(graph_height),
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        if let Some(panel) = panel {
            self.graph(graph, metric, panel, accent);
        } else {
            let track = line(graph, graph.height.saturating_sub(1) / 2);
            self.track(track);
            self.text(track, "_", self.caption());
        }
        let (full, short) = action_labels(metric);
        let padded = format!(" {full} ");
        let (action_label, heading) = if padded.width() <= usize::from(inner.width / 2) {
            (padded.as_str(), "Actions")
        } else {
            (short, "Act")
        };
        let action_width = action_label.width().max(heading.len()) as u16;
        let (index_heading, action_heading) = result_columns(header, action_width);
        self.text(
            index_heading,
            "Findings",
            ink(self.palette.text).add_modifier(Modifier::BOLD),
        );
        self.text(action_heading, heading, self.caption());
        let capacity = usize::from(findings.height.max(1));
        let Some(panel) = panel else {
            self.text(line(findings, 0), "_", self.caption());
            return capacity;
        };
        let offset = offset.min(panel.rows.len().saturating_sub(1));
        let can_prepare =
            metric != Metric::Practices || data.is_some_and(|data| data.rule_root.is_some());
        if panel.rows.is_empty() {
            let empty = if data.is_some_and(|data| data.cached) {
                "Details available after a successful refresh."
            } else {
                metric_explanation(metric).0
            };
            let (text, button) = result_columns(findings, action_width);
            for (index, detail) in wrap_words(empty, usize::from(text.width))
                .iter()
                .enumerate()
            {
                self.text(line(text, index as u16), detail, self.caption());
            }
            self.text(line(button, 0), action_label, self.caption());
        }
        let visible = panel.rows.iter().enumerate().skip(offset).take(capacity);
        let summary_width = visible
            .clone()
            .map(|(_, row)| row.summary.width())
            .max()
            .unwrap_or(0) as u16;
        for (n, row) in visible {
            let (result, button) =
                result_columns(line(findings, (n - offset) as u16), action_width);
            let summary_width = summary_width.min(result.width / 2);
            let [title, meta] =
                Layout::horizontal([Constraint::Fill(1), Constraint::Length(summary_width)])
                    .spacing(1)
                    .areas(result);
            let action = Action::Detail(index, n);
            let hot =
                self.focus == Some(action) || self.pointer.is_some_and(|at| result.contains(at));
            self.text(
                title,
                &row.title,
                ink(if hot { accent } else { self.palette.text }),
            );
            self.text(meta, &row.summary, self.caption());
            self.hits.push((result, action));
            if can_prepare {
                self.action(
                    button,
                    action_label,
                    Action::PrepareRow(index, n),
                    ink(self.palette.text).add_modifier(Modifier::BOLD),
                );
            } else {
                self.text(button, action_label, self.caption());
            }
        }

        let compact = footer.width < 28;
        let about = if compact { "About" } else { "How counted" };
        let mut nav = vec![(about, Action::ExplainMetric(index))];
        if offset > 0 {
            nav.push(("‹", Action::RowPage(index, offset.saturating_sub(capacity))));
        }
        if offset + capacity < panel.rows.len() {
            let more = if compact { "›" } else { "More ›" };
            nav.push((more, Action::RowPage(index, offset + capacity)));
        }
        let label = self.buttons_right(footer, &nav);
        if !panel.rows.is_empty() {
            self.text(
                label,
                &format!(
                    "{}–{} of {}",
                    offset + 1,
                    (offset + capacity).min(panel.rows.len()),
                    panel.rows.len()
                ),
                self.caption(),
            );
        }
        capacity
    }

    fn graph(&mut self, area: Rect, metric: Metric, panel: &Panel, accent: Color) {
        match metric {
            Metric::Reopened => {
                let peak = panel
                    .series
                    .iter()
                    .map(|(_, value)| *value)
                    .max()
                    .unwrap_or(0)
                    .max(1);
                let plot_height = area.height.saturating_sub(1);
                let widths = Layout::horizontal([Constraint::Fill(1); 5]).spacing(1);
                let baseline = widths.split(line(area, plot_height.saturating_sub(1)));
                let labels = widths.split(line(area, plot_height));
                for (week, (base, label)) in baseline.iter().zip(labels.iter()).enumerate() {
                    let value = panel.series.get(week).map_or(0, |(_, value)| *value);
                    self.text(
                        *base,
                        &"▁".repeat(usize::from(base.width)),
                        ink(self.palette.track),
                    );
                    let fill = value
                        .saturating_mul(usize::from(plot_height))
                        .div_ceil(peak) as u16;
                    let width = (base.width / 2).clamp(1, 6).min(base.width);
                    let x = base.x + (base.width - width) / 2;
                    for offset in plot_height.saturating_sub(fill)..plot_height {
                        let plot_row = Rect::new(x, area.y + offset, width, 1);
                        self.text(plot_row, &"█".repeat(usize::from(width)), ink(accent));
                    }
                    let mut text = format!("W{} {value}", week + 1);
                    if text.width() > usize::from(label.width) {
                        text = value.to_string();
                    }
                    self.text(*label, &text, self.caption());
                }
            }
            Metric::Clarify => {
                let total: usize = panel.series.iter().map(|(_, value)| value).sum();
                let legend_rows = clarification_legend_rows(area.width, panel);
                let bar_height = (area.height / 4)
                    .clamp(1, 3)
                    .min(area.height.saturating_sub(legend_rows));
                let bar_top = (area.height.saturating_sub(bar_height + legend_rows)) / 2;
                for offset in bar_top..bar_top + bar_height {
                    self.track(line(area, offset));
                }
                let width = usize::from(area.width);
                // Give each nonzero series a cell before distributing the
                // remaining track by proportion, so rare gaps stay visible.
                let active = panel.series.iter().filter(|(_, value)| *value > 0).count();
                let reserve = usize::from(width >= active);
                let proportional_width = width - reserve * active;
                let mut previous = 0;
                let mut cumulative = 0;
                let mut visible_series = 0;
                let columns = 4 / usize::from(legend_rows);
                let legend = Layout::horizontal(vec![Constraint::Fill(1); columns]);
                for (index, (label, short)) in [
                    ("Ready", "S"),
                    ("Outcome", "O"),
                    ("Repro", "R"),
                    ("Both", "B"),
                ]
                .into_iter()
                .enumerate()
                {
                    let count = panel.series.get(index).map_or(0, |(_, count)| *count);
                    let color = self.palette.clarification[index];
                    cumulative += count;
                    visible_series += usize::from(count != 0);
                    let end = cumulative.saturating_mul(proportional_width) / total.max(1)
                        + reserve * visible_series;
                    let segment = "━".repeat(end - previous);
                    for offset in bar_top..bar_top + bar_height {
                        let filled = Rect::new(
                            area.x + previous as u16,
                            area.y + offset,
                            (end - previous) as u16,
                            1,
                        );
                        self.text(filled, &segment, ink(color));
                    }
                    previous = end;
                    let rect = legend
                        .split(line(area, bar_top + bar_height + (index / columns) as u16))
                        [index % columns];
                    let value = count.to_string();
                    let text = if usize::from(rect.width) > label.len() + value.len() {
                        format!("{label} {value}")
                    } else if usize::from(rect.width) > short.len() + value.len() {
                        format!("{short} {value}")
                    } else {
                        format!("{short}{value}")
                    };
                    self.text(rect, &text, ink(color));
                }
            }
            Metric::Practices | Metric::Regressions => {
                let peak = panel
                    .series
                    .iter()
                    .map(|(_, value)| *value)
                    .max()
                    .unwrap_or(0)
                    .max(1);
                if panel.series.is_empty() {
                    let label = if metric == Metric::Practices {
                        "Occurrences"
                    } else {
                        "Reports"
                    };
                    self.ranked_bar(
                        line(area, area.height.saturating_sub(1) / 2),
                        label,
                        0,
                        peak,
                        accent,
                    );
                } else {
                    let visible = panel.series.len().min(4).min(usize::from(area.height));
                    for (index, (label, count)) in panel.series.iter().take(visible).enumerate() {
                        let y = ((index * 2 + 1) * usize::from(area.height) / (visible * 2)) as u16;
                        self.ranked_bar(line(area, y), label, *count, peak, accent);
                    }
                }
            }
        }
    }

    fn track(&mut self, area: Rect) {
        self.text(
            area,
            &"░".repeat(usize::from(area.width)),
            ink(self.palette.track),
        );
    }

    fn history_lines(
        &self,
        rows: &mut Vec<(String, Option<Action>, Style)>,
        data: &Loaded,
        width: u16,
    ) {
        let text = ink(self.palette.text);
        let muted = self.caption();
        add_lines(
            rows,
            "UTC months · _ unmeasured · ≥ minimum observed",
            width,
            muted,
        );
        add_lines(
            rows,
            "Practices and regressions count first observations. Reopening totals are observed minimums by event date. To clarify uses the latest collection in each month.",
            width,
            muted,
        );
        for month in &data.history {
            rows.push((String::new(), None, muted));
            add_lines(rows, &month.month, width, text.add_modifier(Modifier::BOLD));
            let observed = |count: usize, partial: bool| match (month.collections, count, partial) {
                (0, 0, _) => "_".into(),
                (0, _, _) | (_, _, true) => format!("≥{count}"),
                _ => count.to_string(),
            };
            let practices = observed(
                month.practices.iter().map(|(_, count)| count).sum(),
                month.partial_reviews > 0,
            );
            let regressions = observed(month.regressions, false);
            let reopened = observed(month.reopenings, true);
            let clarify = month
                .awaiting_clarification
                .map_or_else(|| "_".into(), |count| count.to_string());
            add_lines(
                rows,
                &format!("Practices {practices} · Regressions {regressions}"),
                width,
                text,
            );
            add_lines(
                rows,
                &format!("Reopenings {reopened} · To clarify {clarify}"),
                width,
                text,
            );
            let coverage = if month.collections == 0 {
                "No collections in this month".into()
            } else {
                format!(
                    "Collections {} · Partial PR feedback {} · Partial issue histories {}",
                    month.collections, month.partial_reviews, month.partial_histories
                )
            };
            add_lines(rows, &coverage, width, muted);
            for (practice, count) in &month.practices {
                add_lines(
                    rows,
                    &format!("  {count}  {practice}"),
                    width,
                    ink(self.palette.metrics[0]),
                );
            }
        }
    }

    fn ranked_bar(&mut self, area: Rect, label: &str, count: usize, peak: usize, accent: Color) {
        let value = count.to_string();
        let count_width = (peak.to_string().len() as u16 + 2).min(area.width);
        let [name, chart, count_area] = Layout::horizontal([
            Constraint::Percentage(44),
            Constraint::Fill(1),
            Constraint::Length(count_width),
        ])
        .areas(area);
        self.text(name, label, self.caption());
        self.track(chart);
        let filled = count
            .saturating_mul(usize::from(chart.width))
            .div_ceil(peak);
        self.text(chart, &"━".repeat(filled), ink(accent));
        let digits = usize::from(count_area.width.saturating_sub(1));
        self.text(count_area, &format!("{value:>digits$} "), ink(accent));
    }

    fn overlay(
        &mut self,
        rect: Rect,
        overlay: &super::Overlay,
        data: &Loaded,
        row: Option<&morpheus::github::dashboard::Row>,
        feedback: Option<&str>,
    ) -> usize {
        Clear.render(rect, self.buf);
        let metric = Metric::ALL[overlay.panel];
        let panel = &data.snapshot.panels[overlay.panel];
        let can_write = data.rule_root.is_some();
        let title = match (&overlay.page, row) {
            (DetailPage::Metric, _) => metric.title(),
            (DetailPage::History, _) => "Issues history",
            (DetailPage::Summary, Some(row)) => row.title.as_str(),
            (DetailPage::Evidence(index), Some(row)) => row
                .evidence
                .get(*index)
                .map_or("Evidence", |source| source.label.as_str()),
            (DetailPage::Draft, Some(row)) => match row.action {
                RowAction::Draft { label, .. } => label,
                _ => "Draft",
            },
            (DetailPage::Rule(preview), _) if preview.creates_file() => "Create AGENTS.md",
            (DetailPage::Rule(_), _) => "AGENTS.md patch",
            (DetailPage::Review(_), _) => "GitHub report review",
            (_, None) => return 0,
        };
        let inner = self.section(rect, title, "", self.palette.text, 0);
        let width = inner.width;
        let compact = width < 18;
        let mut rows: Vec<(String, Option<Action>, Style)> = Vec::new();
        let text = ink(self.palette.text);
        let muted = self.caption();
        let mut buttons = vec![("Back", Action::Back)];
        if inner.height < 2 {
            self.text(line(rect, 0), "Resize to view", muted);
            self.buttons_right(line(rect, rect.height.saturating_sub(1)), &buttons);
            return 0;
        }

        match (&overlay.page, row) {
            (DetailPage::History, _) => self.history_lines(&mut rows, data, width),
            (DetailPage::Metric, _) => {
                let (empty, explanation) = metric_explanation(metric);
                add_lines(
                    &mut rows,
                    &panel.title_count,
                    width,
                    ink(self.palette.metrics[overlay.panel]),
                );
                rows.push((String::new(), None, text));
                add_lines(&mut rows, explanation, width, text);
                if metric == Metric::Practices && !can_write {
                    add_lines(
                        &mut rows,
                        "Rule previews are available for the current checkout's repository.",
                        width,
                        muted,
                    );
                }
                if panel.rows.is_empty() && !data.cached {
                    rows.push((String::new(), None, text));
                    add_lines(&mut rows, empty, width, muted);
                }
            }
            (DetailPage::Summary, Some(row)) => {
                add_lines(&mut rows, &row.summary, width, muted);
                add_lines(&mut rows, row.impact, width, text);
                rows.push((String::new(), None, text));
                add_lines(&mut rows, "Sources", width, ink(self.palette.metrics[1]));
                for (index, source) in row.evidence.iter().enumerate() {
                    rows.push((
                        format!("  {}  ›", source.label),
                        Some(Action::Evidence(index)),
                        text,
                    ));
                }
                match &row.action {
                    RowAction::Rule(_) if can_write => buttons.push((
                        if compact { "Preview" } else { "Preview rule" },
                        Action::Prepare,
                    )),
                    RowAction::Rule(_) => {
                        add_lines(
                            &mut rows,
                            "Rule editing is available for the current project's GitHub origin.",
                            width,
                            muted,
                        );
                    }
                    RowAction::Draft { label, .. } => {
                        buttons.push((if compact { "Draft" } else { label }, Action::Prepare))
                    }
                }
            }
            (DetailPage::Evidence(index), Some(row)) => {
                if let Some(source) = row.evidence.get(*index) {
                    add_lines(&mut rows, &source.text, width, text);
                    if self.source_links {
                        rows.push((String::new(), None, text));
                        add_lines(&mut rows, &source.url, width, muted);
                        buttons.push((
                            if compact { "Open" } else { "Open GitHub" },
                            Action::OpenGitHub(*index),
                        ));
                    }
                    if self.can_send_report {
                        add_lines(
                            &mut rows,
                            "The session model checks this report. Sending saves it in the session history.",
                            width,
                            muted,
                        );
                        buttons.push((
                            if compact { "Send" } else { "Send to agent" },
                            Action::SendToAgent(*index),
                        ));
                    }
                }
            }
            (DetailPage::Review(page), _) => match page {
                ReviewPage::Checking(job) => add_lines(
                    &mut rows,
                    &format!("{} Checking GitHub report", job.spinner.current_char()),
                    width,
                    text,
                ),
                ReviewPage::Failed(problem) => {
                    add_lines(&mut rows, problem.title, width, text);
                    add_lines(&mut rows, problem.next_step, width, muted);
                }
                ReviewPage::Checked(checked) => {
                    let assessment = checked.review.assessment();
                    let status = match assessment {
                        ReportAssessment::Blocked => "Blocked. Explicit prompt injection detected.",
                        ReportAssessment::Ready(_) => "Report check passed.",
                        ReportAssessment::AwaitingHumanApproval(reason) => {
                            buttons.push((
                                if compact {
                                    "Approve"
                                } else {
                                    "Approve and send"
                                },
                                Action::ApproveReport,
                            ));
                            match reason {
                                ReviewReason::ApprovalRequired => {
                                    "The policy requires your approval."
                                }
                                ReviewReason::SourceNotAllowlisted(hop) if hop.actor.is_none() => {
                                    "A source in the chain could not be verified."
                                }
                                ReviewReason::SourceNotAllowlisted(_) => {
                                    "A source in the chain is outside the allowlist."
                                }
                                ReviewReason::SuspiciousContent => {
                                    "The observer flagged suspicious content. Review before sending."
                                }
                                ReviewReason::ObserverUnavailable(_) => {
                                    "The observer could not classify this report. Review before sending."
                                }
                            }
                        }
                    };
                    add_lines(&mut rows, status, width, ink(self.palette.metrics[0]));
                    let repository = checked.report.repository();
                    add_lines(
                        &mut rows,
                        &format!(
                            "{}/{} #{}",
                            repository.owner(),
                            repository.name(),
                            checked.report.number()
                        ),
                        width,
                        muted,
                    );
                    rows.push((String::new(), None, text));
                    add_lines(&mut rows, "Source chain", width, muted);
                    for hop in checked.report.provenance() {
                        let role = match hop.role {
                            ProvenanceRole::Publisher => "Publisher",
                            ProvenanceRole::PublisherAccount => "Publishing account",
                            ProvenanceRole::ReviewThreadAuthor => "Review thread author",
                            ProvenanceRole::PullRequestAuthor => "Pull request author",
                            ProvenanceRole::AutomationOrigin => "Automation origin",
                        };
                        let actor = hop.actor.as_ref().map_or_else(
                            || "Unverified".into(),
                            |actor| format!("{} ({})", report_text(&actor.name), actor.identity),
                        );
                        let needs_approval = matches!(assessment,
                            ReportAssessment::AwaitingHumanApproval(
                                ReviewReason::SourceNotAllowlisted(source)) if source == hop);
                        let label = if needs_approval {
                            format!("{role} · {actor} · approval required")
                        } else {
                            format!("{role} · {actor}")
                        };
                        add_lines(&mut rows, &label, width, text);
                    }
                    if checked
                        .report
                        .provenance()
                        .iter()
                        .any(|hop| hop.actor.is_some())
                    {
                        buttons.insert(
                            1,
                            (
                                if compact { "IDs" } else { "Copy source IDs" },
                                Action::CopySourceIdentities,
                            ),
                        );
                    }
                    rows.push((String::new(), None, text));
                    add_lines(&mut rows, "Report content", width, muted);
                    add_lines(&mut rows, &report_text(checked.report.title()), width, text);
                    if let Some(location) = checked.report.location() {
                        add_lines(
                            &mut rows,
                            &format!("File · {}", report_text(&location.path)),
                            width,
                            muted,
                        );
                        if let Some(line) = location.line.or(location.original_line) {
                            let side = match location.side {
                                Some(morpheus::github::DiffSide::Left) => " · left",
                                Some(morpheus::github::DiffSide::Right) => " · right",
                                _ => "",
                            };
                            add_lines(&mut rows, &format!("Line {line}{side}"), width, muted);
                        }
                    }
                    if let Some(body) = checked.report.body() {
                        add_lines(&mut rows, &report_text(body), width, text);
                    }
                }
            },
            (DetailPage::Draft, Some(row)) => {
                if let RowAction::Draft { text: draft, .. } = &row.action {
                    add_lines(&mut rows, draft, width, text);
                    buttons.push((
                        if compact { "Copy" } else { "Copy draft" },
                        Action::CopyDraft,
                    ));
                }
            }
            (DetailPage::Rule(preview), _) => {
                add_lines(&mut rows, &preview.path.display().to_string(), width, muted);
                rows.push((String::new(), None, text));
                for line in preview
                    .addition
                    .lines()
                    .filter(|line| !line.starts_with("<!--"))
                {
                    add_lines(
                        &mut rows,
                        &format!("+ {line}"),
                        width,
                        ink(self.palette.metrics[3]),
                    );
                }
                if preview.creates_file() {
                    buttons.push((
                        if compact { "Apply" } else { "Apply rule" },
                        Action::SaveRule,
                    ));
                } else {
                    buttons.push((
                        if compact { "Copy" } else { "Copy patch" },
                        Action::CopyRulePatch,
                    ));
                }
            }
            (_, None) => {}
        }
        let stack_controls = button_width(&buttons, 0) > usize::from(width);
        let footer_height = if stack_controls {
            buttons.len() as u16
        } else {
            1
        };
        if footer_height >= inner.height {
            self.text(line(inner, 0), "Resize to view", muted);
            self.buttons_right(line(inner, inner.height - 1), &buttons[..1]);
            return 0;
        }
        let status_height = u16::from(inner.height > footer_height + 1);
        let [content, status, footer] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(status_height),
            Constraint::Length(footer_height),
        ])
        .areas(inner);
        let max_scroll = rows.len().saturating_sub(usize::from(content.height));
        let scroll = overlay.scroll.min(max_scroll);
        for (index, (row, action, style)) in rows
            .into_iter()
            .skip(scroll)
            .take(usize::from(content.height))
            .enumerate()
        {
            let area = line(content, index as u16);
            if let Some(action) = action {
                self.action(area, &row, action, style);
            } else {
                self.text(area, &row, style);
            }
        }
        let mut nav = Vec::new();
        if scroll != 0 {
            nav.push(("↑", Action::ScrollDetails(-4)));
        }
        if scroll < max_scroll {
            nav.push(("↓", Action::ScrollDetails(4)));
        }
        let mut remainder = footer;
        if stack_controls {
            for (index, button) in buttons.iter().enumerate() {
                let free =
                    self.buttons_right(line(footer, index as u16), std::slice::from_ref(button));
                if index == 0 {
                    remainder = free;
                }
            }
        } else {
            remainder = self.buttons_right(footer, &buttons);
        }
        let status = self.buttons_right(
            if status_height == 0 {
                remainder
            } else {
                status
            },
            &nav,
        );
        if let Some(feedback) = feedback {
            self.text(status, feedback, ink(self.palette.notice));
        }
        // Enter initially focuses Back, including on a write preview.
        self.hits
            .sort_by_key(|(_, action)| u8::from(*action != Action::Back));
        max_scroll
    }
}

fn report_text(input: &str) -> String {
    let mut text = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch != '\n'
            && (ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        {
            text.extend(ch.escape_unicode());
        } else {
            text.push(ch);
        }
    }
    text
}

struct Period {
    lines: Vec<String>,
    full_column: bool,
}

impl Period {
    fn new(data: Option<&Loaded>, column_width: u16) -> Self {
        let Some(data) = data else {
            return Self {
                lines: vec!["_".into()],
                full_column: false,
            };
        };
        let since = data.snapshot.since.format("%d %b");
        let until = data.snapshot.updated.format("%d %b");
        let range = format!("{since} – {until} UTC");
        let value_width =
            usize::from(column_width.saturating_sub(activity_label_width(column_width) + 1));
        if range.width() <= value_width {
            Self {
                lines: vec![range],
                full_column: false,
            }
        } else {
            let end = format!("{until} UTC");
            let full_column = value_width < end.width();
            Self {
                lines: vec![format!("{since} –"), end],
                full_column,
            }
        }
    }

    fn extra_rows(&self) -> u16 {
        self.lines.len() as u16 - 1 + u16::from(self.full_column)
    }
}

fn activity_label_width(column: u16) -> u16 {
    (column / 2).min(16)
}

fn clarification_legend_rows(width: u16, panel: &Panel) -> u16 {
    let shortest_label = panel
        .series
        .iter()
        .map(|(_, count)| count.to_string().len() + 1)
        .max()
        .unwrap_or(2);
    [1, 2, 4]
        .into_iter()
        .find(|rows| usize::from(width) / (4 / usize::from(*rows)) >= shortest_label)
        .unwrap_or(4)
}

fn result_columns(rect: Rect, action_width: u16) -> (Rect, Rect) {
    let [result, action] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(action_width)])
            .spacing(1)
            .areas(rect);
    (result, action)
}

fn button_width(buttons: &[(&str, Action)], padding: usize) -> usize {
    buttons
        .iter()
        .map(|(label, _)| label.width() + padding)
        .sum::<usize>()
        + buttons.len().saturating_sub(1)
}

fn action_labels(metric: Metric) -> (&'static str, &'static str) {
    match metric {
        Metric::Practices => ("Preview rule", "Rule"),
        Metric::Regressions => ("Draft test", "Test"),
        Metric::Reopened => ("Draft validation", "Check"),
        Metric::Clarify => ("Draft question", "Ask"),
    }
}

/// Share every available cell among the tracks. The first `remainder` tracks
/// get one extra cell, and the final track always ends at `length`.
fn grid_tracks(length: u16, count: usize, gap: u16) -> impl Iterator<Item = (u16, u16)> {
    let extent = usize::from(length);
    let gaps = count - 1;
    let gap = usize::from(gap).min(extent / gaps.max(1));
    let usable = extent - gaps * gap;
    let base = usable / count;
    let remainder = usable % count;
    (0..count).map(move |index| {
        let start = index * (base + gap) + index.min(remainder);
        let size = base + usize::from(index < remainder);
        (start as u16, size as u16)
    })
}

fn metric_explanation(metric: Metric) -> (&'static str, &'static str) {
    match metric {
        Metric::Practices => (
            "No repeated practices in this sample.",
            "A practice is listed when two distinct occurrences match the catalog. Open a finding to inspect the issue or review evidence. Preview rule drafts a local instruction for AGENTS.md.",
        ),
        Metric::Regressions => (
            "No reported regressions in this period.",
            "Reports that describe a previously working behavior become candidates for a regression test. Draft test prepares a case to verify against the repository.",
        ),
        Metric::Reopened => (
            "No reopening events in checked histories.",
            "Each reopening event adds one to its week, even if the issue was closed again. Draft validation prepares a checklist for rechecking the earlier fix.",
        ),
        Metric::Clarify => (
            "No open reports flagged for clarification.",
            "Open reports are checked for an expected outcome and, for bug reports, reproduction steps. Draft question prepares a request for the missing detail.",
        ),
    }
}

fn add_lines(
    rows: &mut Vec<(String, Option<Action>, Style)>,
    text: &str,
    width: u16,
    style: Style,
) {
    rows.extend(
        text.split('\n')
            .flat_map(|line| wrap_words(line.trim_end(), usize::from(width)))
            .map(|line| (line, None, style)),
    );
}

fn line(rect: Rect, offset: u16) -> Rect {
    if offset >= rect.height {
        Rect::ZERO
    } else {
        Rect::new(rect.x, rect.y + offset, rect.width, 1)
    }
}

fn ink(color: Color) -> Style {
    Style::default().fg(color)
}

fn activity_status(data: Option<&Loaded>, refresh_error: Option<Problem>) -> Vec<String> {
    let mut status = Vec::new();
    if let Some(problem) = refresh_error.or_else(|| {
        let snapshot = &data?.snapshot;
        snapshot
            .reviews
            .error
            .or(snapshot.histories.error)
            .map(Problem::from)
    }) {
        status.push(format!("{}. {}", problem.title, problem.next_step));
    }
    match data.and_then(|data| data.history_problem) {
        Some(HistoryProblem::SaveFailed) => {
            status.push("Could not save issues history. Refresh to try again.".into())
        }
        Some(HistoryProblem::RepositoryUnverified) => status.push(
            "Repository verification interrupted. The current results were not saved.".into(),
        ),
        Some(HistoryProblem::PrivateAccessUnverified) => {
            status.push("Private history requires verified pull request access.".into())
        }
        None => {}
    }
    status
}
