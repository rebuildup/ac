//! Interaction layer: the reducer, effect dispatch and generation-safe
//! response matching.
//!
//! [`State`] is the whole interactive state of the TUI v2 — route,
//! focus, overlay, per-surface data caches, jobs and the request
//! generation. [`reduce`] is a pure function from [`Event`] to
//! [`Effect`]s; [`Runtime`] executes effects against the daemon client
//! and feeds results back as [`Event::DaemonResult`]. No effect is ever
//! issued twice for the same in-flight action id, and a response whose
//! [`RequestTag`] generation is stale may refresh the cache but never
//! rewrites the visible route.

// Scroll/selection math is isize-based and bounded by list length.
#![allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use ac_ipc::Client;
use ac_session::resolve::{ResolvedTarget, ResolvedUnitTarget, TargetRequest};
use ac_session::rules::Division;
use ac_session::session::{CompetitionKind, Participation, SessionId};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use serde_json::{Value, json};
use std::fmt::Write as _;

use crate::client::{self, CommandError};
use crate::proto;
use crate::tui::action::{self, ActionContext, ActionId, Availability};
use crate::tui::model::{
    AlgSection, AlgorithmOwner, AlgorithmRoute, AnalysisSub, ConfirmKind, DetailKind, Focus,
    FormKind, HeurSection, HeuristicRoute, JobKind, JobState, LoadState, Overlay, PickerKind,
    RequestTag, Route, SurfaceState,
};
use crate::tui::ui::layout::Size;
use crate::tui::ui::theme::Theme;
use crate::tui::view;

/// How long a daemon call may stay in flight before the UI stops waiting
/// (#277 contract carried over): the worker may still finish, but the
/// screen must not pin on `loading…` forever.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a link-transition notice stays visible after the link is
/// Connected — long enough to read, short enough not to contradict the
/// header's steady-state label.
const LINK_NOTICE_TTL: Duration = Duration::from_secs(4);

/// Which text field currently owns keyboard input, if any. Char chords
/// and context actions are suspended while `Some`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditTarget {
    /// Query inside the open palette overlay.
    PaletteQuery,
    /// Query inside the Help overlay.
    HelpQuery,
    /// Named draft field of the open form overlay.
    FormField(String),
    /// Search/filter query of the active route's surface.
    SurfaceQuery,
}

/// Daemon connection state shown in the header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// Last probe succeeded.
    Connected,
    /// Connection lost; reconnect attempts are throttled.
    Down { reason: String },
    /// A reconnect attempt is in flight.
    Reconnecting,
}

/// Cached fetch result for one target+action pair. Stale-generation
/// responses land here without touching the route projection.
#[derive(Clone, Debug)]
pub struct CacheEntry {
    /// Tag of the newest accepted response.
    pub tag: RequestTag,
    /// Load state of the cached value.
    pub state: LoadState<Value>,
}

/// Which step of the join wizard is active. `Title` is the informational
/// header step; `Review` is the last step before the confirm overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JoinStep {
    /// Contest title/slug summary — Enter advances.
    #[default]
    Title,
    /// Practice / Virtual / Official radio.
    Participation,
    /// Division radio — present only when `contest.show` offers
    /// `With AI` / `Human Only` divisions.
    Division,
    /// Create / Adopt / Path workspace mode plus the path field.
    Workspace,
    /// Frozen summary; Enter opens the join confirmation.
    Review,
}

/// Workspace mode inside the join wizard. `Adopt` and `Path` both send
/// `workspace: Some(path)` — the daemon contract carries a single
/// workspace path; the modes differ only in user intent (adopt an
/// existing prepared tree vs. point at an explicit root).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkspaceMode {
    /// Let the daemon generate a fresh workspace under the data dir.
    #[default]
    Create,
    /// Adopt an existing directory (e.g. a cargo-compete tree).
    Adopt,
    /// Use an explicit workspace root path.
    Path,
}

/// Participation modes offered by the join wizard, in cycle order.
/// Wire values are the `Participation` serde names.
const JOIN_PARTICIPATIONS: [&str; 3] = ["practice", "virtual", "contest"];

/// Join-wizard state while [`Overlay::Form`]`(FormKind::Join)` is open.
/// Path text lives in `form_drafts[Join]["path"]` so the generic edit
/// path handles it; everything else is typed wizard state.
#[derive(Clone, Debug, Default)]
pub struct JoinWizard {
    /// Contest slug being joined (set when the wizard opens).
    pub slug: String,
    /// Active wizard step.
    pub step: JoinStep,
    /// Selected participation wire value (`practice`/`virtual`/`contest`).
    pub participation: &'static str,
    /// Selected division wire value (`with_ai`/`human_only`); `None` =
    /// daemon auto (single-division or undivided contests).
    pub division: Option<String>,
    /// Selected workspace mode.
    pub workspace: WorkspaceMode,
}

impl JoinWizard {
    /// Fresh wizard for `slug` with contract defaults (Practice, auto
    /// division, daemon-generated workspace).
    #[must_use]
    pub fn new(slug: String) -> Self {
        Self {
            slug,
            step: JoinStep::Title,
            participation: "practice",
            division: None,
            workspace: WorkspaceMode::Create,
        }
    }
}

/// The whole interactive state. [`reduce`] mutates it; the runtime owns
/// the channels that deliver [`Event::DaemonResult`]s.
/// Browser-extension pairing progress while a sign-in wait is in
/// flight. `Pending` covers both "extension not installed yet" and
/// "installed but hello not yet observed"; the bridge hello flips it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthPairing {
    /// No extension hello received yet.
    #[default]
    Pending,
    /// The bundled extension reported pairing to the bridge.
    Paired,
}

pub struct State {
    /// Active route — the single source of truth for location.
    pub route: Route,
    /// Active focus region.
    pub focus: Focus,
    /// Open overlay layer.
    pub overlay: Overlay,
    /// Focus to restore when the overlay closes.
    pub pre_overlay_focus: Focus,
    /// Selected row inside list-like overlays (palette, picker, help,
    /// confirm buttons).
    pub overlay_sel: usize,
    /// Whether the workspace sidebar is visible (wide layouts).
    pub sidebar_visible: bool,
    /// Last known terminal size in cells.
    pub size: Size,
    /// Active color theme (client-local preference).
    pub theme: Theme,
    /// Daemon link state for the header indicator.
    pub link: Link,
    /// `Some` while daemon resolution fails because no `.ac` project
    /// root was found — Home shows the first-run setup card instead of
    /// implying a transient outage (#464). Holds the instant the state
    /// was first observed (an `Option` keeps `State` under the
    /// excessive-bools lint).
    pub project_missing_at: Option<Instant>,
    /// Request generation — bumped whenever the target context changes
    /// so in-flight responses can be matched and stale ones discarded
    /// from the view.
    pub generation: u64,
    /// Per-kind job lifecycle.
    pub jobs: BTreeMap<JobKind, JobState>,
    /// Action ids currently in flight — duplicate starts are suppressed.
    /// Keys are `method + params`, so two `contest.show` calls for
    /// different slugs do not coalesce.
    pub active_actions: HashSet<String>,
    /// Generic response cache keyed by `target:action`.
    pub cache: BTreeMap<String, CacheEntry>,
    /// `contest.show` payloads by slug — the Discover detail pane and
    /// join wizard read divisions/rules from here.
    pub contest_details: HashMap<String, Value>,
    /// Resolved targets by session id — `problem.list` and later
    /// per-problem calls need the full `ResolvedTarget` document.
    pub targets: HashMap<String, Value>,
    /// Slugs whose `contest.show` was already requested this session —
    /// selection moves must not spam the daemon.
    pub detail_requested: HashSet<String>,
    /// Selected row on the Home surface (action rows + recent sessions).
    pub home_sel: usize,
    /// Join-wizard state while the form overlay is open.
    pub join: JoinWizard,
    /// Status-line message; cleared on the next navigation.
    pub notice: Option<String>,
    /// When the current notice was written by a [`Event::Link`]
    /// transition; link notices expire while the link stays Connected.
    pub link_notice_at: Option<Instant>,
    /// Text field owning input, if any.
    pub edit: Option<EditTarget>,
    /// A browser sign-in wait is in flight on a worker thread; the
    /// auth overlay shows the waiting state until it reports.
    pub auth_login_running: bool,
    /// Extension-setup guide prepared by `ac login`'s `prepare_login`
    /// (absolute export path + detected browser page). Present while a
    /// browser sign-in wait is in flight.
    pub auth_setup: Option<crate::browser::auth::LoginSetup>,
    /// Browser-extension pairing progress during a sign-in wait.
    pub auth_pairing: AuthPairing,
    /// Draft fields per open form kind; survives overlay close/reopen
    /// within the session so accidental Esc does not lose input — the
    /// discard-confirm contract decides when it is actually dropped.
    pub form_drafts: BTreeMap<FormKind, BTreeMap<String, String>>,
    /// Action waiting inside a [`Overlay::Confirm`]; fired (bypassing
    /// the confirm gate) only when the user picks Confirm.
    pub pending_confirm: Option<ActionId>,
    /// Consumer of the next `session.get` response: the external-editor
    /// launch (#239 path) or the submit-source resolution chain.
    pub session_get_intent: Option<SessionGetIntent>,
    /// `submit.preview`/`submit.send` params once `session.resolve_submit`
    /// succeeded. `Some` flips the next `ALG_SUBMIT` dispatch from
    /// preview to send.
    pub submit_params: Option<Value>,
    /// Source path awaiting `session.resolve_submit` in the submit
    /// chain (set by the `session.get` response handler).
    pub submit_source: Option<SubmitSourcePending>,
    /// Task selector requested via Get problem; consumed by the next
    /// `problem.list` response so the session lands on that problem.
    pub pending_problem: Option<String>,
    /// `source.analyze` run id whose `source.analyze.status` is polled.
    pub source_run: Option<String>,
    /// Problems whose missing spec already triggered one automatic
    /// `spec.build` this session — the auto-prepare chain (#466/P10,
    /// VR06) retries once per problem, never in a loop.
    pub auto_spec_built: std::collections::HashSet<String>,
    /// Submission id tracked after `submit.send` and/or opened in the
    /// detail overlay; `submit.status` polls refresh it.
    pub tracked_submission: Option<String>,
    /// Heuristic submit preview chain state (`u` → `session.resolve` →
    /// selection+manifest → confirm → `heuristic.submit` →
    /// `submit.status`). Mirrors the algorithm chain; the daemon
    /// resolves the pinned candidate source itself.
    pub heur_submit: Option<HeurSubmitPending>,
    /// Index into [`HEUR_LANGUAGES`] for the next heuristic submit;
    /// `l` cycles it while the submit confirm is open.
    pub heur_lang: usize,
    /// Experiment id the last `heuristic.eval` targeted — the
    /// holdout-aware derived id (`{id}-holdout`), which is what
    /// `heuristic.eval.status` must be queried with.
    pub eval_target: Option<String>,
    /// `heuristic.submit` params assembled once the preview chain
    /// settled; the confirm overlay's Confirm consumes them.
    pub heur_send_params: Option<Value>,
    /// `heuristic.promote` params awaiting the confirm overlay.
    pub promote_params: Option<Value>,
    /// Durable event-log seq of the last applied daemon event (#504).
    /// `None` until the first live event or an `events.latest`
    /// baseline; gaps trigger an `events.after` resync.
    pub event_seq: Option<i64>,
    /// Manual `algorithm interactive run` sessions observed through
    /// `interactive.session.*` events, keyed by client session id
    /// (#504). Read-only projection — the initiating TTY owns the
    /// session; entries persist for the TUI's lifetime so a finished
    /// session stays visible until replaced.
    pub interactive: BTreeMap<String, crate::tui::model::InteractiveSession>,
    /// Set by [`Effect::Quit`]; the runtime exits the loop.
    pub quit: bool,
}

/// Language patterns offered by the heuristic submit flow — the same
/// set the legacy picker cycled.
pub const HEUR_LANGUAGES: [&str; 3] = ["rust", "c++", "python"];

/// Heuristic submit chain state between `u` and `heuristic.submit`.
#[derive(Clone, Debug)]
pub struct HeurSubmitPending {
    /// Experiment being submitted from.
    pub experiment: String,
    /// Candidate to submit; `None` lets the daemon pick the promoted
    /// selection.
    pub candidate: Option<String>,
    /// `session.resolve` document once it lands.
    pub target: Option<Value>,
    /// Whether `heuristic.selection` settled (ok or failed).
    pub selection_done: bool,
    /// Selection payload once it lands — its `pin` carries the promoted
    /// candidate's source hash for the confirm (VR07).
    pub selection: Option<Value>,
    /// Whether `heuristic.manifest` settled (ok or failed).
    pub manifest_done: bool,
    /// Manifest payload once it lands — supplies the pin for an
    /// explicitly named candidate (route.candidate).
    pub manifest: Option<Value>,
    /// Non-fatal preview fetch notes shown with the confirm.
    pub notes: Vec<String>,
}

/// What the next `session.get` response feeds on the Algorithm route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionGetIntent {
    /// Launch `$EDITOR` on the problem's solution file (#239).
    Editor {
        /// Workspace directory label of the problem (`"a"`).
        dir: String,
    },
    /// Resolve the submit source path, then run `submit.preview`.
    SubmitSource {
        /// Workspace directory label of the problem.
        dir: String,
        /// Task screen name sent as `SubmitParams.problem`.
        task: String,
    },
}

/// Submit-chain state between `session.get` (source path) and
/// `session.resolve_submit` (target document).
#[derive(Clone, Debug)]
pub struct SubmitSourcePending {
    /// Absolute path of the solution file to submit.
    pub source: PathBuf,
    /// Task screen name sent as `SubmitParams.problem`.
    pub task: String,
}

impl State {
    /// Fresh state at Home with default presentation settings.
    #[must_use]
    pub fn new(size: Size) -> Self {
        Self {
            route: Route::Home,
            focus: Focus::Content,
            overlay: Overlay::None,
            pre_overlay_focus: Focus::Content,
            overlay_sel: 0,
            sidebar_visible: true,
            size,
            theme: Theme::Dark,
            link: Link::Connected,
            project_missing_at: None,
            generation: 0,
            jobs: BTreeMap::new(),
            active_actions: HashSet::new(),
            cache: BTreeMap::new(),
            contest_details: HashMap::new(),
            targets: HashMap::new(),
            detail_requested: HashSet::new(),
            home_sel: 0,
            join: JoinWizard::default(),
            notice: None,
            link_notice_at: None,
            edit: None,
            auth_login_running: false,
            auth_setup: None,
            auth_pairing: AuthPairing::Pending,
            form_drafts: BTreeMap::new(),
            pending_confirm: None,
            session_get_intent: None,
            submit_params: None,
            submit_source: None,
            pending_problem: None,
            source_run: None,
            auto_spec_built: std::collections::HashSet::new(),
            tracked_submission: None,
            heur_submit: None,
            heur_lang: 0,
            eval_target: None,
            heur_send_params: None,
            promote_params: None,
            event_seq: None,
            interactive: BTreeMap::new(),
            quit: false,
        }
    }

    /// Snapshot for availability predicates.
    pub(crate) fn action_ctx(&self) -> ActionContext<'_> {
        ActionContext {
            route: &self.route,
            focus: self.focus,
            overlay: &self.overlay,
            // Palette/Help queries are overlay-local editing; they must
            // not suspend route actions (the palette itself fires them).
            editing: self.edit.is_some()
                && !matches!(self.overlay, Overlay::Palette { .. } | Overlay::Help { .. }),
            job_in_flight: self.jobs.values().any(JobState::in_flight),
        }
    }

    /// Bumps the request generation. Called on every target/context
    /// change; in-flight responses tagged with older generations become
    /// cache-only.
    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    /// Mutable access to the buffer owned by the active edit target.
    fn edit_buf_mut(&mut self) -> Option<&mut String> {
        match self.edit.as_ref()? {
            EditTarget::PaletteQuery => match &mut self.overlay {
                Overlay::Palette { query } => Some(query),
                _ => None,
            },
            EditTarget::HelpQuery => match &mut self.overlay {
                Overlay::Help { query } => Some(query),
                _ => None,
            },
            EditTarget::FormField(field) => {
                let field = field.clone();
                let Overlay::Form(kind) = self.overlay else {
                    return None;
                };
                Some(
                    self.form_drafts
                        .entry(kind)
                        .or_default()
                        .entry(field)
                        .or_default(),
                )
            }
            EditTarget::SurfaceQuery => match &mut self.route {
                Route::Discover { query, .. } => Some(query),
                Route::Algorithm(route) => Some(&mut route.surface.query),
                Route::Heuristic(route) => Some(&mut route.surface.query),
                _ => None,
            },
        }
    }
}

/// Everything that can happen to the TUI, besides raw key events which
/// arrive as [`Event::Key`].
#[derive(Debug)]
pub enum Event {
    /// A key press (runtime already filtered to `KeyEventKind::Press`).
    Key(KeyEvent),
    /// Bracketed paste payload.
    Paste(String),
    /// Terminal resize in cells.
    Resize { width: u16, height: u16 },
    /// A daemon call completed. `tag` identifies target/action/generation.
    DaemonResult {
        tag: RequestTag,
        result: Result<Value, String>,
    },
    /// A daemon event-log notification pushed over the IPC event
    /// subscription (#504). `topic` is the event kind
    /// (`test.run.finished`, `submission.matched`, …); `payload` is the
    /// bridge envelope `{seq, created_at, payload}` whose `seq` is the
    /// durable event-log sequence used for gap detection.
    DaemonNotification { topic: String, payload: Value },
    /// Daemon link changed (disconnect/reconnect). `reason` on `Down`.
    Link(Link),
    /// Periodic tick for spinners, timeouts and message expiry.
    Tick,
    /// The background browser sign-in wait finished. `Ok` carries the
    /// daemon's `auth.import` report; `Err` the local failure text.
    LoginSessionDone(Result<Value, String>),
    /// Browser-bridge progress while a sign-in wait is in flight.
    LoginSessionProgress(crate::browser::auth::BridgeEvent),
}

/// Side effects the reducer asks the runtime to perform. Every variant
/// is idempotent-safe: the runtime may drop effects for a dead link but
/// never duplicates an in-flight [`Effect::Call`].
#[derive(Debug)]
pub enum Effect {
    /// Issue one daemon call on a worker; result returns as
    /// [`Event::DaemonResult`] with the same tag.
    Call {
        /// Correlation tag.
        tag: RequestTag,
        /// ac-ipc method name.
        method: &'static str,
        /// Method parameters.
        params: Value,
    },
    /// `source.analyze.report`: page-joined fetch executed inside the
    /// worker (#265 contract).
    CallReport {
        /// Correlation tag.
        tag: RequestTag,
        /// Analysis run id to page.
        run: String,
    },
    /// Open the resolved solution file in `$EDITOR` (terminal suspends).
    Editor {
        /// Absolute path to edit.
        path: PathBuf,
    },
    /// Copy text to the system clipboard.
    Clipboard {
        /// Text payload.
        text: String,
    },
    /// Open a URL in the system browser.
    Browser {
        /// URL to open.
        url: String,
    },
    /// Run the browser-mediated sign-in wait on a worker thread; the
    /// result returns as [`Event::LoginSessionDone`]. Local-only — the
    /// bridge and `auth.import` verification live outside the daemon
    /// call path until a candidate arrives.
    LoginSession,
    /// Show a transient status-line message.
    Notice {
        /// Message text (target context already included by caller).
        text: String,
    },
    /// Persist a client-local preference (theme). Never touches the
    /// daemon.
    SaveTheme {
        /// Theme to persist.
        theme: Theme,
    },
    /// Exit the event loop; the runtime restores the terminal.
    Quit,
}

/// Pure state transition: `(state, event) -> effects`. All legality —
/// availability, confirmation gates, generation matching, in-flight
/// dedup — is decided here, never in views or the runtime.
pub fn reduce(state: &mut State, event: Event) -> Vec<Effect> {
    let mut fx = Vec::new();
    match event {
        Event::Key(key) if key.kind == KeyEventKind::Press => reduce_key(state, key, &mut fx),
        Event::Key(_) => {}
        Event::Paste(text) => reduce_paste(state, &text, &mut fx),
        Event::Resize { width, height } => {
            state.size = Size { width, height };
            if !crate::tui::ui::layout::Band::of(state.size).sidebar_docked() {
                if state.focus == Focus::Sidebar {
                    state.focus = Focus::Content;
                }
                if state.pre_overlay_focus == Focus::Sidebar {
                    state.pre_overlay_focus = Focus::Content;
                }
            }
        }
        Event::DaemonResult { tag, result } => apply_response(state, &tag, result, &mut fx),
        Event::DaemonNotification { topic, payload } => {
            on_daemon_event(state, &topic, &payload, &mut fx);
        }
        Event::LoginSessionProgress(event) => match event {
            crate::browser::auth::BridgeEvent::ExtensionPaired => {
                state.auth_pairing = AuthPairing::Paired;
            }
            crate::browser::auth::BridgeEvent::SetupReminder => {
                state.notice = Some(
                    "browser extension not detected — finish setup, then choose Sign in again"
                        .to_owned(),
                );
            }
        },
        Event::LoginSessionDone(result) => {
            state.auth_login_running = false;
            match result {
                Ok(report) => {
                    if matches!(state.overlay, Overlay::Auth) {
                        close_overlay(state, &mut fx);
                    }
                    let account = report["account"].as_str().unwrap_or("unknown");
                    state.notice = Some(format!("signed in as {account}"));
                    issue_fetch(state, "auth.status", json!({}), &mut fx);
                }
                Err(err) => {
                    state.notice = Some(format!("sign-in failed: {err}"));
                }
            }
        }
        Event::Link(link) => {
            let was_connected = matches!(state.link, Link::Connected);
            match &link {
                Link::Down { reason } => {
                    state.project_missing_at = if project_root_missing(reason) {
                        state.project_missing_at.or(Some(Instant::now()))
                    } else {
                        None
                    };
                    state.notice = Some(format!("daemon unavailable — {reason}"));
                }
                Link::Reconnecting => {
                    state.notice = Some("reconnecting to the daemon…".to_owned());
                }
                Link::Connected if !was_connected => {
                    state.project_missing_at = None;
                    // Recovery contract: re-fetch the current target's
                    // data, never re-send a submit. The route/generation
                    // (and therefore the selected problem/experiment)
                    // survive the outage.
                    state.notice = Some("reconnected — refreshing current view".to_owned());
                    enter_route(state, &mut fx);
                    // #504: the event subscription restarts with the
                    // connection, so events committed during the outage
                    // never arrive live. Replay the durable log since
                    // the last applied seq (`events.latest` baselines
                    // the cursor on first connect).
                    match state.event_seq {
                        Some(last) => issue_events_after(state, last, &mut fx),
                        None => {
                            fetch_quiet(state, proto::EVENTS_LATEST, json!({}), &mut fx);
                        }
                    }
                    // #504: sessions started before this connect never
                    // arrive as live events — restore them from the
                    // daemon's post-start baseline.
                    fetch_quiet(state, proto::INTERACTIVE_SESSIONS, json!({}), &mut fx);
                }
                Link::Connected => {
                    state.project_missing_at = None;
                }
            }
            // Stamp link-transition notices so the Tick arm can expire
            // them once the link stays Connected.
            state.link_notice_at = Some(Instant::now());
            state.link = link;
        }
        Event::Tick => {
            // Link notices describe a transition, not a state: once the
            // link stays Connected, a lingering "reconnecting…" or
            // "reconnected…" line contradicts the header's Connected
            // label (VR01 re-review). They expire after a few seconds;
            // while Down/Reconnecting the notice still matches the
            // header and is left alone.
            if matches!(state.link, Link::Connected)
                && state.notice.as_deref().is_some_and(|notice| {
                    notice.starts_with("reconnecting to the daemon")
                        || notice.starts_with("reconnected —")
                        || notice.starts_with("daemon unavailable —")
                })
                && state
                    .link_notice_at
                    .is_some_and(|at| at.elapsed() > LINK_NOTICE_TTL)
            {
                state.notice = None;
                state.link_notice_at = None;
            }
            tick_status_polls(state, &mut fx);
        }
    }
    fx
}

/// Status polls that must keep running while their job is in flight.
/// Each chain is otherwise driven only by responses — a single lost
/// or failed response ends it silently and the job would stay in
/// flight forever. Re-arming on the tick cadence with the dedup set
/// keeps a live call from stacking.
fn tick_status_polls(state: &mut State, fx: &mut Vec<Effect>) {
    // Heuristic eval progress polls on the runtime cadence while the
    // Evaluation job is in flight.
    if state
        .jobs
        .get(&JobKind::Evaluation)
        .is_some_and(JobState::in_flight)
    {
        if let Some(experiment) = state.eval_target.clone().or_else(|| heur_experiment(state)) {
            let scope = format!("exp:{experiment}");
            let dedup = format!(
                "heuristic.eval.status\u{1f}{}",
                json!({ "experiment": experiment })
            );
            if state.active_actions.insert(dedup.clone()) {
                let target = heur_scoped_key(state, &scope).unwrap_or_default();
                let tag = RequestTag {
                    dedup,
                    ..RequestTag::new(target, "heuristic.eval.status", state.generation)
                };
                fx.push(Effect::Call {
                    tag,
                    method: "heuristic.eval.status",
                    params: json!({ "experiment": experiment }),
                });
            }
        }
    }
    // Source-analysis status polls while a run is in flight.
    if state
        .jobs
        .get(&JobKind::SourceAnalysis)
        .is_some_and(JobState::in_flight)
        && let Some(run) = state.source_run.clone()
    {
        let dedup = format!("source.analyze.status\u{1f}{}", json!({ "run": run }));
        if state.active_actions.insert(dedup.clone()) {
            let tag = RequestTag {
                dedup,
                ..RequestTag::new(
                    state.route.target_key(),
                    "source.analyze.status",
                    state.generation,
                )
            };
            fx.push(Effect::Call {
                tag,
                method: "source.analyze.status",
                params: json!({ "run": run }),
            });
        }
    }
    // `submit.status` polls likewise; the job slot decides when to stop.
    let submit_flight = [JobKind::SubmitAlgorithm, JobKind::SubmitHeuristic]
        .iter()
        .any(|kind| state.jobs.get(kind).is_some_and(JobState::in_flight));
    if submit_flight && let Some(id) = state.tracked_submission.clone() {
        let dedup = format!("submit.status\u{1f}{}", json!({ "id": id }));
        if state.active_actions.insert(dedup.clone()) {
            let tag = RequestTag {
                dedup,
                ..RequestTag::new(state.route.target_key(), "submit.status", state.generation)
            };
            fx.push(Effect::Call {
                tag,
                method: "submit.status",
                params: json!({ "id": id }),
            });
        }
    }
}

// -- key handling -----------------------------------------------------------

fn reduce_key(state: &mut State, key: KeyEvent, fx: &mut Vec<Effect>) {
    if matches!(
        state.overlay,
        Overlay::Palette { .. } | Overlay::Help { .. }
    ) {
        reduce_overlay_key(state, key, fx);
        return;
    }

    // 1. Editing mode: text goes to the focused field; only a small set
    //    of control keys leaves edit mode.
    if state.edit.is_some() {
        reduce_edit_key(state, key, fx);
        return;
    }

    // 2. Overlays own input while open.
    if !matches!(state.overlay, Overlay::None) {
        reduce_overlay_key(state, key, fx);
        return;
    }

    // 3. Esc with no overlay = "detail back → Home" (contract §5); it
    //    never cancels a running job.
    if key.code == KeyCode::Esc {
        if matches!(state.route, Route::Discover { .. }) && state.focus == Focus::Detail {
            state.focus = Focus::Content;
            return;
        }
        match state.route.clone() {
            Route::Algorithm(_) | Route::Heuristic(_) | Route::Discover { .. } | Route::Status => {
                navigate(state, Route::Home, fx);
            }
            Route::Home => {}
        }
        return;
    }

    // 4. Route-level chord resolution through the registry. Crossterm
    //    reports Shift+Tab as BackTab; normalize it to the Tab+SHIFT
    //    chord the registry binds.
    let ctx = state.action_ctx();
    let (code, modifiers) = if key.code == KeyCode::BackTab {
        (KeyCode::Tab, KeyModifiers::SHIFT)
    } else {
        (key.code, key.modifiers)
    };
    if let Some(id) = action::resolve_chord(&ctx, code, modifiers) {
        fire_action(state, id, fx);
        return;
    }

    // 5. Primitive navigation not owned by the registry: j/k and arrows
    //    move selection/scroll inside the active surface.
    reduce_nav_key(state, key, fx);
}

/// Text-editing key path. Enter/Esc/Tab semantics depend on the edit
/// target; everything else edits the buffer.
fn reduce_edit_key(state: &mut State, key: KeyEvent, fx: &mut Vec<Effect>) {
    let target = state.edit.clone().unwrap_or(EditTarget::SurfaceQuery);
    match (key.code, key.modifiers) {
        (KeyCode::Esc, _) => {
            match target {
                // Palette/Help queries: Esc closes the whole overlay —
                // the query is part of the overlay, not a separate mode.
                EditTarget::PaletteQuery | EditTarget::HelpQuery => {
                    close_overlay(state, fx);
                }
                // Form fields: Esc leaves edit mode first; a second Esc
                // reaches the form close path (discard confirm).
                _ => state.edit = None,
            }
        }
        (KeyCode::Enter, _) => {
            match target {
                EditTarget::PaletteQuery | EditTarget::HelpQuery => {
                    // Enter activates the highlighted overlay row.
                    activate_overlay_sel(state, fx);
                }
                _ => {
                    state.edit = None;
                    // Lookup submits on Enter; join-wizard path fields
                    // and surface queries just commit the text.
                    if matches!(state.overlay, Overlay::Form(FormKind::Lookup)) {
                        submit_lookup(state, fx);
                    } else if matches!(state.overlay, Overlay::Form(FormKind::GetProblem)) {
                        submit_get_problem(state, fx);
                    }
                }
            }
        }
        (KeyCode::Backspace, _) => {
            if let Some(buf) = state.edit_buf_mut() {
                // Remove the last char; String::pop handles UTF-8 safely
                // for scalar values, grapheme clusters are a render-time
                // concern per the contract.
                buf.pop();
            }
        }
        (KeyCode::Char(c), m) if m.is_empty() || m == KeyModifiers::SHIFT => {
            if let Some(buf) = state.edit_buf_mut() {
                buf.push(c);
            }
        }
        // Delete-forward, Ctrl+key chords and everything else: no-op.
        _ => {}
    }
}

