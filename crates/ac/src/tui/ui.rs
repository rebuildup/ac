//! ratatui rendering for the TUI screens. All data comes from
//! [`super::view`] builders; this module only lays widgets out.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, Wrap};
use serde_json::Value;

use super::legacy_view::{self, SpecLine, StmtLine};
use super::{App, Screen};
pub mod algorithm;
pub mod discover;
pub mod heuristic;
pub mod home;
#[allow(dead_code)] // wired by T03+ surfaces
pub mod layout;
#[allow(dead_code)] // T03+ surfaces call the remaining primitives
pub mod primitives;
pub mod shell;
pub mod surface;
#[allow(dead_code)] // wired by T03+ surfaces
pub mod theme;
pub mod width;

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
        Screen::HeuristicHome { .. } => draw_heuristic_home(frame, area, app),
        Screen::HeuristicSessions { .. } => draw_heuristic_sessions(frame, area, app),
        Screen::HeuristicHub { .. } => draw_heuristic_hub(frame, area, app),
        Screen::ToolsetPrepare { .. } => draw_toolset_prepare(frame, area, app),
        Screen::HeuristicSeeds { .. } => draw_heuristic_seeds(frame, area, app),
        Screen::SeedDefine { .. } => draw_seed_define(frame, area, app),
        Screen::ExperimentDefine { .. } => draw_experiment_define(frame, area, app),
        Screen::HeuristicSubmit { .. } => draw_heuristic_submit(frame, area, app),
        Screen::HeuristicSubmissions { .. } => draw_heuristic_submissions(frame, area, app),
        Screen::Status { .. } => draw_status(frame, area, app),
        Screen::AuthImport { .. } => draw_auth_import(frame, area, app),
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
    let lines = legacy_view::home_lines(
        state,
        app.session_count,
        app.auth.as_ref(),
        app.ping.is_some(),
    );
    draw_lines(frame, chunks[0], " home ", &lines, 0);
    let rows: Vec<Vec<String>> = legacy_view::home_action_rows(app.session_count)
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
                &legacy_view::session_rows(items),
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
                &legacy_view::contest_rows_filtered(items, filter),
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
        Some(value) => legacy_view::contest_detail_lines(value),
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
        lines.push("editing path — Enter/Esc done".to_string());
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
            &legacy_view::problem_rows(items),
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
                &legacy_view::spec_lines(report),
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
                &legacy_view::bound_lines(report),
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
            lines.extend(legacy_view::io_lines(report));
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
                &legacy_view::source_idle_lines(problem),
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
                Some(status) => lines.extend(legacy_view::source_status_lines(status)),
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
        super::SourcePhase::FetchingReport { status } => {
            let mut lines = legacy_view::source_status_lines(status);
            lines.push(SpecLine::Body(
                "fetching report (paged source.analyze.report)…".to_string(),
            ));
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
                    &legacy_view::source_status_lines(status),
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
    let entries = legacy_view::source_bound_entries(report, bounds.filter, bounds.sort);
    if entries.is_empty() {
        draw_spec_lines(
            frame,
            area,
            &format!(" source analysis — {problem} "),
            &legacy_view::source_context_lines(report),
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
    let rows = legacy_view::source_bound_rows(&entries);
    draw_table(frame, chunks[0], &title, &headers, &rows, sel);
    if bounds.context {
        draw_spec_lines(
            frame,
            chunks[1],
            " run context ",
            &legacy_view::source_context_lines(report),
            bounds.scroll,
        );
    } else {
        draw_spec_lines(
            frame,
            chunks[1],
            " bound detail ",
            &legacy_view::source_bound_detail_lines(&entries[sel]),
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
            let rows = legacy_view::test_case_rows(report);
            if rows.is_empty() {
                let lines = legacy_view::test_header_lines(report);
                draw_lines(frame, area, " test ", &lines, 0);
                return;
            }
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(5), Constraint::Min(4)])
                .split(area);
            let headers = ["CASE", "KIND", "RESULT", "TIME/RSS"];
            draw_table(frame, chunks[0], " cases ", &headers, &rows, *case_sel);
            let detail = legacy_view::test_case_detail(report, *case_sel);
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
            let mut lines = legacy_view::submit_outcome_lines(outcome);
            lines.push(String::new());
            if let Some(status) = status {
                lines.extend(legacy_view::submission_lines(status));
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
            &legacy_view::submission_rows(items),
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
            &legacy_view::submission_lines(value),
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
    let Screen::Experiments {
        items, sel, state, ..
    } = &app.screen
    else {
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
            &legacy_view::experiment_rows(items),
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
        left.extend(legacy_view::eval_status_lines(status));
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
        let (lines, rows) = legacy_view::compare_lines(compare);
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

// ---------------------------------------------------------------------------
// AHC (heuristic) flow screens (#240)
// ---------------------------------------------------------------------------

fn score_direction_label(direction: ac_heuristic::toolset::ScoreDirection) -> &'static str {
    match direction {
        ac_heuristic::toolset::ScoreDirection::Maximize => "maximize",
        ac_heuristic::toolset::ScoreDirection::Minimize => "minimize",
    }
}

fn score_kind_label(kind: ac_heuristic::toolset::ScoreKind) -> &'static str {
    match kind {
        ac_heuristic::toolset::ScoreKind::Absolute => "absolute",
        ac_heuristic::toolset::ScoreKind::RelativeReference => "relative",
    }
}

fn protocol_label(protocol: Option<ac_heuristic::toolset::ToolProtocol>) -> &'static str {
    match protocol {
        None => "auto",
        Some(ac_heuristic::toolset::ToolProtocol::Batch) => "batch",
        Some(ac_heuristic::toolset::ToolProtocol::Interactive) => "interactive",
    }
}

fn seed_kind_label(kind: super::proto::SeedKindName) -> &'static str {
    match kind {
        super::proto::SeedKindName::Train => "train",
        super::proto::SeedKindName::Eval => "eval",
    }
}

fn build_label(build: Option<ac_heuristic::experiment::build::SolverBuildMode>) -> &'static str {
    match build {
        None => "none (run source)",
        Some(ac_heuristic::experiment::build::SolverBuildMode::Auto) => "auto",
        Some(ac_heuristic::experiment::build::SolverBuildMode::Rustc) => "rustc",
        Some(ac_heuristic::experiment::build::SolverBuildMode::Cargo) => "cargo",
    }
}

