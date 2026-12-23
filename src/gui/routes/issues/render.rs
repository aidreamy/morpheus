use gpui::{
    ClipboardItem, Context, Div, FontWeight, KeyDownEvent, Modifiers, MouseButton, ScrollHandle,
    Window, div, prelude::*, px, relative,
};
use morpheus::github::{
    DiffSide, ProvenanceRole, ReportAssessment, ReviewReason,
    dashboard::{CLARIFICATION_LABELS, Metric, RowAction, SampleCoverage, history::Month},
    issues::{
        CheckedReport, HistoryProblem, InboxEntry, Problem, SETTINGS_GUIDE, export_issues,
        export_report, report_text,
    },
};

use super::{Issues, Navigate, OverlayKind, Page, ReportSelection, Review, Selection};
use crate::{
    component::{detail_box::render as card, spinner::spinner},
    keymap::Cancel,
    routes::{activate, content, handle_tab, message, section, titled_section},
    theme::{self, Theme},
    ui::{button, button_with_content},
};

pub(super) const ROWS_PER_PAGE: usize = 5;

impl Render for Issues {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *theme::current(cx);
        let dashboard = matches!(self.page, Page::Dashboard);
        let wide = window.viewport_size().width >= px(900.);
        let scroll = if dashboard {
            &self.dashboard_scroll
        } else {
            &self.detail_scroll
        };
        let body = if dashboard {
            self.dashboard(wide, &theme, cx)
        } else {
            self.detail(&theme, cx)
        };

        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .bg(theme.surface)
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                if !this.back(window, cx) {
                    cx.propagate();
                }
            }))
            .child(
                content()
                    .track_focus(&self.focus)
                    .track_scroll(scroll)
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if matches!(this.page, Page::Dashboard)
                            && is_help_shortcut(event)
                            && let Some(index) = this
                                .metric_focus
                                .iter()
                                .position(|focus| focus.contains_focused(window, cx))
                        {
                            this.open_overlay(
                                OverlayKind::MetricHelp(Metric::ALL[index]),
                                window,
                                cx,
                            );
                            cx.stop_propagation();
                            return;
                        }
                        let scroll = if matches!(this.page, Page::Dashboard) {
                            &this.dashboard_scroll
                        } else {
                            &this.detail_scroll
                        };
                        if matches!(this.page, Page::EditReport(_, _))
                            || !scroll_on_key(scroll, event, cx)
                        {
                            handle_tab(event, window, cx);
                        }
                    }))
                    .child(titled_section(
                        "Issues",
                        section()
                            .max_w(px(if dashboard { 1160. } else { 760. }))
                            .gap(px(14.))
                            .children(
                                self.feedback
                                    .as_deref()
                                    .map(|text| message(&theme, text.to_owned())),
                            )
                            .child(body)
                            .when(dashboard, |section| {
                                section.child(
                                    card(&theme)
                                        .child(title("Configure issue delegation"))
                                        .child(message(&theme, SETTINGS_GUIDE))
                                        .child(controls().child(activate(
                                            cx,
                                            button(
                                                &theme,
                                                "issues-settings",
                                                "Open Issues settings",
                                            ),
                                            |_, cx| cx.emit(Navigate::Settings),
                                        ))),
                                )
                            }),
                    )),
            )
            .children(self.render_overlay(theme, cx))
    }
}