/// Key routing while an overlay is open. Palette/Help queries edit
/// text; pickers/lists navigate; Confirm has its own buttons.
fn reduce_overlay_key(state: &mut State, key: KeyEvent, fx: &mut Vec<Effect>) {
    match state.overlay.clone() {
        Overlay::Palette { .. } | Overlay::Help { .. } => {
            // These overlays are always in edit mode for their query.
            state.edit = Some(match state.overlay {
                Overlay::Palette { .. } => EditTarget::PaletteQuery,
                _ => EditTarget::HelpQuery,
            });
            match key.code {
                KeyCode::Esc => close_overlay(state, fx),
                KeyCode::Up => move_overlay_sel(state, -1),
                KeyCode::Down => move_overlay_sel(state, 1),
                KeyCode::PageUp => move_overlay_sel(state, -10),
                KeyCode::PageDown => move_overlay_sel(state, 10),
                KeyCode::Home => state.overlay_sel = 0,
                KeyCode::End => state.overlay_sel = usize::MAX,
                KeyCode::Enter => activate_overlay_sel(state, fx),
                KeyCode::Backspace => {
                    if let Some(buf) = state.edit_buf_mut() {
                        buf.pop();
                    }
                    state.overlay_sel = 0;
                }
                KeyCode::Char(c)
                    if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
                {
                    if let Some(buf) = state.edit_buf_mut() {
                        buf.push(c);
                    }
                    state.overlay_sel = 0;
                }
                _ => {}
            }
        }
        Overlay::Confirm(kind) => match key.code {
            KeyCode::Esc | KeyCode::Char('n' | 'N') => close_overlay(state, fx),
            KeyCode::Enter => confirm_overlay(state, &kind, fx),
            KeyCode::Tab => state.overlay_sel = 1 - state.overlay_sel.min(1),
            KeyCode::Left | KeyCode::Up => state.overlay_sel = 0,
            KeyCode::Right | KeyCode::Down => state.overlay_sel = 1,
            // `l` cycles the submit language while the heuristic submit
            // confirm is open (legacy picker parity).
            KeyCode::Char('l' | 'L') if matches!(kind, ConfirmKind::SubmitHeuristic { .. }) => {
                state.heur_lang = (state.heur_lang + 1) % HEUR_LANGUAGES.len();
            }
            _ => {}
        },
        Overlay::Form(FormKind::Join) => reduce_join_key(state, key, fx),
        Overlay::Form(kind @ (FormKind::Toolset | FormKind::Seed | FormKind::Experiment)) => {
            let _ = kind;
            reduce_heur_form_key(state, key, fx);
        }
        Overlay::Form(FormKind::Lookup | FormKind::GetProblem) => {
            // The value field owns input via EditTarget::FormField; the
            // overlay arm only handles dismiss while not editing.
            if state.edit.is_none() && key.code == KeyCode::Esc {
                close_overlay_maybe_confirm(state, fx);
            }
        }
        Overlay::Auth => match key.code {
            // The overlay owns Enter directly: overlay input never
            // reaches chord resolution, so the action fires here.
            KeyCode::Enter => {
                fire_action(state, action::AUTH_BROWSER, fx);
            }
            KeyCode::Esc => close_overlay_maybe_confirm(state, fx),
            _ => {}
        },
        Overlay::Picker(_) | Overlay::Detail(_) => {
            // Picker/detail navigation is shared; forms beyond Join and
            // Lookup are filled in per surface (T04/T05).
            match key.code {
                KeyCode::Esc => close_overlay_maybe_confirm(state, fx),
                KeyCode::Up => move_overlay_sel(state, -1),
                KeyCode::Down => move_overlay_sel(state, 1),
                KeyCode::PageUp => move_overlay_sel(state, -10),
                KeyCode::PageDown => move_overlay_sel(state, 10),
                KeyCode::Home => state.overlay_sel = 0,
                KeyCode::End => state.overlay_sel = usize::MAX,
                KeyCode::Enter => activate_overlay_sel(state, fx),
                _ => {}
            }
        }
        Overlay::None => {}
    }
}

/// Join-wizard key handling. Enter advances steps (Review opens the
/// confirm overlay); Left/Right cycle the radio group of the active
/// step; `e` on the Workspace step edits the path field.
fn reduce_join_key(state: &mut State, key: KeyEvent, fx: &mut Vec<Effect>) {
    match key.code {
        KeyCode::Esc => close_overlay_maybe_confirm(state, fx),
        // Ctrl+Enter jumps straight to the confirm step — with the
        // practice/create defaults this is the short path (VR03).
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::CONTROL) => {
            join_confirm_now(state, fx);
        }
        KeyCode::Enter => join_step_enter(state, fx),
        KeyCode::Left | KeyCode::Up => join_cycle(state, -1),
        KeyCode::Right | KeyCode::Down => join_cycle(state, 1),
        KeyCode::Char('e')
            if key.modifiers.is_empty()
                && state.join.step == JoinStep::Workspace
                && state.join.workspace != WorkspaceMode::Create =>
        {
            state.edit = Some(EditTarget::FormField("path".to_owned()));
        }
        _ => {}
    }
}

/// Enter inside the join wizard: advance to the next applicable step;
/// on Review, gate through the confirm overlay.
fn join_step_enter(state: &mut State, fx: &mut Vec<Effect>) {
    let steps = join_steps(state);
    let pos = steps
        .iter()
        .position(|s| *s == state.join.step)
        .unwrap_or(0);
    if let Some(next) = steps.get(pos + 1) {
        state.join.step = *next;
        return;
    }
    // Review reached its end — validate, then confirm.
    if let Err(reason) = join_draft_ready(state) {
        state.notice = Some(reason);
        return;
    }
    state.pre_overlay_focus = state.focus;
    state.focus = Focus::Overlay;
    state.overlay = Overlay::Confirm(ConfirmKind::Join);
    state.overlay_sel = 0;
    state.pending_confirm = Some(action::JOIN_SUBMIT);
    let _ = fx;
}

/// Ctrl+Enter on the wizard: validate the draft, then open the confirm
/// overlay regardless of which step is active.
fn join_confirm_now(state: &mut State, fx: &mut Vec<Effect>) {
    if let Err(reason) = join_draft_ready(state) {
        state.notice = Some(reason);
        return;
    }
    state.pre_overlay_focus = state.focus;
    state.focus = Focus::Overlay;
    state.overlay = Overlay::Confirm(ConfirmKind::Join);
    state.overlay_sel = 0;
    state.pending_confirm = Some(action::JOIN_SUBMIT);
    let _ = fx;
}

/// Steps that apply to the current wizard state — Division appears only
/// when `contest.show` offered divisible rules.
fn join_steps(state: &State) -> Vec<JoinStep> {
    let mut steps = vec![
        JoinStep::Title,
        JoinStep::Participation,
        JoinStep::Workspace,
        JoinStep::Review,
    ];
    if join_division_options(state).len() > 1 {
        steps.insert(2, JoinStep::Division);
    }
    steps
}

/// Division options for the wizard: `None` (auto) plus each offered
/// division, deduplicated — ported from the legacy join flow.
fn join_division_options(state: &State) -> Vec<Option<String>> {
    let mut options = vec![None];
    if let Some(detail) = state.contest_details.get(&state.join.slug) {
        for label in detail["rules"]["divisions"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let Some(label) = label.as_str() else {
                continue;
            };
            let lower = label.to_lowercase();
            let canonical = if lower.contains("with ai") || lower.contains("with_ai") {
                "with_ai"
            } else if lower.contains("human") {
                "human_only"
            } else {
                continue;
            };
            let wrapped = Some(canonical.to_owned());
            if !options.contains(&wrapped) {
                options.push(wrapped);
            }
        }
    }
    options
}

/// Left/Right on a radio step cycles its options.
fn join_cycle(state: &mut State, dir: isize) {
    match state.join.step {
        JoinStep::Participation => {
            let cur = JOIN_PARTICIPATIONS
                .iter()
                .position(|p| *p == state.join.participation)
                .unwrap_or(0) as isize;
            let len = JOIN_PARTICIPATIONS.len() as isize;
            let next = ((cur + dir).rem_euclid(len)) as usize;
            state.join.participation = JOIN_PARTICIPATIONS[next];
        }
        JoinStep::Division => {
            let options = join_division_options(state);
            if options.len() > 1 {
                let cur = options
                    .iter()
                    .position(|d| *d == state.join.division)
                    .unwrap_or(0) as isize;
                let len = options.len() as isize;
                let next = ((cur + dir).rem_euclid(len)) as usize;
                state.join.division.clone_from(&options[next]);
            }
        }
        JoinStep::Workspace => {
            let modes = [
                WorkspaceMode::Create,
                WorkspaceMode::Adopt,
                WorkspaceMode::Path,
            ];
            let cur = modes
                .iter()
                .position(|m| *m == state.join.workspace)
                .unwrap_or(0) as isize;
            let len = modes.len() as isize;
            let next = ((cur + dir).rem_euclid(len)) as usize;
            state.join.workspace = modes[next];
        }
        JoinStep::Title | JoinStep::Review => {}
    }
}

/// Validates the wizard before Review → confirm (ported from the legacy
/// `join_draft_ready`).
fn join_draft_ready(state: &State) -> Result<(), String> {
    if state.join.workspace != WorkspaceMode::Create {
        let path = state
            .form_drafts
            .get(&FormKind::Join)
            .and_then(|d| d.get("path"))
            .map_or("", String::as_str)
            .trim();
        if path.is_empty() {
            return Err("adopt/path mode needs a directory path — press e to enter it".to_owned());
        }
    }
    Ok(())
}

/// Lookup form submit: normalize slug-or-URL via the CLI parser, then
/// hand off to the join wizard on Discover.
fn submit_lookup(state: &mut State, fx: &mut Vec<Effect>) {
    let input = state
        .form_drafts
        .get(&FormKind::Lookup)
        .and_then(|d| d.get("value"))
        .cloned()
        .unwrap_or_default();
    let trimmed = input.trim();
    if trimmed.is_empty() {
        state.notice = Some("enter a contest slug or URL".to_owned());
        state.edit = Some(EditTarget::FormField("value".to_owned()));
        return;
    }
    let slug = match crate::cli::contest_slug_arg(trimmed) {
        Ok(slug) if !slug.contains('/') => slug,
        Ok(_) => {
            state.notice = Some(format!("invalid contest slug `{trimmed}`"));
            state.edit = Some(EditTarget::FormField("value".to_owned()));
            return;
        }
        Err(err) => {
            state.notice = Some(err.to_string());
            state.edit = Some(EditTarget::FormField("value".to_owned()));
            return;
        }
    };
    close_overlay(state, fx);
    navigate(
        state,
        Route::Discover {
            query: slug.clone(),
            selection: 0,
            detail_scroll: 0,
        },
        fx,
    );
    open_join_wizard(state, &slug, fx);
}

/// Get-problem submit: a contest-qualified problem reference
/// (`abc486 c`, `abc486_c`, or a task URL) prepares a practice session
/// scoped to that problem — no join wizard. The requested task is
/// stashed in `pending_problem` so the post-join `problem.list`
/// response lands on it instead of the first task.
fn submit_get_problem(state: &mut State, fx: &mut Vec<Effect>) {
    let input = state
        .form_drafts
        .get(&FormKind::GetProblem)
        .and_then(|d| d.get("value"))
        .cloned()
        .unwrap_or_default();
    let trimmed = input.trim();
    if trimmed.is_empty() {
        state.notice = Some("enter a problem like `abc486 c` or a task URL".to_owned());
        state.edit = Some(EditTarget::FormField("value".to_owned()));
        return;
    }
    let reference = match crate::problem_target::parse_problem_args(&[trimmed.to_owned()]) {
        Ok(reference) => reference,
        Err(err) => {
            state.notice = Some(err);
            state.edit = Some(EditTarget::FormField("value".to_owned()));
            return;
        }
    };
    let crate::problem_target::ProblemReference::Qualified { contest, task, .. } = reference else {
        state.notice = Some(
            "bare labels need an open session — enter `contest problem`, `contest_problem`, or a task URL"
                .to_owned(),
        );
        state.edit = Some(EditTarget::FormField("value".to_owned()));
        return;
    };
    state.pending_problem = Some(task);
    let params = serde_json::to_value(proto::ContestJoinParams {
        slug: contest,
        id: None,
        kind: None,
        participation: Some(Participation::Practice),
        division: None,
        workspace: None,
        account: None,
    })
    .unwrap_or(Value::Null);
    close_overlay(state, fx);
    start_job(state, JobKind::Join, "contest.join", params, fx);
}

/// Opens the join wizard for `slug` and fetches `contest.show` for the
/// division/rules data the wizard and detail pane need.
fn open_join_wizard(state: &mut State, slug: &str, fx: &mut Vec<Effect>) {
    state.join = JoinWizard::new(slug.to_owned());
    state.form_drafts.remove(&FormKind::Join);
    state.pre_overlay_focus = state.focus;
    state.focus = Focus::Overlay;
    state.overlay = Overlay::Form(FormKind::Join);
    state.overlay_sel = 0;
    state.edit = None;
    issue_fetch(state, "contest.show", json!({ "slug": slug }), fx);
}

fn move_overlay_sel(state: &mut State, delta: isize) {
    if matches!(state.overlay, Overlay::Detail(_)) {
        state.overlay_sel = state.overlay_sel.saturating_add_signed(delta);
        return;
    }
    let len = overlay_item_count(state);
    if len == 0 {
        return;
    }
    let sel = state.overlay_sel.min(len - 1);
    state.overlay_sel = ((sel as isize + delta).rem_euclid(len as isize)) as usize;
}

/// Number of selectable rows in the current overlay; `usize::MAX` sel
/// is clamped by callers after they know the rendered count.
fn overlay_item_count(state: &State) -> usize {
    match &state.overlay {
        Overlay::Palette { .. } => {
            action::search_palette(&state.action_ctx(), palette_query(state))
                .len()
                .max(1)
        }
        Overlay::Help { query } => action::search_help(&state.action_ctx(), query).len().max(1),
        Overlay::Picker(PickerKind::Sessions) => cached_value(state, "home", "session.list")
            .map_or(0, |v| view::session_entries(&v).len())
            .max(1),
        Overlay::Picker(PickerKind::Sidebar) if matches!(state.route, Route::Heuristic(_)) => {
            heur_sidebar_entries(state).len().max(1)
        }
        Overlay::Picker(PickerKind::Sidebar) => algorithm_problems(state).len().max(1),
        Overlay::Picker(PickerKind::Copy) => 3,
        _ => 1,
    }
}

fn palette_query(state: &State) -> &str {
    match &state.overlay {
        Overlay::Palette { query } | Overlay::Help { query } => query,
        _ => "",
    }
}

fn close_overlay(state: &mut State, fx: &mut Vec<Effect>) {
    let had_draft = state
        .form_drafts
        .values()
        .any(|drafts| drafts.values().any(|v| !v.is_empty()));
    let was_form = matches!(state.overlay, Overlay::Form(_));
    // Cancelling a submit/promote confirm abandons the stashed params —
    // the next keypress must re-preview/re-confirm, never send stale
    // params.
    match &state.overlay {
        Overlay::Confirm(ConfirmKind::SubmitAlgorithm { .. }) => {
            state.submit_params = None;
        }
        Overlay::Confirm(ConfirmKind::SubmitHeuristic { .. }) => {
            state.heur_send_params = None;
            state.heur_submit = None;
        }
        Overlay::Confirm(ConfirmKind::Promote { .. }) => {
            state.promote_params = None;
        }
        _ => {}
    }
    state.overlay = Overlay::None;
    state.edit = None;
    state.overlay_sel = 0;
    state.focus = state.pre_overlay_focus;
    state.pending_confirm = None;
    if was_form && had_draft {
        // Drafts persist for re-open; the discard decision happens on
        // form submit/cancel, not on Esc.
    }
    let _ = fx;
}

/// Esc inside a form with unsaved drafts asks before discarding.
fn close_overlay_maybe_confirm(state: &mut State, fx: &mut Vec<Effect>) {
    if let Overlay::Form(kind) = state.overlay {
        let has_draft = state
            .form_drafts
            .get(&kind)
            .is_some_and(|drafts| drafts.values().any(|v| !v.is_empty()));
        if has_draft {
            state.overlay = Overlay::Confirm(ConfirmKind::DiscardDraft);
            state.overlay_sel = 0;
            state.pending_confirm = None;
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            return;
        }
    }
    close_overlay(state, fx);
}

fn confirm_overlay(state: &mut State, kind: &ConfirmKind, fx: &mut Vec<Effect>) {
    // overlay_sel: 0 = Cancel (safe default), 1 = Confirm.
    if state.overlay_sel == 0 {
        close_overlay(state, fx);
        return;
    }
    state.overlay = Overlay::None;
    state.edit = None;
    state.overlay_sel = 0;
    state.focus = state.pre_overlay_focus;
    let pending = state.pending_confirm.take();
    match kind {
        ConfirmKind::DiscardDraft => {
            state.form_drafts.clear();
        }
        _ => {
            // Re-dispatch the gated action directly — the gate already
            // ran; firing through `fire_action` would re-open the
            // confirm overlay forever.
            if let Some(id) = pending {
                dispatch_action(state, id, fx);
            }
        }
    }
}

#[allow(clippy::too_many_lines)]
fn activate_overlay_sel(state: &mut State, fx: &mut Vec<Effect>) {
    match state.overlay.clone() {
        Overlay::Palette { query } => {
            let ctx = state.action_ctx();
            let results = action::search_palette(&ctx, &query);
            if let Some(spec) = results
                .get(state.overlay_sel.min(results.len().saturating_sub(1)))
                .copied()
            {
                let id = spec.id;
                close_overlay(state, fx);
                fire_action(state, id, fx);
            }
        }
        Overlay::Confirm(kind) => confirm_overlay(state, &kind, fx),
        Overlay::Picker(PickerKind::Sessions) => {
            // Enter resumes the highlighted session — same path as the
            // Home recent rows.
            let sel = state.overlay_sel;
            close_overlay(state, fx);
            resume_session(state, sel, fx);
        }
        Overlay::Picker(PickerKind::Sidebar) => {
            let sel = state.overlay_sel;
            close_overlay(state, fx);
            if matches!(state.route, Route::Heuristic(_)) {
                heur_select_sidebar(state, sel, fx);
            } else {
                let task = algorithm_problems(state)
                    .get(sel)
                    .map(|entry| entry.task.clone());
                if let Some(task) = task {
                    select_problem(state, &task, fx);
                }
            }
        }
        Overlay::Picker(PickerKind::Copy) => {
            // Copy payload chooser: statement / samples / link.
            const KINDS: [&str; 3] = ["statement", "samples", "link"];
            let kind = KINDS
                .get(state.overlay_sel.min(KINDS.len() - 1))
                .copied()
                .unwrap_or("statement");
            close_overlay(state, fx);
            alg_fetch(
                state,
                "problem.copy",
                &json!({ "kind": kind, "lang": null }),
                fx,
            );
        }
        Overlay::Help { .. } => close_overlay(state, fx),
        Overlay::Form(_) | Overlay::Detail(_) | Overlay::Auth | Overlay::None => {}
    }
}

/// Primitive list/scroll navigation when no registry chord matched.
/// j/k and arrows move the active surface's selection and scroll;
/// Enter activates the surface's primary action.
fn reduce_nav_key(state: &mut State, key: KeyEvent, fx: &mut Vec<Effect>) {
    if key.code == KeyCode::Enter {
        reduce_enter(state, fx);
        return;
    }
    // Space on the Seeds tab toggles the highlighted seed set into the
    // next experiment define (multi-select contract).
    if key.code == KeyCode::Char(' ')
        && key.modifiers.is_empty()
        && matches!(state.route, Route::Heuristic(_))
    {
        if let Route::Heuristic(route) = &state.route {
            if route.section == HeurSection::Seeds {
                if let Some(id) = heur_seed_set_at(state, route.surface.selection) {
                    heur_toggle_seed_set(state, &id);
                }
                return;
            }
        }
    }
    let nav = match key.code {
        KeyCode::Up => Some(-1),
        KeyCode::Down => Some(1),
        _ => None,
    };
    if let Some(dir) = nav {
        if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT {
            let prev = discover_selection(state);
            nudge_selection(state, dir);
            maybe_fetch_contest_show(state, prev, fx);
            return;
        }
    }
    match key.code {
        KeyCode::Char('k') if key.modifiers.is_empty() => {
            let prev = discover_selection(state);
            nudge_selection(state, -1);
            maybe_fetch_contest_show(state, prev, fx);
        }
        KeyCode::Char('j') if key.modifiers.is_empty() => {
            let prev = discover_selection(state);
            nudge_selection(state, 1);
            maybe_fetch_contest_show(state, prev, fx);
        }
        KeyCode::PageUp => page_surface(state, false),
        KeyCode::PageDown => page_surface(state, true),
        KeyCode::Home => {
            if let Some(surface) = surface_mut(state) {
                surface.selection = 0;
                surface.scroll = 0;
            }
        }
        KeyCode::End => {
            if let Some(surface) = surface_mut(state) {
                surface.selection = usize::MAX;
            }
        }
        _ => {}
    }
}

fn reduce_enter(state: &mut State, fx: &mut Vec<Effect>) {
    // Home Enter activates a selected row; Discover Enter opens its detail.
    if matches!(state.route, Route::Home) {
        home_enter(state, fx);
        return;
    }
    if matches!(state.route, Route::Discover { .. }) && state.focus != Focus::Detail {
        state.focus = Focus::Detail;
        return;
    }
    // Enter on the Algorithm sidebar activates the highlighted problem.
    if matches!(state.route, Route::Algorithm(_)) && state.focus == Focus::Sidebar {
        let sel = alg_route(state).map_or(0, |r| r.problem_sel);
        let entries = algorithm_problems(state);
        if let Some(entry) = entries.get(sel) {
            let task = entry.task.clone();
            select_problem(state, &task, fx);
        }
        return;
    }
    if let Some(route) = alg_route(state)
        && route.section == AlgSection::Test
        && state.focus == Focus::Content
        && let Some(report) = alg_test_report(state)
        && let Some(cases) = report["cases"].as_array().filter(|cases| !cases.is_empty())
    {
        let index = route.surface.selection.min(cases.len() - 1);
        state.pre_overlay_focus = state.focus;
        state.focus = Focus::Overlay;
        state.overlay_sel = 0;
        state.overlay = Overlay::Detail(DetailKind::TestCase { index });
        return;
    }
    // Heuristic sidebar Enter selects the highlighted toolset or experiment.
    if matches!(state.route, Route::Heuristic(_)) && state.focus == Focus::Sidebar {
        let sel = heur_route(state).map_or(0, |r| r.sidebar_sel);
        heur_select_sidebar(state, sel, fx);
        return;
    }
    if let Route::Heuristic(route) = &state.route
        && matches!(
            route.section,
            HeurSection::Evaluation | HeurSection::Compare
        )
        && state.focus == Focus::Content
    {
        if let Some(candidate) = heur_candidate_at(state, route.surface.selection) {
            if let Route::Heuristic(route) = &mut state.route {
                route.candidate = Some(candidate.clone());
            }
            state.notice = Some(format!("candidate {candidate} selected"));
        }
        return;
    }
    // Enter on the analysis digest drills into the Source detail view
    // (#532): the digest is a read surface; its detail lives one `[`/`]`
    // step away and Enter takes the shortest path to it.
    if let Route::Algorithm(route) = &mut state.route
        && route.section == AlgSection::Analysis
        && route.analysis == AnalysisSub::Overview
    {
        alg_switch_sub(route, AnalysisSub::Source);
        return;
    }
    if let Some(id) = primary_action(state) {
        fire_action(state, id, fx);
    }
}

/// Home surface rows in display order: the two entry actions, then one
/// row per recent session, then the status entry. Enter activates the
/// selected row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HomeItem {
    GetProblem,
    Find,
    OpenUrl,
    Session(usize),
    /// Work-unit row index into the `work_unit.list` cache (#504).
    Unit(usize),
    Status,
    Help,
}

/// `true` when a daemon-connect failure means "no `.ac` project root"
/// rather than a transient outage — the wording comes from
/// [`ac_services::paths::ProjectPaths::resolve_current`].
fn project_root_missing(reason: &str) -> bool {
    reason.contains("no ac project root") || reason.contains("is not an ac project root")
}

/// Ordered Home rows; session rows index into `session.list` order and
/// unit rows into `work_unit.list` order (#504).
#[must_use]
pub fn home_items(state: &State) -> Vec<HomeItem> {
    let sessions =
        cached_value(state, "home", "session.list").map_or(0, |v| view::session_entries(&v).len());
    let units =
        cached_value(state, "home", "work_unit.list").map_or(0, |v| view::unit_entries(&v).len());
    let mut items = vec![HomeItem::GetProblem, HomeItem::Find, HomeItem::OpenUrl];
    items.extend((0..sessions).map(HomeItem::Session));
    items.extend((0..units).map(HomeItem::Unit));
    items.push(HomeItem::Status);
    items.push(HomeItem::Help);
    items
}

/// Enter on Home: activate the selected row. Session rows resume via
/// `session.resolve` + `problem.list`; action rows fire their action.
fn home_enter(state: &mut State, fx: &mut Vec<Effect>) {
    let items = home_items(state);
    if items.is_empty() {
        return;
    }
    let sel = state.home_sel.min(items.len() - 1);
    match items[sel] {
        HomeItem::GetProblem => fire_action(state, action::HOME_GET_PROBLEM, fx),
        HomeItem::Find => fire_action(state, action::HOME_FIND, fx),
        HomeItem::OpenUrl => fire_action(state, action::HOME_OPEN_URL, fx),
        HomeItem::Status => fire_action(state, action::NAV_STATUS, fx),
        HomeItem::Help => fire_action(state, action::UI_HELP, fx),
        HomeItem::Session(index) => resume_session(state, index, fx),
        HomeItem::Unit(index) => resume_unit(state, index, fx),
    }
}

/// Resumes the `index`-th session from the `session.list` cache:
/// algorithm sessions land on the Algorithm route and chain
/// `session.resolve` → `problem.list` → first problem; heuristic
/// sessions land on the Heuristic overview (T05 fills the workspace).
fn resume_session(state: &mut State, index: usize, fx: &mut Vec<Effect>) {
    let Some(list) = cached_value(state, "home", "session.list") else {
        return;
    };
    let entries = view::session_entries(&list);
    let Some(row) = entries.get(index) else {
        return;
    };
    let (Some(id), kind) = (row.id.clone(), row.kind.clone()) else {
        return;
    };
    open_session(state, SessionId::new(id), kind == "Heuristic", fx);
}

fn open_session(state: &mut State, session: SessionId, heuristic: bool, fx: &mut Vec<Effect>) {
    if heuristic {
        navigate(
            state,
            Route::Heuristic(Box::new(HeuristicRoute {
                session: session.clone(),
                toolset: None,
                experiment: None,
                candidate: None,
                section: HeurSection::Overview,
                sidebar_sel: 0,
                surface: SurfaceState::default(),
                surfaces: BTreeMap::new(),
            })),
            fx,
        );
    } else {
        navigate(
            state,
            Route::Algorithm(Box::new(AlgorithmRoute {
                owner: AlgorithmOwner::Session(session.clone()),
                problem: String::new(),
                section: AlgSection::Target,
                analysis: AnalysisSub::Overview,
                problem_sel: 0,
                surface: SurfaceState::default(),
                surfaces: BTreeMap::new(),
            })),
            fx,
        );
    }
    // Resolve the session target; the response handler chains
    // problem.list for algorithm sessions.
    let params = serde_json::to_value(TargetRequest {
        session: Some(session),
        cwd: None,
        editing_file: None,
    })
    .unwrap_or(Value::Null);
    issue_fetch(state, "session.resolve", params, fx);
}

/// Opens the `index`-th work unit from the `work_unit.list` cache on
/// the Algorithm route (#504). The unit target JSON *is* the
/// `OperationTarget::Unit` wire shape, so it is cached under the unit
/// id and reused verbatim by every problem-scoped call — no session
/// is fabricated.
fn resume_unit(state: &mut State, index: usize, fx: &mut Vec<Effect>) {
    let Some(list) = cached_value(state, "home", "work_unit.list") else {
        return;
    };
    let units = view::unit_entries(&list);
    let Some(unit_id) = units.get(index).map(|unit| unit.unit_id.clone()) else {
        return;
    };
    if unit_id.is_empty() {
        return;
    }
    // The raw `ResolvedUnitTarget` document, kept for `state.targets`.
    let target = list["units"]
        .as_array()
        .and_then(|units| {
            units
                .iter()
                .find(|unit| unit["binding"]["unit_id"].as_str() == Some(unit_id.as_str()))
        })
        .cloned();
    let Some(target) = target else {
        return;
    };
    state.targets.insert(unit_id.clone(), target.clone());
    navigate(
        state,
        Route::Algorithm(Box::new(AlgorithmRoute {
            owner: AlgorithmOwner::Unit { unit_id },
            problem: String::new(),
            section: AlgSection::Target,
            analysis: AnalysisSub::Overview,
            problem_sel: 0,
            surface: SurfaceState::default(),
            surfaces: BTreeMap::new(),
        })),
        fx,
    );
    // Units skip `session.resolve`: the listing already carries the
    // resolved target, so `problem.list` goes out immediately and its
    // single entry lands as the selected problem.
    issue_fetch(state, "problem.list", json!({ "target": target }), fx);
}

/// Boot-time cwd/file context for bare `ac` (problem-first §2): the
/// daemon-resolved session or work unit the TUI opens directly instead
/// of Home. Resolved client-side before the terminal is taken over;
/// `problem` is the workspace task/dir label the cwd pointed at, when
/// known.
#[derive(Clone, Debug)]
pub enum BootTarget {
    /// `session.resolve` document for the cwd.
    Session {
        /// Resolved session target.
        target: ResolvedTarget,
        /// Task label hint steering the post-`problem.list` landing.
        problem: Option<String>,
    },
    /// `work_unit.resolve` document for the cwd (sessionless units
    /// included — the binding is the identity, #498/#504).
    Unit {
        /// Resolved work-unit target.
        target: Box<ResolvedUnitTarget>,
        /// Task label hint steering the post-`problem.list` landing.
        problem: Option<String>,
    },
}

