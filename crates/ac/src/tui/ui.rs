//! ratatui rendering for the TUI screens. All data comes from
//! [`super::view`] builders; this module only lays widgets out.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, Wrap};
use serde_json::Value;

use super::view::{self, SpecLine, StmtLine};
use super::{App, Screen};

const ACCENT: Color = Color::Cyan;
const SELECTED_BG: Color = Color::DarkGray;

pub(crate) fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(if app.message.is_some() { 2 } else { 1 }),
        ])
        .split(area);

    draw_header(frame, chunks[0], app);
    draw_content(frame, chunks[1], app);
    draw_footer(frame, chunks[2], app);
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let title = format!(" ac tui — {} ", app.screen_title());
    let right = app.status_summary();
    let line = Line::from(vec![
        Span::styled(
            title,
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::raw(right),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    let mut spans = vec![Span::styled(
        format!(" {} ", app.key_hints()),
        Style::default().fg(Color::DarkGray),
    )];
    if let Some(message) = &app.message {
        spans.push(Span::styled(
            format!("  {message}"),
            Style::default().fg(Color::Yellow),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_content(frame: &mut Frame, area: Rect, app: &App) {
    match &app.screen {
        Screen::Home { .. } => draw_home(frame, area, app),
        Screen::Sessions { .. } => draw_sessions(frame, area, app),
        Screen::Contests { .. } => draw_contests(frame, area, app),
        Screen::ContestLookup { .. } => draw_contest_lookup(frame, area, app),
        Screen::Contest { .. } => draw_contest_detail(frame, area, app),
        Screen::Problems { .. } => draw_problems(frame, area, app),
        Screen::Statement { .. } => draw_statement(frame, area, app),
        Screen::Copy { .. } => draw_copy(frame, area, app),
        Screen::Analysis { .. } => draw_analysis(frame, area, app),
        Screen::MaxSolve { .. } => draw_max_solve(frame, area, app),
        Screen::IoGenerate { .. } => draw_io_generate(frame, area, app),
        Screen::SourceAnalysis { .. } => draw_source_analysis(frame, area, app),
        Screen::Test { .. } => draw_test(frame, area, app),
        Screen::Submit { .. } => draw_submit(frame, area, app),
        Screen::Submissions { .. } => draw_submissions(frame, area, app),
        Screen::Submission { .. } => draw_submission(frame, area, app),
        Screen::Experiments { .. } => draw_experiments(frame, area, app),
        Screen::Experiment { .. } => draw_experiment(frame, area, app),
        Screen::Status { .. } => draw_status(frame, area, app),
    }
}

// ---------------------------------------------------------------------------
// Shared widgets
// ---------------------------------------------------------------------------

fn centered(area: Rect, percent_y: u16, percent_x: u16) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

fn message_box(lines: &[String]) -> Paragraph<'static> {
    Paragraph::new(Text::from(
        lines
            .iter()
            .map(|line| Line::from(line.clone()))
            .collect::<Vec<_>>(),
    ))
    .block(Block::default().borders(Borders::ALL).title(" message "))
    .wrap(Wrap { trim: false })
}

/// Renders a bordered table; `selected` row gets the highlight style.
fn draw_table(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    headers: &[&str],
    rows: &[Vec<String>],
    selected: usize,
) {
    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new("(empty)").block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(format!(" {title} ")),
            ),
            area,
        );
        return;
    }
    let mut widths: Vec<usize> = headers.iter().map(|h| h.len()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i < widths.len() {
                widths[i] = widths[i].max(cell.len());
            }
        }
    }
    let constraints: Vec<Constraint> = widths
        .iter()
        .map(|w| Constraint::Length(u16::try_from(*w + 2).unwrap_or(u16::MAX)))
        .collect();
    let header = Row::new(
        headers
            .iter()
            .map(|h| {
                Cell::from((*h).to_string()).style(Style::default().add_modifier(Modifier::BOLD))
            })
            .collect::<Vec<_>>(),
    );
    let body = rows
        .iter()
        .enumerate()
        .map(|(i, cells)| {
            let style = if i == selected {
                Style::default()
                    .bg(SELECTED_BG)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            Row::new(
                cells
                    .iter()
                    .map(|c| Cell::from(c.clone()))
                    .collect::<Vec<_>>(),
            )
            .style(style)
        })
        .collect::<Vec<_>>();
    let table = Table::new(body, constraints).header(header).block(
        Block::default()
            .borders(Borders::ALL)
            .title(format!(" {title} ")),
    );
    frame.render_stateful_widget(table, area, &mut ratatui::widgets::TableState::default());
}

fn draw_lines(frame: &mut Frame, area: Rect, title: &str, lines: &[String], scroll: u16) {
    let text = Text::from(
        lines
            .iter()
            .map(|line| Line::from(line.clone()))
            .collect::<Vec<_>>(),
    );
    let paragraph = Paragraph::new(text)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(" {title} ")),
        )
        .wrap(Wrap { trim: false })
        .scroll((scroll, 0));
    frame.render_widget(paragraph, area);
}