impl Issues {
    fn render_overlay(&self, theme: Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let overlay = self.overlay.as_ref()?;
        let (label, width, body) = match overlay.kind {
            OverlayKind::History => (
                "Issues history",
                px(760.),
                self.loaded.as_ref().map_or_else(
                    || message(&theme, "No history available."),
                    |data| history(&theme, &data.history),
                ),
            ),
            OverlayKind::MetricHelp(metric) => (metric.title(), px(480.), prose(metric.help())),
        };
        let close = cx.listener(|this, _, window, cx| {
            this.close_overlay(window, cx);
        });
        Some(
            div()
                .id("issues-overlay")
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .p(px(16.))
                .bg(theme.scrim)
                .on_mouse_down(MouseButton::Left, close)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    let Some(overlay) = &this.overlay else { return };
                    if matches!(overlay.kind, OverlayKind::MetricHelp(_)) && is_help_shortcut(event)
                    {
                        this.close_overlay(window, cx);
                        cx.stop_propagation();
                    } else if event.keystroke.key == "tab" {
                        // Close is the only tab stop within this overlay.
                        cx.stop_propagation();
                    } else {
                        scroll_on_key(&overlay.scroll, event, cx);
                    }
                }))
                .child(
                    card(&theme)
                        .occlude()
                        .w_full()
                        .max_w(width)
                        .max_h_full()
                        .min_h_0()
                        .bg(theme.menu)
                        .border_color(theme.menu_border)
                        .shadow_md()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .flex_shrink_0()
                                .gap(px(8.))
                                .child(title(label))
                                .child(
                                    button(&theme, "close-issues-overlay", "Close")
                                        .track_focus(&overlay.focus)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.close_overlay(window, cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .id("issues-overlay-scroll")
                                .min_h_0()
                                .overflow_y_scroll()
                                .track_scroll(&overlay.scroll)
                                .child(body),
                        ),
                ),
        )
    }

    fn dashboard(&self, wide: bool, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let mut activity = card(theme);
        let loading = self.refresh_job.is_some();
        if let Some(data) = &self.loaded {
            let snapshot = &data.snapshot;
            activity = activity
                .child(title(format!(
                    "{}/{}",
                    snapshot.repository.owner(),
                    snapshot.repository.name()
                )))
                .child(message(
                    theme,
                    format!(
                        "{} – {} UTC · {}",
                        snapshot.since.format("%b %d, %Y"),
                        snapshot.updated.format("%b %d, %Y"),
                        if data.cached {
                            "Saved sample"
                        } else if loading || self.problem.is_some() {
                            "Previous sample"
                        } else {
                            "Latest sample"
                        },
                    ),
                ))
                .child(message(
                    theme,
                    format!("Collected at {} UTC", snapshot.updated.format("%H:%M")),
                ))
                .child(
                    controls()
                        .child(coverage(theme, "PR feedback", &snapshot.reviews))
                        .child(coverage(theme, "Issue histories", &snapshot.histories)),
                );
            if let Some(problem) = data.history_problem {
                activity = activity.child(message(theme, match problem {
                    HistoryProblem::SaveFailed => "Could not save Issues history. Refresh to try again.",
                    HistoryProblem::RepositoryUnverified =>
                        "Repository verification interrupted. The current results were not saved.",
                    HistoryProblem::PrivateAccessUnverified =>
                        "Private history requires verified pull request access.",
                }));
            }
        }
        if let Some(problem) = self.problem {
            activity = activity
                .child(heading(problem.title))
                .child(message(theme, problem.next_step));
        }
        let has_history = self
            .loaded
            .as_ref()
            .is_some_and(|data| !data.history.is_empty());
        activity = activity.child(
            controls()
                .child(if loading {
                    controls()
                        .child(spinner(theme.text, 14.))
                        .child(message(
                            theme,
                            if self.loaded.is_some() {
                                "Refreshing"
                            } else {
                                "Loading GitHub activity"
                            },
                        ))
                        .into_any_element()
                } else {
                    button(theme, "refresh", "Refresh")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.focus(window, cx);
                            this.refresh(true, cx);
                        }))
                        .into_any_element()
                })
                .when(has_history, |bar| {
                    bar.child(button(theme, "history", "History").on_click(cx.listener(
                        |this, _, window, cx| this.open_overlay(OverlayKind::History, window, cx),
                    )))
                })
                .when(
                    self.loaded
                        .as_ref()
                        .is_some_and(|data| data.snapshot.inbox.is_some()),
                    |bar| {
                        bar.child(activate(
                            cx,
                            button(theme, "export-issues", "Export reports"),
                            |this, cx| {
                                if let Some(data) = &this.loaded {
                                    this.export_feedback(export_issues(data), cx);
                                }
                            },
                        ))
                    },
                ),
        );
        let Some(_) = self.loaded else {
            return activity;
        };
        let panels = div().flex().flex_col().gap(px(14.)).children(
            Metric::ALL
                .chunks(if wide { 2 } else { 1 })
                .enumerate()
                .map(|(index, metrics)| {
                    let start = index * if wide { 2 } else { 1 };
                    div().flex().gap(px(14.)).w_full().min_w_0().children(
                        metrics.iter().enumerate().map(|(offset, &metric)| {
                            self.metric_card(start + offset, metric, theme, cx)
                        }),
                    )
                }),
        );
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(activity)
            .children(
                self.loaded
                    .as_ref()
                    .and_then(|data| data.snapshot.inbox.as_ref())
                    .map(|inbox| {
                        let mut body = card(theme)
                            .child(title("Open reports"))
                            .child(message(theme, inbox.status()));
                        if let Some(problem) = inbox.problem() {
                            body = body.child(message(theme, problem.next_step));
                        }
                        body.children(inbox.reports.iter().take(self.inbox_limit).enumerate().map(
                            |(index, report)| {
                                button_with_content(
                                    theme,
                                    ("inbox-report", index),
                                    inbox_row(theme, report.inbox_entry()),
                                )
                                .w_full()
                                .min_w_0()
                                .whitespace_normal()
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.draft = None;
                                        this.change_page(Page::Report(index), cx);
                                        this.focus(window, cx);
                                    },
                                ))
                            },
                        ))
                        .when(
                            self.inbox_limit < inbox.reports.len(),
                            |body| {
                                body.child(controls().child(activate(
                                    cx,
                                    button(theme, "more-reports", "Show more reports"),
                                    |this, cx| {
                                        this.inbox_limit += ROWS_PER_PAGE;
                                        cx.notify();
                                    },
                                )))
                            },
                        )
                    }),
            )
            .child(panels)
    }

    fn metric_card(
        &self,
        index: usize,
        metric: Metric,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = *theme;
        let color = metric_color(metric, &theme);
        let data = self
            .loaded
            .as_ref()
            .expect("only render panels with a loaded sample");
        let panel = &data.snapshot.panels[index];
        let row_limit = self.row_limits[index];
        let focus = &self.metric_focus[index];
        let body = card(&theme)
            .track_focus(focus)
            .tab_stop(true)
            .in_focus(move |style| style.border_color(theme.focus))
            .flex_1()
            .flex_basis(px(0.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(title(metric.title()).flex_1())
                    .child(
                        div()
                            .id(("metric-help", index))
                            .bg(theme.warning)
                            .text_color(theme::contrast_text(theme.warning))
                            .font_weight(FontWeight::BOLD)
                            .px(px(8.))
                            .py(px(3.))
                            .rounded(px(4.))
                            .focusable()
                            .tab_stop(true)
                            .focus(|style| style.underline())
                            .hover(|style| style.underline())
                            .tooltip(move |_, cx| {
                                crate::left_panel::tooltip(theme, "Metric help · Ctrl+H", cx)
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_overlay(OverlayKind::MetricHelp(metric), window, cx)
                            }))
                            .child("!"),
                    ),
            );
        if metric == Metric::Practices
            && let Some(notice) = data.snapshot.practice_catalog.notice()
        {
            return body.child(message(&theme, report_text(notice)));
        }
        body.child(heading(panel.title_count.clone()).text_color(color))
            .child(bars(&theme, metric, &panel.series))
            .when(panel.rows.is_empty(), |body| {
                body.child(message(
                    &theme,
                    if data.cached {
                        "Refresh to see current findings and sources."
                    } else {
                        metric.empty()
                    },
                ))
            })
            .children(
                panel
                    .rows
                    .iter()
                    .take(row_limit)
                    .enumerate()
                    .map(|(row_index, row)| {
                        let selection = Selection {
                            panel: index,
                            row: row_index,
                        };
                        div()
                            .border_t_1()
                            .border_color(theme.border)
                            .pt(px(8.))
                            .child(
                                navigate(
                                    &theme,
                                    (metric.title(), row_index),
                                    report_text(&row.title),
                                    cx,
                                    move || Page::Row(selection),
                                )
                                .w_full()
                                .min_w_0()
                                .whitespace_normal(),
                            )
                    }),
            )
            .when(row_limit < panel.rows.len(), |body| {
                body.child(controls().child(
                    button(&theme, ("more-findings", index), "Show more").on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.metric_focus[index].focus(window, cx);
                            this.row_limits[index] += ROWS_PER_PAGE;
                            cx.notify();
                        },
                    )),
                ))
            })
    }

    fn detail(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let Some(data) = &self.loaded else {
            return div();
        };
        match &self.page {
            Page::Dashboard => div(),
            Page::Row(selection) => {
                let selection = *selection;
                let Some(row) = self.row(selection) else {
                    return div();
                };
                let action = match &row.action {
                    RowAction::Rule(_) if data.rule_root.is_none() => Some(message(
                        theme,
                        "Rule previews are available for the current checkout’s GitHub repository.",
                    )
                    .into_any_element()),
                    RowAction::Rule(_) if self.detail_job.is_some() => None,
                    action => {
                        let label = match action {
                            RowAction::None => None,
                            RowAction::Rule(_) => Some(Metric::Practices.action_label()),
                            RowAction::Draft { label, .. } => Some(*label),
                        };
                        label.map(|label| {
                            button(theme, "prepare-finding", label)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.prepare(selection, window, cx)
                                }))
                                .into_any_element()
                        })
                    }
                };
                card(theme)
                    .child(title(report_text(&row.title)))
                    .child(prose(report_text(&row.summary)))
                    .when(!row.impact.is_empty(), |body| {
                        body.child(prose(row.impact.clone()))
                    })
                    .children(action.map(|action| controls().child(action)))
                    .child(heading("Sources"))
                    .children(row.evidence.iter().enumerate().map(|(index, source)| {
                        navigate(
                            theme,
                            ("source", index),
                            report_text(&source.label),
                            cx,
                            move || Page::Evidence(selection, index),
                        )
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                    }))
            }
            Page::Evidence(selection, index) => {
                let (selection, index) = (*selection, *index);
                let Some(source) = self.evidence(selection, index) else {
                    return div();
                };
                let url = source.url.clone();
                let mut body = card(theme)
                    .child(title(report_text(&source.label)))
                    .child(prose(report_text(&source.text)));
                if !self.mock_active() {
                    body = body.child(message(theme, url.clone())).child(
                        controls()
                            .child(activate(
                                cx,
                                button(theme, "open-source", "Open GitHub"),
                                move |this, cx| {
                                    this.feedback = Some(
                                        match open::that_detached(&url) {
                                            Ok(()) => "Opened in your browser.",
                                            Err(_) => "Could not open your browser.",
                                        }
                                        .into(),
                                    );
                                    cx.notify();
                                },
                            ))
                            .when(self.can_review(), |bar| {
                                bar.child(button(theme, "review-source", "Send to agent").on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        this.review(
                                            ReportSelection::Finding(selection, index),
                                            window,
                                            cx,
                                        )
                                    }),
                                ))
                            }),
                    );
                    if self.can_review() {
                        body = body.child(message(
                            theme,
                            format!("Destination · {}", self.settings.delegation.summary()),
                        ));
                    }
                }
                body
            }
            Page::Draft(selection) => {
                let Some(RowAction::Draft { label, text }) =
                    self.row(*selection).map(|row| &row.action)
                else {
                    return div();
                };
                card(theme)
                    .child(title(*label))
                    .child(prose(report_text(text)))
                    .child(controls().child(copy(
                        theme,
                        "copy-draft",
                        "Copy draft",
                        "Draft copied.",
                        text.clone(),
                        cx,
                    )))
            }
            Page::Rule(_, preview) => {
                let mut body = card(theme)
                    .child(title(if preview.creates_file() {
                        "Create AGENTS.md"
                    } else {
                        "AGENTS.md patch"
                    }))
                    .child(message(theme, preview.path.display().to_string()))
                    .child(prose(
                        preview
                            .addition
                            .lines()
                            .filter(|line| !line.starts_with("<!--"))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    ));
                if preview.creates_file() && self.detail_job.is_none() {
                    body = body.child(controls().child(
                        button(theme, "apply-rule", "Create AGENTS.md").on_click(
                            cx.listener(|this, _, window, cx| this.apply_rule(window, cx)),
                        ),
                    ));
                } else if !preview.creates_file() {
                    body = body.child(controls().child(activate(
                        cx,
                        button(theme, "copy-rule", "Copy patch"),
                        |this, cx| {
                            let Page::Rule(_, preview) = &this.page else {
                                return;
                            };
                            this.feedback = Some(match preview.patch() {
                                Ok(patch) => {
                                    cx.write_to_clipboard(ClipboardItem::new_string(patch));
                                    "Rule patch copied.".into()
                                }
                                Err(error) => error.to_string(),
                            });
                            cx.notify();
                        },
                    )));
                }
                body
            }
            Page::Report(index) => self.inbox_detail(*index, theme, cx),
            Page::EditReport(_, editor) => {
                card(theme)
                    .child(title("Edit delegation draft"))
                    .child(editor.clone())
                    .child(controls().child(
                        button(theme, "save-report-draft", "Save draft").on_click(
                            cx.listener(|this, _, window, cx| this.save_draft(window, cx)),
                        ),
                    ))
            }
            Page::Review(_, review) => match review {
                Review::Checking => card(theme).child(
                    controls()
                        .child(spinner(theme.text, 14.))
                        .child(title("Checking GitHub report")),
                ),
                Review::Sending | Review::Dispatching(..) => card(theme).child(
                    controls()
                        .child(spinner(theme.text, 14.))
                        .child(title("Verifying report for delivery")),
                ),
                Review::Failed(error) => card(theme)
                    .child(title("Could not send report"))
                    .child(prose(error.clone())),
                Review::Checked(checked) => self.review_detail(&checked.1, &checked.0, theme, cx),
            },
        }
    }

    fn inbox_detail(&self, index: usize, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let Some(report) = self.inbox_report(index) else {
            return div();
        };
        let source_url = report.source_url();
        let can_review = self.can_review();
        let mock = self.mock_active();
        let entry = report.inbox_entry();
        let mut body = card(theme)
            .child(title(entry.headline))
            .when(can_review, |body| {
                body.child(message(
                    theme,
                    format!("Destination · {}", self.settings.delegation.summary()),
                ))
            })
            .child(
                controls()
                    .child(message(theme, entry.source))
                    .child(message(theme, entry.author))
                    .children(
                        entry
                            .feedback_id
                            .map(|id| message(theme, format!("ID {id}"))),
                    ),
            )
            .children(report.location().map(|location| {
                let path = report_text(&location.path);
                message(
                    theme,
                    location
                        .line
                        .or(location.original_line)
                        .map_or(path.clone(), |line| format!("{path}:{line}")),
                )
            }))
            .child(
                controls()
                    .when(!mock, |bar| {
                        bar.child(activate(
                            cx,
                            button(theme, "open-inbox-source", "Open GitHub"),
                            move |this, cx| {
                                this.feedback = Some(if open::that_detached(&source_url).is_ok() {
                                    "Opened in your browser.".into()
                                } else {
                                    "Could not open your browser.".into()
                                });
                                cx.notify();
                            },
                        ))
                    })
                    .child(button(theme, "edit-report-draft", "Edit draft").on_click(
                        cx.listener(move |this, _, window, cx| this.edit_report(index, window, cx)),
                    ))
                    .when(self.draft.is_some(), |bar| {
                        bar.child(activate(
                            cx,
                            button(theme, "reset-report-draft", "Reset draft"),
                            |this, cx| {
                                this.draft = None;
                                cx.notify();
                            },
                        ))
                    })
                    .when(can_review, |bar| {
                        bar.child(
                            button(theme, "review-inbox-source", "Review & send").on_click(
                                cx.listener(move |this, _, window, cx| {
                                    this.review(ReportSelection::Inbox(index), window, cx)
                                }),
                            ),
                        )
                    }),
            );
        if let Some(draft) = &self.draft {
            body = body
                .child(heading("Delegation draft"))
                .child(prose(report_text(draft)));
        } else if let Some(prompt) = report.agent_prompt() {
            body = body
                .child(heading("CodeRabbit prompt"))
                .child(prose(report_text(&prompt)));
        }
        body.when(!can_review && !mock, |body| {
            body.child(message(
                theme,
                "Sending requires a live report from this session's GitHub checkout.",
            ))
        })
        .child(heading("Original report"))
        .child(prose(report_text(
            report.body().unwrap_or("No report body."),
        )))
        .child(controls().child(activate(
            cx,
            button(theme, "export-github-report", "Export"),
            move |this, cx| {
                if let Some(report) = this.inbox_report(index) {
                    this.export_feedback(export_report(report), cx);
                }
            },
        )))
    }

    fn review_detail(
        &self,
        checked: &CheckedReport,
        destination: &super::GitHubTurnTarget,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let assessment = checked.review.assessment();
        let report = &checked.report;
        let repository = report.repository();
        let (status, needs_approval) = match assessment {
            ReportAssessment::Blocked => ("Blocked. Explicit prompt injection detected.", false),
            ReportAssessment::Ready(_) => ("Report check passed.", false),
            ReportAssessment::AwaitingHumanApproval(reason) => (
                match reason {
                    ReviewReason::ApprovalRequired => "The policy requires your approval.",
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
                },
                true,
            ),
        };
        let ids = report
            .provenance()
            .iter()
            .filter_map(|hop| hop.actor.as_ref())
            .map(|actor| actor.identity.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let mut body = card(theme)
            .child(title("GitHub report review"))
            .child(message(
                theme,
                format!("Destination · {}", destination.label),
            ))
            .child(prose(status).text_color(if needs_approval {
                theme.warning
            } else {
                theme.text
            }))
            .child(message(
                theme,
                format!(
                    "{}/{} #{}",
                    repository.owner(),
                    repository.name(),
                    report.number()
                ),
            ))
            .child(heading("Source chain"))
            .children(report.provenance().iter().map(|hop| {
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
                let approval = matches!(assessment, ReportAssessment::AwaitingHumanApproval(
                    ReviewReason::SourceNotAllowlisted(source)) if source == hop);
                prose(format!(
                    "{role} · {actor}{}",
                    if approval {
                        " · approval required"
                    } else {
                        ""
                    }
                ))
            }))
            .when(!ids.is_empty(), |body| {
                body.child(controls().child(copy(
                    theme,
                    "copy-ids",
                    "Copy source IDs",
                    "Source IDs copied.",
                    ids,
                    cx,
                )))
            })
            .child(heading(if checked.has_draft() {
                "Delegation draft"
            } else {
                "Report content"
            }))
            .child(prose(report_text(report.title())));
        if let Some(location) = report.location() {
            let mut label = format!("File · {}", report_text(&location.path));
            if let Some(line) = location.line.or(location.original_line) {
                label.push_str(&format!(" · Line {line}"));
            }
            label.push_str(match location.side {
                Some(DiffSide::Left) => " · left",
                Some(DiffSide::Right) => " · right",
                Some(DiffSide::Unknown) | None => "",
            });
            body = body.child(message(theme, label));
        }
        body.children(report.body().map(|text| prose(report_text(text))))
            .when(needs_approval, |body| {
                body.child(controls().child(activate(
                    cx,
                    button(theme, "approve-report", "Approve and send"),
                    |this, cx| this.send_review(true, cx),
                )))
            })
    }
}