/// Opens the cwd-resolved [`BootTarget`] on TUI start (problem-first
/// §2): algorithm sessions land on the problem workspace, heuristic
/// sessions on the heuristic overview, units on the unit workspace —
/// the same routes the Home resume flows use. Fetch effects populate
/// the route; resolution failures upstream mean Home, never an error
/// screen.
pub(crate) fn open_boot_target(state: &mut State, boot: BootTarget, fx: &mut Vec<Effect>) {
    match boot {
        BootTarget::Session { target, problem } => {
            let session = target.session.clone();
            let heuristic = target.kind == CompetitionKind::Heuristic;
            if heuristic {
                navigate(
                    state,
                    Route::Heuristic(Box::new(HeuristicRoute {
                        session: session.clone(),
                        toolset: None,
                        experiment: None,
                        candidate: None,
                        section: HeurSection::Overview,
                        sidebar_sel: 0,
                        surface: SurfaceState::default(),
                        surfaces: BTreeMap::new(),
                    })),
                    fx,
                );
            } else {
                navigate(
                    state,
                    Route::Algorithm(Box::new(AlgorithmRoute {
                        owner: AlgorithmOwner::Session(session.clone()),
                        problem: String::new(),
                        section: AlgSection::Target,
                        analysis: AnalysisSub::Overview,
                        problem_sel: 0,
                        surface: SurfaceState::default(),
                        surfaces: BTreeMap::new(),
                    })),
                    fx,
                );
                // The resolve response caches the target and chains
                // problem.list, which lands on this hint (or the first
                // problem at a contest root).
                state.pending_problem = problem;
            }
            // Re-resolve by explicit session id: cheap, and it fills
            // `state.targets` exactly like the Home resume flow.
            let params = serde_json::to_value(TargetRequest {
                session: Some(session),
                cwd: None,
                editing_file: None,
            })
            .unwrap_or(Value::Null);
            issue_fetch(state, "session.resolve", params, fx);
        }
        BootTarget::Unit { target, problem } => {
            let unit_id = target.binding.unit_id.clone();
            let value = serde_json::to_value(target.as_ref()).unwrap_or(Value::Null);
            state.targets.insert(unit_id.clone(), value);
            state.pending_problem = problem;
            navigate(
                state,
                Route::Algorithm(Box::new(AlgorithmRoute {
                    owner: AlgorithmOwner::Unit { unit_id },
                    problem: String::new(),
                    section: AlgSection::Target,
                    analysis: AnalysisSub::Overview,
                    problem_sel: 0,
                    surface: SurfaceState::default(),
                    surfaces: BTreeMap::new(),
                })),
                fx,
            );
            // `enter_route` already issued `problem.list` from the
            // cached target above; nothing further to fetch.
        }
    }
}

/// Current Discover selection index (0 when not on Discover).
fn discover_selection(state: &State) -> Option<usize> {
    match &state.route {
        Route::Discover { selection, .. } => Some(*selection),
        _ => None,
    }
}

/// Fetches `contest.show` for the newly selected contest — once per
/// slug per session (`detail_requested` dedupes).
fn maybe_fetch_contest_show(state: &mut State, prev: Option<usize>, fx: &mut Vec<Effect>) {
    let Some(sel) = discover_selection(state) else {
        return;
    };
    if Some(sel) == prev {
        return;
    }
    let Some(slug) = selected_contest_slug(state) else {
        return;
    };
    if !state.detail_requested.insert(slug.clone()) {
        return;
    }
    issue_fetch(state, "contest.show", json!({ "slug": slug }), fx);
}

/// Slug of the currently selected Discover row, from the cached
/// `contest.list` filtered by the route query.
fn selected_contest_slug(state: &State) -> Option<String> {
    let Route::Discover {
        query, selection, ..
    } = &state.route
    else {
        return None;
    };
    let list = cached_value(state, "discover", "contest.list")?;
    view::contest_entries(&list, query)
        .get(*selection)
        .map(|row| row.slug.clone())
        .filter(|slug| !slug.is_empty())
}

/// Latest cached payload for `target:action`, if any load state holds
/// a value (Ready / Refreshing / Failed-with-last).
pub(crate) fn cached_value(state: &State, target: &str, action: &str) -> Option<Value> {
    state
        .cache
        .get(&format!("{target}:{action}"))
        .and_then(|entry| entry.state.value().cloned())
}

// -- Algorithm workspace helpers ---------------------------------------------

/// The active Algorithm route, if any.
fn alg_route(state: &State) -> Option<&AlgorithmRoute> {
    match &state.route {
        Route::Algorithm(route) => Some(route),
        _ => None,
    }
}

/// Cache/fetch key of the active Algorithm route — same shape as
/// [`Route::target_key`] without cloning the route.
pub(crate) fn alg_target_key(route: &AlgorithmRoute) -> String {
    format!("algorithm:{}:{}", route.owner.key(), route.problem)
}

/// Sidebar problem entries with official verdicts joined from the
/// cached `submit.list` (matched on task screen name or dir label).
pub(crate) fn algorithm_problems(state: &State) -> Vec<view::ProblemEntry> {
    let Some(route) = alg_route(state) else {
        return Vec::new();
    };
    let key = alg_target_key(route);
    let session_prefix = format!("algorithm:{}:", route.owner.key());
    // `problem.list` is session-scoped but cached under the current
    // problem's target key; fall back to any cached copy.
    let list = cached_value(state, &key, "problem.list").or_else(|| {
        state
            .cache
            .iter()
            .find(|(k, _)| k.ends_with(":problem.list") && k.starts_with(&session_prefix))
            .and_then(|(_, e)| e.state.value().cloned())
    });
    let verdicts = cached_value(state, &key, "submit.list")
        .or_else(|| {
            state
                .cache
                .iter()
                .find(|(k, _)| k.ends_with(":submit.list") && k.starts_with(&session_prefix))
                .and_then(|(_, e)| e.state.value().cloned())
        })
        .map(|v| view::submission_verdicts(&v))
        .unwrap_or_default();
    let mut entries = list.map_or_else(Vec::new, |v| view::problem_entries(&v));
    for entry in &mut entries {
        entry.official = entry
            .dir
            .as_ref()
            .and_then(|dir| verdicts.get(dir).copied())
            .or_else(|| verdicts.get(&entry.task).copied());
    }
    entries
}

/// Latest test report for the selected problem: the synchronous
/// `algorithm.test` payload, or the watcher/recorded run's inline
/// report carried by `algorithm.test.state` when the daemon inlined it
/// (#504). `None` while a run is still in flight or its report spilled
/// to pages.
pub(crate) fn alg_test_report(state: &State) -> Option<Value> {
    let route = alg_route(state)?;
    let key = alg_target_key(route);
    cached_value(state, &key, "algorithm.test").or_else(|| {
        cached_value(state, &key, "algorithm.test.state").and_then(|s| {
            let report = s["run"]["report"].clone();
            (!report.is_null()).then_some(report)
        })
    })
}

/// Problem reference accepted by every problem-scoped daemon method:
/// the workspace dir label when `problem.list` knows it, else the task
/// screen name (both resolve daemon-side).
fn alg_problem_ref(state: &State) -> Option<String> {
    let route = alg_route(state)?;
    if route.problem.is_empty() {
        return None;
    }
    let entries = algorithm_problems(state);
    entries
        .iter()
        .find(|e| e.task == route.problem)
        .and_then(|e| e.dir.clone().or_else(|| Some(e.task.clone())))
        .or_else(|| Some(route.problem.clone()))
}

/// `target` + `problem` params shared by problem-scoped calls, merged
/// with `extra`. `None` when no problem is selected or the session
/// target is unresolved.
fn alg_params(state: &State, extra: &Value) -> Option<Value> {
    let route = alg_route(state)?;
    let target = state.targets.get(route.owner.key())?;
    let problem = alg_problem_ref(state)?;
    let mut params = json!({ "target": target, "problem": problem });
    if let (Some(obj), Some(extra_obj)) = (params.as_object_mut(), extra.as_object()) {
        for (key, value) in extra_obj {
            obj.insert(key.clone(), value.clone());
        }
    }
    Some(params)
}

/// Issues a problem-scoped daemon call; notices when no problem is
/// selected instead of sending a malformed request.
fn alg_fetch(state: &mut State, method: &'static str, extra: &Value, fx: &mut Vec<Effect>) {
    match alg_params(state, extra) {
        Some(params) => issue_fetch(state, method, params, fx),
        None => fx.push(Effect::Notice {
            text: "select a problem first (Ctrl+B Problems)".to_owned(),
        }),
    }
}

/// Job-tracked variant of [`alg_fetch`].
fn alg_job(
    state: &mut State,
    kind: JobKind,
    method: &'static str,
    extra: &Value,
    fx: &mut Vec<Effect>,
) {
    if state.jobs.get(&kind).is_some_and(JobState::in_flight) {
        return;
    }
    match alg_params(state, extra) {
        Some(params) => start_job(state, kind, method, params, fx),
        None => fx.push(Effect::Notice {
            text: "select a problem first (Ctrl+B Problems)".to_owned(),
        }),
    }
}

/// Stable per-section id for the Algorithm route's surface states.
/// Every section (and every analysis sub-surface) owns an independent
/// selection/scroll/draft state so switching focus back restores
/// position instead of resetting it (#504).
fn alg_section_key(section: AlgSection, analysis: AnalysisSub) -> &'static str {
    match section {
        AlgSection::Target => "target",
        AlgSection::Analysis => match analysis {
            AnalysisSub::Overview => "analysis.overview",
            AnalysisSub::Source => "analysis.source",
            AnalysisSub::Spec => "analysis.spec",
            AnalysisSub::Max => "analysis.max",
            AnalysisSub::Io => "analysis.io",
        },
        AlgSection::Test => "test",
        AlgSection::Submit => "submit",
    }
}

/// Stores the active surface under its current section key and loads
/// (or defaults) the surface for `section` + `analysis`. Call only
/// after `route.section`/`route.analysis` already hold the NEW values
/// while `route.surface` still belongs to the OLD section — see
/// [`alg_switch_section`]/[`alg_switch_sub`].
fn alg_stash_surface(route: &mut AlgorithmRoute, old_key: &'static str) {
    route
        .surfaces
        .insert(old_key.to_owned(), std::mem::take(&mut route.surface));
}

fn alg_load_surface(route: &mut AlgorithmRoute) {
    let key = alg_section_key(route.section, route.analysis);
    route.surface = route.surfaces.remove(key).unwrap_or_default();
}

/// Moves section focus to `section`, swapping surface state. The
/// sections themselves are always visible — this only chooses which
/// one owns the content-pane selection/scroll/drafts. Returns `true`
/// when the section actually changed.
fn alg_switch_section(route: &mut AlgorithmRoute, section: AlgSection) -> bool {
    if route.section == section {
        return false;
    }
    let old_key = alg_section_key(route.section, route.analysis);
    alg_stash_surface(route, old_key);
    route.section = section;
    alg_load_surface(route);
    true
}

/// Switches the analysis sub-surface, swapping surface state.
/// Returns `true` when the sub-surface actually changed.
fn alg_switch_sub(route: &mut AlgorithmRoute, sub: AnalysisSub) -> bool {
    if route.analysis == sub {
        return false;
    }
    let old_key = alg_section_key(route.section, route.analysis);
    alg_stash_surface(route, old_key);
    route.analysis = sub;
    alg_load_surface(route);
    true
}

/// Read-only surface state of `section`: `route.surface` while it is
/// the focused section, else the stashed entry under its section key.
/// The workspace draws every section at once, so each section reads
/// its own selection/scroll/drafts through this (#504).
#[must_use]
pub(crate) fn alg_surface_for(route: &AlgorithmRoute, section: AlgSection) -> SurfaceState {
    if route.section == section {
        return route.surface.clone();
    }
    route
        .surfaces
        .get(alg_section_key(section, route.analysis))
        .cloned()
        .unwrap_or_default()
}

/// Stable per-section id for the Heuristic route's surface states —
/// same contract as [`alg_section_key`].
fn heur_section_key(section: HeurSection) -> &'static str {
    match section {
        HeurSection::Overview => "overview",
        HeurSection::Seeds => "seeds",
        HeurSection::Evaluation => "evaluation",
        HeurSection::Compare => "compare",
        HeurSection::Submissions => "submissions",
    }
}

/// Moves Heuristic section focus to `section`, swapping surface state.
/// Returns `true` when the section actually changed.
fn heur_switch_section(route: &mut HeuristicRoute, section: HeurSection) -> bool {
    if route.section == section {
        return false;
    }
    let old_key = heur_section_key(route.section);
    route
        .surfaces
        .insert(old_key.to_owned(), std::mem::take(&mut route.surface));
    route.section = section;
    let key = heur_section_key(route.section);
    route.surface = route.surfaces.remove(key).unwrap_or_default();
    true
}

/// [`alg_surface_for`] for the Heuristic route.
#[must_use]
pub(crate) fn heur_surface_for(route: &HeuristicRoute, section: HeurSection) -> SurfaceState {
    if route.section == section {
        return route.surface.clone();
    }
    route
        .surfaces
        .get(heur_section_key(section))
        .cloned()
        .unwrap_or_default()
}

/// Whether the active Algorithm target can reach an official
/// submission destination (#535): session targets always can; work
/// units can iff their binding carries an official attachment — a
/// sessionless official unit submits, a local-only unit never does.
/// Eligibility is attachment/identity, never session presence.
pub(crate) fn alg_submit_eligible(state: &State) -> bool {
    let Some(route) = alg_route(state) else {
        return false;
    };
    match &route.owner {
        AlgorithmOwner::Session(_) => true,
        AlgorithmOwner::Unit { unit_id } => state
            .targets
            .get(unit_id)
            .is_some_and(|target| !target["binding"]["official"].is_null()),
    }
}

/// `submit.list` params for the active target: session targets list by
/// resolved session; eligible work units list by `unit_id` so
/// sessionless official history stays visible (#535).
fn alg_submit_list_params(state: &State) -> Option<Value> {
    let route = alg_route(state)?;
    if !alg_submit_eligible(state) {
        return None;
    }
    match &route.owner {
        AlgorithmOwner::Session(_) => alg_params(state, &json!({}))
            .map(|params| json!({ "target": params["target"].clone() })),
        AlgorithmOwner::Unit { unit_id } => Some(json!({ "unit_id": unit_id })),
    }
}

/// Fetches every snapshot the Algorithm workspace renders for the
/// selected problem. All sections are visible at once (#504), so a
/// unit select — or a manual refresh — warms the whole surface:
/// statement/limits (`problem.get`), official verdicts + submission
/// history (`submit.list`), local test runs (`algorithm.test.state`,
/// which also carries watcher/recorded/manual run state) and the
/// analysis pipeline (`source.analyze.state` + persisted `spec.get`).
fn alg_section_enter(state: &mut State, fx: &mut Vec<Effect>) {
    let problem_selected = alg_route(state).is_some_and(|route| !route.problem.is_empty());
    if !problem_selected {
        return;
    }
    alg_fetch(state, "problem.get", &json!({ "lang": null }), fx);
    // `submit.list` is cheap (local store); it feeds both the sidebar
    // verdicts and the Submissions section. Units without an official
    // attachment have no submission surface (#504, #535).
    if let Some(params) = alg_submit_list_params(state) {
        issue_fetch(state, "submit.list", params, fx);
    }
    // #504: watcher/recorded runs never pass through `algorithm.test`;
    // their lifecycle surfaces via `algorithm.test.state` (queued/
    // running/finished + the inline report when small enough).
    alg_fetch(state, "algorithm.test.state", &json!({}), fx);
    // VR06: the automation-aware state view discovers daemon-queued
    // analysis runs; the Spec sub-surface still reads the persisted
    // spec directly.
    alg_fetch(state, "source.analyze.state", &json!({}), fx);
    alg_fetch(state, "spec.get", &json!({}), fx);
}

/// Selects `task` (a `problem.list` screen name) as the workspace
/// problem: resets per-section surface state, bumps the generation and
/// fetches every section snapshot (`alg_section_enter`).
fn select_problem(state: &mut State, task: &str, fx: &mut Vec<Effect>) {
    let mut changed = false;
    if let Route::Algorithm(route) = &mut state.route {
        if route.problem != task {
            route.problem.clear();
            route.problem.push_str(task);
            route.surface = SurfaceState::default();
            route.surfaces.clear();
            changed = true;
        }
    }
    // Per-problem pipelines never leak across a target switch.
    state.submit_params = None;
    state.submit_source = None;
    state.source_run = None;
    state.tracked_submission = None;
    if changed {
        state.bump_generation();
        // VR06 auto-prepare: a freshly selected problem gets its spec
        // ensured once — `spec.get` fails without a persisted spec and
        // the response handler chains one `spec.build`, after which the
        // daemon save watcher queues source analysis by itself.
        // `alg_section_enter` already issues that `spec.get`.
        alg_section_enter(state, fx);
    }
}

/// `session.get` → workspace root → solution path under the problem
/// dir. Shared by the editor flow and the submit-source resolution.
fn session_get_for(state: &mut State, session: &SessionId, fx: &mut Vec<Effect>) {
    issue_fetch(state, "session.get", json!({ "id": session.as_str() }), fx);
}

/// Path of the solution file inside a problem dir: `src/main.rs` when
/// present, else `main.rs`, else the conventional `src/main.rs` the
/// editor creates (#239 contract).
fn solution_source(problem_dir: &std::path::Path) -> PathBuf {
    [
        problem_dir.join("src").join("main.rs"),
        problem_dir.join("main.rs"),
    ]
    .into_iter()
    .find(|p| p.is_file())
    .unwrap_or_else(|| problem_dir.join("src").join("main.rs"))
}

/// Source-file candidates for a session problem `dir`. Single-package
/// workspaces (#522) keep one `src/<unit>.rs` per task at the
/// workspace root; per-problem workspaces keep `<dir>/src/main.rs` or
/// `<dir>/main.rs`. The recorded layout orders the probes so a
/// same-named stray file cannot shadow the real unit source.
fn session_source_candidates(workspace_root: &std::path::Path, dir: &str) -> Vec<PathBuf> {
    let problem_dir = workspace_root.join(dir);
    let per_problem = [
        problem_dir.join("src").join("main.rs"),
        problem_dir.join("main.rs"),
    ];
    let single_package = workspace_root.join("src").join(format!("{dir}.rs"));
    let single_first = crate::workspace::read_meta(workspace_root)
        .is_some_and(|meta| meta.layout == crate::workspace::WorkspaceLayout::SinglePackage);
    let mut candidates = Vec::with_capacity(3);
    if single_first {
        candidates.push(single_package);
        candidates.extend(per_problem);
    } else {
        candidates.extend(per_problem);
        candidates.push(single_package);
    }
    candidates
}

/// Source file for a session problem: first existing candidate, else
/// the layout-appropriate conventional path the editor creates.
fn session_solution_source(workspace_root: &std::path::Path, dir: &str) -> PathBuf {
    let candidates = session_source_candidates(workspace_root, dir);
    candidates
        .iter()
        .find(|p| p.is_file())
        .cloned()
        .unwrap_or_else(|| candidates[0].clone())
}

/// `io.generate` reader styles in picker order (mirrors the legacy
/// screen's `IO_STYLES`).
const IO_STYLES: [&str; 4] = ["token", "scanner", "line", "proconio"];

fn io_style_name(sel: usize) -> &'static str {
    IO_STYLES[sel.min(IO_STYLES.len() - 1)]
}

/// `u` on the Algorithm workspace: resolve the session's submit target
/// for the selected problem's source file, then preview. The chain is
/// `session.get` → source path → `session.resolve_submit` →
/// `submit.preview` → confirm overlay → `submit.send` → `submit.status`.
fn start_submit_preview(state: &mut State, fx: &mut Vec<Effect>) {
    let Some(route) = alg_route(state) else {
        return;
    };
    let task = route.problem.clone();
    if task.is_empty() {
        fx.push(Effect::Notice {
            text: "select a problem first".to_owned(),
        });
        return;
    }
    let owner = route.owner.clone();
    match owner {
        AlgorithmOwner::Session(session) => {
            let dir = algorithm_problems(state)
                .iter()
                .find(|e| e.task == task)
                .and_then(|e| e.dir.clone())
                .unwrap_or_else(|| task.clone());
            state.session_get_intent = Some(SessionGetIntent::SubmitSource { dir, task });
            state.submit_params = None;
            session_get_for(state, &session, fx);
        }
        AlgorithmOwner::Unit { unit_id } => {
            // #535: submit eligibility comes from the unit's official
            // attachment, not session presence. The resolved unit
            // target already carries binding + source; the daemon
            // re-derives the concrete source path itself.
            let Some(target) = state.targets.get(&unit_id).cloned() else {
                fx.push(Effect::Notice {
                    text: "work unit target is not resolved yet".to_owned(),
                });
                return;
            };
            if target["binding"]["official"].is_null() {
                fx.push(Effect::Notice {
                    text: "local work unit — no official problem to submit to".to_owned(),
                });
                return;
            }
            let decoded: Result<ac_session::resolve::ResolvedUnitTarget, _> =
                serde_json::from_value(target);
            let Ok(unit) = decoded else {
                fx.push(Effect::Notice {
                    text: "cannot decode the work unit target".to_owned(),
                });
                return;
            };
            let language = crate::cli::language_for_path(
                unit.binding
                    .source
                    .as_ref()
                    .map_or(std::path::Path::new(""), |s| s.path.as_path()),
            )
            .unwrap_or("rust")
            .to_owned();
            let params = serde_json::to_value(proto::SubmitParams {
                target: proto::SubmitTargetSelector::Unit(proto::UnitSubmitTarget {
                    target: Box::new(unit),
                    source: None,
                }),
                language,
                problem: Some(task),
                expected_sha256: None,
                expected_byte_length: None,
                intent: None,
                confirm_override: false,
            })
            .unwrap_or(Value::Null);
            state.submit_params = Some(params.clone());
            issue_fetch(state, "submit.preview", params, fx);
        }
    }
}

// -- Heuristic workspace helpers ---------------------------------------------

/// The active Heuristic route, if any.
pub(crate) fn heur_route(state: &State) -> Option<&HeuristicRoute> {
    match &state.route {
        Route::Heuristic(route) => Some(route),
        _ => None,
    }
}

/// Cache/fetch key root of the active Heuristic route.
pub(crate) fn heur_target_key(route: &HeuristicRoute) -> String {
    format!("heuristic:{}", route.session)
}

/// Scoped cache target for heuristic entity calls: empty scope is the
/// session-level key; `exp:{id}` / `toolset:{id}` keep per-entity
/// responses (eval/compare/submissions/seeds) from colliding.
fn heur_scoped_key(state: &State, scope: &str) -> Option<String> {
    let route = heur_route(state)?;
    Some(if scope.is_empty() {
        heur_target_key(route)
    } else {
        format!("{}:{scope}", heur_target_key(route))
    })
}

/// Issues a heuristic-scoped daemon call under `scope`.
fn heur_fetch(
    state: &mut State,
    scope: &str,
    method: &'static str,
    params: Value,
    fx: &mut Vec<Effect>,
) {
    if let Some(target) = heur_scoped_key(state, scope) {
        issue_fetch_as(state, target, method, params, fx);
    }
}

/// Job-tracked variant of [`heur_fetch`].
fn heur_job(
    state: &mut State,
    kind: JobKind,
    scope: &str,
    method: &'static str,
    params: Value,
    fx: &mut Vec<Effect>,
) {
    if state.jobs.get(&kind).is_some_and(JobState::in_flight) {
        return;
    }
    if let Some(target) = heur_scoped_key(state, scope) {
        start_job_as(state, kind, target, method, params, fx);
    }
}

/// Cached heuristic response for `scope`+`method`, if landed.
pub(crate) fn heur_cached(state: &State, scope: &str, method: &str) -> Option<Value> {
    let target = heur_scoped_key(state, scope)?;
    cached_value(state, &target, method)
}

/// The selected experiment id, when any.
pub(crate) fn heur_experiment(state: &State) -> Option<String> {
    heur_route(state)?.experiment.clone()
}

/// `exp:{id}` scope for eval-status reads — the holdout-aware run
/// target when a holdout eval is/was in flight.
pub(crate) fn heur_eval_scope(state: &State) -> Option<String> {
    state
        .eval_target
        .clone()
        .or_else(|| heur_experiment(state))
        .map(|id| format!("exp:{id}"))
}

/// `toolset:{id}` scope of the selected toolset.
pub(crate) fn heur_toolset_scope(state: &State) -> Option<String> {
    heur_route(state)?
        .toolset
        .clone()
        .map(|id| format!("toolset:{id}"))
}

/// Sidebar rows: toolsets then experiments of this session, in the
/// flattened order [`HeuristicRoute::sidebar_sel`] indexes.
#[derive(Clone, Debug)]
pub enum HeurSidebarEntry {
    /// A persisted toolset.
    Toolset(view::ToolsetRow),
    /// An experiment bound to this session.
    Experiment(view::ExperimentRow),
}

/// Toolset + experiment entries for the sidebar, filtered to the
/// session's contest when `session.get` has landed.
pub(crate) fn heur_sidebar_entries(state: &State) -> Vec<HeurSidebarEntry> {
    let Some(route) = heur_route(state) else {
        return Vec::new();
    };
    let target = heur_target_key(route);
    let contest = cached_value(state, &format!("{target}:session"), "session.get")
        .or_else(|| {
            cached_value(state, "home", "session.list").and_then(|list| {
                // session.list rows carry contest.slug; match by id.
                list["sessions"]
                    .as_array()?
                    .iter()
                    .find(|s| s["id"].as_str() == Some(route.session.as_str()))
                    .and_then(|s| s["contest"]["slug"].as_str().map(str::to_owned))
                    .map(|slug| json!({ "contest": { "slug": slug } }))
            })
        })
        .and_then(|v| v["contest"]["slug"].as_str().map(str::to_owned));
    let mut entries = Vec::new();
    if let Some(list) = cached_value(state, &target, "heuristic.toolsets.list") {
        for toolset in view::toolset_entries(&list) {
            if contest
                .as_ref()
                .is_some_and(|c| !toolset.contest.is_empty() && toolset.contest != *c)
            {
                continue;
            }
            entries.push(HeurSidebarEntry::Toolset(toolset));
        }
    }
    if let Some(list) = cached_value(state, &target, "heuristic.experiments") {
        for experiment in view::experiment_entries(&list) {
            if experiment
                .session
                .as_ref()
                .is_some_and(|s| s != route.session.as_str())
            {
                continue;
            }
            entries.push(HeurSidebarEntry::Experiment(experiment));
        }
    }
    entries
}

/// Fetches every snapshot the Heuristic workspace renders. All
/// sections are visible at once (#504), so selection changes warm the
/// whole surface: session detail (contest slug scoping), the toolset
/// and experiment lists, seed sets for the selected toolset, and the
/// eval/compare/submission views for the selected experiment.
#[allow(clippy::too_many_lines)]
fn heur_section_enter(state: &mut State, fx: &mut Vec<Effect>) {
    let Some(route) = heur_route(state) else {
        return;
    };
    let session = route.session.clone();
    let toolset = route.toolset.clone();
    let experiment = route.experiment.clone();
    // Session detail supplies the contest slug that scopes the
    // toolset list; both lists refresh on every visit.
    heur_fetch(
        state,
        "session",
        "session.get",
        json!({ "id": session.as_str() }),
        fx,
    );
    heur_fetch(state, "", "heuristic.toolsets.list", json!({}), fx);
    heur_fetch(
        state,
        "",
        "heuristic.experiments",
        json!({ "session": session.as_str() }),
        fx,
    );
    if let Some(toolset) = toolset {
        if let Some(scope) = heur_toolset_scope(state) {
            heur_fetch(
                state,
                &scope,
                "heuristic.seeds.list",
                json!({ "toolset": toolset }),
                fx,
            );
        }
    }
    if let Some(experiment) = experiment {
        let scope = format!("exp:{experiment}");
        // eval.status is cached under the run target's scope — the
        // derived `{id}-holdout` id while a holdout eval is in flight,
        // matching `heur_eval_scope` reads.
        let eval_experiment = state
            .eval_target
            .clone()
            .unwrap_or_else(|| experiment.clone());
        let eval_scope = format!("exp:{eval_experiment}");
        heur_fetch(
            state,
            &eval_scope,
            "heuristic.eval.status",
            json!({ "experiment": eval_experiment }),
            fx,
        );
        // Compare supplies the per-candidate score/failed/missing
        // columns the Evaluation and Compare sections render.
        heur_fetch(
            state,
            &scope,
            "heuristic.compare",
            json!({ "experiment": experiment.clone() }),
            fx,
        );
        heur_fetch(
            state,
            &scope,
            "heuristic.submissions",
            json!({ "experiment": experiment }),
            fx,
        );
    }
}

/// Selects a sidebar entry: toolsets scope Seeds/Evaluation fetches,
/// experiments scope eval/compare/submissions. Generation bumps so
/// in-flight responses for the previous entity become cache-only.
fn heur_select_sidebar(state: &mut State, index: usize, fx: &mut Vec<Effect>) {
    let Some(entry) = heur_sidebar_entries(state).get(index).cloned() else {
        return;
    };
    let mut changed = false;
    if let Route::Heuristic(route) = &mut state.route {
        match entry {
            HeurSidebarEntry::Toolset(toolset) => {
                if route.toolset.as_deref() != Some(toolset.id.as_str()) {
                    route.toolset = Some(toolset.id);
                    changed = true;
                }
            }
            HeurSidebarEntry::Experiment(experiment) => {
                if route.experiment.as_deref() != Some(experiment.id.as_str()) {
                    route.experiment = Some(experiment.id.clone());
                    route.toolset = Some(experiment.toolset.clone());
                    route.candidate.clone_from(&experiment.promoted);
                    changed = true;
                }
            }
        }
        route.sidebar_sel = index;
    }
    // Per-entity pipelines never leak across a selection change.
    state.eval_target = None;
    state.heur_submit = None;
    if changed {
        state.bump_generation();
        heur_section_enter(state, fx);
    }
}