fn draw_heuristic_home(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::HeuristicHome { sel, state } = &app.screen else {
        return;
    };
    if let super::Load::Failed(err) = state {
        frame.render_widget(
            message_box(std::slice::from_ref(err)),
            centered(area, 40, 60),
        );
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(5), Constraint::Min(3)])
        .split(area);
    let lines = vec![
        "AHC heuristic competitions — an independent flow:".to_string(),
        String::new(),
        "  session → toolset → seeds → experiment define".to_string(),
        "  → eval → compare → promote → submit preview".to_string(),
        String::new(),
        if matches!(state, super::Load::Loading) {
            "checking sessions…".to_string()
        } else {
            "daemon state is in the header; sessions resume across restarts".to_string()
        },
    ];
    draw_lines(frame, chunks[0], " ahc home ", &lines, 0);
    let rows: Vec<Vec<String>> = legacy_view::heuristic_home_action_rows()
        .into_iter()
        .map(|label| vec![label])
        .collect();
    draw_table(frame, chunks[1], " actions ", &["ACTION"], &rows, *sel);
}

fn draw_heuristic_sessions(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::HeuristicSessions { items, sel, state } = &app.screen else {
        return;
    };
    match state {
        super::Load::Loading => loading(area, frame, "heuristic sessions"),
        super::Load::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
        super::Load::Ready => draw_table(
            frame,
            area,
            " ahc sessions ",
            &["ID", "PHASE", "CONTEST", "WORKSPACE"],
            &legacy_view::heuristic_session_rows(items),
            *sel,
        ),
    }
}

fn draw_heuristic_hub(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::HeuristicHub {
        detail,
        toolsets,
        experiments,
        sel,
        state,
        notice,
        ..
    } = &app.screen
    else {
        return;
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(5),
            Constraint::Percentage(50),
            Constraint::Percentage(50),
        ])
        .split(area);
    let mut lines = match (detail, state) {
        (Some(detail), _) => legacy_view::hub_session_lines(detail),
        (None, super::Load::Failed(err)) => vec![format!("session.get failed: {err}")],
        (None, _) => vec!["loading session…".to_string()],
    };
    if let Some(notice) = notice {
        lines.push(String::new());
        lines.push(format!("note: {notice}"));
    }
    draw_lines(frame, chunks[0], " session ", &lines, 0);
    draw_table(
        frame,
        chunks[1],
        " toolsets ",
        &["ID", "CONTEST", "PROBLEM", "STATUS", "PROTOCOL", "SCORE"],
        &legacy_view::toolset_rows(toolsets),
        *sel,
    );
    draw_table(
        frame,
        chunks[2],
        " experiments ",
        &[
            "ID",
            "STATUS",
            "PROBLEM",
            "TOOLSET",
            "CANDIDATES",
            "PROMOTED",
        ],
        &legacy_view::experiment_rows(experiments),
        0,
    );
}