fn title(text: impl Into<gpui::SharedString>) -> Div {
    prose(text)
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(18.))
}

fn is_help_shortcut(event: &KeyDownEvent) -> bool {
    event.keystroke.key == "h"
        && event.keystroke.modifiers
            == (Modifiers {
                control: true,
                ..Modifiers::none()
            })
}

fn scroll_on_key(scroll: &ScrollHandle, event: &KeyDownEvent, cx: &mut Context<Issues>) -> bool {
    if event.keystroke.modifiers != Modifiers::none() {
        return false;
    }
    let page = scroll.bounds().size.height;
    let step = match event.keystroke.key.as_str() {
        "up" => px(24.),
        "down" => px(-24.),
        "pageup" => page,
        "pagedown" => -page,
        _ => return false,
    };
    let mut offset = scroll.offset();
    offset.y = (offset.y + step).clamp(-scroll.max_offset().y, px(0.));
    scroll.set_offset(offset);
    cx.stop_propagation();
    cx.notify();
    true
}

fn heading(text: impl Into<gpui::SharedString>) -> Div {
    prose(text).font_weight(FontWeight::SEMIBOLD)
}

fn prose(text: impl Into<gpui::SharedString>) -> Div {
    div()
        .min_w_0()
        .text_size(px(14.))
        .whitespace_normal()
        .child(text.into())
}