/// `u` on the Heuristic workspace: resolve the session target, then
/// fetch selection + manifest for the preview. The confirm overlay
/// opens once both parts settle; Confirm re-dispatches into
/// `heuristic.submit`, whose result feeds `submit.status` polling.
fn start_heur_submit_preview(state: &mut State, fx: &mut Vec<Effect>) {
    let Some(route) = heur_route(state) else {
        return;
    };
    let (session, experiment) = (route.session.clone(), route.experiment.clone());
    let Some(experiment) = experiment.filter(|e| !e.is_empty()) else {
        fx.push(Effect::Notice {
            text: "select an experiment first (Ctrl+B)".to_owned(),
        });
        return;
    };
    state.heur_submit = Some(HeurSubmitPending {
        experiment: experiment.clone(),
        candidate: route.candidate.clone(),
        target: None,
        selection_done: false,
        selection: None,
        manifest_done: false,
        manifest: None,
        notes: Vec::new(),
    });
    issue_fetch(
        state,
        "session.resolve",
        json!({
            "session": session.as_str(),
            "cwd": null,
            "editing_file": null,
        }),
        fx,
    );
    let scope = format!("exp:{experiment}");
    heur_fetch(
        state,
        &scope,
        "heuristic.selection",
        json!({ "experiment": experiment }),
        fx,
    );
    heur_fetch(
        state,
        &scope,
        "heuristic.manifest",
        json!({ "experiment": experiment }),
        fx,
    );
}

/// Opens the heuristic submit confirm once `session.resolve` +
/// `heuristic.selection` + `heuristic.manifest` all settled. Fetch
/// failures degrade to notes — the daemon re-validates pins at send.
fn heur_submit_maybe_confirm(state: &mut State, _fx: &mut Vec<Effect>) {
    let ready = state.heur_submit.as_ref().is_some_and(|pending| {
        pending.target.is_some() && pending.selection_done && pending.manifest_done
    });
    if !ready {
        return;
    }
    let Some(pending) = state.heur_submit.take() else {
        return;
    };
    let language = HEUR_LANGUAGES[state.heur_lang.min(HEUR_LANGUAGES.len() - 1)].to_owned();
    let experiment = pending.experiment.clone();
    let mut params = json!({
        "target": pending.target,
        "experiment": experiment,
        "language": language,
    });
    if let Some(candidate) = &pending.candidate {
        params["candidate"] = json!(candidate);
    }
    state.heur_send_params = Some(params);
    let display = pending
        .candidate
        .clone()
        .unwrap_or_else(|| "promoted selection".to_owned());
    // Surface the pinned payload identity on the confirm so the user
    // approves the exact bytes, not just a moving label (VR07). The
    // selection's `pin` covers the promoted candidate; an explicitly
    // named candidate is looked up in the manifest instead.
    let mut detail = String::new();
    let selection_pin = |s: &Value| {
        let src = &s["pin"]["source"];
        src.is_object().then(|| src.clone())
    };
    let source_pin = if pending.candidate.is_none() {
        pending.selection.as_ref().and_then(selection_pin)
    } else {
        let named = pending.candidate.as_deref();
        pending
            .manifest
            .as_ref()
            .and_then(|manifest| {
                manifest["candidates"]
                    .as_array()?
                    .iter()
                    .find_map(|row| (row["id"].as_str() == named).then(|| row["source"].clone()))
            })
            .or_else(|| {
                // Named candidate equals the promoted one: the
                // selection pin is the same fingerprint, cheaper than
                // depending on manifest id serialization.
                pending.selection.as_ref().and_then(|s| {
                    (s["candidate"].as_str() == named)
                        .then(|| selection_pin(s))
                        .flatten()
                })
            })
    };
    if let Some(source) = source_pin {
        let sha = source["sha256"].as_str().unwrap_or_default();
        let bytes = source["byte_length"].as_u64().unwrap_or(0);
        if !sha.is_empty() {
            // VR07: the confirm must carry the complete pinned digest —
            // a truncated hash cannot be cross-checked against the send
            // record. Long hashes wrap inside the overlay instead.
            let _ = write!(detail, " · {language} · {bytes}B · sha256:{sha}");
        }
    }
    state.pre_overlay_focus = state.focus;
    state.focus = Focus::Overlay;
    state.overlay = Overlay::Confirm(ConfirmKind::SubmitHeuristic {
        experiment: pending.experiment,
        candidate: format!("{display}{detail}"),
    });
    state.overlay_sel = 0;
    state.pending_confirm = Some(action::HEUR_SUBMIT);
    let mut summary = format!("preview: {experiment}{detail}");
    if !pending.notes.is_empty() {
        let _ = write!(summary, " · {} note(s)", pending.notes.len());
    }
    state.notice = Some(summary);
}

// -- Heuristic form overlays -------------------------------------------------

/// One row of a heuristic form: draft key and label.
struct HeurFormRow {
    key: &'static str,
    label: &'static str,
}

/// Rows of the toolset-prepare form (plus Cancel/Prepare buttons the
/// caller appends).
fn toolset_form_rows() -> Vec<HeurFormRow> {
    vec![
        HeurFormRow {
            key: "contest",
            label: "Contest",
        },
        HeurFormRow {
            key: "problem",
            label: "Problem",
        },
        HeurFormRow {
            key: "direction",
            label: "Score dir",
        },
        HeurFormRow {
            key: "kind",
            label: "Score kind",
        },
        HeurFormRow {
            key: "protocol",
            label: "Protocol",
        },
        HeurFormRow {
            key: "limits",
            label: "Limits (ms MiB)",
        },
        HeurFormRow {
            key: "archive_url",
            label: "Archive URL (opt)",
        },
    ]
}

/// Rows of the seed-define form.
fn seed_form_rows(_state: &State) -> Vec<HeurFormRow> {
    vec![
        HeurFormRow {
            key: "toolset",
            label: "Toolset",
        },
        HeurFormRow {
            key: "kind",
            label: "Kind",
        },
        HeurFormRow {
            key: "source",
            label: "Source",
        },
        HeurFormRow {
            key: "spec",
            label: "Spec",
        },
    ]
    .into_iter()
    .collect()
}

/// Rows of the experiment-define form.
fn experiment_form_rows() -> Vec<HeurFormRow> {
    vec![
        HeurFormRow {
            key: "id",
            label: "Experiment",
        },
        HeurFormRow {
            key: "candidates",
            label: "Candidates (id=path,…)",
        },
        HeurFormRow {
            key: "build",
            label: "Build mode",
        },
    ]
}

/// Row count of the open heuristic form (fields + 2 buttons).
pub(crate) fn heur_form_row_count(state: &State) -> usize {
    let fields = match state.overlay {
        Overlay::Form(FormKind::Toolset) => toolset_form_rows().len(),
        Overlay::Form(FormKind::Seed) => seed_form_rows(state).len(),
        Overlay::Form(FormKind::Experiment) => experiment_form_rows().len(),
        _ => 0,
    };
    fields + 2
}

/// Field descriptor at `row` for rendering, or `None` on the button rows.
pub(crate) fn heur_form_row(state: &State, row: usize) -> Option<(String, String, Option<String>)> {
    let (key, label) = match state.overlay {
        Overlay::Form(FormKind::Toolset) => {
            let rows = toolset_form_rows();
            let r = rows.get(row)?;
            (r.key, r.label)
        }
        Overlay::Form(FormKind::Seed) => {
            let rows = seed_form_rows(state);
            let r = rows.get(row)?;
            (r.key, r.label)
        }
        Overlay::Form(FormKind::Experiment) => {
            let rows = experiment_form_rows();
            let r = rows.get(row)?;
            (r.key, r.label)
        }
        _ => return None,
    };
    Some((key.to_owned(), label.to_owned(), None))
}

/// Draft value of a form field with its radio default applied.
pub(crate) fn heur_form_value(state: &State, key: &str) -> String {
    let drafts = state.form_drafts.get(&match state.overlay {
        Overlay::Form(kind) => kind,
        _ => FormKind::Toolset,
    });
    if let Some(value) = drafts.and_then(|d| d.get(key)) {
        if !value.is_empty() {
            return value.clone();
        }
    }
    // Radio defaults: first option unless the draft was explicitly set.
    let options: &[&str] = match (&state.overlay, key) {
        (Overlay::Form(FormKind::Toolset), "direction") => &["Maximize", "Minimize"],
        (Overlay::Form(FormKind::Toolset), "kind") => &["Absolute", "RelativeReference"],
        (Overlay::Form(FormKind::Toolset), "protocol") => &["auto", "Batch", "Interactive"],
        (Overlay::Form(FormKind::Seed), "kind") => &["train", "eval"],
        (Overlay::Form(FormKind::Seed), "source") => &["range", "values", "file"],
        (Overlay::Form(FormKind::Experiment), "build") => &["none", "auto", "rustc", "cargo"],
        _ => &[],
    };
    options
        .first()
        .map_or_else(String::new, |o| (*o).to_owned())
}

/// Radio options for a form field, when it is one.
pub(crate) fn heur_form_options(state: &State, key: &str) -> Option<&'static [&'static str]> {
    match (&state.overlay, key) {
        (Overlay::Form(FormKind::Toolset), "direction") => Some(&["Maximize", "Minimize"]),
        (Overlay::Form(FormKind::Toolset), "kind") => Some(&["Absolute", "RelativeReference"]),
        (Overlay::Form(FormKind::Toolset), "protocol") => Some(&["auto", "Batch", "Interactive"]),
        (Overlay::Form(FormKind::Seed), "kind") => Some(&["train", "eval"]),
        (Overlay::Form(FormKind::Seed), "source") => Some(&["range", "values", "file"]),
        (Overlay::Form(FormKind::Experiment), "build") => Some(&["none", "auto", "rustc", "cargo"]),
        _ => None,
    }
}

/// Key handling shared by the three heuristic form overlays.
fn reduce_heur_form_key(state: &mut State, key: KeyEvent, fx: &mut Vec<Effect>) {
    let rows = heur_form_row_count(state);
    match key.code {
        KeyCode::Esc => close_overlay_maybe_confirm(state, fx),
        KeyCode::Up => {
            state.overlay_sel = state.overlay_sel.saturating_sub(1);
        }
        KeyCode::Down => {
            if rows > 0 {
                state.overlay_sel = (state.overlay_sel + 1).min(rows - 1);
            }
        }
        KeyCode::Left | KeyCode::Right => {
            // Radio rows cycle; text rows ignore lateral keys.
            if let Some((fkey, _)) = heur_form_row_at(state, state.overlay_sel) {
                if heur_form_options(state, &fkey).is_some() {
                    cycle_form_radio(state, &fkey, if key.code == KeyCode::Left { -1 } else { 1 });
                }
            }
        }
        KeyCode::Enter => {
            if state.overlay_sel + 2 >= rows && rows > 0 {
                // Button rows: Cancel then Define/Prepare.
                if state.overlay_sel + 2 == rows - 1 {
                    close_overlay(state, fx);
                } else {
                    submit_heur_form(state, fx);
                }
            } else if let Some((fkey, _)) = heur_form_row_at(state, state.overlay_sel) {
                if heur_form_options(state, &fkey).is_some() {
                    cycle_form_radio(state, &fkey, 1);
                } else {
                    state.edit = Some(EditTarget::FormField(fkey));
                }
            }
        }
        _ => {}
    }
}

/// Field key at overlay row `sel`, or `None` on the button rows.
fn heur_form_row_at(state: &State, sel: usize) -> Option<(String, String)> {
    let field_count = heur_form_row_count(state).saturating_sub(2);
    if sel >= field_count {
        return None;
    }
    let keys: Vec<&'static str> = match state.overlay {
        Overlay::Form(FormKind::Toolset) => {
            toolset_form_rows().into_iter().map(|r| r.key).collect()
        }
        Overlay::Form(FormKind::Seed) => seed_form_rows(state).into_iter().map(|r| r.key).collect(),
        Overlay::Form(FormKind::Experiment) => {
            experiment_form_rows().into_iter().map(|r| r.key).collect()
        }
        _ => return None,
    };
    keys.get(sel)
        .map(|k| ((*k).to_owned(), heur_form_label(state, k)))
}

fn heur_form_label(state: &State, key: &str) -> String {
    let _ = state;
    match key {
        "contest" => "Contest",
        "problem" => "Problem",
        "direction" => "Score dir",
        "kind" => "Kind",
        "protocol" => "Protocol",
        "limits" => "Limits",
        "archive_url" => "Archive URL",
        "toolset" => "Toolset",
        "source" => "Source",
        "spec" => "Spec",
        "id" => "Experiment",
        "candidates" => "Candidates",
        "build" => "Build mode",
        _ => key,
    }
    .to_owned()
}

/// Cycles a radio draft value through its options.
fn cycle_form_radio(state: &mut State, key: &str, dir: isize) {
    let Some(options) = heur_form_options(state, key) else {
        return;
    };
    let Overlay::Form(kind) = state.overlay else {
        return;
    };
    let current = heur_form_value(state, key);
    let pos = options.iter().position(|o| *o == current).unwrap_or(0);
    let next = options
        .iter()
        .cycle()
        .nth((pos as isize + dir).rem_euclid(options.len() as isize) as usize + options.len() * 2)
        .copied()
        .unwrap_or(options[0]);
    state
        .form_drafts
        .entry(kind)
        .or_default()
        .insert(key.to_owned(), next.to_owned());
}

/// Submits the open heuristic form: validates drafts, issues the
/// daemon call, closes the overlay and refreshes via the response
/// handler's notice+refetch arms.
#[allow(clippy::too_many_lines)]
fn submit_heur_form(state: &mut State, fx: &mut Vec<Effect>) {
    let Overlay::Form(kind @ (FormKind::Toolset | FormKind::Seed | FormKind::Experiment)) =
        state.overlay
    else {
        return;
    };
    match kind {
        FormKind::Toolset => {
            let contest = heur_form_value(state, "contest").trim().to_owned();
            let problem = heur_form_value(state, "problem").trim().to_owned();
            if contest.is_empty() || problem.is_empty() {
                state.notice = Some("contest and problem are required".to_owned());
                return;
            }
            let mut params = json!({
                "contest": contest,
                "problem": problem,
                "score_direction": heur_form_value(state, "direction"),
                "score_kind": heur_form_value(state, "kind"),
            });
            let protocol = heur_form_value(state, "protocol");
            if protocol != "auto" {
                params["protocol"] = json!(protocol);
            }
            let limits_text = heur_form_value(state, "limits");
            let limits: Vec<&str> = limits_text.split_whitespace().collect();
            if let Some(ms) = limits.first().and_then(|v| v.parse::<u64>().ok()) {
                params["time_limit_ms"] = json!(ms);
            }
            if let Some(mb) = limits.get(1).and_then(|v| v.parse::<u64>().ok()) {
                params["memory_limit_mb"] = json!(mb);
            }
            let url = heur_form_value(state, "archive_url").trim().to_owned();
            if !url.is_empty() {
                params["archive_url"] = json!(url);
            }
            close_overlay(state, fx);
            issue_fetch(state, "heuristic.toolsets.prepare", params, fx);
        }
        FormKind::Seed => {
            let Some(toolset) = heur_route(state).and_then(|r| r.toolset.clone()) else {
                state.notice = Some("select a toolset first (Ctrl+B)".to_owned());
                return;
            };
            let spec_text = heur_form_value(state, "spec").trim().to_owned();
            if spec_text.is_empty() {
                state.notice = Some("seed spec is required".to_owned());
                return;
            }
            let source = heur_form_value(state, "source");
            let spec = match source.as_str() {
                "range" => {
                    let parts: Vec<&str> = spec_text.split_whitespace().collect();
                    if parts.len() != 3 {
                        state.notice = Some("range expects `START END STEP`".to_owned());
                        return;
                    }
                    let (Ok(start), Ok(end), Ok(step)) = (
                        parts[0].parse::<u64>(),
                        parts[1].parse::<u64>(),
                        parts[2].parse::<u64>(),
                    ) else {
                        state.notice = Some("range values must be unsigned integers".to_owned());
                        return;
                    };
                    if step == 0 {
                        state.notice = Some("range step must be non-zero".to_owned());
                        return;
                    }
                    json!({ "type": "range", "start": start, "end": end, "step": step })
                }
                "file" => json!({ "type": "file", "path": spec_text }),
                _ => {
                    let values: Result<Vec<u64>, _> = spec_text
                        .split(',')
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::parse::<u64>)
                        .collect();
                    match values {
                        Ok(values) if !values.is_empty() => {
                            json!({ "type": "values", "values": values })
                        }
                        _ => {
                            state.notice =
                                Some("values expects comma-separated integers".to_owned());
                            return;
                        }
                    }
                }
            };
            // Read every draft before close_overlay: afterwards the
            // overlay is gone and heur_form_value can no longer see
            // this form's radio defaults (#568).
            let kind = heur_form_value(state, "kind");
            close_overlay(state, fx);
            let scope = format!("toolset:{toolset}");
            heur_fetch(
                state,
                &scope,
                "heuristic.seeds.define",
                json!({
                    "toolset": toolset,
                    "kind": kind,
                    "spec": spec,
                }),
                fx,
            );
        }
        FormKind::Experiment => {
            let id = heur_form_value(state, "id").trim().to_owned();
            if id.is_empty() {
                state.notice = Some("experiment id is required".to_owned());
                return;
            }
            let seed_sets = heur_selected_seed_sets(state);
            if seed_sets.is_empty() {
                state.notice = Some(
                    "no seed sets selected — toggle rows with Space on the Seeds tab".to_owned(),
                );
                return;
            }
            let candidates_text = heur_form_value(state, "candidates").trim().to_owned();
            let mut candidates = Vec::new();
            for entry in candidates_text
                .split(',')
                .map(str::trim)
                .filter(|e| !e.is_empty())
            {
                let (cid, path) = match entry.split_once('=') {
                    Some((cid, path)) if !cid.is_empty() && !path.is_empty() => {
                        (cid.to_owned(), path.to_owned())
                    }
                    _ => {
                        let stem = std::path::Path::new(entry)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or(entry)
                            .to_owned();
                        (stem, entry.to_owned())
                    }
                };
                candidates.push(json!({ "id": cid, "source": path }));
            }
            if candidates.is_empty() {
                state.notice = Some("at least one candidate is required".to_owned());
                return;
            }
            let build = heur_form_value(state, "build");
            if build != "none" {
                for candidate in &mut candidates {
                    candidate["build"] = json!({ "mode": build });
                }
            }
            let session = heur_route(state).map(|r| r.session.as_str().to_owned());
            let toolset = heur_route(state).and_then(|r| r.toolset.clone());
            let Some(toolset) = toolset else {
                state.notice = Some("select a toolset first (Ctrl+B)".to_owned());
                return;
            };
            close_overlay(state, fx);
            heur_fetch(
                state,
                "",
                "heuristic.experiments.define",
                json!({
                    "id": id,
                    "session": session,
                    "toolset": toolset,
                    "seed_sets": seed_sets,
                    "candidates": candidates,
                }),
                fx,
            );
        }
        _ => {}
    }
}