fn loading(area: Rect, frame: &mut Frame, what: &str) {
    let para = Paragraph::new(format!("loading {what}…"))
        .block(Block::default().borders(Borders::ALL).title(" … "));
    frame.render_widget(para, area);
}

// ---------------------------------------------------------------------------
// Screens
// ---------------------------------------------------------------------------

fn draw_home(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Home { sel, state } = &app.screen else {
        return;
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(5), Constraint::Min(3)])
        .split(area);
    let lines = view::home_lines(
        state,
        app.session_count,
        app.auth.as_ref(),
        app.ping.is_some(),
    );
    draw_lines(frame, chunks[0], " home ", &lines, 0);
    let rows: Vec<Vec<String>> = view::home_action_rows(app.session_count)
        .into_iter()
        .map(|label| vec![label])
        .collect();
    draw_table(frame, chunks[1], " actions ", &["ACTION"], &rows, *sel);
}

fn draw_sessions(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Sessions { items, sel, state } = &app.screen else {
        return;
    };
    match state {
        super::Load::Loading => loading(area, frame, "sessions"),
        super::Load::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
        super::Load::Ready => {
            draw_table(
                frame,
                area,
                " sessions ",
                &["ID", "KIND", "PHASE", "CONTEST", "WORKSPACE"],
                &view::session_rows(items),
                *sel,
            );
        }
    }
}

fn draw_contests(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Contests {
        items,
        sel,
        state,
        filter,
        filtering,
    } = &app.screen
    else {
        return;
    };
    match state {
        super::Load::Loading => loading(area, frame, "contests"),
        super::Load::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
        super::Load::Ready => {
            let marker = if *filtering { "/" } else { "" };
            let title = if filter.is_empty() {
                " contests ".to_string()
            } else {
                format!(" contests {marker}{filter} ")
            };
            draw_table(
                frame,
                area,
                &title,
                &["ID", "NAME", "STARTS", "DURATION", "RATED"],
                &view::contest_rows_filtered(items, filter),
                *sel,
            );
        }
    }
}

fn draw_contest_lookup(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::ContestLookup { input, error } = &app.screen else {
        return;
    };
    let mut lines = vec![
        "enter a contest slug (e.g. abc351) or an atcoder.jp contest URL".to_string(),
        String::new(),
        format!("{input}▌"),
    ];
    if let Some(error) = error {
        lines.push(String::new());
        lines.push(format!("error: {error}"));
    }
    draw_lines(frame, area, " open contest ", &lines, 0);
}

fn draw_contest_detail(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Contest { slug, detail, join } = &app.screen else {
        return;
    };
    let mut lines = match detail {
        Some(value) => view::contest_detail_lines(value),
        None => vec!["loading…".to_string()],
    };
    match join {
        super::JoinFlow::Idle => {
            lines.push(String::new());
            lines.push("press j to set up a join (practice / virtual / official)".to_string());
        }
        super::JoinFlow::Setup(draft) => {
            let divisions = super::offered_divisions(detail.as_ref());
            lines.push(String::new());
            lines.extend(join_setup_lines(draft, &divisions));
        }
        super::JoinFlow::Confirm(draft) => {
            let divisions = super::offered_divisions(detail.as_ref());
            lines.push(String::new());
            lines.push(format!("join `{slug}` with these settings?"));
            lines.extend(join_setup_lines(draft, &divisions));
            lines.push(String::new());
            lines.push("y confirm · n back to setup".to_string());
        }
        super::JoinFlow::Joining => {
            lines.push(String::new());
            lines.push("joining… (contest.join in flight)".to_string());
        }
        super::JoinFlow::Done { lines: result, .. } => {
            lines.push(String::new());
            lines.extend(result.iter().cloned());
        }
    }
    draw_lines(frame, area, &format!(" contest {slug} "), &lines, 0);
}

