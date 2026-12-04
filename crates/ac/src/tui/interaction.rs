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
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use ac_ipc::Client;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use serde_json::{Value, json};

use crate::client::{self, CommandError};
use crate::tui::action::{self, ActionContext, ActionId, Availability};
use crate::tui::model::{
    AlgorithmTab, AnalysisSub, ConfirmKind, DetailKind, Focus, FormKind, HeuristicTab, JobKind,
    JobState, LoadState, Overlay, PickerKind, RequestTag, Route, SurfaceState,
};
use crate::tui::ui::layout::Size;
use crate::tui::ui::theme::Theme;

/// How long a daemon call may stay in flight before the UI stops waiting
/// (#277 contract carried over): the worker may still finish, but the
/// screen must not pin on `loading…` forever.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);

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
    /// Masked credential field of the Auth overlay.
    AuthField,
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

/// The whole interactive state. [`reduce`] mutates it; the runtime owns
/// the channels that deliver [`Event::DaemonResult`]s.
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
    /// Request generation — bumped whenever the target context changes
    /// so in-flight responses can be matched and stale ones discarded
    /// from the view.
    pub generation: u64,
    /// Per-kind job lifecycle.
    pub jobs: BTreeMap<JobKind, JobState>,
    /// Action ids currently in flight — duplicate starts are suppressed.
    pub active_actions: HashSet<ActionId>,
    /// Generic response cache keyed by `target:action`.
    pub cache: BTreeMap<String, CacheEntry>,
    /// Status-line message; cleared on the next navigation.
    pub notice: Option<String>,
    /// Text field owning input, if any.
    pub edit: Option<EditTarget>,
    /// Scratch buffer for [`EditTarget::AuthField`] — never rendered
    /// unmasked and never stored in [`SurfaceState::drafts`].
    pub auth_buf: String,
    /// Draft fields per open form kind; survives overlay close/reopen
    /// within the session so accidental Esc does not lose input — the
    /// discard-confirm contract decides when it is actually dropped.
    pub form_drafts: BTreeMap<FormKind, BTreeMap<String, String>>,
    /// Action waiting inside a [`Overlay::Confirm`]; fired (bypassing
    /// the confirm gate) only when the user picks Confirm.
    pub pending_confirm: Option<ActionId>,
    /// Set by [`Effect::Quit`]; the runtime exits the loop.
    pub quit: bool,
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
            generation: 0,
            jobs: BTreeMap::new(),
            active_actions: HashSet::new(),
            cache: BTreeMap::new(),
            notice: None,
            edit: None,
            auth_buf: String::new(),
            form_drafts: BTreeMap::new(),
            pending_confirm: None,
            quit: false,
        }
    }

    /// Snapshot for availability predicates.
    fn action_ctx(&self) -> ActionContext<'_> {
        ActionContext {
            route: &self.route,
            focus: self.focus,
            overlay: &self.overlay,
            // Palette/Help queries are overlay-local editing; they must
            // not suspend route actions (the palette itself fires them).
            editing: self.edit.is_some()
                && !matches!(self.overlay, Overlay::Palette { .. } | Overlay::Help { .. }),
            sidebar_visible: self.sidebar_visible,
            narrow: self.size.width < 100,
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
            EditTarget::AuthField => Some(&mut self.auth_buf),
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
    /// Daemon link changed (disconnect/reconnect). `reason` on `Down`.
    Link(Link),
    /// Periodic tick for spinners, timeouts and message expiry.
    Tick,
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
            // Narrow layouts auto-hide the sidebar; the user can still
            // summon it with Ctrl+B (picker overlay).
            if width < 100 {
                state.sidebar_visible = false;
            }
        }
        Event::DaemonResult { tag, result } => apply_response(state, &tag, result, &mut fx),
        Event::Link(link) => state.link = link,
        Event::Tick => {
            // Job progress refresh and message expiry are driven by the
            // runtime's poll cadence; the reducer only ages the notice.
            if state.notice.is_some() {
                // Notices persist until the next action; expiry is a
                // runtime concern (it emits a synthetic clear via Link?
                // no — keep notices sticky per contract: "message は
                // body 内の status 行" until replaced).
            }
        }
    }
    fx
}

// -- key handling -----------------------------------------------------------