/// Seed set ids toggled on the Seeds tab (comma-joined draft).
pub(crate) fn heur_selected_seed_sets(state: &State) -> Vec<String> {
    heur_route(state)
        .and_then(|r| r.surface.drafts.get("seeds.selected"))
        .map(|joined| {
            joined
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Toggles a seed set id in the Seeds-tab multi-select draft.
fn heur_toggle_seed_set(state: &mut State, id: &str) {
    let Some(route) = heur_route_mut(state) else {
        return;
    };
    let mut selected: Vec<String> = route
        .surface
        .drafts
        .get("seeds.selected")
        .map(|joined| {
            joined
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if let Some(pos) = selected.iter().position(|s| s == id) {
        selected.remove(pos);
    } else {
        selected.push(id.to_owned());
    }
    route
        .surface
        .drafts
        .insert("seeds.selected".to_owned(), selected.join(","));
}

/// Candidate id at content row `sel` on Evaluation/Compare — compare
/// rows when cached, else the experiment record's candidate list.
pub(crate) fn heur_candidate_at(state: &State, sel: usize) -> Option<String> {
    let experiment = heur_experiment(state)?;
    let scope = format!("exp:{experiment}");
    if let Some(compare) = heur_cached(state, &scope, "heuristic.compare") {
        if let Some(id) = compare["candidates"]
            .as_array()
            .and_then(|c| c.get(sel))
            .and_then(|c| c["candidate"].as_str())
        {
            return Some(id.to_owned());
        }
    }
    let target = heur_target_key(heur_route(state)?);
    cached_value(state, &target, "heuristic.experiments")
        .and_then(|list| {
            view::experiment_entries(&list)
                .into_iter()
                .find(|e| e.id == experiment)
        })
        .and_then(|e| e.candidates.get(sel).cloned())
}

/// Seed set id at content row `sel` on the Seeds tab.
pub(crate) fn heur_seed_set_at(state: &State, sel: usize) -> Option<String> {
    let scope = heur_toolset_scope(state)?;
    heur_cached(state, &scope, "heuristic.seeds.list").and_then(|list| {
        view::seed_set_entries(&list)
            .into_iter()
            .nth(sel)
            .map(|row| row.id)
    })
}

fn heur_route_mut(state: &mut State) -> Option<&mut HeuristicRoute> {
    match &mut state.route {
        Route::Heuristic(route) => Some(route),
        _ => None,
    }
}

fn nudge_selection(state: &mut State, dir: isize) {
    // Sidebar focus moves the sidebar selection; every other focus
    // region moves the active surface's selection. Home's row count is
    // computed before the route borrow.
    let sidebar = state.focus == Focus::Sidebar;
    if state.focus == Focus::Detail
        && let Some(surface) = surface_mut(state)
    {
        surface.detail_scroll = surface.detail_scroll.saturating_add_signed(dir);
        return;
    }
    let home_len = if matches!(state.route, Route::Home) {
        home_items(state).len()
    } else {
        0
    };
    match &mut state.route {
        Route::Home => {
            if home_len > 0 {
                state.home_sel =
                    ((state.home_sel as isize + dir).rem_euclid(home_len as isize)) as usize;
            }
        }
        Route::Discover {
            selection,
            detail_scroll,
            ..
        } => {
            if state.focus == Focus::Detail {
                // Detail focus scrolls the detail pane instead of moving
                // the list selection.
                *detail_scroll = (*detail_scroll as isize + dir).max(0) as usize;
            } else {
                *selection = ((*selection as isize + dir).max(0)) as usize;
            }
        }
        Route::Algorithm(route) => {
            if sidebar {
                route.problem_sel = ((route.problem_sel as isize + dir).max(0)) as usize;
            } else {
                route.surface.selection =
                    ((route.surface.selection as isize + dir).max(0)) as usize;
            }
        }
        Route::Heuristic(route) => {
            if sidebar {
                route.sidebar_sel = ((route.sidebar_sel as isize + dir).max(0)) as usize;
            } else {
                route.surface.selection =
                    ((route.surface.selection as isize + dir).max(0)) as usize;
            }
        }
        Route::Status => {}
    }
}

fn page_surface(state: &mut State, down: bool) {
    let page = (state.size.height.saturating_sub(6) as usize).max(3);
    if let Route::Discover { detail_scroll, .. } = &mut state.route {
        if down {
            *detail_scroll = detail_scroll.saturating_add(page);
        } else {
            *detail_scroll = detail_scroll.saturating_sub(page);
        }
    } else {
        let detail = state.focus == Focus::Detail;
        let Some(surface) = surface_mut(state) else {
            return;
        };
        let scroll = if detail {
            &mut surface.detail_scroll
        } else {
            &mut surface.scroll
        };
        if down {
            *scroll = scroll.saturating_add(page);
        } else {
            *scroll = scroll.saturating_sub(page);
        }
    }
}

fn surface_mut(state: &mut State) -> Option<&mut SurfaceState> {
    match &mut state.route {
        Route::Discover {
            selection,
            detail_scroll,
            ..
        } => {
            // Discover keeps selection/scroll inline; project into a
            // temporary SurfaceState view is not possible — handled by
            // dedicated arm below.
            let _ = (selection, detail_scroll);
            None
        }
        Route::Algorithm(route) => Some(&mut route.surface),
        Route::Heuristic(route) => Some(&mut route.surface),
        Route::Home | Route::Status => None,
    }
}

/// The action Enter triggers on the active route — kept in one place so
/// palette and key paths converge.
fn primary_action(state: &State) -> Option<ActionId> {
    match &state.route {
        Route::Home => Some(action::HOME_FIND),
        Route::Discover { .. } => Some(action::DISCOVER_JOIN),
        Route::Algorithm(route) => match route.section {
            AlgSection::Target => Some(action::ALG_EDIT),
            AlgSection::Analysis => match route.analysis {
                // The digest has no primary action: Enter drills into
                // the Source detail view (handled in `reduce_enter`).
                AnalysisSub::Overview => None,
                AnalysisSub::Source => Some(action::ALG_ANALYZE),
                AnalysisSub::Spec => Some(action::ALG_SPEC_BUILD),
                AnalysisSub::Max => Some(action::ALG_MAX_SOLVE),
                AnalysisSub::Io => Some(action::ALG_IO_PREVIEW),
            },
            AlgSection::Test => Some(action::ALG_TEST_RUN),
            AlgSection::Submit => Some(action::ALG_SUBMISSION_DETAIL),
        },
        Route::Heuristic(route) => match route.section {
            HeurSection::Overview => Some(action::HEUR_PREPARE),
            HeurSection::Seeds => Some(action::HEUR_SEEDS_DEFINE),
            HeurSection::Evaluation => Some(action::HEUR_EVAL_RUN),
            HeurSection::Compare => Some(action::HEUR_PROMOTE),
            HeurSection::Submissions => None,
        },
        Route::Status => Some(action::STATUS_REFRESH),
    }
}

fn reduce_paste(state: &mut State, text: &str, _fx: &mut Vec<Effect>) {
    // Paste goes to the active edit buffer. The Auth overlay has no
    // input field (ADR-0019): it is browser sign-in only.
    if let Some(buf) = state.edit_buf_mut() {
        buf.push_str(text);
    }
}

// -- action dispatch ---------------------------------------------------------

/// Single entry point for every action — key chord, palette selection,
/// footer hint and confirm-gate resolution all land here.
fn fire_action(state: &mut State, id: ActionId, fx: &mut Vec<Effect>) {
    let spec = action::ActionSpec::find(id);
    let Some(spec) = spec else { return };
    if !matches!((spec.available)(&state.action_ctx()), Availability::Yes) {
        return;
    }
    // Confirmation gate: state-changing actions open the matching
    // confirm overlay instead of firing directly.
    if spec.confirm {
        open_confirm(state, id);
        return;
    }
    dispatch_action(state, id, fx);
}

fn open_confirm(state: &mut State, id: ActionId) {
    let kind = match id {
        action::ALG_SUBMIT => match &state.route {
            Route::Algorithm(route) => ConfirmKind::SubmitAlgorithm {
                problem: route.problem.clone(),
            },
            _ => return,
        },
        action::HEUR_SUBMIT => match &state.route {
            Route::Heuristic(route) => ConfirmKind::SubmitHeuristic {
                experiment: route.experiment.clone().unwrap_or_default(),
                candidate: route.candidate.clone().unwrap_or_default(),
            },
            _ => return,
        },
        action::HEUR_PROMOTE => match &state.route {
            Route::Heuristic(route) => ConfirmKind::Promote {
                experiment: route.experiment.clone().unwrap_or_default(),
                candidate: route.candidate.clone().unwrap_or_default(),
            },
            _ => return,
        },
        action::ALG_IO_WRITE => ConfirmKind::IoWrite {
            path: String::new(), // filled by the IO surface with the target path
        },
        _ => return,
    };
    state.pre_overlay_focus = state.focus;
    state.focus = Focus::Overlay;
    state.overlay = Overlay::Confirm(kind);
    state.overlay_sel = 0;
    state.pending_confirm = Some(id);
}

/// Executes an action that passed availability + confirmation. This is
/// where `ActionId` maps to concrete effects; T03–T05 extend the match as
/// surfaces land. Unknown-to-this-build ids are ignored safely.
#[allow(clippy::too_many_lines)]
fn dispatch_action(state: &mut State, id: ActionId, fx: &mut Vec<Effect>) {
    state.notice = None;
    match id {
        // -- global / navigation -------------------------------------------
        action::UI_PALETTE => open_palette(state),
        action::UI_SIDEBAR => {
            if crate::tui::ui::layout::Band::of(state.size).sidebar_docked() {
                state.sidebar_visible = !state.sidebar_visible;
                if !state.sidebar_visible && state.focus == Focus::Sidebar {
                    state.focus = Focus::Content;
                }
            } else {
                state.overlay = Overlay::Picker(PickerKind::Sidebar);
                state.pre_overlay_focus = state.focus;
                state.focus = Focus::Overlay;
            }
            state.overlay_sel = 0;
        }
        action::UI_FOCUS_NEXT => focus_step(state, 1),
        action::UI_FOCUS_PREV => focus_step(state, -1),
        action::UI_CLOSE => {
            if matches!(state.overlay, Overlay::None) {
                // Esc with no overlay: detail back → Home (never cancels
                // a running job — contract §5).
                match state.route.clone() {
                    Route::Algorithm(_) | Route::Heuristic(_) | Route::Discover { .. } => {
                        navigate(state, Route::Home, fx);
                    }
                    Route::Home | Route::Status => {}
                }
            } else {
                close_overlay_maybe_confirm(state, fx);
            }
        }
        action::UI_QUIT => {
            state.quit = true;
            fx.push(Effect::Quit);
        }
        action::UI_HELP => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Help {
                query: String::new(),
            };
            state.overlay_sel = 0;
        }
        action::UI_THEME => {
            let next = state.theme.next();
            state.theme = next;
            fx.push(Effect::SaveTheme { theme: next });
        }
        action::NAV_HOME => navigate(state, Route::Home, fx),
        action::NAV_DISCOVER => {
            navigate(
                state,
                Route::Discover {
                    query: String::new(),
                    selection: 0,
                    detail_scroll: 0,
                },
                fx,
            );
            // Focus the search field per surface contract.
            state.edit = Some(EditTarget::SurfaceQuery);
        }
        action::NAV_STATUS => navigate(state, Route::Status, fx),
        // -- Home ------------------------------------------------------------
        action::HOME_FIND => {
            navigate(
                state,
                Route::Discover {
                    query: String::new(),
                    selection: 0,
                    detail_scroll: 0,
                },
                fx,
            );
            state.edit = Some(EditTarget::SurfaceQuery);
        }
        action::HOME_GET_PROBLEM => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Form(FormKind::GetProblem);
            state.overlay_sel = 0;
            state.edit = Some(EditTarget::FormField("value".to_owned()));
        }
        action::HOME_OPEN_URL => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Form(FormKind::Lookup);
            state.overlay_sel = 0;
            state.edit = Some(EditTarget::FormField("value".to_owned()));
        }
        action::HOME_SESSIONS => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Picker(PickerKind::Sessions);
            state.overlay_sel = 0;
            // The picker reads the session.list cache — fetch when cold.
            if cached_value(state, "home", "session.list").is_none() {
                issue_fetch(state, "session.list", json!({}), fx);
            }
        }
        action::HOME_REFRESH => {
            issue_fetch(state, "session.list", json!({}), fx);
            issue_fetch(state, "auth.status", json!({}), fx);
        }
        // -- Discover ---------------------------------------------------------
        action::DISCOVER_SEARCH => {
            state.edit = Some(EditTarget::SurfaceQuery);
        }
        action::DISCOVER_DETAILS => {
            state.focus = Focus::Detail;
        }
        // Bounds browser: `f` cycles the cost-class filter, `o` cycles
        // the ordering — both live in `surface.drafts` so they survive
        // tab switches within the problem.
        action::ALG_FILTER => {
            if let Route::Algorithm(route) = &mut state.route {
                let cur = route
                    .surface
                    .drafts
                    .get("bounds.filter")
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                route
                    .surface
                    .drafts
                    .insert("bounds.filter".to_owned(), ((cur + 1) % 4).to_string());
            }
        }
        action::ALG_SORT => {
            if let Route::Algorithm(route) = &mut state.route {
                let cur = route
                    .surface
                    .drafts
                    .get("bounds.sort")
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                route
                    .surface
                    .drafts
                    .insert("bounds.sort".to_owned(), ((cur + 1) % 2).to_string());
            }
        }
        action::DISCOVER_JOIN => {
            // Join wizard opens for the selected contest; contest.show
            // supplies divisions/rules for the wizard steps.
            match selected_contest_slug(state) {
                Some(slug) => open_join_wizard(state, &slug, fx),
                None => {
                    state.notice = Some("select a contest first".to_owned());
                }
            }
        }
        action::JOIN_SUBMIT => {
            // Confirmed join: build ContestJoinParams from the wizard
            // state and run it as a tracked job.
            submit_join(state, fx);
        }
        action::DISCOVER_REFRESH => issue_fetch(state, "contest.list", json!({}), fx),
        // -- Algorithm sections -------------------------------------------------
        // Section keys move focus between the always-visible sections;
        // every snapshot is already cached from `alg_section_enter`, so
        // switching only swaps the per-section surface state — no
        // refetch, no generation bump.
        action::ALG_SEC_1 | action::ALG_SEC_2 | action::ALG_SEC_3 | action::ALG_SEC_4 => {
            let section = match id {
                action::ALG_SEC_1 => AlgSection::Target,
                action::ALG_SEC_2 => AlgSection::Analysis,
                action::ALG_SEC_3 => AlgSection::Test,
                _ => AlgSection::Submit,
            };
            if let Route::Algorithm(route) = &mut state.route {
                alg_switch_section(route, section);
            }
        }
        // Analysis sub-views share the section's cached snapshots —
        // only the sub-surface state swaps.
        action::ALG_SUBTAB_PREV => {
            if let Route::Algorithm(route) = &mut state.route {
                let next = route.analysis.prev();
                alg_switch_sub(route, next);
            }
        }
        action::ALG_SUBTAB_NEXT => {
            if let Route::Algorithm(route) = &mut state.route {
                let next = route.analysis.next();
                alg_switch_sub(route, next);
            }
        }
        action::ALG_EDIT => {
            // `e` edits the Max cost expression while on that sub-surface;
            // everywhere else it launches the external editor (#239).
            let on_max = matches!(
                &state.route,
                Route::Algorithm(route)
                    if route.section == AlgSection::Analysis
                        && route.analysis == AnalysisSub::Max
            );
            if on_max {
                state.edit = Some(EditTarget::SurfaceQuery);
                return;
            }
            let Some(route) = alg_route(state) else {
                return;
            };
            let task = route.problem.clone();
            if task.is_empty() {
                fx.push(Effect::Notice {
                    text: "select a problem first".to_owned(),
                });
                return;
            }
            // Sessionless units edit their own root directly — there is
            // no session workspace to resolve through (#504).
            if let AlgorithmOwner::Unit { unit_id } = &route.owner
                && let Some(target) = state.targets.get(unit_id)
                && let Some(root) = target["unit_root"].as_str()
            {
                let root = PathBuf::from(root);
                // The binding's project-relative source resolves under
                // the unit root by file name; the conventional
                // `src/main.rs` is the fallback.
                let file = target["source"]
                    .as_str()
                    .and_then(|source| {
                        Path::new(source)
                            .file_name()
                            .map(|name| root.join("src").join(name))
                    })
                    .filter(|p| p.is_file())
                    .unwrap_or_else(|| solution_source(&root));
                fx.push(Effect::Editor { path: file });
                return;
            }
            let Some(session) = route.owner.session_id().cloned() else {
                return;
            };
            let dir = algorithm_problems(state)
                .iter()
                .find(|e| e.task == task)
                .and_then(|e| e.dir.clone())
                .unwrap_or_else(|| task.clone());
            state.session_get_intent = Some(SessionGetIntent::Editor { dir });
            session_get_for(state, &session, fx);
        }
        action::ALG_TEST_RUN | action::ALG_TEST_RERUN => {
            alg_job(
                state,
                JobKind::Test,
                "algorithm.test",
                &json!({
                    "cases": [],
                    "samples": true,
                    "stdin": null,
                    "stdin_file": null,
                    "comparator": null,
                    "epsilon": null,
                    "release": false,
                    "language": null,
                    "profile": null,
                    "timeout_ms": null,
                }),
                fx,
            );
        }
        action::ALG_COPY => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Picker(PickerKind::Copy);
            state.overlay_sel = 0;
        }
        action::ALG_SAMPLES => {
            // Persist official samples for the selected problem only.
            alg_fetch(
                state,
                "problem.samples",
                &json!({ "all": false, "refresh": false, "lang": null }),
                fx,
            );
        }
        action::ALG_SUBMIT => {
            // Preview first; the confirm overlay opens when the preview
            // lands, and only its Confirm re-dispatches into `submit.send`.
            if state
                .jobs
                .get(&JobKind::SubmitAlgorithm)
                .is_some_and(JobState::in_flight)
            {
                fx.push(Effect::Notice {
                    text: "submit already in flight".to_owned(),
                });
            } else if let Some(params) = state.submit_params.take() {
                state
                    .jobs
                    .insert(JobKind::SubmitAlgorithm, JobState::Submitting);
                issue_fetch(state, "submit.send", params, fx);
            } else {
                start_submit_preview(state, fx);
            }
        }
        action::ALG_REFRESH => match alg_route(state).map(|r| r.section) {
            Some(AlgSection::Target) => {
                alg_fetch(state, "problem.get", &json!({ "lang": null }), fx);
            }
            Some(AlgSection::Submit) => {
                if let Some(params) = alg_submit_list_params(state) {
                    issue_fetch(state, "submit.list", params, fx);
                }
            }
            _ => {}
        },
        action::ALG_ANALYZE => {
            alg_job(
                state,
                JobKind::SourceAnalysis,
                "source.analyze",
                &json!({}),
                fx,
            );
        }
        action::ALG_SPEC_BUILD | action::ALG_SPEC_RELOAD => {
            let method = if id == action::ALG_SPEC_BUILD {
                "spec.build"
            } else {
                "spec.get"
            };
            if id == action::ALG_SPEC_BUILD {
                alg_job(
                    state,
                    JobKind::SpecBuild,
                    method,
                    &json!({ "refresh": false, "lang": null }),
                    fx,
                );
            } else {
                alg_fetch(state, method, &json!({}), fx);
            }
        }
        action::ALG_MAX_SOLVE | action::ALG_MAX_RESOLVE => {
            let cost = alg_route(state)
                .map(|r| r.surface.query.clone())
                .unwrap_or_default();
            if cost.trim().is_empty() {
                fx.push(Effect::Notice {
                    text: "enter a cost expression first (e edits it)".to_owned(),
                });
                return;
            }
            alg_job(
                state,
                JobKind::MaxSolve,
                "max.solve",
                &json!({ "cost": cost, "name": null }),
                fx,
            );
        }
        action::ALG_IO_PREVIEW => {
            let style = alg_route(state)
                .and_then(|r| {
                    r.surface
                        .drafts
                        .get("io.style")
                        .and_then(|v| v.parse::<usize>().ok())
                })
                .unwrap_or(0);
            alg_job(
                state,
                JobKind::IoGenerate,
                "io.generate",
                &json!({ "style": io_style_name(style), "write": false }),
                fx,
            );
        }
        action::ALG_IO_WRITE => {
            // Reached only through the confirm overlay.
            let style = alg_route(state)
                .and_then(|r| {
                    r.surface
                        .drafts
                        .get("io.style")
                        .and_then(|v| v.parse::<usize>().ok())
                })
                .unwrap_or(0);
            alg_fetch(
                state,
                "io.generate",
                &json!({ "style": io_style_name(style), "write": true }),
                fx,
            );
        }
        // Selection moves are handled by reduce_nav_key; these ids
        // exist so the palette can offer them (dispatch is a no-op).
        action::ALG_JOB_CANCEL => cancel_jobs(state, fx),
        action::ALG_SUBMISSION_DETAIL => {
            // Enter on the Submissions tab opens the selected row's
            // detail overlay and polls `submit.status` for it.
            let sel = alg_route(state).map_or(0, |r| r.surface.selection);
            let id = alg_route(state)
                .and_then(|route| cached_value(state, &alg_target_key(route), "submit.list"))
                .and_then(|list| {
                    view::submission_entries(&list)
                        .get(sel)
                        .map(|row| row.id.clone())
                });
            match id.filter(|id| !id.is_empty()) {
                Some(id) => {
                    state.tracked_submission = Some(id.clone());
                    issue_fetch(state, "submit.status", json!({ "id": id }), fx);
                    state.pre_overlay_focus = state.focus;
                    state.focus = Focus::Overlay;
                    state.overlay = Overlay::Detail(DetailKind::Submission { id });
                }
                None => fx.push(Effect::Notice {
                    text: "select a submission first".to_owned(),
                }),
            }
        }
        action::ALG_BROWSER => {
            // Statement tab: the task page URL from `problem.get` (or
            // `problem.list` as fallback).
            let url = alg_route(state).and_then(|route| {
                cached_value(state, &alg_target_key(route), "problem.get")
                    .and_then(|v| v["url"].as_str().map(str::to_owned))
                    .or_else(|| {
                        algorithm_problems(state)
                            .iter()
                            .find(|e| Some(&e.task) == Some(&route.problem))
                            .and_then(|e| e.url.clone())
                    })
            });
            match url {
                Some(url) if !url.is_empty() => fx.push(Effect::Browser { url }),
                _ => fx.push(Effect::Notice {
                    text: "no problem URL known yet".to_owned(),
                }),
            }
        }
        // -- Heuristic sections --------------------------------------------------
        // Section keys move focus between the always-visible sections;
        // every snapshot is already cached from `heur_section_enter`,
        // so switching only swaps the per-section surface state.
        action::HEUR_SEC_1
        | action::HEUR_SEC_2
        | action::HEUR_SEC_3
        | action::HEUR_SEC_4
        | action::HEUR_SEC_5 => {
            let section = match id {
                action::HEUR_SEC_1 => HeurSection::Overview,
                action::HEUR_SEC_2 => HeurSection::Seeds,
                action::HEUR_SEC_3 => HeurSection::Evaluation,
                action::HEUR_SEC_4 => HeurSection::Compare,
                _ => HeurSection::Submissions,
            };
            if let Route::Heuristic(route) = &mut state.route {
                heur_switch_section(route, section);
            }
        }
        action::HEUR_PREPARE => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Form(FormKind::Toolset);
            state.overlay_sel = 0;
            // Prefill the contest from the session record when known.
            let contest = heur_cached(state, "session", "session.get")
                .and_then(|v| v["contest"]["slug"].as_str().map(str::to_owned))
                .unwrap_or_default();
            state
                .form_drafts
                .entry(FormKind::Toolset)
                .or_default()
                .entry("contest".to_owned())
                .or_insert(contest);
        }
        action::HEUR_SEEDS_DEFINE => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Form(FormKind::Seed);
            state.overlay_sel = 0;
            // The form is toolset-scoped; without a selection there is
            // nothing to define seeds for.
            if heur_toolset_scope(state).is_none() {
                state.notice = Some("select a toolset first (Ctrl+B)".to_owned());
                state.overlay = Overlay::None;
                state.focus = state.pre_overlay_focus;
            }
        }
        action::HEUR_EXPERIMENT_DEFINE => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Form(FormKind::Experiment);
            state.overlay_sel = 0;
        }
        action::HEUR_EVAL_RUN | action::HEUR_EVAL_HOLDOUT => {
            let holdout = id == action::HEUR_EVAL_HOLDOUT;
            match heur_experiment(state) {
                Some(experiment) => {
                    let scope = format!("exp:{experiment}");
                    heur_job(
                        state,
                        JobKind::Evaluation,
                        &scope,
                        "heuristic.eval",
                        json!({ "experiment": experiment, "holdout": holdout, "candidates": [] }),
                        fx,
                    );
                }
                None => fx.push(Effect::Notice {
                    text: "select an experiment first (Ctrl+B)".to_owned(),
                }),
            }
        }
        action::HEUR_EVAL_CANCEL => {
            // Cancel targets the run's actual experiment — the derived
            // holdout id while a holdout eval is in flight.
            let experiment = state.eval_target.clone().or_else(|| heur_experiment(state));
            match experiment {
                Some(experiment) => {
                    let scope = format!("exp:{experiment}");
                    heur_fetch(
                        state,
                        &scope,
                        "heuristic.eval.cancel",
                        json!({ "experiment": experiment }),
                        fx,
                    );
                }
                None => fx.push(Effect::Notice {
                    text: "no evaluation to cancel".to_owned(),
                }),
            }
        }
        action::HEUR_COMPARE => {
            if let Some(experiment) = heur_experiment(state) {
                let scope = format!("exp:{experiment}");
                heur_fetch(
                    state,
                    &scope,
                    "heuristic.compare",
                    json!({ "experiment": experiment }),
                    fx,
                );
                if let Route::Heuristic(route) = &mut state.route {
                    heur_switch_section(route, HeurSection::Compare);
                }
            } else {
                fx.push(Effect::Notice {
                    text: "select an experiment first (Ctrl+B)".to_owned(),
                });
            }
        }
        action::HEUR_PROMOTE => {
            // Confirm re-dispatch consumes the stashed params; the
            // first pass only opens the confirm naming the pair.
            if let Some(params) = state.promote_params.take() {
                if let Some(experiment) = params["experiment"].as_str() {
                    let scope = format!("exp:{experiment}");
                    heur_fetch(state, &scope, "heuristic.promote", params, fx);
                }
            } else {
                match (
                    heur_experiment(state),
                    heur_route(state).and_then(|r| r.candidate.clone()),
                ) {
                    (Some(experiment), Some(candidate)) => {
                        state.promote_params = Some(json!({
                            "experiment": experiment,
                            "candidate": candidate,
                        }));
                        state.pre_overlay_focus = state.focus;
                        state.focus = Focus::Overlay;
                        state.overlay = Overlay::Confirm(ConfirmKind::Promote {
                            experiment,
                            candidate,
                        });
                        state.overlay_sel = 0;
                        state.pending_confirm = Some(action::HEUR_PROMOTE);
                    }
                    _ => fx.push(Effect::Notice {
                        text: "select an experiment and candidate first".to_owned(),
                    }),
                }
            }
        }
        action::HEUR_SUBMIT => {
            // Confirm re-dispatch consumes the assembled send params;
            // otherwise the preview chain runs and the confirm opens
            // when selection+manifest settle.
            if let Some(mut params) = state.heur_send_params.take() {
                state.heur_submit = None;
                // `l` may have cycled the language while the confirm
                // was open — apply the current pick at send time.
                params["language"] =
                    json!(HEUR_LANGUAGES[state.heur_lang.min(HEUR_LANGUAGES.len() - 1)]);
                state
                    .jobs
                    .insert(JobKind::SubmitHeuristic, JobState::Submitting);
                issue_fetch(state, "heuristic.submit", params, fx);
            } else if state
                .jobs
                .get(&JobKind::SubmitHeuristic)
                .is_some_and(JobState::in_flight)
            {
                fx.push(Effect::Notice {
                    text: "submit already in flight".to_owned(),
                });
            } else if state.heur_submit.is_some() {
                fx.push(Effect::Notice {
                    text: "submit preview already in flight".to_owned(),
                });
            } else {
                start_heur_submit_preview(state, fx);
            }
        }
        action::HEUR_REFRESH => {
            // Refresh every section snapshot — they are all visible.
            heur_section_enter(state, fx);
        }
        // -- Status / auth -------------------------------------------------------
        action::STATUS_REFRESH => {
            issue_fetch(state, "auth.status", json!({}), fx);
            issue_fetch(state, "ping", Value::Null, fx);
            issue_fetch(state, "session.list", json!({}), fx);
        }
        action::AUTH_OPEN => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Auth;
            state.overlay_sel = 0;
            state.auth_login_running = false;
            state.auth_setup = None;
            state.auth_pairing = AuthPairing::Pending;
            state.edit = None;
        }
        action::AUTH_BROWSER => {
            if state.auth_login_running {
                state.notice = Some("browser sign-in is already waiting".to_owned());
                return;
            }
            state.auth_login_running = true;
            state.auth_pairing = AuthPairing::Pending;
            fx.push(Effect::LoginSession);
        }
        // -- overlay-internal -----------------------------------------------------
        action::OVERLAY_CONFIRM => {
            if let Overlay::Confirm(kind) = state.overlay.clone() {
                confirm_overlay(state, &kind, fx);
            }
        }
        action::OVERLAY_DENY => {
            if matches!(state.overlay, Overlay::Confirm(_)) {
                close_overlay(state, fx);
            }
        }
        _ => {}
    }
}

fn open_palette(state: &mut State) {
    state.pre_overlay_focus = state.focus;
    state.focus = Focus::Overlay;
    state.overlay = Overlay::Palette {
        query: String::new(),
    };
    state.overlay_sel = 0;
    state.edit = Some(EditTarget::PaletteQuery);
}

/// Tab/Shift+Tab cycle focus across the regions the current layout
/// actually shows.
fn focus_step(state: &mut State, dir: isize) {
    // Regions depend on the route: workspaces have sidebar+content+
    // detail; Discover has content+detail; Home/Status are content-only.
    // Section focus lives on the route (`section`), not a Focus region —
    // the sections are all visible at once (#504).
    let workspace = matches!(state.route, Route::Algorithm(_) | Route::Heuristic(_));
    let has_detail = workspace || matches!(state.route, Route::Discover { .. });
    let mut regions: Vec<Focus> = Vec::new();
    if workspace
        && state.sidebar_visible
        && crate::tui::ui::layout::Band::of(state.size).sidebar_docked()
    {
        regions.push(Focus::Sidebar);
    }
    regions.push(Focus::Content);
    if has_detail {
        regions.push(Focus::Detail);
    }
    let cur = regions.iter().position(|f| *f == state.focus).unwrap_or(0);
    let next = ((cur as isize + dir).rem_euclid(regions.len() as isize)) as usize;
    state.focus = regions[next];
}

/// Confirmed join submit: maps the wizard state onto
/// [`proto::ContestJoinParams`] and runs `contest.join` as a tracked job.
fn submit_join(state: &mut State, fx: &mut Vec<Effect>) {
    state.pending_problem = None;
    let path = state
        .form_drafts
        .get(&FormKind::Join)
        .and_then(|drafts| drafts.get("path"))
        .map_or("", String::as_str)
        .trim();
    let workspace = match state.join.workspace {
        WorkspaceMode::Create => None,
        WorkspaceMode::Adopt | WorkspaceMode::Path => {
            if path.is_empty() {
                state.notice =
                    Some("adopt/path mode needs a directory path — press e to enter it".to_owned());
                return;
            }
            Some(PathBuf::from(path))
        }
    };
    let participation = match state.join.participation {
        "virtual" => Participation::Virtual,
        "contest" => Participation::Contest,
        _ => Participation::Practice,
    };
    let division = state
        .join
        .division
        .as_deref()
        .and_then(|d| serde_json::from_value::<Division>(json!(d)).ok());
    let params = serde_json::to_value(proto::ContestJoinParams {
        slug: state.join.slug.clone(),
        id: None,
        kind: None,
        participation: Some(participation),
        division,
        workspace,
        account: None,
    })
    .unwrap_or(Value::Null);
    start_job(state, JobKind::Join, "contest.join", params, fx);
}

// -- daemon event stream (#504) ------------------------------------------------

/// [`issue_fetch`] without the in-flight notice — event-driven
/// refreshes must stay silent when an identical fetch is already
/// running, or a burst of events would spam the status line.
fn fetch_quiet(state: &mut State, method: &'static str, params: Value, fx: &mut Vec<Effect>) {
    let dedup = format!("{method}\u{1f}{params}");
    if state.active_actions.contains(&dedup) {
        return;
    }
    issue_fetch(state, method, params, fx);
}

/// [`alg_fetch`] variant that never notices on missing selection or
/// in-flight dedup — used by event-driven refreshes.
fn alg_fetch_quiet(state: &mut State, method: &'static str, extra: &Value, fx: &mut Vec<Effect>) {
    if let Some(params) = alg_params(state, extra) {
        fetch_quiet(state, method, params, fx);
    }
}

/// Issues an `events.after` resync for `after_seq` — silent while one
/// is already in flight.
fn issue_events_after(state: &mut State, after_seq: i64, fx: &mut Vec<Effect>) {
    fetch_quiet(
        state,
        proto::EVENTS_AFTER,
        json!({ "after_seq": after_seq, "limit": 500 }),
        fx,
    );
}

/// Applies one live daemon event: advances the durable seq cursor,
/// triggers an `events.after` resync when a gap is detected, then maps
/// the event kind onto targeted refreshes. Replayed entries
/// (`seq <= event_seq`) are ignored.
fn on_daemon_event(state: &mut State, topic: &str, envelope: &Value, fx: &mut Vec<Effect>) {
    let seq = envelope.get("seq").and_then(Value::as_i64);
    if let Some(seq) = seq {
        match state.event_seq {
            Some(last) if seq <= last => return,
            Some(last) if seq > last + 1 => {
                issue_events_after(state, last, fx);
            }
            _ => {}
        }
        state.event_seq = Some(seq);
    }
    let payload = envelope.get("payload").cloned().unwrap_or(Value::Null);
    daemon_event_refresh(state, topic, &payload, fx);
}

/// Whether a run-lifecycle event payload refers to the problem
/// selected on the Algorithm route. `problem` is the workspace dir
/// label, `task` the screen name; either may be absent.
fn daemon_event_matches_problem(state: &State, payload: &Value) -> bool {
    let Some(route) = alg_route(state) else {
        return false;
    };
    if route.problem.is_empty() {
        return false;
    }
    if payload.get("task").and_then(Value::as_str) == Some(route.problem.as_str())
        || payload.get("problem").and_then(Value::as_str) == Some(route.problem.as_str())
    {
        return true;
    }
    let dir = payload.get("problem").and_then(Value::as_str);
    algorithm_problems(state)
        .iter()
        .any(|entry| entry.task == route.problem && entry.dir.as_deref() == dir)
}

/// Maps a daemon event kind onto the refreshes the visible route
/// needs. Everything stays silent for unrelated routes/problems —
/// entering a route refetches its snapshot anyway.
fn daemon_event_refresh(state: &mut State, topic: &str, payload: &Value, fx: &mut Vec<Effect>) {
    if topic.starts_with("test.run.") || topic == "interactive.replay.finished" {
        // Watcher/recorded/manual runs all surface through
        // `algorithm.test.state`; the Tests tab renders its `run`
        // status (and inline report when small enough).
        if daemon_event_matches_problem(state, payload) {
            alg_fetch_quiet(state, "algorithm.test.state", &json!({}), fx);
        }
    } else if topic.starts_with("analysis.run.") {
        if daemon_event_matches_problem(state, payload) {
            alg_fetch_quiet(state, "source.analyze.state", &json!({}), fx);
        }
    } else if topic.starts_with("interactive.session.") {
        apply_interactive_session_event(state, topic, payload);
    } else if topic.starts_with("submission.") {
        refresh_submission_views(state, payload, fx);
    } else if topic.starts_with("evaluation.") {
        // Eval lifecycle for the selected experiment refreshes the
        // status poll target; other experiments stay untouched.
        if let Route::Heuristic(_) = state.route
            && let Some(experiment) = payload.get("experiment").and_then(Value::as_str)
        {
            let selected = state.eval_target.clone().or_else(|| heur_experiment(state));
            if selected.as_deref() == Some(experiment) {
                let scope = format!("exp:{experiment}");
                heur_fetch(
                    state,
                    &scope,
                    "heuristic.eval.status",
                    json!({ "experiment": experiment }),
                    fx,
                );
            }
        }
    }
}

/// Applies one `interactive.session.*` event payload to the
/// read-only session projection (#504). Events for other sessions
/// still merge (keyed by session id); a session ends `running` when a
/// terminal phase lands, and stale out-of-order phases never
/// downgrade a finished session.
fn apply_interactive_session_event(state: &mut State, topic: &str, payload: &Value) {
    use crate::tui::model::InteractiveSession;
    let phase = topic.rsplit('.').next().unwrap_or("");
    let state_name = match phase {
        "started" | "turn" => "running",
        "finished" => "finished",
        "failed" => "failed",
        _ => return,
    };
    let Some(id) = payload
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return;
    };
    let entry = state.interactive.entry(id.to_owned()).or_default();
    // A terminal phase is final — never regress to `running`.
    if matches!(entry.state.as_str(), "finished" | "failed") && state_name == "running" {
        return;
    }
    id.clone_into(&mut entry.id);
    if let Some(problem) = payload.get("problem").and_then(Value::as_str) {
        problem.clone_into(&mut entry.problem);
    }
    if let Some(task) = payload.get("task").and_then(Value::as_str) {
        task.clone_into(&mut entry.task);
    }
    state_name.clone_into(&mut entry.state);
    if let Some(verdict) = payload.get("verdict").filter(|v| !v.is_null()) {
        entry.verdict = Some(match verdict {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        });
    }
    if let Some(turns) = payload.get("turns").and_then(Value::as_u64) {
        entry.turns = usize::try_from(turns).ok();
    }
    if let Some(tail) = payload.get("tail").and_then(Value::as_array) {
        entry.tail = tail
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        entry.tail.truncate(InteractiveSession::TAIL_CAP);
    }
    if let Some(detail) = payload.get("detail").and_then(Value::as_str)
        && !detail.is_empty()
    {
        // The detail line carries the end reason/record path; keep it
        // as the verdict suffix when no structured verdict exists.
        if entry.verdict.is_none() {
            entry.verdict = Some(detail.to_owned());
        }
    }
}

/// Merges one `interactive.sessions` baseline entry (#504): the
/// daemon's latest observed payload per session id, in the same shape
/// as an `interactive.session.*` event payload. `started`/`turn`
/// phases restore an in-flight session; terminal phases restore the
/// finished record — full pre-connect history is not replayed.
fn apply_interactive_session_snapshot(state: &mut State, payload: &Value) {
    let phase = payload.get("phase").and_then(Value::as_str).unwrap_or("");
    let topic = match phase {
        "started" | "turn" => "interactive.session.started",
        "finished" => "interactive.session.finished",
        "failed" => "interactive.session.failed",
        _ => return,
    };
    apply_interactive_session_event(state, topic, payload);
}

/// `submission.*` events refresh the session-scoped submission list
/// (sidebar verdicts + Submissions tab) and the tracked submission's
/// status poll when the event names it.
fn refresh_submission_views(state: &mut State, payload: &Value, fx: &mut Vec<Effect>) {
    let session = match &state.route {
        Route::Algorithm(route) => route.owner.session_id().cloned(),
        Route::Heuristic(route) => Some(route.session.clone()),
        _ => None,
    };
    if let Some(session) = session
        && let Some(target) = state.targets.get(session.as_str())
    {
        fetch_quiet(
            state,
            "submit.list",
            json!({ "target": target.clone() }),
            fx,
        );
    }
    if let Some(id) = state.tracked_submission.clone()
        && payload.get("id").and_then(Value::as_str) == Some(id.as_str())
    {
        fetch_quiet(state, "submit.status", json!({ "id": id }), fx);
    }
}

/// Fetches the data the active route needs on entry. Called by
/// [`navigate`] and once at startup via [`bootstrap`].
fn enter_route(state: &mut State, fx: &mut Vec<Effect>) {
    match &state.route {
        Route::Home => {
            issue_fetch(state, "session.list", json!({}), fx);
            issue_fetch(state, "work_unit.list", json!({}), fx);
            issue_fetch(state, "auth.status", json!({}), fx);
        }
        Route::Discover { .. } => {
            issue_fetch(state, "contest.list", json!({}), fx);
            // Detail pane for the initial selection.
            maybe_fetch_contest_show(state, None, fx);
        }
        Route::Status => {
            issue_fetch(state, "ping", Value::Null, fx);
            issue_fetch(state, "auth.status", json!({}), fx);
            issue_fetch(state, "session.list", json!({}), fx);
        }
        Route::Algorithm(_) => {
            // Reconnect recovery: refresh the sidebar list and the
            // active tab for the same session/problem. Selection and
            // per-surface scroll state are untouched.
            if let Some(route) = alg_route(state) {
                if let Some(target) = state.targets.get(route.owner.key()).cloned() {
                    issue_fetch(state, "problem.list", json!({ "target": target }), fx);
                }
            }
            if let Some(id) = alg_route(state).and_then(|route| route.owner.session_id().cloned()) {
                issue_fetch_as(
                    state,
                    format!("session:{id}"),
                    "session.get",
                    json!({ "id": id }),
                    fx,
                );
            }
            alg_section_enter(state, fx);
        }
        Route::Heuristic(_) => heur_section_enter(state, fx),
    }
}

/// Issues the entry fetches for the initial route. The runtime calls
/// this once after [`State::new`] and executes the returned effects.
#[must_use]
#[cfg(test)]
pub fn bootstrap(state: &mut State) -> Vec<Effect> {
    let mut fx = Vec::new();
    enter_route(state, &mut fx);
    fx
}