/// Join-setup panel lines: the three explicit choices plus the
/// workspace path state. Division rows appear only when the contest
/// offers divisions.
fn join_setup_lines(
    draft: &super::JoinDraft,
    divisions: &[ac_session::rules::Division],
) -> Vec<String> {
    let participation = match draft.participation {
        ac_session::session::Participation::Practice => "practice",
        ac_session::session::Participation::Virtual => "virtual",
        ac_session::session::Participation::Contest => "contest (official)",
    };
    let division = match draft.division {
        Some(ac_session::rules::Division::WithAi) => "with_ai",
        Some(ac_session::rules::Division::HumanOnly) => "human_only",
        None => "auto",
    };
    let mut lines = vec![
        format!("participation  {participation}   (p to change)"),
        format!("workspace      {}", workspace_pick_label(draft)),
    ];
    if !divisions.is_empty() {
        lines.push(format!("division       {division}   (d to change)"));
    }
    if draft.editing_path {
        lines.push("editing path — Enter/e done, Esc cancel edit".to_string());
    }
    if let Some(error) = &draft.error {
        lines.push(format!("error         {error}"));
    }
    lines.push("Enter/y next · n cancel · r refresh".to_string());
    lines
}

fn workspace_pick_label(draft: &super::JoinDraft) -> String {
    match draft.workspace {
        super::WorkspacePick::Generate => "generate under the data dir   (w to change)".to_string(),
        super::WorkspacePick::Adopt => {
            if draft.path.trim().is_empty() {
                "adopt existing dir — press e to enter path   (w to change)".to_string()
            } else {
                format!(
                    "adopt `{}` (never overwritten)   (w mode · e path)",
                    draft.path.trim()
                )
            }
        }
    }
}

fn draw_problems(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Problems {
        session,
        items,
        sel,
        state,
        ..
    } = &app.screen
    else {
        return;
    };
    match state {
        super::Load::Loading => loading(area, frame, &format!("problems of {session}")),
        super::Load::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
        super::Load::Ready => draw_table(
            frame,
            area,
            &format!(" problems — {session} "),
            &["PROBLEM", "NAME", "DIR", "TIME", "MEM"],
            &view::problem_rows(items),
            *sel,
        ),
    }
}

fn draw_statement(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Statement { lines, scroll, .. } = &app.screen else {
        return;
    };
    // Section headings and sample labels carry their own emphasis so
    // long statements stay scannable; metadata rows recede.
    let text = Text::from(
        lines
            .iter()
            .map(|line| {
                let (content, style) = match line {
                    StmtLine::Meta(text) => (text, Style::default().fg(Color::DarkGray)),
                    StmtLine::Section(text) => (
                        text,
                        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                    ),
                    StmtLine::SampleLabel(text) => (
                        text,
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    ),
                    StmtLine::Body(text) => (text, Style::default()),
                };
                Line::styled(content.clone(), style)
            })
            .collect::<Vec<_>>(),
    );
    let paragraph = Paragraph::new(text)
        .block(Block::default().borders(Borders::ALL).title(" statement "))
        .wrap(Wrap { trim: false })
        .scroll((*scroll, 0));
    frame.render_widget(paragraph, area);
}

/// Copy-kind picker (`problem.copy`): one row per payload kind; Enter
/// copies the selected payload to the clipboard (#239).
fn draw_copy(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Copy { problem, sel, .. } = &app.screen else {
        return;
    };
    let rows: Vec<Vec<String>> = super::COPY_KINDS
        .iter()
        .map(|kind| {
            let (label, desc) = match kind {
                crate::proto::CopyKind::Link => ("link", "canonical problem URL"),
                crate::proto::CopyKind::Statement => ("statement", "full statement text"),
                crate::proto::CopyKind::Samples => ("samples", "sample input/output pairs"),
            };
            vec![label.to_string(), desc.to_string()]
        })
        .collect();
    draw_table(
        frame,
        area,
        &format!(" copy — {problem} "),
        &["KIND", "PAYLOAD"],
        &rows,
        *sel,
    );
}