fn controls() -> Div {
    div()
        .flex()
        .items_center()
        .flex_wrap()
        .gap(px(8.))
        .min_w_0()
}

fn inbox_row(theme: &Theme, entry: InboxEntry) -> Div {
    div()
        .flex()
        .w_full()
        .min_w_0()
        .gap(px(8.))
        .child(
            message(theme, entry.author)
                .w(relative(0.23))
                .flex_shrink_0(),
        )
        .child(
            message(theme, entry.source)
                .w(relative(0.23))
                .flex_shrink_0(),
        )
        .child(prose(entry.headline).flex_1())
        .child(
            message(theme, entry.feedback_id.unwrap_or_default())
                .w(relative(0.16))
                .flex_shrink_0()
                .text_right(),
        )
}

fn navigate(
    theme: &Theme,
    id: impl Into<gpui::ElementId>,
    text: impl Into<gpui::SharedString>,
    cx: &mut Context<Issues>,
    page: impl Fn() -> Page + 'static,
) -> gpui::Stateful<Div> {
    button(theme, id, text).on_click(cx.listener(move |this, _, window, cx| {
        this.change_page(page(), cx);
        this.focus(window, cx);
    }))
}

fn copy(
    theme: &Theme,
    id: &'static str,
    label: &'static str,
    feedback: &'static str,
    value: String,
    cx: &mut Context<Issues>,
) -> gpui::Stateful<Div> {
    activate(cx, button(theme, id, label), move |this, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
        this.feedback = Some(feedback.into());
        cx.notify();
    })
}