fn reduce_key(state: &mut State, key: KeyEvent, fx: &mut Vec<Effect>) {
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
        match state.route.clone() {
            Route::Algorithm(_) | Route::Heuristic(_) | Route::Discover { .. } => {
                navigate(state, Route::Home, fx);
            }
            Route::Home | Route::Status => {}
        }
        return;
    }

    // 4. Route-level chord resolution through the registry.
    let ctx = state.action_ctx();
    if let Some(id) = action::resolve_chord(&ctx, key.code, key.modifiers) {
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
                EditTarget::PaletteQuery | EditTarget::HelpQuery => close_overlay(state, fx),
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
                    // SurfaceQuery commits implicitly; form fields
                    // advance via form logic in T03+.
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
                }
                KeyCode::Char(c)
                    if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
                {
                    if let Some(buf) = state.edit_buf_mut() {
                        buf.push(c);
                    }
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
            _ => {}
        },
        Overlay::Picker(_) | Overlay::Form(_) | Overlay::Detail(_) | Overlay::Auth => {
            // Form/detail navigation is filled in per surface (T03+);
            // the shared skeleton already handles Esc and arrows.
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

fn move_overlay_sel(state: &mut State, delta: isize) {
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
        Overlay::Help { .. } => action::registry_len().max(1),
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

fn activate_overlay_sel(state: &mut State, fx: &mut Vec<Effect>) {
    match state.overlay.clone() {
        Overlay::Palette { query } => {
            let ctx = state.action_ctx();
            let results = action::search_palette(&ctx, &query);
            if let Some(spec) = results
                .get(state.overlay_sel)
                .copied()
                .or_else(|| results.first().copied())
            {
                let id = spec.id;
                close_overlay(state, fx);
                fire_action(state, id, fx);
            }
        }
        Overlay::Help { .. } => close_overlay(state, fx),
        Overlay::Confirm(kind) => confirm_overlay(state, &kind, fx),
        Overlay::Picker(kind) => {
            // Picker activation is surface-specific; T03+ wires the
            // selection payload. For now Enter closes with a notice.
            let _ = kind;
            close_overlay(state, fx);
        }
        Overlay::Form(_) | Overlay::Detail(_) | Overlay::Auth | Overlay::None => {}
    }
}

/// Primitive list/scroll navigation when no registry chord matched.
/// j/k and arrows move the active surface's selection and scroll;
/// Enter activates the surface's primary action.
fn reduce_nav_key(state: &mut State, key: KeyEvent, fx: &mut Vec<Effect>) {
    if key.code == KeyCode::Enter {
        if let Some(id) = primary_action(state) {
            fire_action(state, id, fx);
        }
        return;
    }
    let nav = match key.code {
        KeyCode::Up => Some(-1),
        KeyCode::Down => Some(1),
        _ => None,
    };
    if let Some(dir) = nav {
        if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT {
            nudge_selection(state, dir);
            return;
        }
    }
    match key.code {
        KeyCode::Char('k') if key.modifiers.is_empty() => {
            nudge_selection(state, -1);
        }
        KeyCode::Char('j') if key.modifiers.is_empty() => {
            nudge_selection(state, 1);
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

fn nudge_selection(state: &mut State, dir: isize) {
    // Sidebar focus moves the sidebar selection; every other focus
    // region moves the active surface's selection.
    let sidebar = state.focus == Focus::Sidebar;
    match &mut state.route {
        Route::Discover { selection, .. } => {
            *selection = ((*selection as isize + dir).max(0)) as usize;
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
        Route::Home | Route::Status => {}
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
    } else if let Some(surface) = surface_mut(state) {
        if down {
            surface.scroll = surface.scroll.saturating_add(page);
        } else {
            surface.scroll = surface.scroll.saturating_sub(page);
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
        Route::Algorithm(route) => match route.tab {
            AlgorithmTab::Statement => Some(action::ALG_EDIT),
            AlgorithmTab::Tests => Some(action::ALG_TEST_RUN),
            AlgorithmTab::Analysis => match route.analysis {
                AnalysisSub::Source => Some(action::ALG_ANALYZE),
                AnalysisSub::Spec => Some(action::ALG_SPEC_BUILD),
                AnalysisSub::Max => Some(action::ALG_MAX_SOLVE),
                AnalysisSub::Io => Some(action::ALG_IO_PREVIEW),
            },
            AlgorithmTab::Submissions => Some(action::ALG_SUBMISSION_DETAIL),
        },
        Route::Heuristic(route) => match route.tab {
            HeuristicTab::Overview => Some(action::HEUR_PREPARE),
            HeuristicTab::Seeds => Some(action::HEUR_SEEDS_DEFINE),
            HeuristicTab::Evaluation => Some(action::HEUR_EVAL_RUN),
            HeuristicTab::Compare => Some(action::HEUR_PROMOTE),
            HeuristicTab::Submissions => None,
        },
        Route::Status => Some(action::STATUS_REFRESH),
    }
}

fn reduce_paste(state: &mut State, text: &str, _fx: &mut Vec<Effect>) {
    // Paste goes to the active edit buffer; the Auth overlay accepts it
    // (masked) per the credential-import contract.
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
            if state.size.width < 100 {
                state.overlay = Overlay::Picker(PickerKind::Sidebar);
                state.pre_overlay_focus = state.focus;
                state.focus = Focus::Overlay;
            } else {
                state.sidebar_visible = !state.sidebar_visible;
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
        action::HOME_OPEN_URL => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Form(FormKind::Lookup);
            state.overlay_sel = 0;
        }
        action::HOME_SESSIONS => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Picker(PickerKind::Sessions);
            state.overlay_sel = 0;
        }
        action::HOME_REFRESH => issue_fetch(state, "session.list", json!({}), fx),
        // -- Discover ---------------------------------------------------------
        action::DISCOVER_SEARCH | action::ALG_FILTER | action::ALG_SORT => {
            state.edit = Some(EditTarget::SurfaceQuery);
        }
        action::DISCOVER_JOIN => {
            // Join wizard opens with the selected contest as draft.
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Form(FormKind::Join);
            state.overlay_sel = 0;
        }
        action::DISCOVER_REFRESH => issue_fetch(state, "contest.list", json!({}), fx),
        // -- Algorithm tabs ----------------------------------------------------
        action::ALG_TAB_1 | action::ALG_TAB_2 | action::ALG_TAB_3 | action::ALG_TAB_4 => {
            let mut changed = false;
            if let Route::Algorithm(route) = &mut state.route {
                let tab = match id {
                    action::ALG_TAB_1 => AlgorithmTab::Statement,
                    action::ALG_TAB_2 => AlgorithmTab::Tests,
                    action::ALG_TAB_3 => AlgorithmTab::Analysis,
                    _ => AlgorithmTab::Submissions,
                };
                changed = route.tab != tab;
                route.tab = tab;
                route.surface.selection = 0;
                route.surface.scroll = 0;
                route.surface.detail_scroll = 0;
            }
            if changed {
                state.bump_generation();
            }
        }
        action::ALG_SUBTAB_PREV => {
            if let Route::Algorithm(route) = &mut state.route {
                route.analysis = route.analysis.prev();
            }
        }
        action::ALG_SUBTAB_NEXT => {
            if let Route::Algorithm(route) = &mut state.route {
                route.analysis = route.analysis.next();
            }
        }
        action::ALG_EDIT => {
            // Editor launch needs the resolved source path; the surface
            // issues session.resolve + editor flow (existing #239 path).
            fx.push(Effect::Notice {
                text: "edit: resolve source path (wired per surface)".to_owned(),
            });
        }
        action::ALG_TEST_RUN | action::ALG_TEST_RERUN => {
            start_job(state, JobKind::Test, "algorithm.test", json!({}), fx);
        }
        action::ALG_COPY => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Picker(PickerKind::Copy);
            state.overlay_sel = 0;
        }
        action::ALG_SAMPLES => issue_fetch(state, "problem.samples", json!({}), fx),
        action::ALG_SUBMIT => {
            // Preview first; send only after explicit confirm (AC-04).
            issue_fetch(state, "submit.preview", json!({}), fx);
        }
        action::ALG_REFRESH => issue_fetch(state, "problem.get", json!({}), fx),
        action::ALG_ANALYZE => start_job(
            state,
            JobKind::SourceAnalysis,
            "source.analyze",
            json!({}),
            fx,
        ),
        action::ALG_SPEC_BUILD | action::ALG_SPEC_RELOAD => {
            start_job(state, JobKind::SpecBuild, "spec.build", json!({}), fx);
        }
        action::ALG_MAX_SOLVE | action::ALG_MAX_RESOLVE => {
            start_job(state, JobKind::MaxSolve, "max.solve", json!({}), fx);
        }
        action::ALG_IO_PREVIEW => {
            start_job(state, JobKind::IoGenerate, "io.generate", json!({}), fx);
        }
        action::ALG_IO_WRITE => {
            // Write is confirm-gated; reaching here means confirmed.
            issue_fetch(state, "io.generate", json!({ "write": true }), fx);
        }
        // Selection moves are handled by reduce_nav_key; these ids
        // exist so the palette can offer them (dispatch is a no-op).
        action::ALG_JOB_CANCEL | action::HEUR_EVAL_CANCEL => cancel_jobs(state, fx),
        action::ALG_SUBMISSION_DETAIL => {
            state.overlay = Overlay::Detail(DetailKind::Submission { id: String::new() });
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
        }
        action::ALG_BROWSER => {
            fx.push(Effect::Notice {
                text: "browser: url resolved per surface".to_owned(),
            });
        }
        // -- Heuristic tabs -----------------------------------------------------
        action::HEUR_TAB_1
        | action::HEUR_TAB_2
        | action::HEUR_TAB_3
        | action::HEUR_TAB_4
        | action::HEUR_TAB_5 => {
            let mut changed = false;
            if let Route::Heuristic(route) = &mut state.route {
                let tab = match id {
                    action::HEUR_TAB_1 => HeuristicTab::Overview,
                    action::HEUR_TAB_2 => HeuristicTab::Seeds,
                    action::HEUR_TAB_3 => HeuristicTab::Evaluation,
                    action::HEUR_TAB_4 => HeuristicTab::Compare,
                    _ => HeuristicTab::Submissions,
                };
                changed = route.tab != tab;
                route.tab = tab;
                route.surface.selection = 0;
                route.surface.scroll = 0;
            }
            if changed {
                state.bump_generation();
            }
        }
        action::HEUR_PREPARE => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Form(FormKind::Toolset);
            state.overlay_sel = 0;
        }
        action::HEUR_SEEDS_DEFINE => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Form(FormKind::Seed);
            state.overlay_sel = 0;
        }
        action::HEUR_EXPERIMENT_DEFINE => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Form(FormKind::Experiment);
            state.overlay_sel = 0;
        }
        action::HEUR_EVAL_RUN => start_job(
            state,
            JobKind::Evaluation,
            "eval.start",
            json!({ "holdout": false }),
            fx,
        ),
        action::HEUR_EVAL_HOLDOUT => start_job(
            state,
            JobKind::Evaluation,
            "eval.start",
            json!({ "holdout": true }),
            fx,
        ),
        action::HEUR_COMPARE => {
            if let Route::Heuristic(route) = &mut state.route {
                route.tab = HeuristicTab::Compare;
            }
        }
        action::HEUR_PROMOTE => {
            // Confirm-gated; confirm path re-fires "heur.promote.confirm".
            fx.push(Effect::Notice {
                text: "promote: needs selected candidate".to_owned(),
            });
        }
        action::HEUR_SUBMIT => issue_fetch(state, "heuristic.submit.preview", json!({}), fx),
        action::HEUR_REFRESH => issue_fetch(state, "experiment.get", json!({}), fx),
        // -- Status / auth -------------------------------------------------------
        action::STATUS_REFRESH => issue_fetch(state, "auth.status", json!({}), fx),
        action::AUTH_OPEN => {
            state.pre_overlay_focus = state.focus;
            state.focus = Focus::Overlay;
            state.overlay = Overlay::Auth;
            state.overlay_sel = 0;
            state.auth_buf.clear();
            state.edit = Some(EditTarget::AuthField);
        }
        action::AUTH_IMPORT => issue_fetch(state, "auth.import", json!({}), fx),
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
    // Regions depend on the route: workspaces have sidebar+tabs+content+
    // detail; Discover has content+detail; Home/Status are content-only.
    let workspace = matches!(state.route, Route::Algorithm(_) | Route::Heuristic(_));
    let has_detail = workspace || matches!(state.route, Route::Discover { .. });
    let mut regions: Vec<Focus> = Vec::new();
    if workspace && state.sidebar_visible && state.size.width >= 100 {
        regions.push(Focus::Sidebar);
    }
    if workspace {
        regions.push(Focus::Tabs);
    }
    regions.push(Focus::Content);
    if has_detail {
        regions.push(Focus::Detail);
    }
    let cur = regions.iter().position(|f| *f == state.focus).unwrap_or(0);
    let next = ((cur as isize + dir).rem_euclid(regions.len() as isize)) as usize;
    state.focus = regions[next];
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
    let _ = fx;
}

// -- effects → daemon ---------------------------------------------------------

/// Cache key for a fetch: target + action.
fn cache_key(tag: &RequestTag) -> String {
    format!("{}:{}", tag.target, tag.action)
}

/// Issues a plain daemon call tagged with the current target/generation.
fn issue_fetch(state: &mut State, method: &'static str, params: Value, fx: &mut Vec<Effect>) {
    // Coalesce duplicate in-flight requests for the same method — a
    // second keypress while the daemon works must not double-execute.
    if !state.active_actions.insert(method) {
        fx.push(Effect::Notice {
            text: format!("{method} is already in flight"),
        });
        return;
    }
    let tag = RequestTag::new(state.route.target_key(), method, state.generation);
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
    if state.jobs.get(&kind).is_some_and(JobState::in_flight) {
        return; // in-flight suppression (contract: no double execution)
    }
    state.jobs.insert(kind, JobState::Submitting);
    issue_fetch(state, method, params, fx);
}

/// Cancels every in-flight job that the daemon contract supports; the
/// reducer only *requests* — terminal state still arrives via results.
fn cancel_jobs(state: &mut State, fx: &mut Vec<Effect>) {
    let mut methods = Vec::new();
    for (kind, job) in &mut state.jobs {
        if job.in_flight() {
            *job = JobState::Cancelling;
            if let Some(method) = match kind {
                JobKind::SourceAnalysis => Some("source.analyze.cancel"),
                JobKind::Evaluation => Some("eval.cancel"),
                _ => None,
            } {
                methods.push(method);
            }
        }
    }
    for method in methods {
        issue_fetch(state, method, json!({}), fx);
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
    state.active_actions.remove(tag.action);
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

/// Route-level bookkeeping for a current response: job completion and
/// user-facing notices. Per-surface interpretation lands with T03+.
fn on_current_response(state: &mut State, tag: &RequestTag, fx: &mut Vec<Effect>) {
    let cached = state.cache.get(&cache_key(tag)).map(|e| e.state.clone());
    match tag.action {
        "algorithm.test" | "source.analyze" | "eval.start" | "spec.build" | "max.solve"
        | "io.generate" => {
            let kind = match tag.action {
                "algorithm.test" => JobKind::Test,
                "source.analyze" => JobKind::SourceAnalysis,
                "eval.start" => JobKind::Evaluation,
                "spec.build" => JobKind::SpecBuild,
                "max.solve" => JobKind::MaxSolve,
                _ => JobKind::IoGenerate,
            };
            match cached {
                Some(LoadState::Ready(_)) => {
                    state.jobs.insert(kind, JobState::Terminal);
                }
                Some(LoadState::Failed { reason, .. }) => {
                    state.jobs.insert(kind, JobState::Failed { reason });
                }
                _ => {}
            }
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

/// Executes [`Effect`]s against the daemon and feeds results back as
/// events. Owns the client, worker threads and the pending table — the
/// reducer stays pure.
pub struct Runtime {
    client: Client,
    pending: HashMap<u64, PendingCall>,
    next_call: u64,
    results: Receiver<(u64, Result<Value, String>)>,
    result_tx: Sender<(u64, Result<Value, String>)>,
    /// Reconnect plumbing mirrors the previous TUI: `client::connect`
    /// is injectable for tests.
    connect: std::sync::Arc<dyn Fn() -> Result<Client, CommandError> + Send + Sync>,
    connect_tx: Sender<Result<Client, String>>,
    connect_result: Receiver<Result<Client, String>>,
    reconnecting: bool,
}

impl Runtime {
    /// Wraps an established client.
    #[must_use]
    pub fn new(client: Client) -> Self {
        let (result_tx, results) = channel();
        let (connect_tx, connect_result) = channel();
        Self {
            client,
            pending: HashMap::new(),
            next_call: 0,
            results,
            result_tx,
            connect: std::sync::Arc::new(client::connect),
            connect_tx,
            connect_result,
            reconnecting: false,
        }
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
                } => self.spawn_call(tag, method, params, None),
                Effect::CallReport { tag, run } => {
                    self.spawn_call(tag, "source.analyze.report", json!({}), Some(run));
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
        let client = self.client.clone();
        let tx = self.result_tx.clone();
        thread::spawn(move || {
            let result = match report_run {
                Some(run) => {
                    client::source_analyze_report(&client, &run).map_err(|e| e.to_string())
                }
                None => client
                    .call(method, params)
                    .map_err(|err| CommandError::from_call(method, err).to_string()),
            };
            let _ = tx.send((id, result));
        });
    }

    /// Drains completed calls into reducer events. Also expires calls
    /// past [`CALL_TIMEOUT`] — the worker may still deliver later; with
    /// no pending entry its result is dropped.
    pub fn drain(&mut self, state: &mut State, fx_out: &mut Vec<Effect>) {
        let now = Instant::now();
        let expired: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, p)| now.duration_since(p.issued_at) >= CALL_TIMEOUT)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            if let Some(p) = self.pending.remove(&id) {
                state.active_actions.remove(p.tag.action);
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
                // Route the result through the reducer so cache/generation
                // rules apply uniformly.
                let _ = reduce(state, Event::DaemonResult { tag: p.tag, result });
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::assert_is_empty)]
mod tests {
    use super::*;
    use crate::tui::model::{AlgorithmRoute, AlgorithmTab, AnalysisSub, SurfaceState};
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

    fn alg_state(tab: AlgorithmTab, sub: AnalysisSub) -> State {
        let mut state = state_at_home();
        state.route = Route::Algorithm(Box::new(AlgorithmRoute {
            session: SessionId::new("s-1"),
            problem: "C".to_owned(),
            tab,
            analysis: sub,
            problem_sel: 0,
            surface: SurfaceState::default(),
            statement_scroll: 0,
        }));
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
    fn resize_bands_and_sidebar_auto_hide() {
        let mut state = state_at_home();
        state.sidebar_visible = true;
        reduce(
            &mut state,
            Event::Resize {
                width: 90,
                height: 30,
            },
        );
        assert!(!state.sidebar_visible, "compact width hides sidebar");
        reduce(
            &mut state,
            Event::Resize {
                width: 130,
                height: 40,
            },
        );
        // Widening does not resurrect the sidebar — user toggles it.
        assert!(!state.sidebar_visible);
    }

    #[test]
    fn tab_switch_bumps_generation_and_resets_surface() {
        let mut state = alg_state(AlgorithmTab::Statement, AnalysisSub::Source);
        if let Route::Algorithm(route) = &mut state.route {
            route.surface.selection = 7;
        }
        let gen_before = state.generation;
        let fx = reduce(&mut state, char_key('2'));
        let Route::Algorithm(route) = &state.route else {
            panic!()
        };
        assert_eq!(route.tab, AlgorithmTab::Tests);
        assert_eq!(route.surface.selection, 0);
        assert!(state.generation > gen_before);
        assert!(fx.is_empty());
    }

    #[test]
    fn stale_generation_response_does_not_clobber_cache() {
        let mut state = alg_state(AlgorithmTab::Tests, AnalysisSub::Source);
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
        let mut state = alg_state(AlgorithmTab::Tests, AnalysisSub::Source);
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
    fn confirm_gate_requires_explicit_confirm() {
        let mut state = alg_state(AlgorithmTab::Statement, AnalysisSub::Source);
        // 'u' submit → confirm overlay, no daemon call yet.
        let fx = reduce(&mut state, char_key('u'));
        assert!(call_effects(&fx).is_empty());
        assert!(matches!(
            state.overlay,
            Overlay::Confirm(ConfirmKind::SubmitAlgorithm { .. })
        ));
        assert_eq!(state.pending_confirm, Some(action::ALG_SUBMIT));
        // Cancel (sel 0 + Enter) → nothing fires.
        reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(state.overlay, Overlay::None));
        // Re-open, move to Confirm (sel 1), Enter → preview call fires.
        reduce(&mut state, char_key('u'));
        reduce(&mut state, key(KeyCode::Right, KeyModifiers::NONE));
        let fx = reduce(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(call_effects(&fx).len(), 1);
        assert_eq!(call_effects(&fx)[0].0, "submit.preview");
    }

    #[test]
    fn esc_without_overlay_navigates_home() {
        let mut state = alg_state(AlgorithmTab::Statement, AnalysisSub::Source);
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
        // On algorithm workspace with sidebar: Sidebar → Tabs → Content → Detail.
        let mut state = alg_state(AlgorithmTab::Statement, AnalysisSub::Source);
        state.focus = Focus::Sidebar;
        reduce(&mut state, key(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(state.focus, Focus::Tabs);
        reduce(&mut state, key(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(state.focus, Focus::Content);
        reduce(&mut state, key(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(state.focus, Focus::Detail);
        reduce(&mut state, key(KeyCode::Tab, KeyModifiers::SHIFT));
        assert_eq!(state.focus, Focus::Content);
    }

    #[test]
    fn form_esc_with_draft_asks_discard_confirm() {
        let mut state = alg_state(AlgorithmTab::Statement, AnalysisSub::Source);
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
        let mut state = state_at_home();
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
}