/// Scrollable [`SpecLine`] list shared by the analysis screens; each
/// variant maps to a fixed style so warnings (unparsed items, non-sound
/// guarantee axes) stay visually distinct from body text.
fn draw_spec_lines(frame: &mut Frame, area: Rect, title: &str, lines: &[SpecLine], scroll: u16) {
    let text = Text::from(
        lines
            .iter()
            .map(|line| {
                let (content, style) = match line {
                    SpecLine::Meta(text) => (text, Style::default().fg(Color::DarkGray)),
                    SpecLine::Section(text) => (
                        text,
                        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                    ),
                    SpecLine::Warn(text) => (text, Style::default().fg(Color::Yellow)),
                    SpecLine::Body(text) => (text, Style::default()),
                    SpecLine::Code(text) => (text, Style::default().fg(Color::Green)),
                };
                Line::styled(content.clone(), style)
            })
            .collect::<Vec<_>>(),
    );
    let paragraph = Paragraph::new(text)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(" {title} ")),
        )
        .wrap(Wrap { trim: false })
        .scroll((scroll, 0));
    frame.render_widget(paragraph, area);
}

fn draw_analysis(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Analysis {
        problem,
        spec,
        error,
        building,
        scroll,
        ..
    } = &app.screen
    else {
        return;
    };
    match (spec, error) {
        (Some(report), _) => {
            draw_spec_lines(
                frame,
                area,
                &format!(" analysis — {problem} "),
                &view::spec_lines(report),
                *scroll,
            );
        }
        (None, Some(err)) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
        (None, None) if *building => loading(area, frame, "spec.build"),
        (None, None) => loading(area, frame, "spec.get"),
    }
}

fn draw_max_solve(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::MaxSolve {
        problem,
        cost,
        phase,
        scroll,
        ..
    } = &app.screen
    else {
        return;
    };
    match phase {
        super::MaxPhase::Editing => {
            let lines = vec![
                format!("problem      {problem}"),
                String::new(),
                format!("cost         {cost}▌"),
                String::new(),
                "type the cost expression (ac-max DSL), Enter to solve".to_string(),
                "e.g.  N * M        or        sum(i=1..N, A[i])".to_string(),
            ];
            draw_lines(frame, area, " max solve ", &lines, 0);
        }
        super::MaxPhase::Solving => loading(area, frame, "max.solve"),
        super::MaxPhase::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
        super::MaxPhase::Done(report) => {
            draw_spec_lines(
                frame,
                area,
                &format!(" max solve — {problem} "),
                &view::bound_lines(report),
                *scroll,
            );
        }
    }
}

fn draw_io_generate(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::IoGenerate {
        problem,
        style_sel,
        phase,
        scroll,
        ..
    } = &app.screen
    else {
        return;
    };
    match phase {
        super::IoPhase::Previewing => loading(area, frame, "io.generate"),
        super::IoPhase::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
        super::IoPhase::Ready(report) => {
            let mut lines = vec![SpecLine::Meta(format!(
                "style pick   {} (Tab/BackTab)",
                super::io_style_name(*style_sel)
            ))];
            lines.extend(view::io_lines(report));
            draw_spec_lines(
                frame,
                area,
                &format!(" io generate — {problem} "),
                &lines,
                *scroll,
            );
        }
    }
}

/// Spinner frames for the `source.analyze` running state.
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

fn draw_source_analysis(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::SourceAnalysis {
        problem,
        phase,
        scroll,
        bounds,
        ..
    } = &app.screen
    else {
        return;
    };
    match phase {
        super::SourcePhase::Idle => {
            draw_spec_lines(
                frame,
                area,
                &format!(" source analysis — {problem} "),
                &view::source_idle_lines(problem),
                0,
            );
        }
        super::SourcePhase::Submitting => loading(area, frame, "source.analyze"),
        super::SourcePhase::Failed(err) => {
            let lines: Vec<String> = err.lines().map(str::to_string).collect();
            frame.render_widget(message_box(&lines), centered(area, 40, 60));
        }
        super::SourcePhase::Running {
            run,
            status,
            cancel_requested,
        } => {
            let spinner = SPINNER[usize::try_from(app.frames % SPINNER.len() as u64).unwrap_or(0)];
            let mut lines = vec![
                SpecLine::Body(format!("{spinner} source.analyze running (x cancels)")),
                SpecLine::Meta(format!("run          {run}")),
            ];
            match status {
                Some(status) => lines.extend(view::source_status_lines(status)),
                None => lines.push(SpecLine::Body("waiting for first status…".to_string())),
            }
            if *cancel_requested {
                lines.push(SpecLine::Warn(
                    "cancel requested — waiting for the run to settle".to_string(),
                ));
            }
            draw_spec_lines(
                frame,
                area,
                &format!(" source analysis — {problem} "),
                &lines,
                *scroll,
            );
        }
        super::SourcePhase::Terminal { status } => {
            // `finished` carries the full SourceAnalyzeReport; failed
            // and cancelled runs render the terminal status document.
            if status["status"].as_str() == Some("finished") && status["report"].is_object() {
                draw_source_report(frame, area, problem, &status["report"], bounds);
            } else {
                draw_spec_lines(
                    frame,
                    area,
                    &format!(" source analysis — {problem} "),
                    &view::source_status_lines(status),
                    *scroll,
                );
            }
        }
    }
}