fn metric_color(metric: Metric, theme: &Theme) -> gpui::Hsla {
    match metric {
        Metric::Practices => theme.info,
        Metric::Regressions => theme.error,
        Metric::Reopened => theme.warning,
        Metric::Clarify => theme.success,
    }
}

fn bars(theme: &Theme, metric: Metric, series: &[(String, usize)]) -> Div {
    let max = series
        .iter()
        .map(|(_, count)| *count)
        .max()
        .unwrap_or(0)
        .max(1);
    let color = metric_color(metric, theme);
    div()
        .flex()
        .flex_col()
        .gap(px(5.))
        .children(series.iter().enumerate().map(|(index, (label, count))| {
            let color = if metric == Metric::Clarify {
                [theme.success, theme.warning, theme.info, theme.error]
                    .get(index)
                    .copied()
                    .unwrap_or(color)
            } else {
                color
            };
            let label = if metric == Metric::Clarify {
                CLARIFICATION_LABELS.get(index).copied().unwrap_or(label)
            } else {
                label
            };
            let fraction = *count as f32 / max as f32;
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    controls()
                        .justify_between()
                        .child(message(theme, label.to_owned()))
                        .child(prose(count.to_string())),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(4.))
                        .bg(theme.hover)
                        .rounded_full()
                        .overflow_hidden()
                        .child(div().w(relative(fraction)).h_full().bg(color)),
                )
        }))
}