/// Route change: bump generation so in-flight responses for the old
/// target become cache-only, clear the notice and reset overlay/edit.
fn navigate(state: &mut State, route: Route, fx: &mut Vec<Effect>) {
    if state.route == route {
        return;
    }
    state.route = route;
    state.bump_generation();
    state.notice = None;
    state.overlay = Overlay::None;
    state.edit = None;
    state.overlay_sel = 0;
    state.focus = Focus::Content;
    state.home_sel = 0;
    enter_route(state, fx);
}

// -- effects → daemon ---------------------------------------------------------

/// Cache key for a fetch: target + action.
fn cache_key(tag: &RequestTag) -> String {
    format!("{}:{}", tag.target, tag.action)
}

/// Issues a plain daemon call tagged with the current target/generation.
fn issue_fetch(state: &mut State, method: &'static str, params: Value, fx: &mut Vec<Effect>) {
    let target = state.route.target_key();
    issue_fetch_as(state, target, method, params, fx);
}

/// [`issue_fetch`] with an explicit cache/fetch target — heuristic
/// entity calls scope their cache key (`heuristic:{session}:exp:{id}`).
fn issue_fetch_as(
    state: &mut State,
    target: String,
    method: &'static str,
    params: Value,
    fx: &mut Vec<Effect>,
) {
    // Coalesce duplicate in-flight requests for the same method+params —
    // a second keypress while the daemon works must not double-execute,
    // but the same method for different slugs/targets still runs. The
    // suppression is silent: the pending call already owns the view's
    // loading state, and an IPC-method notice would linger as internal
    // jargon on the observation surface (#532).
    let dedup = format!("{method}\u{1f}{params}");
    if !state.active_actions.insert(dedup.clone()) {
        return;
    }
    let tag = RequestTag {
        dedup,
        ..RequestTag::new(target, method, state.generation)
    };
    // Mark the cache entry loading so views can render the contract's
    // Loading/Refreshing states instead of guessing from absence.
    let key = cache_key(&tag);
    let entry = state.cache.entry(key).or_insert_with(|| CacheEntry {
        tag: tag.clone(),
        state: LoadState::Empty,
    });
    entry.tag = tag.clone();
    entry.state = match entry.state.value() {
        Some(value) => LoadState::Refreshing(value.clone()),
        None => LoadState::Loading,
    };
    fx.push(Effect::Call {
        tag,
        method,
        params,
    });
}

/// Starts a job-tracked call: marks the job in-flight and registers the
/// action id so a second keypress cannot double-submit.
fn start_job(
    state: &mut State,
    kind: JobKind,
    method: &'static str,
    params: Value,
    fx: &mut Vec<Effect>,
) {
    let target = state.route.target_key();
    start_job_as(state, kind, target, method, params, fx);
}

/// [`start_job`] with an explicit cache/fetch target (heuristic scopes).
fn start_job_as(
    state: &mut State,
    kind: JobKind,
    target: String,
    method: &'static str,
    params: Value,
    fx: &mut Vec<Effect>,
) {
    if state.jobs.get(&kind).is_some_and(JobState::in_flight) {
        return; // in-flight suppression (contract: no double execution)
    }
    state.jobs.insert(kind, JobState::Submitting);
    issue_fetch_as(state, target, method, params, fx);
}

/// Cancels every in-flight job that the daemon contract supports; the
/// reducer only *requests* — terminal state still arrives via results.
fn cancel_jobs(state: &mut State, fx: &mut Vec<Effect>) {
    if let Some(run) = state.source_run.clone()
        && matches!(
            state.jobs.get(&JobKind::SourceAnalysis),
            Some(JobState::Running { .. })
        )
    {
        state
            .jobs
            .insert(JobKind::SourceAnalysis, JobState::Cancelling);
        issue_fetch(state, "source.analyze.cancel", json!({ "run": run }), fx);
    }
}

/// Applies a daemon response: cache always (monotonic in generation),
/// view-affecting state only when the tag is current.
fn apply_response(
    state: &mut State,
    tag: &RequestTag,
    result: Result<Value, String>,
    fx: &mut Vec<Effect>,
) {
    state.active_actions.remove(&tag.dedup);
    let key = cache_key(tag);
    let entry = state.cache.entry(key).or_insert_with(|| CacheEntry {
        tag: tag.clone(),
        state: LoadState::Empty,
    });
    // Monotonic guard: an older-generation response never overwrites a
    // newer cached value for the same key.
    if tag.generation < entry.tag.generation {
        return;
    }
    entry.tag = tag.clone();
    entry.state = match result {
        Ok(value) => LoadState::Ready(value),
        Err(reason) => LoadState::Failed {
            last: entry.state.value().cloned().map(Box::new),
            reason,
        },
    };
    // Current-generation responses may update route-level jobs/notices.
    if tag.is_current(state.generation) {
        on_current_response(state, tag, fx);
    }
}

/// Route-level bookkeeping for a current response: job completion,
/// resume chains, contest detail caching and user-facing notices.
#[allow(clippy::too_many_lines)]
fn on_current_response(state: &mut State, tag: &RequestTag, fx: &mut Vec<Effect>) {
    let cached = state.cache.get(&cache_key(tag)).map(|e| e.state.clone());
    let value = cached.as_ref().and_then(LoadState::value).cloned();
    match tag.action {
        "session.resolve" => {
            // Cache the ResolvedTarget for later problem-scoped calls,
            // then chain problem.list for algorithm sessions that have
            // no problem selected yet (resume flow).
            if let Some(ref target) = value {
                let session_key = match &state.route {
                    Route::Algorithm(route) => Some(route.owner.key().to_owned()),
                    Route::Heuristic(route) => Some(route.session.as_str().to_owned()),
                    _ => None,
                };
                let needs_problem_list = matches!(
                    &state.route,
                    Route::Algorithm(route) if route.problem.is_empty()
                );
                if let Some(key) = session_key {
                    state.targets.insert(key, target.clone());
                }
                if needs_problem_list {
                    issue_fetch(state, "problem.list", json!({ "target": target }), fx);
                }
            }
            // Heuristic submit preview: the resolved target completes
            // the first leg; selection+manifest were fetched in
            // parallel at `u`.
            if let Some(pending) = state.heur_submit.as_mut() {
                if pending.target.is_none() {
                    if let Some(target) = value.clone() {
                        pending.target = Some(target);
                    } else {
                        state.heur_submit = None;
                        state.notice = Some("cannot resolve submit target".to_owned());
                    }
                }
            }
            heur_submit_maybe_confirm(state, fx);
        }
        "heuristic.selection" | "heuristic.manifest" => {
            // Preview parts settle independently; failures degrade to
            // notes — the daemon re-validates pins at send time.
            if let Some(pending) = state.heur_submit.as_mut() {
                let failed = matches!(&cached, Some(LoadState::Failed { .. }));
                if tag.action == "heuristic.selection" {
                    pending.selection_done = true;
                    if let Some(v) = value.clone() {
                        pending.selection = Some(v);
                    }
                    if failed {
                        pending.notes.push("selection unavailable".to_owned());
                    }
                } else {
                    pending.manifest_done = true;
                    if let Some(v) = value.clone() {
                        pending.manifest = Some(v);
                    }
                    if failed {
                        pending.notes.push("manifest unavailable".to_owned());
                    }
                }
            }
            heur_submit_maybe_confirm(state, fx);
        }
        "heuristic.eval" => match &cached {
            Some(LoadState::Ready(v)) => {
                // The daemon returns the run target — the derived
                // `{id}-holdout` id for holdout evals; status polls
                // must use it.
                if let Some(target) = v["target"].as_str().map(str::to_owned) {
                    state.eval_target = Some(target);
                }
                if v["status"].as_str() == Some("completed") {
                    state.jobs.insert(JobKind::Evaluation, JobState::Terminal);
                    state.notice = Some("evaluation: nothing to run".to_owned());
                } else {
                    state.jobs.insert(
                        JobKind::Evaluation,
                        JobState::Running {
                            completed: None,
                            total: None,
                        },
                    );
                }
            }
            Some(LoadState::Failed { reason, .. }) => {
                state.jobs.insert(
                    JobKind::Evaluation,
                    JobState::Failed {
                        reason: reason.clone(),
                    },
                );
                state.notice = Some(format!("eval failed: {reason}"));
            }
            _ => {}
        },
        "heuristic.eval.status" => {
            if let Some(v) = &value {
                let status = v["status"].as_str().unwrap_or("");
                let terminal = matches!(status, "completed" | "failed" | "cancelled");
                if terminal {
                    state.jobs.insert(JobKind::Evaluation, JobState::Terminal);
                    let completed = v["counts"]["completed"].as_u64().unwrap_or(0);
                    let total = v["counts"]["total"].as_u64().unwrap_or(0);
                    state.notice = Some(format!("evaluation {status}: {completed}/{total}"));
                } else if state
                    .jobs
                    .get(&JobKind::Evaluation)
                    .is_some_and(JobState::in_flight)
                {
                    state.jobs.insert(
                        JobKind::Evaluation,
                        JobState::Running {
                            completed: v["counts"]["completed"]
                                .as_u64()
                                .map(|v| usize::try_from(v).unwrap_or(usize::MAX)),
                            total: v["counts"]["total"]
                                .as_u64()
                                .map(|v| usize::try_from(v).unwrap_or(usize::MAX)),
                        },
                    );
                }
            }
        }
        "heuristic.eval.cancel" => {
            // Terminal state still arrives via eval.status polls.
            if matches!(cached, Some(LoadState::Failed { .. })) {
                state.jobs.insert(
                    JobKind::Evaluation,
                    JobState::Failed {
                        reason: String::new(),
                    },
                );
            }
        }
        "heuristic.promote" => match &cached {
            Some(LoadState::Ready(v)) => {
                let candidate = v["candidate"]
                    .as_str()
                    .or_else(|| v["promotion"]["candidate"].as_str())
                    .unwrap_or("?");
                state.notice = Some(format!("promoted {candidate} to baseline"));
                // Refresh the experiment list so the sidebar shows the
                // new promoted marker.
                if let Route::Heuristic(route) = &state.route {
                    let session = route.session.as_str().to_owned();
                    heur_fetch(
                        state,
                        "",
                        "heuristic.experiments",
                        json!({ "session": session }),
                        fx,
                    );
                }
            }
            Some(LoadState::Failed { reason, .. }) => {
                state.notice = Some(format!("promote failed: {reason}"));
            }
            _ => {}
        },
        "heuristic.submit" => match &cached {
            Some(LoadState::Ready(v)) => {
                state.jobs.insert(
                    JobKind::SubmitHeuristic,
                    JobState::Running {
                        completed: None,
                        total: None,
                    },
                );
                if let Some(id) = v["submission"]["id"].as_str().map(str::to_owned) {
                    state.tracked_submission = Some(id.clone());
                    issue_fetch(state, "submit.status", json!({ "id": id }), fx);
                } else {
                    state
                        .jobs
                        .insert(JobKind::SubmitHeuristic, JobState::Terminal);
                    state.notice = Some("submitted (id unknown)".to_owned());
                }
            }
            Some(LoadState::Failed { reason, .. }) => {
                state.jobs.insert(
                    JobKind::SubmitHeuristic,
                    JobState::Failed {
                        reason: reason.clone(),
                    },
                );
                state.notice = Some(format!("submit failed: {reason}"));
            }
            _ => {}
        },
        "heuristic.toolsets.prepare" => match &cached {
            Some(LoadState::Ready(v)) => {
                let id = v["toolset"]["id"].as_str().unwrap_or("?");
                state.notice = Some(format!("toolset ready: {id}"));
                heur_fetch(state, "", "heuristic.toolsets.list", json!({}), fx);
            }
            Some(LoadState::Failed { reason, .. }) => {
                state.notice = Some(format!("toolset prepare failed: {reason}"));
            }
            _ => {}
        },
        "heuristic.seeds.define" => match &cached {
            Some(LoadState::Ready(v)) => {
                let id = v["id"].as_str().unwrap_or("?");
                let count = v["entries"].as_array().map_or(0, Vec::len);
                state.notice = Some(format!("seed set defined: {id} ({count} seeds)"));
                if let Some(toolset) = v["toolset"].as_str().map(str::to_owned) {
                    let scope = format!("toolset:{toolset}");
                    heur_fetch(
                        state,
                        &scope,
                        "heuristic.seeds.list",
                        json!({ "toolset": toolset }),
                        fx,
                    );
                }
            }
            Some(LoadState::Failed { reason, .. }) => {
                state.notice = Some(format!("seed define failed: {reason}"));
            }
            _ => {}
        },
        "heuristic.experiments.define" => match &cached {
            Some(LoadState::Ready(v)) => {
                let id = v["experiment"]["id"].as_str().unwrap_or("?").to_owned();
                state.notice = Some(format!("experiment defined: {id}"));
                if let Route::Heuristic(route) = &mut state.route {
                    route.experiment = Some(id.clone());
                }
                if let Route::Heuristic(route) = &state.route {
                    let session = route.session.as_str().to_owned();
                    heur_fetch(
                        state,
                        "",
                        "heuristic.experiments",
                        json!({ "session": session }),
                        fx,
                    );
                }
            }
            Some(LoadState::Failed { reason, .. }) => {
                state.notice = Some(format!("experiment define failed: {reason}"));
            }
            _ => {}
        },
        "problem.list" => {
            // Resume lands on the first problem of the session; any
            // problem selection then pulls the statement + verdicts.
            // A pending Get-problem request wins over the first task.
            let mut landed = false;
            if let (Some(list), Route::Algorithm(route)) = (&value, &mut state.route) {
                if route.problem.is_empty() {
                    let pending = state.pending_problem.take();
                    let pick = |wanted: Option<&str>| {
                        list["problems"].as_array().and_then(|problems| {
                            problems.iter().find_map(|p| {
                                let task = p["task"].as_str().or_else(|| p["name"].as_str())?;
                                (wanted.is_none_or(|w| {
                                    task == w
                                        || task.ends_with(&format!("_{w}"))
                                        || w.ends_with(&format!("_{task}"))
                                }))
                                .then(|| task.to_owned())
                            })
                        })
                    };
                    if let Some(task) = pick(pending.as_deref()).or_else(|| pick(None)) {
                        route.problem = task;
                        landed = true;
                    }
                }
            }
            if landed {
                // Same auto-prepare ensure as `select_problem` (VR06) —
                // `alg_section_enter` issues the `spec.get` itself.
                alg_section_enter(state, fx);
            }
        }
        "session.get" => {
            if tag.target.starts_with("session:") {
                return;
            }
            let intent = state.session_get_intent.take();
            match (intent, &value, &cached) {
                (Some(SessionGetIntent::Editor { dir }), Some(record), _) => {
                    let Some(root) = record["workspace_root"].as_str() else {
                        state.notice = Some(
                            "session has no workspace_root — cannot locate the solution file"
                                .to_owned(),
                        );
                        return;
                    };
                    let file = session_solution_source(&PathBuf::from(root), &dir);
                    fx.push(Effect::Editor { path: file });
                }
                (Some(SessionGetIntent::SubmitSource { dir, task }), Some(record), _) => {
                    let Some(root) = record["workspace_root"].as_str() else {
                        state.notice = Some(
                            "session has no workspace_root — cannot locate the source file"
                                .to_owned(),
                        );
                        return;
                    };
                    let workspace_root = PathBuf::from(root);
                    let source = session_source_candidates(&workspace_root, &dir)
                        .into_iter()
                        .find(|p| p.is_file());
                    match source {
                        Some(source) => {
                            if let Route::Algorithm(route) = &state.route
                                && let Some(session) = route.owner.session_id().cloned()
                            {
                                state.submit_source = Some(SubmitSourcePending { source, task });
                                let source = state.submit_source.as_ref().map(|p| p.source.clone());
                                issue_fetch(
                                    state,
                                    "session.resolve_submit",
                                    serde_json::to_value(ac_session::resolve::SubmitRequest {
                                        session: Some(session),
                                        source,
                                        cwd: None,
                                        editing_file: None,
                                    })
                                    .unwrap_or(Value::Null),
                                    fx,
                                );
                            }
                        }
                        None => {
                            state.notice = Some(format!(
                                "no source file under {} — create the unit source first",
                                workspace_root.join(&dir).display()
                            ));
                        }
                    }
                }
                (Some(_), _, Some(LoadState::Failed { reason, .. })) => {
                    state.notice = Some(format!("session.get failed: {reason}"));
                }
                _ => {}
            }
        }
        "session.resolve_submit" => {
            // Wrap the resolved SubmitTarget with language/problem
            // overrides into `submit.preview` params (legacy parity).
            let pending = state.submit_source.take();
            match (&value, pending) {
                (Some(target), Some(pending)) => {
                    let language = crate::cli::language_for_path(&pending.source)
                        .unwrap_or("rust")
                        .to_owned();
                    let decoded: Result<ac_session::resolve::SubmitTarget, _> =
                        serde_json::from_value(target.clone());
                    match decoded {
                        Ok(target) => {
                            let params = serde_json::to_value(proto::SubmitParams {
                                target: proto::SubmitTargetSelector::Session(target),
                                language,
                                problem: Some(pending.task.clone()),
                                expected_sha256: None,
                                expected_byte_length: None,
                                intent: None,
                                confirm_override: false,
                            })
                            .unwrap_or(Value::Null);
                            state.submit_params = Some(params.clone());
                            issue_fetch(state, "submit.preview", params, fx);
                        }
                        Err(err) => {
                            state.notice = Some(format!("cannot decode submit target: {err}"));
                        }
                    }
                }
                (_, Some(_)) => {
                    state.notice = Some("cannot resolve submit target".to_owned());
                }
                _ => {}
            }
        }
        "submit.preview" => match &cached {
            Some(LoadState::Ready(v)) => {
                // Preview lands → confirm overlay gates the actual send.
                // Pin the confirmed fingerprint into the params reused by
                // submit.send; the daemon refuses changed bytes.
                if let Some(params) = state.submit_params.as_mut() {
                    params["expected_sha256"] = v["submission"]["source"]["sha256"].clone();
                    params["expected_byte_length"] =
                        v["submission"]["source"]["byte_length"].clone();
                }
                // #504: an async preview completion must not steal focus —
                // when another overlay is already open the confirm gate is
                // deferred to the notice line instead of replacing it.
                if state.overlay == Overlay::None {
                    let problem = alg_route(state)
                        .map(|r| r.problem.clone())
                        .unwrap_or_default();
                    state.pre_overlay_focus = state.focus;
                    state.focus = Focus::Overlay;
                    state.overlay = Overlay::Confirm(ConfirmKind::SubmitAlgorithm { problem });
                    state.overlay_sel = 0;
                    state.pending_confirm = Some(action::ALG_SUBMIT);
                    state.notice = Some(view::submit_preview_summary(v));
                } else {
                    state.notice = Some(format!(
                        "{} — press u to review the submit confirmation",
                        view::submit_preview_summary(v)
                    ));
                }
            }
            Some(LoadState::Failed { reason, .. }) => {
                state.submit_params = None;
                state.notice = Some(if reason.contains("authentication") {
                    // VR07: the next action leads so width truncation
                    // can never cut it off; the daemon reason tail is
                    // what gets elided.
                    let reason = crate::tui::ui::width::sanitize(reason);
                    let short = crate::tui::ui::width::truncate(&reason, 48, "…");
                    format!("sign in via Status (i), then submit again — {short}")
                } else {
                    format!("submit preview failed: {reason}")
                });
            }
            _ => {}
        },
        "submit.send" => match &cached {
            Some(LoadState::Ready(v)) => {
                state.jobs.insert(
                    JobKind::SubmitAlgorithm,
                    JobState::Running {
                        completed: None,
                        total: None,
                    },
                );
                if let Some(id) = v["submission"]["id"].as_str().map(str::to_owned) {
                    state.tracked_submission = Some(id.clone());
                    issue_fetch(state, "submit.status", json!({ "id": id }), fx);
                } else {
                    state
                        .jobs
                        .insert(JobKind::SubmitAlgorithm, JobState::Terminal);
                    state.notice = Some("submitted (id unknown)".to_owned());
                }
            }
            Some(LoadState::Failed { reason, .. }) => {
                state.jobs.insert(
                    JobKind::SubmitAlgorithm,
                    JobState::Failed {
                        reason: reason.clone(),
                    },
                );
                state.submit_params = None;
                state.notice = Some(format!("submit failed: {reason}"));
            }
            _ => {}
        },
        "submit.status" => {
            // Poll chain: non-terminal states re-issue the status call;
            // terminal states settle the job and refresh the list. The
            // in-flight submit job kind decides which slot settles —
            // algorithm and heuristic submissions share the pipeline.
            if let Some(v) = &value {
                let state_name = v["submission"]["state"].as_str().unwrap_or("");
                let terminal = matches!(state_name, "final" | "not_accepted");
                let alg_flight = state
                    .jobs
                    .get(&JobKind::SubmitAlgorithm)
                    .is_some_and(JobState::in_flight);
                let heur_flight = state
                    .jobs
                    .get(&JobKind::SubmitHeuristic)
                    .is_some_and(JobState::in_flight);
                if terminal {
                    let kind = if alg_flight {
                        JobKind::SubmitAlgorithm
                    } else {
                        JobKind::SubmitHeuristic
                    };
                    state.jobs.insert(kind, JobState::Terminal);
                    let verdict = v["submission"]["verdict"].as_str().unwrap_or("?");
                    state.notice = Some(format!("submission {state_name}: {verdict}"));
                    if let Some(params) = alg_submit_list_params(state) {
                        issue_fetch(state, "submit.list", params, fx);
                    }
                    if let Route::Heuristic(route) = &state.route {
                        if let Some(experiment) = route.experiment.clone() {
                            let scope = format!("exp:{experiment}");
                            heur_fetch(
                                state,
                                &scope,
                                "heuristic.submissions",
                                json!({ "experiment": experiment }),
                                fx,
                            );
                        }
                    }
                } else if alg_flight || heur_flight || state.tracked_submission.is_some() {
                    let id = v["submission"]["id"]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| state.tracked_submission.clone());
                    if let Some(id) = id {
                        issue_fetch(state, "submit.status", json!({ "id": id }), fx);
                    }
                }
            }
        }
        "spec.get" => {
            // VR06 auto-prepare: a missing persisted spec triggers one
            // `spec.build` per problem — after it lands, the daemon
            // save watcher queues source analysis with no further
            // user action. Other spec.get failures stay visible in the
            // Spec tab and do not retry behind the user's back.
            if matches!(&cached, Some(LoadState::Failed { .. }))
                && let Route::Algorithm(route) = &state.route
                && !route.problem.is_empty()
            {
                let key = format!("{}:{}", alg_target_key(route), route.problem);
                if state.auto_spec_built.insert(key) {
                    alg_job(state, JobKind::SpecBuild, "spec.build", &json!({}), fx);
                }
            }
        }
        "source.analyze.state" => {
            // VR06: adopt the daemon-recorded analysis generation so
            // auto-queued runs (save watcher / auto-prepare) render and
            // poll through the same status→report machinery as runs
            // this client submitted itself.
            if let Some(v) = &value {
                // Adopt only live runs: a terminal recorded generation
                // must not be re-adopted — the status handler clears
                // `source_run` on settle, so re-adoption would loop
                // status→state refetches forever.
                let run = v["run"]["run"]
                    .as_str()
                    .filter(|_| v["run"]["status"].as_str() == Some("running"))
                    .map(str::to_owned);
                let interactive = state.source_run.is_some()
                    || state
                        .jobs
                        .get(&JobKind::SourceAnalysis)
                        .is_some_and(JobState::in_flight);
                if let Some(run) = run
                    && !interactive
                    && state.source_run.as_deref() != Some(run.as_str())
                {
                    state.source_run = Some(run.clone());
                    state.jobs.insert(
                        JobKind::SourceAnalysis,
                        JobState::Running {
                            completed: None,
                            total: None,
                        },
                    );
                    issue_fetch(state, "source.analyze.status", json!({ "run": run }), fx);
                }
                // A recorded generation that already settled still owes
                // the view its status lines and report payload — fetch
                // `source.analyze.status` once. The terminal-status
                // handler refetches this state doc, so skip when the
                // cache already holds this run's status.
                if !interactive
                    && let Some(run_id) = v["run"]["run"].as_str()
                    && matches!(
                        v["run"]["status"].as_str(),
                        Some("finished" | "failed" | "blocked" | "cancelled" | "timed_out")
                    )
                    && cached_value(state, &state.route.target_key(), "source.analyze.status")
                        .and_then(|s| s["run"].as_str().map(str::to_owned))
                        .as_deref()
                        != Some(run_id)
                {
                    issue_fetch(state, "source.analyze.status", json!({ "run": run_id }), fx);
                }
            }
        }
        "source.analyze" => match &cached {
            Some(LoadState::Ready(v)) => {
                // Submit accepted — the run id drives the status poll.
                state.jobs.insert(
                    JobKind::SourceAnalysis,
                    JobState::Running {
                        completed: None,
                        total: None,
                    },
                );
                if let Some(run) = v["run"].as_str().map(str::to_owned) {
                    state.source_run = Some(run.clone());
                    issue_fetch(state, "source.analyze.status", json!({ "run": run }), fx);
                }
            }
            Some(LoadState::Failed { reason, .. }) => {
                state.jobs.insert(
                    JobKind::SourceAnalysis,
                    JobState::Failed {
                        reason: reason.clone(),
                    },
                );
            }
            _ => {}
        },
        "source.analyze.cancel" => {
            if let Some(LoadState::Failed { reason, .. }) = cached {
                state.notice = Some(format!("cancel failed: {reason}"));
                state.jobs.insert(
                    JobKind::SourceAnalysis,
                    JobState::Running {
                        completed: None,
                        total: None,
                    },
                );
            }
        }
        "source.analyze.status" => {
            if let Some(v) = &value {
                let status = v["status"].as_str().unwrap_or("");
                let terminal = matches!(
                    status,
                    "finished" | "failed" | "blocked" | "cancelled" | "timed_out"
                );
                if terminal {
                    state
                        .jobs
                        .insert(JobKind::SourceAnalysis, JobState::Terminal);
                    // The notice reports a transition the user just
                    // watched; a passive status fetch for an
                    // already-settled run on view entry would only
                    // echo the `analysis <state>` word the Analysis
                    // section already renders (#532).
                    let tracked = state.source_run.is_some()
                        && state.source_run.as_deref() == v["run"].as_str();
                    state.source_run = None;
                    if tracked {
                        state.notice = Some(match status {
                            "finished" => "analysis finished".to_owned(),
                            other => format!("analysis {other}"),
                        });
                    }
                    // The pipeline view (`source.analyze.state`) is only
                    // fetched on tab entry; without a refetch its
                    // automation/analysis lines keep showing the last
                    // pre-terminal phase ("queued…") next to a finished
                    // run — the contradictory-state defect from review-3.
                    alg_fetch(state, "source.analyze.state", &json!({}), fx);
                    // Oversized reports arrive via paged fetch (#265).
                    if status == "finished"
                        && v["report"].is_null()
                        && v["report_bytes"].as_u64().unwrap_or(0) > 0
                    {
                        if let Some(run) = v["run"].as_str().map(str::to_owned) {
                            let tag = RequestTag::new(
                                state.route.target_key(),
                                "source.analyze.report",
                                state.generation,
                            );
                            fx.push(Effect::CallReport { tag, run });
                        }
                    }
                } else if state
                    .jobs
                    .get(&JobKind::SourceAnalysis)
                    .is_some_and(JobState::in_flight)
                {
                    if let Some(run) = v["run"].as_str().map(str::to_owned) {
                        issue_fetch(state, "source.analyze.status", json!({ "run": run }), fx);
                    }
                }
            }
        }
        "problem.copy" => match &cached {
            Some(LoadState::Ready(v)) => {
                if let Some(text) = v["text"].as_str() {
                    fx.push(Effect::Clipboard {
                        text: text.to_owned(),
                    });
                    state.notice = Some("copied to clipboard".to_owned());
                }
            }
            Some(LoadState::Failed { reason, .. }) => {
                state.notice = Some(format!("copy failed: {reason}"));
            }
            _ => {}
        },
        "problem.samples" => match &cached {
            Some(LoadState::Ready(_)) => {
                state.jobs.insert(JobKind::Samples, JobState::Terminal);
                state.notice = Some("samples synced".to_owned());
            }
            Some(LoadState::Failed { reason, .. }) => {
                state.jobs.insert(
                    JobKind::Samples,
                    JobState::Failed {
                        reason: reason.clone(),
                    },
                );
            }
            _ => {}
        },
        "contest.show" => {
            // Index by the slug inside the payload so the detail pane
            // and join wizard can look it up regardless of which route
            // issued the fetch.
            if let Some(slug) = value
                .as_ref()
                .and_then(|v| v["slug"].as_str().map(str::to_owned))
            {
                if let Some(v) = &value {
                    state.contest_details.insert(slug, v.clone());
                }
            }
        }
        "contest.join" => match &cached {
            Some(LoadState::Ready(v)) => {
                state.jobs.insert(JobKind::Join, JobState::Terminal);
                if let Some(id) = v["session"]["id"].as_str() {
                    open_session(
                        state,
                        SessionId::new(id.to_owned()),
                        v["session"]["kind"].as_str() == Some("heuristic"),
                        fx,
                    );
                }
                state.notice = Some(view::join_summary(v));
            }
            Some(LoadState::Failed { reason, .. }) => {
                state.jobs.insert(
                    JobKind::Join,
                    JobState::Failed {
                        reason: reason.clone(),
                    },
                );
                state.notice = Some(if reason.contains("authentication required") {
                    format!("{reason} — press i on Status to sign in, then join again")
                } else {
                    reason.clone()
                });
            }
            _ => {}
        },
        "algorithm.test" | "eval.start" | "spec.build" | "max.solve" | "io.generate" => {
            let kind = match tag.action {
                "algorithm.test" => JobKind::Test,
                "eval.start" => JobKind::Evaluation,
                "spec.build" => JobKind::SpecBuild,
                "max.solve" => JobKind::MaxSolve,
                _ => JobKind::IoGenerate,
            };
            match cached {
                Some(LoadState::Ready(_)) => {
                    state.jobs.insert(kind, JobState::Terminal);
                    // VR06: a successful auto `spec.build` refreshes the
                    // Spec tab and re-reads the automation state so the
                    // newly queued analysis run appears without waiting
                    // for the next tab entry.
                    if kind == JobKind::SpecBuild && alg_route(state).is_some() {
                        alg_fetch(state, "spec.get", &json!({}), fx);
                        alg_fetch(state, "source.analyze.state", &json!({}), fx);
                    }
                    // #504: async test completion must not steal
                    // selection/scroll — the Tests surface keeps the
                    // user's position; the report refresh is enough.
                }
                Some(LoadState::Failed { reason, .. }) => {
                    state.jobs.insert(kind, JobState::Failed { reason });
                }
                _ => {}
            }
        }
        // -- event-log resync (#504) --------------------------------------
        proto::INTERACTIVE_SESSIONS => {
            // Post-start baseline: restore in-flight (and recently
            // finished) manual interactive sessions a late-connecting
            // TUI never saw live events for.
            if let Some(sessions) = value.as_ref().and_then(|v| v["sessions"].as_array()) {
                for payload in sessions {
                    apply_interactive_session_snapshot(state, payload);
                }
            }
        }
        proto::EVENTS_LATEST => {
            // Baseline the durable seq cursor once per (re)connect; live
            // events already applied keep the cursor ahead via `max`.
            if let Some(latest) = value.as_ref().and_then(|v| v["latest"].as_i64()) {
                state.event_seq = Some(state.event_seq.map_or(latest, |cur| cur.max(latest)));
            }
        }
        proto::EVENTS_AFTER => {
            // Snapshot recovery: advance the cursor over the replayed
            // range, then refresh the current route once — per-event
            // mapping already ran for live events, and `enter_route`
            // refetches every visible snapshot.
            if let Some(entries) = value.as_ref().and_then(|v| v["events"].as_array()) {
                for entry in entries {
                    let topic = entry["kind"].as_str().unwrap_or("");
                    let payload = entry.get("payload").cloned().unwrap_or(Value::Null);
                    if let Some(seq) = entry["seq"].as_i64() {
                        state.event_seq = Some(state.event_seq.map_or(seq, |cur| cur.max(seq)));
                        daemon_event_refresh(state, topic, &payload, fx);
                    }
                }
            }
            if let Some(latest) = value.as_ref().and_then(|v| v["latest"].as_i64()) {
                state.event_seq = Some(state.event_seq.map_or(latest, |cur| cur.max(latest)));
            }
            enter_route(state, fx);
        }
        _ => {}
    }
    let _ = fx;
}