/// Finished `source.analyze` report (#242): a bounds summary table
/// over `report.bounds` (time/space class, derivation, endpoints,
/// honesty flags) plus a detail pane showing either the selected
/// bound's full rendering or — via `Tab` — the run context
/// (provenance, binding, I/O contracts, errors, notes). Reports
/// without bounds collapse to the scrollable context view.
fn draw_source_report(
    frame: &mut Frame,
    area: Rect,
    problem: &str,
    report: &Value,
    bounds: &super::BoundsView,
) {
    let entries = view::source_bound_entries(report, bounds.filter, bounds.sort);
    if entries.is_empty() {
        draw_spec_lines(
            frame,
            area,
            &format!(" source analysis — {problem} "),
            &view::source_context_lines(report),
            bounds.scroll,
        );
        return;
    }
    let sel = bounds.sel.min(entries.len() - 1);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(6), Constraint::Min(6)])
        .split(area);
    let total = report["bounds"].as_array().map_or(0, Vec::len);
    let title = format!(
        " bounds {}/{} · f:{} · o:{} ",
        entries.len(),
        total,
        bounds.filter.label(),
        bounds.sort.label()
    );
    let headers = ["#", "SCOPE", "COST", "DERIV", "BOUND", "FLAGS"];
    let rows = view::source_bound_rows(&entries);
    draw_table(frame, chunks[0], &title, &headers, &rows, sel);
    if bounds.context {
        draw_spec_lines(
            frame,
            chunks[1],
            " run context ",
            &view::source_context_lines(report),
            bounds.scroll,
        );
    } else {
        draw_spec_lines(
            frame,
            chunks[1],
            " bound detail ",
            &view::source_bound_detail_lines(&entries[sel]),
            bounds.scroll,
        );
    }
}

fn draw_test(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Test {
        phase, case_sel, ..
    } = &app.screen
    else {
        return;
    };
    match phase {
        super::TestPhase::Running => loading(area, frame, "algorithm.test"),
        super::TestPhase::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
        super::TestPhase::Done(report) => {
            let rows = view::test_case_rows(report);
            if rows.is_empty() {
                let lines = view::test_header_lines(report);
                draw_lines(frame, area, " test ", &lines, 0);
                return;
            }
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(5), Constraint::Min(4)])
                .split(area);
            let headers = ["CASE", "KIND", "RESULT", "TIME/RSS"];
            draw_table(frame, chunks[0], " cases ", &headers, &rows, *case_sel);
            let detail = view::test_case_detail(report, *case_sel);
            draw_lines(frame, chunks[1], " case detail ", &detail, 0);
        }
    }
}

fn draw_submit(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Submit { stage, .. } = &app.screen else {
        return;
    };
    match stage {
        super::SubmitStage::Resolving => loading(area, frame, "submit target"),
        super::SubmitStage::Previewing => loading(area, frame, "submit.preview"),
        super::SubmitStage::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
        super::SubmitStage::Preview { lines, .. } => {
            let mut all = lines.clone();
            all.push(String::new());
            all.push("press Enter/y to send, Esc to cancel".to_string());
            draw_lines(frame, area, " submit preview ", &all, 0);
        }
        super::SubmitStage::Sending => loading(area, frame, "submit.send"),
        super::SubmitStage::Outcome { outcome, status } => {
            let mut lines = view::submit_outcome_lines(outcome);
            lines.push(String::new());
            if let Some(status) = status {
                lines.extend(view::submission_lines(status));
            } else {
                lines.push("polling submit.status…".to_string());
            }
            draw_lines(frame, area, " submission ", &lines, 0);
        }
    }
}