fn coverage(theme: &Theme, label: &'static str, sample: &SampleCoverage) -> Div {
    let partial = sample.checked < sample.candidates || sample.error.is_some();
    div()
        .min_w_0()
        .p(px(8.))
        .rounded(px(6.))
        .bg(theme.surface)
        .child(heading(label))
        .child(prose(format!(
            "{} of {} checked",
            sample.checked, sample.candidates
        )))
        .children(partial.then(|| message(theme, "Partial sample")))
        .children(
            sample
                .error
                .map(|error| message(theme, Problem::from(error).to_string())),
        )
}

fn history(theme: &Theme, months: &[Month]) -> Div {
    div().flex().flex_col().gap(px(14.))
        .child(message(theme, "UTC months · — unmeasured · ≥ minimum observed"))
        .child(message(theme, "Practices and regressions count first observations. Reopenings count events by date. To clarify uses the latest collection in each month."))
        .children(months.iter().map(|month| {
            let display = |value, partial| observed(month.collections, value, partial);
            let practices = display(month.practices.iter().map(|(_, count)| count).sum(), month.partial_reviews > 0);
            let regressions = display(month.regressions, false);
            let reopenings = display(month.reopenings, true);
            let clarify = month.awaiting_clarification.map_or_else(|| "—".into(), |count| count.to_string());
            card(theme)
                .child(title(month.month.clone()))
                .child(prose(format!("Practices {practices} · Regressions {regressions}")))
                .child(prose(format!("Reopenings {reopenings} · To clarify {clarify}")))
                .child(message(theme, if month.collections == 0 {
                    "No collections in this month".into()
                } else {
                    format!("Collections {} · Partial PR feedback {} · Partial issue histories {}",
                        month.collections, month.partial_reviews, month.partial_histories)
                }))
                .children(month.practices.iter().map(|(practice, count)| message(
                    theme, format!("{count} · {practice}"),
                )))
        }))
}

fn observed(collections: usize, count: usize, partial: bool) -> String {
    match (collections, count, partial) {
        (0, 0, _) => "—".into(),
        (0, _, _) | (_, _, true) => format!("≥{count}"),
        _ => count.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::observed;

    #[test]
    fn history_distinguishes_zero_partial_and_unmeasured_periods() {
        assert_eq!(observed(0, 0, false), "—");
        assert_eq!(observed(1, 0, false), "0");
        assert_eq!(observed(1, 0, true), "≥0");
        assert_eq!(observed(0, 2, false), "≥2");
    }
}