// -- runtime -----------------------------------------------------------------

struct PendingCall {
    tag: RequestTag,
    method: &'static str,
    issued_at: Instant,
}

/// Failure detail kept by the runtime so a lost daemon connection can
/// be distinguished from a method-level error (the latter must not
/// trigger reconnection churn).
#[derive(Debug)]
struct CallFailure {
    message: String,
    recoverable: bool,
}

/// Executes [`Effect`]s against the daemon and feeds results back as
/// events. Owns the client, worker threads and the pending table — the
/// reducer stays pure.
pub struct Runtime {
    client: Option<Client>,
    pending: HashMap<u64, PendingCall>,
    next_call: u64,
    results: Receiver<(u64, Result<Value, CallFailure>)>,
    result_tx: Sender<(u64, Result<Value, CallFailure>)>,
    /// Daemon event subscription (#504): one forwarder per client
    /// pushes `(topic, envelope)` pairs the drain loop reduces as
    /// [`Event::DaemonNotification`].
    events: Receiver<(String, Value)>,
    events_tx: Sender<(String, Value)>,
    /// Reconnect plumbing mirrors the previous TUI: `client::connect`
    /// is injectable for tests.
    connect: std::sync::Arc<dyn Fn() -> Result<Client, CommandError> + Send + Sync>,
    connect_tx: Sender<Result<Client, String>>,
    connect_result: Receiver<Result<Client, String>>,
    reconnecting: bool,
    /// Throttle: earliest instant for the next reconnect attempt.
    next_reconnect: Option<Instant>,
}

impl Runtime {
    /// Starts daemon connection in the background so the first Home
    /// frame does not wait for spawn-on-demand IPC setup.
    #[must_use]
    pub fn connecting() -> Self {
        let mut runtime = Self::with_client(None);
        runtime.start_reconnect();
        runtime
    }

    fn with_client(client: Option<Client>) -> Self {
        let (result_tx, results) = channel();
        let (connect_tx, connect_result) = channel();
        let (events_tx, events) = channel();
        if let Some(client) = &client {
            // Test/diagnostic clients subscribe eagerly; the production
            // path arms the stream when the connect result lands.
            Self::spawn_event_forwarder(client, &events_tx);
        }
        Self {
            client,
            pending: HashMap::new(),
            next_call: 0,
            results,
            result_tx,
            events,
            events_tx,
            connect: std::sync::Arc::new(client::connect),
            connect_tx,
            connect_result,
            reconnecting: false,
            next_reconnect: None,
        }
    }

    /// Spawns the subscription forwarder for `client`: every live
    /// event-log notification becomes a `(topic, payload)` pair on the
    /// runtime channel. The stream ends (and the thread exits) when the
    /// connection drops; a reconnect arms a fresh subscription.
    fn spawn_event_forwarder(client: &Client, tx: &Sender<(String, Value)>) {
        // Subscribe on the worker, not the drain thread: the ack
        // round-trip must never stall the UI loop.
        let client = client.clone();
        let tx = tx.clone();
        thread::spawn(move || {
            let Ok(mut stream) = client.subscribe() else {
                return;
            };
            while let Some(event) = stream.recv() {
                if tx.send((event.topic, event.payload)).is_err() {
                    return;
                }
            }
        });
    }

    /// Read-side IPC and reconnect completions need the active poll cadence too.
    pub fn has_pending_response(&self) -> bool {
        !self.pending.is_empty() || self.reconnecting
    }

    /// Executes effects. Local effects (clipboard/browser/editor/notice/
    /// theme) are handled by the caller's adapter layer; this method only
    /// owns daemon calls and returns the effects it did NOT consume.
    pub fn dispatch_daemon(&mut self, effects: Vec<Effect>) -> Vec<Effect> {
        let mut rest = Vec::new();
        for effect in effects {
            match effect {
                Effect::Call {
                    tag,
                    method,
                    params,
                } => {
                    if self.client.is_some() {
                        self.spawn_call(tag, method, params, None);
                    }
                }
                Effect::CallReport { tag, run } => {
                    if self.client.is_some() {
                        self.spawn_call(tag, "source.analyze.report", json!({}), Some(run));
                    }
                }
                other => rest.push(other),
            }
        }
        rest
    }

    fn spawn_call(
        &mut self,
        tag: RequestTag,
        method: &'static str,
        params: Value,
        report_run: Option<String>,
    ) {
        let id = self.next_call;
        self.next_call += 1;
        self.pending.insert(
            id,
            PendingCall {
                tag,
                method,
                issued_at: Instant::now(),
            },
        );
        let Some(client) = self.client.clone() else {
            self.pending.remove(&id);
            return;
        };
        let tx = self.result_tx.clone();
        thread::spawn(move || {
            let result = match report_run {
                Some(run) => {
                    client::source_analyze_report(&client, &run).map_err(|err| CallFailure {
                        recoverable: matches!(err, CommandError::Unavailable(_)),
                        message: err.to_string(),
                    })
                }
                None => client.call(method, params).map_err(|err| {
                    let mapped = CommandError::from_call(method, err);
                    CallFailure {
                        recoverable: matches!(mapped, CommandError::Unavailable(_)),
                        message: mapped.to_string(),
                    }
                }),
            };
            let _ = tx.send((id, result));
        });
    }

    /// Starts one throttled reconnect attempt on a worker. `connect`
    /// spawns the daemon on demand, so a recovered endpoint is picked
    /// up without restarting the TUI. Concurrent attempts are
    /// suppressed; a failure schedules the next try, never a busy loop.
    fn start_reconnect(&mut self) {
        if self.reconnecting {
            return;
        }
        self.reconnecting = true;
        self.next_reconnect = None;
        let connect = std::sync::Arc::clone(&self.connect);
        let tx = self.connect_tx.clone();
        thread::spawn(move || {
            let result = connect().map_err(|err| err.to_string());
            let _ = tx.send(result);
        });
    }

    /// Drains completed calls into reducer events. Also expires calls
    /// past [`CALL_TIMEOUT`] — the worker may still deliver later; with
    /// no pending entry its result is dropped. Returns `true` when the
    /// reducer state changed (a result landed or a call expired) so the
    /// caller knows a redraw is due even without a key event.
    pub fn drain(&mut self, state: &mut State, fx_out: &mut Vec<Effect>) -> bool {
        let mut touched = false;
        let now = Instant::now();
        // Reconnect completion: swap in the fresh client and let the
        // reducer re-fetch the current route. Failures wait for the
        // throttle window before the next attempt.
        while let Ok(result) = self.connect_result.try_recv() {
            self.reconnecting = false;
            touched = true;
            match result {
                Ok(client) => {
                    self.client = Some(client.clone());
                    Self::spawn_event_forwarder(&client, &self.events_tx);
                    self.next_reconnect = None;
                    // Calls issued while disconnected are intentionally
                    // dropped. Clear their dedup markers and re-enter the
                    // current route once the link is ready.
                    state.active_actions.clear();
                    let mut fx = reduce(state, Event::Link(Link::Connected));
                    fx_out.append(&mut fx);
                }
                Err(reason) => {
                    self.next_reconnect = Some(now + Duration::from_secs(2));
                    let mut fx = reduce(state, Event::Link(Link::Down { reason }));
                    fx_out.append(&mut fx);
                }
            }
        }
        if matches!(state.link, Link::Down { .. })
            && !self.reconnecting
            && self.next_reconnect.is_none_or(|at| now >= at)
        {
            self.start_reconnect();
            if !matches!(state.link, Link::Reconnecting) {
                let mut fx = reduce(state, Event::Link(Link::Reconnecting));
                fx_out.append(&mut fx);
            }
        }
        let expired: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, p)| now.duration_since(p.issued_at) >= CALL_TIMEOUT)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            if let Some(p) = self.pending.remove(&id) {
                touched = true;
                state.active_actions.remove(&p.tag.dedup);
                fx_out.push(Effect::Notice {
                    text: format!(
                        "{} timed out after {}s; the daemon may still be working",
                        p.method,
                        CALL_TIMEOUT.as_secs()
                    ),
                });
            }
        }
        while let Ok((id, result)) = self.results.try_recv() {
            if let Some(p) = self.pending.remove(&id) {
                touched = true;
                let result = match result {
                    Ok(value) => Ok(value),
                    Err(failure) => {
                        if failure.recoverable {
                            // Connection-level failure: surface it and
                            // start recovery. The target/generation stay
                            // put so the post-reconnect refetch restores
                            // the same problem/experiment.
                            let mut fx = reduce(
                                state,
                                Event::Link(Link::Down {
                                    reason: failure.message.clone(),
                                }),
                            );
                            fx_out.append(&mut fx);
                            self.start_reconnect();
                        }
                        Err(failure.message)
                    }
                };
                // Route the result through the reducer so cache/generation
                // rules apply uniformly. Chained effects (follow-up
                // fetches, status polls) must reach the caller — dropping
                // them would strand every multi-call flow.
                let mut fx = reduce(state, Event::DaemonResult { tag: p.tag, result });
                fx_out.append(&mut fx);
            }
        }
        // Live daemon events (#504): pushed by the subscription
        // forwarder; each becomes a reducer event so gap detection and
        // refresh mapping stay in the pure reducer.
        while let Ok((topic, payload)) = self.events.try_recv() {
            touched = true;
            let mut fx = reduce(state, Event::DaemonNotification { topic, payload });
            fx_out.append(&mut fx);
        }
        touched
    }
}

#[cfg(test)]
#[allow(clippy::assert_is_empty)]
mod tests {
    use super::*;
    use crate::tui::model::{AlgSection, AlgorithmRoute, AnalysisSub, SurfaceState};
    use ac_session::session::SessionId;
    use crossterm::event::KeyEvent;