fn draw_toolset_prepare(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::ToolsetPrepare {
        contest,
        draft,
        phase,
    } = &app.screen
    else {
        return;
    };
    match phase {
        super::FormPhase::Editing => {
            let problem = if draft.editing_problem {
                format!("{}▌", draft.problem)
            } else if draft.problem.is_empty() {
                "(press e)".to_string()
            } else {
                draft.problem.clone()
            };
            let mut lines = vec![
                format!("contest     {contest}"),
                format!("problem     {problem}"),
                format!(
                    "direction   {}",
                    score_direction_label(super::SCORE_DIRECTIONS[draft.score_direction])
                ),
                format!(
                    "score kind  {}",
                    score_kind_label(super::SCORE_KINDS[draft.score_kind])
                ),
                format!(
                    "protocol    {}",
                    protocol_label(super::PROTOCOL_PICKS[draft.protocol])
                ),
            ];
            if let Some(error) = &draft.error {
                lines.push(String::new());
                lines.push(format!("error: {error}"));
            }
            lines.push(String::new());
            lines.push("Enter prepares the official toolset (downloads + builds)".to_string());
            draw_lines(frame, area, " toolset prepare ", &lines, 0);
        }
        super::FormPhase::Working => loading(area, frame, "heuristic.toolsets.prepare"),
        super::FormPhase::Done(lines) => {
            draw_lines(frame, area, " toolset prepared ", lines, 0);
        }
        super::FormPhase::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
    }
}

fn draw_heuristic_seeds(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::HeuristicSeeds {
        toolset,
        items,
        sel,
        selected,
        state,
        notice,
        ..
    } = &app.screen
    else {
        return;
    };
    match state {
        super::Load::Loading => loading(area, frame, "seed sets"),
        super::Load::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
        super::Load::Ready => {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(2), Constraint::Min(3)])
                .split(area);
            let mut header = vec![format!("toolset  {toolset}")];
            if let Some(notice) = notice {
                header.push(format!("note: {notice}"));
            }
            header.push(format!(
                "selected {} seed set(s) for the next experiment",
                selected.len()
            ));
            draw_lines(frame, chunks[0], " seeds ", &header, 0);
            draw_table(
                frame,
                chunks[1],
                " seed sets ",
                &["", "ID", "KIND", "SEEDS"],
                &legacy_view::seed_set_rows(items, selected),
                *sel,
            );
        }
    }
}

fn draw_seed_define(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::SeedDefine {
        toolset,
        kind,
        spec,
        input,
        editing,
        phase,
    } = &app.screen
    else {
        return;
    };
    match phase {
        super::FormPhase::Editing => {
            let input_text = if *editing {
                format!("{input}▌")
            } else if input.is_empty() {
                format!("({})", super::SEED_SPECS[*spec])
            } else {
                input.clone()
            };
            let lines = vec![
                format!("toolset     {toolset}"),
                format!("kind        {}", seed_kind_label(super::SEED_KINDS[*kind])),
                format!("spec        {}", super::SEED_SPECS[*spec]),
                format!("input       {input_text}"),
                String::new(),
                "range: `START END STEP` · values: `1,2,3` · file: path".to_string(),
            ];
            draw_lines(frame, area, " seed define ", &lines, 0);
        }
        super::FormPhase::Working => loading(area, frame, "heuristic.seeds.define"),
        super::FormPhase::Done(lines) => {
            draw_lines(frame, area, " seed defined ", lines, 0);
        }
        super::FormPhase::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
    }
}

fn draw_experiment_define(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::ExperimentDefine {
        toolset,
        seed_sets,
        id,
        candidates,
        build,
        editing,
        phase,
        ..
    } = &app.screen
    else {
        return;
    };
    match phase {
        super::FormPhase::Editing => {
            let field = |label: &str, value: &str, focused: bool| {
                if focused {
                    format!("{label:<11} {value}▌")
                } else if value.is_empty() {
                    format!(
                        "{label:<11} (press {})",
                        if label == "id" { "i" } else { "c" }
                    )
                } else {
                    format!("{label:<11} {value}")
                }
            };
            let lines = vec![
                format!("toolset     {toolset}"),
                format!("seed sets   {}", seed_sets.join(", ")),
                field("id", id, *editing == Some(super::DefineField::Id)),
                field(
                    "candidates",
                    candidates,
                    *editing == Some(super::DefineField::Candidates),
                ),
                format!(
                    "build       {}",
                    build_label(super::EXPERIMENT_BUILDS[*build])
                ),
                String::new(),
                "candidates: comma-separated `ID=PATH` (bare PATH → file stem)".to_string(),
            ];
            draw_lines(frame, area, " experiment define ", &lines, 0);
        }
        super::FormPhase::Working => loading(area, frame, "heuristic.experiments.define"),
        super::FormPhase::Done(lines) => {
            draw_lines(frame, area, " experiment defined ", lines, 0);
        }
        super::FormPhase::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
    }
}