fn draw_submissions(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Submissions {
        items, sel, state, ..
    } = &app.screen
    else {
        return;
    };
    match state {
        super::Load::Loading => loading(area, frame, "submissions"),
        super::Load::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
        super::Load::Ready => draw_table(
            frame,
            area,
            " submissions ",
            &["ID", "STATE", "VERDICT", "PROBLEM", "LANG", "BYTES"],
            &view::submission_rows(items),
            *sel,
        ),
    }
}

fn draw_submission(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Submission { id, data, error } = &app.screen else {
        return;
    };
    match (data, error) {
        (Some(value), _) => draw_lines(
            frame,
            area,
            &format!(" submission {id} "),
            &view::submission_lines(value),
            0,
        ),
        (None, Some(err)) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
        (None, None) => loading(area, frame, &format!("submission {id}")),
    }
}

fn draw_experiments(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Experiments { items, sel, state } = &app.screen else {
        return;
    };
    match state {
        super::Load::Loading => loading(area, frame, "experiments"),
        super::Load::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
        super::Load::Ready => draw_table(
            frame,
            area,
            " experiments ",
            &[
                "ID",
                "STATUS",
                "PROBLEM",
                "TOOLSET",
                "CANDIDATES",
                "PROMOTED",
            ],
            &view::experiment_rows(items),
            *sel,
        ),
    }
}

fn draw_experiment(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Experiment {
        id,
        record,
        eval_status,
        compare,
        notice,
        cand_sel,
        ..
    } = &app.screen
    else {
        return;
    };
    let mut left = Vec::new();
    if let Some(record) = record {
        left.push(format!("experiment  {id}"));
        for (key, field) in [
            ("status", "status"),
            ("problem", "problem"),
            ("toolset", "toolset"),
            ("promoted", "promoted_candidate"),
            ("session", "session"),
        ] {
            if let Some(text) = record[field].as_str() {
                left.push(format!("{key:<11} {text}"));
            }
        }
        let candidates = record["candidates"]
            .as_array()
            .map(|c| {
                c.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if !candidates.is_empty() {
            left.push(String::new());
            left.push("candidates:".to_string());
            for (i, candidate) in candidates.iter().enumerate() {
                let marker = if i == *cand_sel { ">" } else { " " };
                left.push(format!(" {marker} {candidate}"));
            }
        }
    } else {
        left.push(format!("experiment  {id}"));
        left.push("loading record…".to_string());
    }
    if let Some(status) = eval_status {
        left.push(String::new());
        left.extend(view::eval_status_lines(status));
    }
    if let Some(notice) = notice {
        left.push(String::new());
        left.push(format!("note: {notice}"));
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(area);
    draw_lines(frame, chunks[0], " experiment ", &left, 0);

    if let Some(compare) = compare {
        let (lines, rows) = view::compare_lines(compare);
        let inner = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(6), Constraint::Min(3)])
            .split(chunks[1]);
        draw_lines(frame, inner[0], " compare ", &lines, 0);
        draw_table(
            frame,
            inner[1],
            " candidates ",
            &[
                "CANDIDATE",
                "VALID",
                "SUM",
                "MEAN",
                "MEDIAN",
                "Q1..Q3",
                "VAR",
                "W/L/T (n)",
                "OUTLIERS",
            ],
            &rows,
            0,
        );
    } else {
        let para = Paragraph::new("press c to compare, e to eval, p to promote selected candidate")
            .block(Block::default().borders(Borders::ALL).title(" actions "))
            .wrap(Wrap { trim: false });
        frame.render_widget(para, chunks[1]);
    }
}

fn draw_status(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::Status {
        auth,
        ping,
        sessions,
        error,
    } = &app.screen
    else {
        return;
    };
    let mut lines = Vec::new();
    if let Some(ping) = ping {
        lines.extend(view::ping_lines(ping));
    } else {
        lines.push("daemon      (no response)".to_string());
    }
    lines.push(format!("sessions    {sessions}"));
    lines.push(String::new());
    match (auth, error) {
        (Some(auth), _) => lines.extend(view::auth_lines(auth)),
        (None, Some(err)) => lines.push(format!("auth        error: {err}")),
        (None, None) => lines.push("auth        loading…".to_string()),
    }
    draw_lines(frame, area, " status ", &lines, 0);
}