    fn key(code: KeyCode, mods: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new(code, mods))
    }

    fn char_key(c: char) -> Event {
        key(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> Event {
        key(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn state_at_home() -> State {
        State::new(Size {
            width: 120,
            height: 36,
        })
    }

    fn alg_state(section: AlgSection, sub: AnalysisSub) -> State {
        let mut state = state_at_home();
        state.route = Route::Algorithm(Box::new(AlgorithmRoute {
            owner: AlgorithmOwner::Session(SessionId::new("s-1")),
            problem: "C".to_owned(),
            section,
            analysis: sub,
            problem_sel: 0,
            surface: SurfaceState::default(),
            surfaces: BTreeMap::new(),
        }));
        state.targets.insert(
            "s-1".to_owned(),
            serde_json::to_value(ac_session::resolve::ResolvedTarget {
                session: SessionId::new("s-1"),
                kind: ac_session::session::CompetitionKind::Algorithm,
                contest: Some("abc351".to_owned()),
                phase: ac_session::session::SessionPhase::Active,
                participation: Participation::Practice,
                subject: None,
                unit_id: None,
                problem_ref: None,
                unit_root: None,
            })
            .expect("resolved target"),
        );
        state
    }

    fn call_effects(fx: &[Effect]) -> Vec<(&'static str, RequestTag)> {
        fx.iter()
            .filter_map(|e| match e {
                Effect::Call { tag, method, .. } => Some((*method, tag.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn palette_opens_and_restores_focus() {
        let mut state = state_at_home();
        state.focus = Focus::Content;
        let fx = reduce(&mut state, ctrl('p'));
        assert!(matches!(state.overlay, Overlay::Palette { .. }));
        assert_eq!(state.focus, Focus::Overlay);
        assert_eq!(state.pre_overlay_focus, Focus::Content);
        assert!(call_effects(&fx).is_empty());
        // Esc closes and restores.
        reduce(&mut state, key(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(state.overlay, Overlay::None));
        assert_eq!(state.focus, Focus::Content);
    }

    #[test]
    fn palette_query_typing_and_enter_dispatch() {
        let mut state = state_at_home();
        reduce(&mut state, ctrl('p'));
        // Type "qui" → top hit is Quit.
        for c in ['q', 'u', 'i'] {
            reduce(&mut state, char_key(c));
        }
        let Overlay::Palette { query } = &state.overlay else {
            panic!("palette closed")
        };
        assert_eq!(query, "qui");
        let fx = reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(state.quit);
        assert!(fx.iter().any(|e| matches!(e, Effect::Quit)));
    }

    #[test]
    fn char_keys_are_text_while_editing() {
        let mut state = state_at_home();
        reduce(&mut state, ctrl('p'));
        // 'c' would be home.find outside editing; inside palette it is text.
        reduce(&mut state, char_key('c'));
        let Overlay::Palette { query } = &state.overlay else {
            panic!()
        };
        assert_eq!(query, "c");
    }

    #[test]
    fn resizing_preserves_sidebar_preference() {
        let mut state = state_at_home();
        state.sidebar_visible = true;
        reduce(
            &mut state,
            Event::Resize {
                width: 90,
                height: 30,
            },
        );
        assert!(
            state.sidebar_visible,
            "compact layout preserves the wide preference"
        );
        reduce(
            &mut state,
            Event::Resize {
                width: 130,
                height: 40,
            },
        );
        assert!(state.sidebar_visible);
    }

    #[test]
    fn section_switch_swaps_surface_without_refetch() {
        let mut state = alg_state(AlgSection::Target, AnalysisSub::Source);
        if let Route::Algorithm(route) = &mut state.route {
            route.surface.selection = 7;
        }
        let gen_before = state.generation;
        // Section keys move focus between the always-visible sections
        // (#504): no generation bump, no refetch — every snapshot was
        // already warmed by `alg_section_enter`.
        let fx = reduce(&mut state, char_key('3'));
        let Route::Algorithm(route) = &state.route else {
            panic!()
        };
        assert_eq!(route.section, AlgSection::Test);
        assert_eq!(route.surface.selection, 0);
        assert_eq!(state.generation, gen_before);
        assert!(
            call_effects(&fx).is_empty(),
            "section switch fetched: {fx:?}"
        );
        // Switching back restores the Target section's selection —
        // per-section surface states replace the old reset (#504).
        let _ = reduce(&mut state, char_key('1'));
        let Route::Algorithm(route) = &state.route else {
            panic!()
        };
        assert_eq!(route.section, AlgSection::Target);
        assert_eq!(route.surface.selection, 7);
    }

    #[test]
    fn stale_generation_response_does_not_clobber_cache() {
        let mut state = alg_state(AlgSection::Test, AnalysisSub::Source);
        // Fetch #1 at gen G.
        let fx = reduce(&mut state, char_key('t'));
        let tag1 = call_effects(&fx)[0].1.clone();
        reduce(
            &mut state,
            Event::DaemonResult {
                tag: tag1.clone(),
                result: Ok(json!({"cases": []})),
            },
        );
        let key = format!("{}:{}", tag1.target, tag1.action);
        // Fetch #2 at gen G+1 (target change bumps generation).
        state.bump_generation();
        let fx = reduce(&mut state, char_key('t'));
        let tag2 = call_effects(&fx)[0].1.clone();
        assert!(tag2.generation > tag1.generation);
        reduce(
            &mut state,
            Event::DaemonResult {
                tag: tag2.clone(),
                result: Ok(json!({"cases": [{"name": "s1"}]})),
            },
        );
        // Replay the OLDER gen-G response: cache keeps the newer value.
        reduce(
            &mut state,
            Event::DaemonResult {
                tag: tag1.clone(),
                result: Ok(json!({"cases": [{"name": "stale"}]})),
            },
        );
        let LoadState::Ready(v) = &state.cache[&key].state else {
            panic!("not ready")
        };
        assert_eq!(v["cases"][0]["name"], "s1");
    }

    #[test]
    fn duplicate_job_start_is_suppressed() {
        let mut state = alg_state(AlgSection::Test, AnalysisSub::Source);
        let fx1 = reduce(&mut state, char_key('t'));
        assert_eq!(call_effects(&fx1).len(), 1);
        assert_eq!(state.jobs.get(&JobKind::Test), Some(&JobState::Submitting));
        // Second 't' while in flight: no new call.
        let fx2 = reduce(&mut state, char_key('t'));
        assert!(call_effects(&fx2).is_empty());
        // 'r' rerun also suppressed.
        let fx3 = reduce(&mut state, char_key('r'));
        assert!(call_effects(&fx3).is_empty());
    }

    #[test]
    fn settled_analysis_status_only_notices_for_tracked_runs() {
        let mut state = alg_state(AlgSection::Analysis, AnalysisSub::Overview);
        let target = state.route.target_key();
        let tag = |state: &State| {
            RequestTag::new(target.clone(), "source.analyze.status", state.generation)
        };
        let result = Ok(json!({ "run": "run-1", "status": "blocked" }));
        // Passive observation of an already-settled run on view entry:
        // the Analysis section already renders `analysis blocked`, so
        // the status line must not echo it (#532).
        let t = tag(&state);
        reduce(
            &mut state,
            Event::DaemonResult {
                tag: t,
                result: result.clone(),
            },
        );
        assert_eq!(state.notice, None);
        // A run this client tracked to completion still reports the
        // transition once.
        state.source_run = Some("run-1".to_owned());
        let t = tag(&state);
        reduce(&mut state, Event::DaemonResult { tag: t, result });
        assert_eq!(state.notice.as_deref(), Some("analysis blocked"));
    }

    #[test]
    fn submit_gate_requires_explicit_confirm() {
        // 'u' starts the preview chain: session.get → resolve_submit →
        // submit.preview, and only the preview response opens the
        // confirm overlay that gates submit.send.
        let mut state = alg_state(AlgSection::Target, AnalysisSub::Source);
        let tmp = tempfile::tempdir().expect("tmp");
        let problem_dir = tmp.path().join("C");
        std::fs::create_dir_all(problem_dir.join("src")).expect("mkdir");
        let source = problem_dir.join("src").join("main.rs");
        std::fs::write(&source, "fn main() {}\n").expect("write");

        let fx = reduce(&mut state, char_key('u'));
        let calls = call_effects(&fx);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "session.get");

        let fx = reduce(
            &mut state,
            Event::DaemonResult {
                tag: calls[0].1.clone(),
                result: Ok(json!({ "workspace_root": tmp.path().to_string_lossy() })),
            },
        );
        let calls = call_effects(&fx);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "session.resolve_submit");

        let submit_target = serde_json::to_value(ac_session::resolve::SubmitTarget {
            session: SessionId::new("s-1"),
            kind: ac_session::session::CompetitionKind::Algorithm,
            contest: Some("abc351".to_owned()),
            phase: ac_session::session::SessionPhase::Active,
            source: source.clone(),
            unit_id: None,
            problem_ref: None,
        })
        .expect("submit target");
        let fx = reduce(
            &mut state,
            Event::DaemonResult {
                tag: calls[0].1.clone(),
                result: Ok(submit_target),
            },
        );
        let calls = call_effects(&fx);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "submit.preview");

        // Preview lands → confirm overlay opens; nothing sent yet.
        let fx = reduce(
            &mut state,
            Event::DaemonResult {
                tag: calls[0].1.clone(),
                result: Ok(json!({ "ok": true })),
            },
        );
        assert!(call_effects(&fx).is_empty());
        assert!(matches!(
            state.overlay,
            Overlay::Confirm(ConfirmKind::SubmitAlgorithm { .. })
        ));
        assert_eq!(state.pending_confirm, Some(action::ALG_SUBMIT));

        // Cancel (sel 0 + Enter) → nothing fires.
        reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(state.overlay, Overlay::None));

        // Re-run the chain, this time confirm (sel 1) → submit.send.
        let submit_target = serde_json::to_value(ac_session::resolve::SubmitTarget {
            session: SessionId::new("s-1"),
            kind: ac_session::session::CompetitionKind::Algorithm,
            contest: Some("abc351".to_owned()),
            phase: ac_session::session::SessionPhase::Active,
            source: source.clone(),
            unit_id: None,
            problem_ref: None,
        })
        .expect("submit target");
        let fx = reduce(&mut state, char_key('u'));
        let calls = call_effects(&fx);
        let fx = reduce(
            &mut state,
            Event::DaemonResult {
                tag: calls[0].1.clone(),
                result: Ok(json!({ "workspace_root": tmp.path().to_string_lossy() })),
            },
        );
        let calls = call_effects(&fx);
        let fx = reduce(
            &mut state,
            Event::DaemonResult {
                tag: calls[0].1.clone(),
                result: Ok(submit_target),
            },
        );
        let calls = call_effects(&fx);
        let _fx = reduce(
            &mut state,
            Event::DaemonResult {
                tag: calls[0].1.clone(),
                result: Ok(json!({ "ok": true })),
            },
        );
        assert!(matches!(
            state.overlay,
            Overlay::Confirm(ConfirmKind::SubmitAlgorithm { .. })
        ));
        reduce(&mut state, key(KeyCode::Right, KeyModifiers::NONE));
        let fx = reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        let calls = call_effects(&fx);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "submit.send");
    }

    #[test]
    fn session_source_prefers_single_package_layout() {
        // #522/#566: single-package workspaces keep `src/<unit>.rs` at
        // the root; the session submit/editor path must find it
        // instead of probing only `<dir>/src/main.rs`.
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        std::fs::create_dir_all(root.join(".ac")).expect("mkdir .ac");
        std::fs::create_dir_all(root.join("src")).expect("mkdir src");
        std::fs::write(
            root.join(".ac/workspace.json"),
            serde_json::json!({
                "format_version": 1,
                "contest": "abc351",
                "layout": "single_package",
                "problems": ["a"],
                "tasks": {"abc351_a": "a"},
                "template": {"name": "builtin", "version": "1", "sha256": "x"},
                "updated_at": 0,
            })
            .to_string(),
        )
        .expect("meta");
        let source = root.join("src").join("a.rs");
        std::fs::write(&source, "fn main() {}\n").expect("write");

        let candidates = session_source_candidates(root, "a");
        assert_eq!(candidates[0], source);
        assert_eq!(session_solution_source(root, "a"), source);
    }

    #[test]
    fn session_source_keeps_per_problem_order_without_meta() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let problem_dir = root.join("a");
        std::fs::create_dir_all(problem_dir.join("src")).expect("mkdir");
        let main = problem_dir.join("src").join("main.rs");
        std::fs::write(&main, "fn main() {}\n").expect("write");
        // A stray single-package-style file must not shadow the
        // per-problem layout when no meta records single_package.
        std::fs::create_dir_all(root.join("src")).expect("mkdir src");
        std::fs::write(root.join("src").join("a.rs"), "fn main() {}\n").expect("write");

        assert_eq!(session_solution_source(root, "a"), main);
    }

    #[test]
    fn esc_without_overlay_navigates_home() {
        let mut state = alg_state(AlgSection::Target, AnalysisSub::Source);
        reduce(&mut state, key(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(state.route, Route::Home));
        assert!(state.generation > 0);
    }

    #[test]
    fn focus_cycles_regions() {
        let mut state = state_at_home();
        state.sidebar_visible = false;
        state.size = Size {
            width: 130,
            height: 40,
        };
        // Home has no sidebar/tabs — focus stays Content.
        reduce(&mut state, key(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(state.focus, Focus::Content);
        // On algorithm workspace with sidebar: Sidebar → Content →
        // Detail — section focus lives on the route, not a Focus
        // region (#504).
        let mut state = alg_state(AlgSection::Target, AnalysisSub::Source);
        state.focus = Focus::Sidebar;
        reduce(&mut state, key(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(state.focus, Focus::Content);
        reduce(&mut state, key(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(state.focus, Focus::Detail);
        reduce(&mut state, key(KeyCode::Tab, KeyModifiers::SHIFT));
        assert_eq!(state.focus, Focus::Content);
        // Crossterm reports Shift+Tab as BackTab; it must behave the same.
        reduce(&mut state, key(KeyCode::BackTab, KeyModifiers::NONE));
        assert_eq!(state.focus, Focus::Sidebar);
    }

    #[test]
    fn form_esc_with_draft_asks_discard_confirm() {
        let mut state = alg_state(AlgSection::Target, AnalysisSub::Source);
        // Open copy picker? Use a Form overlay via join on Discover.
        state.route = Route::Discover {
            query: String::new(),
            selection: 0,
            detail_scroll: 0,
        };
        reduce(&mut state, char_key('o'));
        // 'o' on Discover isn't bound; open lookup via Home instead.
        state.route = Route::Home;
        reduce(&mut state, char_key('o'));
        assert!(matches!(state.overlay, Overlay::Form(FormKind::Lookup)));
        // Type a draft.
        state.edit = Some(EditTarget::FormField("url".to_owned()));
        reduce(&mut state, char_key('h'));
        reduce(&mut state, char_key('i'));
        // First Esc leaves the field; second Esc hits the form close
        // path which asks before discarding drafts.
        reduce(&mut state, key(KeyCode::Esc, KeyModifiers::NONE));
        reduce(&mut state, key(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(
            state.overlay,
            Overlay::Confirm(ConfirmKind::DiscardDraft)
        ));
        // Confirm discard clears drafts.
        reduce(&mut state, key(KeyCode::Right, KeyModifiers::NONE));
        reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(state.overlay, Overlay::None));
        assert!(
            state
                .form_drafts
                .values()
                .all(|d| d.is_empty() || !d.contains_key("url"))
        );
    }

    #[test]
    fn sidebar_toggle_on_narrow_opens_picker() {
        // Sidebar only exists on workspace routes (VR01/VR08): Home
        // reports it unavailable, so the picker path needs Algorithm.
        let mut state = alg_state(AlgSection::Target, AnalysisSub::Source);
        state.size = Size {
            width: 90,
            height: 30,
        };
        reduce(&mut state, ctrl('b'));
        assert!(matches!(
            state.overlay,
            Overlay::Picker(PickerKind::Sidebar)
        ));
    }

    #[test]
    fn theme_cycles_and_persists_effect() {
        let mut state = state_at_home();
        let _fx = reduce(&mut state, char_key('?')); // help, not theme
        assert!(matches!(state.overlay, Overlay::Help { .. }));
        reduce(&mut state, key(KeyCode::Esc, KeyModifiers::NONE));
        // Theme via palette would need query; call fire path through
        // registry dispatch is internal — use palette.
        reduce(&mut state, ctrl('p'));
        for c in "theme".chars() {
            reduce(&mut state, char_key(c));
        }
        let fx = reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(state.theme, Theme::Light);
        assert!(fx.iter().any(|e| matches!(
            e,
            Effect::SaveTheme {
                theme: Theme::Light
            }
        )));
    }

    // -- T03: Home / Discover / join wizard fixtures -------------------------

    /// Finds the `Effect::Call` for `method` in a reducer result.
    fn find_call<'a>(fx: &'a [Effect], method: &str) -> Option<(&'a RequestTag, &'a Value)> {
        fx.iter().find_map(|e| match e {
            Effect::Call {
                tag,
                method: m,
                params,
            } if *m == method => Some((tag, params)),
            _ => None,
        })
    }

    /// Seeds the `target:action` cache as if a daemon response landed.
    fn seed_cache(state: &mut State, target: &str, action: &'static str, value: Value) {
        let key = format!("{target}:{action}");
        state.cache.insert(
            key,
            CacheEntry {
                tag: RequestTag::new(target, action, state.generation),
                state: LoadState::Ready(value),
            },
        );
    }

    /// Feeds a daemon result for the call matching `method` inside `fx`.
    fn answer(fx: &[Effect], state: &mut State, method: &str, result: Result<Value, String>) {
        let (tag, _) = find_call(fx, method).unwrap_or_else(|| panic!("no call for {method}"));
        let tag = tag.clone();
        reduce(state, Event::DaemonResult { tag, result });
    }

    /// Walks the join wizard from Title to the confirm overlay and fires
    /// it, returning the `contest.join` params the daemon would see.
    fn complete_join(state: &mut State) -> Value {
        // Title → Participation → (Division?) → Workspace → Review →
        // confirm. Step advances emit no effects, so just count Enters.
        for _ in 0..8 {
            if matches!(state.overlay, Overlay::Confirm(ConfirmKind::Join)) {
                break;
            }
            reduce(state, key(KeyCode::Enter, KeyModifiers::NONE));
        }
        assert!(matches!(state.overlay, Overlay::Confirm(ConfirmKind::Join)));
        // sel 1 = Confirm.
        reduce(state, key(KeyCode::Right, KeyModifiers::NONE));
        let fx = reduce(state, key(KeyCode::Enter, KeyModifiers::NONE));
        let (_, params) = find_call(&fx, "contest.join").expect("contest.join not issued");
        params.clone()
    }

    /// Opens the join wizard on Discover for the first listed contest:
    /// Enter moves focus to the detail pane, Enter again joins.
    fn open_first_join(state: &mut State) {
        state.route = Route::Discover {
            query: String::new(),
            selection: 0,
            detail_scroll: 0,
        };
        reduce(state, key(KeyCode::Enter, KeyModifiers::NONE)); // → Detail focus
        assert_eq!(state.focus, Focus::Detail);
        let fx = reduce(state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(state.overlay, Overlay::Form(FormKind::Join)));
        answer(
            &fx,
            state,
            "contest.show",
            Ok(json!({
                "slug": "abc381",
                "name": "AtCoder Beginner Contest 381",
                "rules": { "divisions": ["A", "B"] },
                "registerable": true
            })),
        );
        assert!(matches!(state.route, Route::Discover { .. }));
    }

    #[test]
    fn home_bootstrap_fetches_sessions_and_auth() {
        let mut state = state_at_home();
        let fx = bootstrap(&mut state);
        assert!(find_call(&fx, "session.list").is_some());
        assert!(find_call(&fx, "auth.status").is_some());
    }

    #[test]
    fn home_empty_state_lists_only_actions() {
        let mut state = state_at_home();
        let fx = bootstrap(&mut state);
        answer(
            &fx,
            &mut state,
            "session.list",
            Ok(json!({ "sessions": [] })),
        );
        let items = home_items(&state);
        assert_eq!(items.len(), 5);
        assert!(matches!(items[0], HomeItem::GetProblem));
        assert!(matches!(items[1], HomeItem::Find));
        assert!(matches!(items[2], HomeItem::OpenUrl));
        assert!(matches!(items[3], HomeItem::Status));
        assert!(matches!(items[4], HomeItem::Help));
    }

    #[test]
    fn home_help_row_opens_getting_started_help() {
        let mut state = state_at_home();
        seed_cache(
            &mut state,
            "home",
            "session.list",
            json!({ "sessions": [] }),
        );
        reduce(&mut state, char_key('j'));
        reduce(&mut state, char_key('j'));
        reduce(&mut state, char_key('j'));
        reduce(&mut state, char_key('j'));
        assert!(matches!(home_items(&state)[state.home_sel], HomeItem::Help));

        reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));

        assert!(matches!(state.overlay, Overlay::Help { .. }));
    }

    #[test]
    fn home_recent_session_resume_chains_problem_list() {
        let mut state = state_at_home();
        seed_cache(
            &mut state,
            "home",
            "session.list",
            json!({ "sessions": [{
                "id": "sess-1",
                "kind": "algorithm",
                "phase": "running",
                "participation": "practice",
                "contest": { "slug": "abc381" },
                "workspace_root": "/tmp/ws"
            }] }),
        );
        // Items: GetProblem, Find, OpenUrl, Session(0), Status — 'j'
        // three times selects the session row, Enter resumes it.
        reduce(&mut state, char_key('j'));
        reduce(&mut state, char_key('j'));
        reduce(&mut state, char_key('j'));
        assert!(matches!(
            home_items(&state)[state.home_sel],
            HomeItem::Session(0)
        ));
        let fx = reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        let Route::Algorithm(route) = &state.route else {
            panic!("resume did not land on Algorithm")
        };
        assert_eq!(route.owner.key(), "sess-1");
        // session.resolve was issued; answering it chains problem.list.
        let (tag, _) = find_call(&fx, "session.resolve").expect("session.resolve missing");
        let fx2 = reduce(
            &mut state,
            Event::DaemonResult {
                tag: tag.clone(),
                result: Ok(json!({ "session": "sess-1", "cwd": "/tmp/ws" })),
            },
        );
        assert!(
            find_call(&fx2, "problem.list").is_some(),
            "problem.list not chained after session.resolve"
        );
        // Answering problem.list lands on the first problem.
        let (tag, _) = find_call(&fx2, "problem.list").expect("problem.list missing");
        reduce(
            &mut state,
            Event::DaemonResult {
                tag: tag.clone(),
                result: Ok(json!({ "problems": [{ "task": "A", "title": "A - Welcome" }] })),
            },
        );
        let Route::Algorithm(route) = &state.route else {
            panic!()
        };
        assert_eq!(route.problem, "A");
        assert!(state.targets.contains_key("sess-1"));
    }

    #[test]
    fn join_wizard_anonymous_practice_submit() {
        let mut state = state_at_home();
        seed_cache(
            &mut state,
            "discover",
            "contest.list",
            json!({ "contests": [{ "id": "abc381", "name": "ABC 381" }] }),
        );
        open_first_join(&mut state);
        // contest.show offered divisions A/B — neither maps to a Division
        // wire value, so the Division step stays hidden.
        assert_eq!(state.join.step, JoinStep::Title);
        let params = complete_join(&mut state);
        assert_eq!(params["slug"], "abc381");
        assert_eq!(params["participation"], "practice");
        assert!(params.get("division").is_none() || params["division"].is_null());
        assert!(params.get("workspace").is_none() || params["workspace"].is_null());
    }

    #[test]
    fn join_wizard_division_step_and_with_ai_param() {
        let mut state = state_at_home();
        seed_cache(
            &mut state,
            "discover",
            "contest.list",
            json!({ "contests": [{ "id": "ahc001", "name": "AHC 001" }] }),
        );
        state.route = Route::Discover {
            query: String::new(),
            selection: 0,
            detail_scroll: 0,
        };
        reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        let fx = reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        answer(
            &fx,
            &mut state,
            "contest.show",
            Ok(json!({
                "slug": "ahc001",
                "name": "AHC 001",
                "rules": { "divisions": ["With AI", "Human Only"], "long_term": true }
            })),
        );
        // Steps now include Division.
        let steps = join_steps(&state);
        assert!(steps.contains(&JoinStep::Division));
        // Walk to the Division step and cycle to With AI.
        while state.join.step != JoinStep::Division {
            reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        }
        reduce(&mut state, key(KeyCode::Right, KeyModifiers::NONE)); // auto → with_ai
        // Participation → Official for realism, then finish.
        while state.join.step != JoinStep::Review {
            reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        }
        let params = {
            // Re-enter confirm path manually: Review Enter opens confirm.
            reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
            assert!(matches!(state.overlay, Overlay::Confirm(ConfirmKind::Join)));
            reduce(&mut state, key(KeyCode::Right, KeyModifiers::NONE));
            let fx = reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
            find_call(&fx, "contest.join")
                .expect("contest.join missing")
                .1
                .clone()
        };
        assert_eq!(params["slug"], "ahc001");
        assert_eq!(params["division"], "with_ai");
    }

    #[test]
    fn join_wizard_adopt_workspace_sends_path() {
        let mut state = state_at_home();
        seed_cache(
            &mut state,
            "discover",
            "contest.list",
            json!({ "contests": [{ "id": "abc381", "name": "ABC 381" }] }),
        );
        open_first_join(&mut state);
        // Advance to Workspace step and switch to Adopt.
        while state.join.step != JoinStep::Workspace {
            reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        }
        reduce(&mut state, key(KeyCode::Right, KeyModifiers::NONE)); // Create → Adopt
        // 'e' opens the path field; type the adopt path.
        reduce(&mut state, char_key('e'));
        for c in "/tmp/existing-ws".chars() {
            reduce(&mut state, char_key(c));
        }
        reduce(&mut state, key(KeyCode::Esc, KeyModifiers::NONE)); // leave field
        // Finish the wizard.
        let params = complete_join(&mut state);
        assert_eq!(params["slug"], "abc381");
        assert_eq!(params["workspace"], "/tmp/existing-ws");
    }

    #[test]
    fn join_auth_required_surfaces_sign_in_notice() {
        let mut state = state_at_home();
        seed_cache(
            &mut state,
            "discover",
            "contest.list",
            json!({ "contests": [{ "id": "abc381", "name": "ABC 381" }] }),
        );
        open_first_join(&mut state);
        let params = complete_join(&mut state);
        assert_eq!(params["slug"], "abc381");
        // Daemon rejects official registration without credentials.
        let (tag, _) = {
            // Re-issue was consumed inside complete_join; the join call's
            // tag is gone — find the cache entry tag instead.
            let key = "discover:contest.join";
            let entry = state.cache.get(key).expect("join cache entry");
            (entry.tag.clone(), json!(null))
        };
        reduce(
            &mut state,
            Event::DaemonResult {
                tag,
                result: Err("authentication required: run `ac auth login`".to_owned()),
            },
        );
        assert_eq!(
            state.jobs.get(&JobKind::Join),
            Some(&JobState::Failed {
                reason: "authentication required: run `ac auth login`".to_owned(),
            })
        );
        let notice = state.notice.clone().unwrap_or_default();
        assert!(notice.contains("sign in"), "notice was: {notice}");
    }

    #[test]
    fn url_lookup_normalizes_and_opens_join() {
        let mut state = state_at_home();
        // Home 'o' opens the Lookup form.
        reduce(&mut state, char_key('o'));
        assert!(matches!(state.overlay, Overlay::Form(FormKind::Lookup)));
        // Paste a contest URL into the value field.
        state.edit = Some(EditTarget::FormField("value".to_owned()));
        for c in "https://atcoder.jp/contests/abc381".chars() {
            reduce(&mut state, char_key(c));
        }
        let fx = reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        // Lookup submit navigates to Discover filtered by slug and opens
        // the join wizard.
        let Route::Discover { query, .. } = &state.route else {
            panic!("lookup did not navigate to Discover")
        };
        assert!(query.contains("abc381"), "query was {query}");
        assert!(matches!(state.overlay, Overlay::Form(FormKind::Join)));
        answer(
            &fx,
            &mut state,
            "contest.show",
            Ok(json!({
                "slug": "abc381", "name": "ABC 381", "rules": {}
            })),
        );
        assert_eq!(state.join.slug, "abc381");
    }

    // -- Heuristic workspace -------------------------------------------------

    fn heur_state() -> State {
        let mut state = state_at_home();
        state.route = Route::Heuristic(Box::new(HeuristicRoute {
            session: SessionId::new("h-1"),
            toolset: Some("ts-1".to_owned()),
            experiment: Some("exp-1".to_owned()),
            candidate: Some("cand-a".to_owned()),
            section: HeurSection::Overview,
            sidebar_sel: 0,
            surface: SurfaceState::default(),
            surfaces: BTreeMap::new(),
        }));
        state
    }

    #[test]
    fn seed_form_submit_keeps_radio_draft_kind() {
        // #568: `kind` must be read before close_overlay — afterwards
        // the overlay is gone and heur_form_value loses the Seed
        // form's radio options, silently submitting "" instead of the
        // cycled "eval".
        let mut state = heur_state();
        state.overlay = Overlay::Form(FormKind::Seed);
        state.focus = Focus::Overlay;
        let drafts = state.form_drafts.entry(FormKind::Seed).or_default();
        drafts.insert("kind".to_owned(), "eval".to_owned());
        drafts.insert("spec".to_owned(), "1 10 1".to_owned());

        let mut fx = Vec::new();
        submit_heur_form(&mut state, &mut fx);

        let (_, params) = find_call(&fx, "heuristic.seeds.define").expect("seeds.define missing");
        assert_eq!(params["kind"], json!("eval"));
        assert_eq!(params["toolset"], json!("ts-1"));
        assert_eq!(
            params["spec"],
            json!({ "type": "range", "start": 1, "end": 10, "step": 1 })
        );
        assert!(matches!(state.overlay, Overlay::None));
    }

    #[test]
    fn heur_enter_fetches_all_section_snapshots() {
        // #504: every section is visible at once, so entering the
        // workspace warms all of them — not just the focused one.
        let mut state = heur_state();
        let mut fx = Vec::new();
        enter_route(&mut state, &mut fx);
        let calls = call_effects(&fx);
        for method in [
            "session.get",
            "heuristic.toolsets.list",
            "heuristic.experiments",
            "heuristic.seeds.list",
            "heuristic.eval.status",
            "heuristic.compare",
            "heuristic.submissions",
        ] {
            assert!(
                calls.iter().any(|(m, _)| *m == method),
                "enter must fetch {method}: {calls:?}"
            );
        }
    }

    #[test]
    fn heur_section_switch_swaps_surface_without_refetch() {
        let mut state = heur_state();
        if let Route::Heuristic(route) = &mut state.route {
            route.surface.selection = 4;
        }
        let gen_before = state.generation;
        let fx = reduce(&mut state, char_key('3')); // Evaluation section
        let Route::Heuristic(route) = &state.route else {
            panic!()
        };
        assert_eq!(route.section, HeurSection::Evaluation);
        assert_eq!(route.surface.selection, 0);
        assert_eq!(state.generation, gen_before);
        assert!(
            call_effects(&fx).is_empty(),
            "section switch fetched: {fx:?}"
        );
        let _ = reduce(&mut state, char_key('1')); // back to Overview
        let Route::Heuristic(route) = &state.route else {
            panic!()
        };
        assert_eq!(route.section, HeurSection::Overview);
        assert_eq!(route.surface.selection, 4);
    }

    #[test]
    fn heur_seed_toggle_roundtrip() {
        let mut state = heur_state();
        // Switch to Seeds tab, seed set rows come from the cache — seed
        // the cache directly, then toggle via Space.
        let scope = "toolset:ts-1";
        let target = format!("heuristic:h-1:{scope}");
        state.cache.insert(
            format!("{target}:heuristic.seeds.list"),
            CacheEntry {
                tag: RequestTag::new(target.clone(), "heuristic.seeds.list", state.generation),
                state: LoadState::Ready(json!({
                    "seed_sets": [{
                        "id": "seeds-train",
                        "kind": "train",
                        "entries": [1, 2, 3],
                        "spec": {"Range": {"start": 1, "end": 3, "step": 1}}
                    }]
                })),
            },
        );
        reduce(&mut state, char_key('2')); // Seeds tab
        let Route::Heuristic(ref mut r) = state.route else {
            panic!("not heuristic")
        };
        r.surface.selection = 0;
        reduce(&mut state, key(KeyCode::Char(' '), KeyModifiers::NONE));
        let Route::Heuristic(ref r) = state.route else {
            panic!("not heuristic")
        };
        assert_eq!(
            r.surface.drafts.get("seeds.selected").map(String::as_str),
            Some("seeds-train")
        );
    }

    #[test]
    fn heur_submit_preview_chain_opens_confirm() {
        let mut state = heur_state();
        let fx = reduce(&mut state, char_key('u'));
        // session.resolve + selection + manifest fired.
        let calls = call_effects(&fx);
        assert!(calls.iter().any(|(m, _)| *m == "session.resolve"));
        assert!(calls.iter().any(|(m, _)| *m == "heuristic.selection"));
        assert!(calls.iter().any(|(m, _)| *m == "heuristic.manifest"));
        assert!(state.heur_submit.is_some());
        // session.resolve lands the target.
        let (tag, _) = find_call(&fx, "session.resolve").expect("resolve call");
        reduce(
            &mut state,
            Event::DaemonResult {
                tag: tag.clone(),
                result: Ok(json!({
                    "session": "h-1",
                    "kind": "heuristic",
                    "contest": {"slug": "ahc001"},
                    "phase": "active",
                    "participation": "practice",
                    "subject": null
                })),
            },
        );
        // selection/manifest responses were issued by `u`; find their
        // tags in the original fx and answer them.
        for method in ["heuristic.selection", "heuristic.manifest"] {
            if let Some((tag, _)) = find_call(&fx, method) {
                reduce(
                    &mut state,
                    Event::DaemonResult {
                        tag: tag.clone(),
                        result: Ok(json!({})),
                    },
                );
            }
        }
        assert!(matches!(
            state.overlay,
            Overlay::Confirm(ConfirmKind::SubmitHeuristic { .. })
        ));
        assert!(state.heur_send_params.is_some());
        // Cancel restores focus and drops the stashed params.
        reduce(&mut state, key(KeyCode::Esc, KeyModifiers::NONE));
        assert!(state.heur_send_params.is_none());
        assert!(state.heur_submit.is_none());
    }

    #[test]
    fn heur_promote_requires_confirm_then_sends() {
        let mut state = heur_state();
        // First `p` opens the confirm and stashes params.
        reduce(&mut state, char_key('p'));
        assert!(matches!(
            state.overlay,
            Overlay::Confirm(ConfirmKind::Promote { .. })
        ));
        assert!(state.promote_params.is_some());
        // Confirm (sel 1) re-dispatches and issues heuristic.promote.
        reduce(&mut state, key(KeyCode::Right, KeyModifiers::NONE));
        let fx = reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            call_effects(&fx)
                .iter()
                .any(|(m, _)| *m == "heuristic.promote")
        );
        assert!(state.promote_params.is_none());
    }

    // -- T06: Status, browser auth and reconnect recovery ----------------------

    fn status_state() -> State {
        let mut state = state_at_home();
        state.route = Route::Status;
        state
    }

    #[test]
    fn status_entry_fetches_ping_auth_and_sessions() {
        let mut state = status_state();
        let fx = reduce(&mut state, char_key('r'));
        assert!(find_call(&fx, "ping").is_some());
        assert!(find_call(&fx, "auth.status").is_some());
        assert!(find_call(&fx, "session.list").is_some());
    }

    #[test]
    fn auth_browser_sign_in_runs_bridge_and_reports() {
        let mut state = status_state();
        reduce(&mut state, char_key('i'));
        assert!(matches!(state.overlay, Overlay::Auth));
        assert!(state.edit.is_none());
        // Enter starts the local bridge wait; a second press is a no-op.
        let fx = reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(fx.iter().any(|e| matches!(e, Effect::LoginSession)));
        assert!(state.auth_login_running);
        let fx = reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(!fx.iter().any(|e| matches!(e, Effect::LoginSession)));
        // The worker's verified import closes the overlay and refetches.
        reduce(
            &mut state,
            Event::LoginSessionDone(Ok(json!({
                "state": "authenticated",
                "account": "alice"
            }))),
        );
        assert!(!state.auth_login_running);
        assert!(matches!(state.overlay, Overlay::None));
        assert!(
            state
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("signed in as alice"))
        );
        // A bridge failure keeps the overlay and surfaces the reason.
        reduce(&mut state, char_key('i'));
        reduce(
            &mut state,
            Event::LoginSessionDone(Err("pairing timed out".to_owned())),
        );
        assert!(matches!(state.overlay, Overlay::Auth));
        assert!(
            state
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("pairing timed out"))
        );
    }

    #[test]
    fn reconnect_restores_the_same_target() {
        let mut state = alg_state(AlgSection::Target, AnalysisSub::Source);
        state.targets.insert(
            "s-1".to_owned(),
            json!({ "session": "s-1", "contest": {"slug": "abc351"} }),
        );
        seed_cache(
            &mut state,
            "algorithm:s-1:C",
            "problem.list",
            json!({ "problems": [] }),
        );
        let fx = reduce(
            &mut state,
            Event::Link(Link::Down {
                reason: "daemon unavailable".to_owned(),
            }),
        );
        assert!(fx.is_empty());
        assert!(matches!(state.link, Link::Down { .. }));
        assert!(
            state
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("daemon unavailable"))
        );
        // Recovery re-fetches the current problem list without
        // changing the selected problem or generation.
        let generation = state.generation;
        let sel = alg_route(&state).map_or(0, |r| r.problem_sel);
        let fx = reduce(&mut state, Event::Link(Link::Connected));
        assert!(matches!(state.link, Link::Connected));
        assert!(find_call(&fx, "problem.list").is_some());
        assert_eq!(state.generation, generation);
        assert_eq!(alg_route(&state).map_or(0, |r| r.problem_sel), sel);
        assert_eq!(
            alg_route(&state).map(|r| r.problem.clone()),
            Some("C".to_owned())
        );
    }

    #[test]
    fn missing_project_root_flags_first_run_until_connected() {
        let mut state = State::new(Size::new(80, 24));
        reduce(
            &mut state,
            Event::Link(Link::Down {
                reason: "cannot resolve ac project: no ac project root found from /tmp/x; \
                         run `ac project init` or pass --project"
                    .to_owned(),
            }),
        );
        assert!(state.project_missing_at.is_some());
        // A transient outage is not a first-run state.
        reduce(
            &mut state,
            Event::Link(Link::Down {
                reason: "daemon unavailable: connection refused".to_owned(),
            }),
        );
        assert!(state.project_missing_at.is_none());
        reduce(
            &mut state,
            Event::Link(Link::Down {
                reason: "cannot resolve ac project: no ac project root found from /tmp/x"
                    .to_owned(),
            }),
        );
        assert!(state.project_missing_at.is_some());
        reduce(&mut state, Event::Link(Link::Connected));
        assert!(state.project_missing_at.is_none());
    }

    #[test]
    fn duplicate_connected_link_does_not_re_fetch() {
        let mut state = alg_state(AlgSection::Target, AnalysisSub::Source);
        let fx = reduce(&mut state, Event::Link(Link::Connected));
        assert!(fx.is_empty());
    }

    fn daemon_event(seq: i64, topic: &str, payload: &Value) -> Event {
        Event::DaemonNotification {
            topic: topic.to_owned(),
            payload: json!({ "seq": seq, "created_at": 0, "payload": payload }),
        }
    }

    #[test]
    fn daemon_event_test_run_finished_refreshes_test_state() {
        let mut state = alg_state(AlgSection::Test, AnalysisSub::Source);
        let fx = reduce(
            &mut state,
            daemon_event(
                1,
                "test.run.finished",
                &json!({ "run": "r1", "problem": "a", "task": "C", "phase": "finished" }),
            ),
        );
        assert_eq!(state.event_seq, Some(1));
        assert!(
            call_effects(&fx)
                .iter()
                .any(|(method, _)| *method == "algorithm.test.state"),
            "test.run.finished must refresh algorithm.test.state: {fx:?}"
        );
    }

    #[test]
    fn daemon_event_ignores_other_problems() {
        let mut state = alg_state(AlgSection::Test, AnalysisSub::Source);
        let fx = reduce(
            &mut state,
            daemon_event(
                1,
                "test.run.finished",
                &json!({ "run": "r1", "problem": "b", "task": "D" }),
            ),
        );
        assert!(call_effects(&fx).is_empty(), "unrelated problem: {fx:?}");
    }

    #[test]
    fn daemon_event_seq_gap_triggers_events_after() {
        let mut state = alg_state(AlgSection::Test, AnalysisSub::Source);
        reduce(
            &mut state,
            daemon_event(
                3,
                "test.run.finished",
                &json!({ "problem": "a", "task": "C" }),
            ),
        );
        let fx = reduce(
            &mut state,
            daemon_event(
                7,
                "test.run.finished",
                &json!({ "problem": "a", "task": "C" }),
            ),
        );
        assert_eq!(state.event_seq, Some(7));
        let after = fx.iter().find_map(|e| match e {
            Effect::Call { method, params, .. } if *method == "events.after" => {
                Some(params.clone())
            }
            _ => None,
        });
        assert_eq!(after, Some(json!({ "after_seq": 3, "limit": 500 })));
    }

    #[test]
    fn daemon_event_replayed_seq_is_ignored() {
        let mut state = alg_state(AlgSection::Test, AnalysisSub::Source);
        reduce(
            &mut state,
            daemon_event(
                5,
                "test.run.finished",
                &json!({ "problem": "a", "task": "C" }),
            ),
        );
        let fx = reduce(
            &mut state,
            daemon_event(
                5,
                "test.run.finished",
                &json!({ "problem": "a", "task": "C" }),
            ),
        );
        assert!(fx.is_empty(), "duplicate seq must not refetch: {fx:?}");
    }

    #[test]
    fn daemon_event_submission_refreshes_submit_list() {
        let mut state = alg_state(AlgSection::Submit, AnalysisSub::Source);
        let fx = reduce(
            &mut state,
            daemon_event(
                1,
                "submission.matched",
                &json!({ "id": "sub-1", "problem": "C", "state": "matched" }),
            ),
        );
        assert!(
            call_effects(&fx)
                .iter()
                .any(|(method, _)| *method == "submit.list"),
            "submission.* must refresh submit.list: {fx:?}"
        );
    }

    #[test]
    fn events_after_response_baselines_cursor_and_refetches() {
        let mut state = alg_state(AlgSection::Test, AnalysisSub::Source);
        state.event_seq = Some(4);
        let tag = RequestTag::new("t".to_owned(), proto::EVENTS_AFTER, state.generation);
        let fx = reduce(
            &mut state,
            Event::DaemonResult {
                tag,
                result: Ok(json!({
                    "events": [
                        { "seq": 5, "kind": "test.run.finished", "payload": {}, "created_at": 0 },
                        { "seq": 6, "kind": "submission.matched", "payload": {}, "created_at": 0 }
                    ],
                    "latest": 6
                })),
            },
        );
        assert_eq!(state.event_seq, Some(6));
        // Snapshot recovery re-enters the route (Tests → test.state).
        assert!(
            call_effects(&fx)
                .iter()
                .any(|(method, _)| *method == "algorithm.test.state"),
            "events.after must refresh the route snapshot: {fx:?}"
        );
    }

    #[test]
    fn interactive_session_events_project_lifecycle() {
        let mut state = alg_state(AlgSection::Test, AnalysisSub::Source);
        reduce(
            &mut state,
            daemon_event(
                1,
                "interactive.session.started",
                &json!({
                    "session_id": "run-1",
                    "problem": "a",
                    "task": "C",
                    // Real `started` payloads carry explicit nulls —
                    // they must not surface as a "null" verdict.
                    "verdict": null,
                    "turns": null,
                }),
            ),
        );
        let session = &state.interactive["run-1"];
        assert_eq!(session.state, "running");
        assert_eq!(session.problem, "a");
        assert_eq!(session.verdict, None);
        reduce(
            &mut state,
            daemon_event(
                2,
                "interactive.session.finished",
                &json!({
                    "session_id": "run-1",
                    "verdict": { "kind": "manual_completed" },
                    "turns": 3,
                    "tail": ["solver → you: 1 2", "you → solver: 3 4"],
                    "detail": "Eof · recorded .ac/cases/x.json",
                }),
            ),
        );
        let session = &state.interactive["run-1"];
        assert_eq!(session.state, "finished");
        assert_eq!(session.turns, Some(3));
        assert_eq!(session.tail.len(), 2);
        assert!(
            session
                .verdict
                .as_deref()
                .unwrap_or("")
                .contains("manual_completed")
        );
        // A late `started` replay never downgrades a finished session.
        reduce(
            &mut state,
            daemon_event(
                3,
                "interactive.session.started",
                &json!({ "session_id": "run-1", "problem": "a" }),
            ),
        );
        assert_eq!(state.interactive["run-1"].state, "finished");
    }

    #[test]
    fn interactive_session_events_replayed_via_events_after() {
        let mut state = alg_state(AlgSection::Test, AnalysisSub::Source);
        state.event_seq = Some(4);
        let tag = RequestTag::new("t".to_owned(), proto::EVENTS_AFTER, state.generation);
        reduce(
            &mut state,
            Event::DaemonResult {
                tag,
                result: Ok(json!({
                    "events": [
                        {
                            "seq": 5,
                            "kind": "interactive.session.started",
                            "payload": { "session_id": "run-9", "problem": "a", "task": "C" },
                            "created_at": 0
                        }
                    ],
                    "latest": 5
                })),
            },
        );
        assert_eq!(state.interactive["run-9"].state, "running");
    }

    #[test]
    fn interactive_turn_events_and_sessions_baseline() {
        let mut state = alg_state(AlgSection::Test, AnalysisSub::Source);
        // A `turn` event keeps the session running and grows the tail.
        reduce(
            &mut state,
            daemon_event(
                1,
                "interactive.session.turn",
                &json!({
                    "session_id": "run-t",
                    "problem": "a",
                    "tail": ["solver → you: 3", "you → solver: 4 5"],
                }),
            ),
        );
        let session = &state.interactive["run-t"];
        assert_eq!(session.state, "running");
        assert_eq!(session.tail.len(), 2);

        // The post-start baseline restores an in-flight session a
        // late-connecting TUI never saw live events for (#504).
        let tag = RequestTag::new(
            "t".to_owned(),
            proto::INTERACTIVE_SESSIONS,
            state.generation,
        );
        reduce(
            &mut state,
            Event::DaemonResult {
                tag,
                result: Ok(json!({
                    "sessions": [{
                        "session_id": "run-late",
                        "problem": "b",
                        "phase": "turn",
                        "tail": ["solver → you: 9"],
                    }]
                })),
            },
        );
        let late = &state.interactive["run-late"];
        assert_eq!(late.state, "running");
        assert_eq!(late.tail.len(), 1);
        // The earlier live session is untouched by the baseline.
        assert_eq!(state.interactive["run-t"].state, "running");
    }

    #[test]
    fn home_work_unit_resume_opens_algorithm_route_without_session() {
        let mut state = state_at_home();
        seed_cache(
            &mut state,
            "home",
            "session.list",
            json!({ "sessions": [] }),
        );
        seed_cache(
            &mut state,
            "home",
            "work_unit.list",
            json!({ "units": [{
                "binding": {
                    "unit_id": "unit-abc",
                    "kind": "algorithm",
                    "display_name": "practice x"
                },
                "unit_root": "/tmp/proj/practice/x",
                "kind": "algorithm",
                "session": null
            }] }),
        );
        // Items: GetProblem, Find, OpenUrl, Unit(0), Status, Help —
        // three 'j' selects the unit row.
        reduce(&mut state, char_key('j'));
        reduce(&mut state, char_key('j'));
        reduce(&mut state, char_key('j'));
        assert!(matches!(
            home_items(&state)[state.home_sel],
            HomeItem::Unit(0)
        ));

        let fx = reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        let Route::Algorithm(route) = &state.route else {
            panic!("unit resume did not land on Algorithm")
        };
        assert_eq!(route.owner.key(), "unit-abc");
        assert!(route.owner.session_id().is_none());
        // No session.resolve is issued for a unit; problem.list goes
        // out directly with the unit target JSON.
        assert!(find_call(&fx, "session.resolve").is_none());
        assert!(find_call(&fx, "problem.list").is_some());
        assert!(state.targets.contains_key("unit-abc"));

        // The single unit problem lands as the selected problem.
        let (tag, _) = find_call(&fx, "problem.list").expect("problem.list missing");
        reduce(
            &mut state,
            Event::DaemonResult {
                tag: tag.clone(),
                result: Ok(json!({
                    "problems": [{ "task": "x", "dir": "x" }],
                    "unit": "unit-abc"
                })),
            },
        );
        let Route::Algorithm(route) = &state.route else {
            panic!()
        };
        assert_eq!(route.problem, "x");
    }
}