fn draw_heuristic_submit(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::HeuristicSubmit { stage, .. } = &app.screen else {
        return;
    };
    match stage {
        super::HeuristicSubmitStage::Resolving => loading(area, frame, "session.resolve"),
        super::HeuristicSubmitStage::Previewing { .. } => {
            loading(area, frame, "selection + manifest");
        }
        super::HeuristicSubmitStage::Failed(err) => {
            frame.render_widget(
                message_box(std::slice::from_ref(err)),
                centered(area, 40, 60),
            );
        }
        super::HeuristicSubmitStage::Preview { lines, .. } => {
            draw_lines(frame, area, " ahc submit preview ", lines, 0);
        }
        super::HeuristicSubmitStage::Sending => loading(area, frame, "heuristic.submit"),
        super::HeuristicSubmitStage::Outcome { outcome, status } => {
            let mut lines = legacy_view::submit_outcome_lines(outcome);
            lines.push(String::new());
            if let Some(status) = status {
                lines.extend(legacy_view::submission_lines(status));
            } else {
                lines.push("polling submit.status…".to_string());
            }
            draw_lines(frame, area, " ahc submission ", &lines, 0);
        }
    }
}

fn draw_heuristic_submissions(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::HeuristicSubmissions {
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
            " ahc submissions ",
            &["ID", "STATE", "VERDICT", "PROBLEM", "CANDIDATE", "OFFICIAL"],
            &legacy_view::heuristic_submission_rows(items),
            *sel,
        ),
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
        lines.extend(legacy_view::ping_lines(ping));
    } else {
        lines.push("daemon      (no response)".to_string());
    }
    lines.push(format!("sessions    {sessions}"));
    lines.push(String::new());
    match (auth, error) {
        (Some(auth), _) => lines.extend(legacy_view::auth_lines(auth)),
        (None, Some(err)) => lines.push(format!("auth        error: {err}")),
        (None, None) => lines.push("auth        loading…".to_string()),
    }
    draw_lines(frame, area, " status ", &lines, 0);
}

/// In-TUI sign-in screen (#252/U07): browser-mediated official login
/// is primary; advanced paste still verifies through `auth.import`.
/// `retry` marks the post-import continuation (the failed `contest.join`).
fn draw_auth_import(frame: &mut Frame, area: Rect, app: &App) {
    let Screen::AuthImport {
        input,
        error,
        phase,
        retry,
    } = &app.screen
    else {
        return;
    };
    let mut lines = vec![
        "official entry and submission need a signed-in AtCoder account".to_string(),
        String::new(),
        "Enter opens https://atcoder.jp/login in your normal browser.".to_string(),
        "One-time setup: Tampermonkey beta + script cookie access, then".to_string(),
        "paste `ac login --print-userscript` output into a new Tampermonkey".to_string(),
        "script. It sends only REVEL_SESSION to ac's local bridge; ac".to_string(),
        "verifies and stores it, so no cookie copy is needed.".to_string(),
        String::new(),
        "Press a only for the advanced compatibility paste path.".to_string(),
        String::new(),
    ];
    match phase {
        super::AuthImportPhase::BrowserPrompt => {
            if let Some(error) = error {
                lines.push(format!("error: {error}"));
                lines.push(String::new());
            }
            lines.push("Enter: open official login (Tampermonkey bridge)".to_string());
        }
        super::AuthImportPhase::BrowserWaiting => {
            lines.push("complete sign-in in the browser; the userscript delivers".to_string());
            lines.push("the session candidate to ac automatically.".to_string());
            lines.push("Esc leaves this screen; the login wait continues.".to_string());
        }
        super::AuthImportPhase::Editing => {
            lines.push(
                "advanced paste — bare value, `REVEL_SESSION=…`, or `Cookie:` paste".to_string(),
            );
            lines.push(format!("{input}▌"));
            if let Some(error) = error {
                lines.push(String::new());
                lines.push(format!("error: {error}"));
            }
        }
        super::AuthImportPhase::Working => {
            lines.push("verifying and storing the session… (auth.import)".to_string());
        }
        super::AuthImportPhase::Done { lines: result, .. } => {
            lines.extend(result.iter().cloned());
            if retry.is_some() {
                lines.push(String::new());
                lines.push("on Enter the failed join runs again".to_string());
            }
        }
    }
    draw_lines(frame, area, " sign in ", &lines, 0);
}
