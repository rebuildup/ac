//! Action registry: the single definition of every invocable operation.
//!
//! The keyboard handler, the footer hints, the command palette and the
//! reducer all resolve through [`REGISTRY`] — there is no second key
//! table and no render-side availability logic. An [`ActionSpec`] says
//! *what* an action is (title, aliases, chord, availability, confirmation
//! gate, dispatch class); [`crate::tui::interaction`] decides *how* the
//! dispatch executes against the current [`crate::tui::model::Route`].

use crossterm::event::{KeyCode, KeyModifiers};

use crate::tui::model::{Focus, Overlay, Route};

/// Stable identifier of an action. These strings are the public contract
/// between the registry, request tags and tests — never rename casually.
pub type ActionId = &'static str;

// Global
pub const UI_PALETTE: ActionId = "ui.palette";
pub const UI_SIDEBAR: ActionId = "ui.sidebar";
pub const UI_FOCUS_NEXT: ActionId = "ui.focus.next";
pub const UI_FOCUS_PREV: ActionId = "ui.focus.prev";
pub const UI_CLOSE: ActionId = "ui.close";
pub const UI_QUIT: ActionId = "ui.quit";
pub const UI_HELP: ActionId = "ui.help";
pub const UI_THEME: ActionId = "ui.theme";
// Navigation
pub const NAV_HOME: ActionId = "nav.home";
pub const NAV_DISCOVER: ActionId = "nav.discover";
pub const NAV_STATUS: ActionId = "nav.status";
// Home
pub const HOME_GET_PROBLEM: ActionId = "home.get_problem";
pub const HOME_FIND: ActionId = "home.find";
pub const HOME_OPEN_URL: ActionId = "home.open_url";
pub const HOME_SESSIONS: ActionId = "home.sessions";
pub const HOME_REFRESH: ActionId = "home.refresh";
// Discover
pub const DISCOVER_SEARCH: ActionId = "discover.search";
pub const DISCOVER_DETAILS: ActionId = "discover.details";
pub const DISCOVER_JOIN: ActionId = "discover.join";
pub const DISCOVER_REFRESH: ActionId = "discover.refresh";
/// Confirmed join submit — fired only by the confirm overlay's
/// re-dispatch, never bound to a chord or the palette.
pub const JOIN_SUBMIT: ActionId = "join.submit";
// Algorithm workspace
pub const ALG_TAB_1: ActionId = "alg.tab.statement";
pub const ALG_TAB_2: ActionId = "alg.tab.tests";
pub const ALG_TAB_3: ActionId = "alg.tab.analysis";
pub const ALG_TAB_4: ActionId = "alg.tab.submissions";
pub const ALG_SUBTAB_PREV: ActionId = "alg.subtab.prev";
pub const ALG_SUBTAB_NEXT: ActionId = "alg.subtab.next";
pub const ALG_EDIT: ActionId = "alg.edit";
pub const ALG_TEST_RUN: ActionId = "alg.test.run";
pub const ALG_TEST_RERUN: ActionId = "alg.test.rerun";
pub const ALG_COPY: ActionId = "alg.copy";
pub const ALG_SAMPLES: ActionId = "alg.samples";
pub const ALG_SUBMIT: ActionId = "alg.submit";
pub const ALG_REFRESH: ActionId = "alg.refresh";
pub const ALG_ANALYZE: ActionId = "alg.analyze";
pub const ALG_SPEC_BUILD: ActionId = "alg.spec.build";
pub const ALG_SPEC_RELOAD: ActionId = "alg.spec.reload";
pub const ALG_MAX_SOLVE: ActionId = "alg.max.solve";
pub const ALG_MAX_RESOLVE: ActionId = "alg.max.resolve";
pub const ALG_IO_PREVIEW: ActionId = "alg.io.preview";
pub const ALG_IO_WRITE: ActionId = "alg.io.write";
pub const ALG_JOB_CANCEL: ActionId = "alg.job.cancel";
pub const ALG_FILTER: ActionId = "alg.filter";
pub const ALG_SORT: ActionId = "alg.sort";
pub const ALG_SUBMISSION_DETAIL: ActionId = "alg.submission.detail";
pub const ALG_BROWSER: ActionId = "alg.browser";
// Heuristic workspace
pub const HEUR_TAB_1: ActionId = "heur.tab.overview";
pub const HEUR_TAB_2: ActionId = "heur.tab.seeds";
pub const HEUR_TAB_3: ActionId = "heur.tab.evaluation";
pub const HEUR_TAB_4: ActionId = "heur.tab.compare";
pub const HEUR_TAB_5: ActionId = "heur.tab.submissions";
pub const HEUR_PREPARE: ActionId = "heur.prepare";
pub const HEUR_SEEDS_DEFINE: ActionId = "heur.seeds.define";
pub const HEUR_EXPERIMENT_DEFINE: ActionId = "heur.experiment.define";
pub const HEUR_EVAL_RUN: ActionId = "heur.eval.run";
pub const HEUR_EVAL_HOLDOUT: ActionId = "heur.eval.holdout";
pub const HEUR_EVAL_CANCEL: ActionId = "heur.eval.cancel";
pub const HEUR_COMPARE: ActionId = "heur.compare";
pub const HEUR_PROMOTE: ActionId = "heur.promote";
pub const HEUR_SUBMIT: ActionId = "heur.submit";
pub const HEUR_REFRESH: ActionId = "heur.refresh";
// Status / auth
pub const STATUS_REFRESH: ActionId = "status.refresh";
pub const AUTH_OPEN: ActionId = "auth.open";
pub const AUTH_BROWSER: ActionId = "auth.browser";
pub const AUTH_PASTE: ActionId = "auth.paste";
pub const AUTH_IMPORT: ActionId = "auth.import";
// Overlay-internal
pub const OVERLAY_CONFIRM: ActionId = "overlay.confirm";
pub const OVERLAY_DENY: ActionId = "overlay.deny";

/// A keyboard chord: key code plus required modifiers. `Char` chords are
/// context-scoped — they only fire when their action is available *and*
/// the user is not editing text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    /// Key code.
    pub code: KeyCode,
    /// Required modifiers (empty for plain keys).
    pub modifiers: KeyModifiers,
}

impl Chord {
    /// Plain character key.
    #[must_use]
    pub const fn char(key: char) -> Self {
        Self {
            code: KeyCode::Char(key),
            modifiers: KeyModifiers::NONE,
        }
    }

    /// Character with CTRL held.
    #[must_use]
    pub const fn ctrl(key: char) -> Self {
        Self {
            code: KeyCode::Char(key),
            modifiers: KeyModifiers::CONTROL,
        }
    }

    /// Special key with no modifiers.
    #[must_use]
    pub const fn key(code: KeyCode) -> Self {
        Self {
            code,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// Special key with modifiers.
    #[must_use]
    pub const fn mod_key(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self { code, modifiers }
    }
}

/// Snapshot of the context an availability predicate sees. The reducer
/// builds it once per input event; predicates must be cheap and pure.
#[allow(clippy::struct_excessive_bools)]
pub struct ActionContext<'a> {
    /// Active route.
    pub route: &'a Route,
    /// Focus within the active route.
    pub focus: Focus,
    /// Open overlay, if any.
    pub overlay: &'a Overlay,
    /// True while a text field owns input (palette query, form field,
    /// filter). Char chords never fire in this state.
    pub editing: bool,
    /// Whether any daemon job is in flight (suppresses duplicate starts
    /// and enables cancel where supported).
    pub job_in_flight: bool,
}

impl ActionContext<'_> {
    fn on_home(&self) -> bool {
        matches!(self.route, Route::Home)
    }

    fn on_discover(&self) -> bool {
        matches!(self.route, Route::Discover { .. })
    }

    fn overlay_is(&self, pred: impl Fn(&Overlay) -> bool) -> bool {
        !matches!(self.overlay, Overlay::None) && pred(self.overlay)
    }
}

/// Whether an action may fire right now. `Unavailable` actions stay in
/// the registry (Help can explain why); the palette hides them per the
/// screen contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    /// Action may fire.
    Yes,
    /// Action exists but cannot fire; carries the Help-visible reason.
    No(&'static str),
}

/// One registry entry.
pub struct ActionSpec {
    /// Stable id.
    pub id: ActionId,
    /// Human title shown in palette/footer/Help.
    pub title: &'static str,
    /// Extra search terms for the palette (case-folded substring match).
    pub aliases: &'static [&'static str],
    /// Primary chord, if any. Context char chords are scoped by
    /// [`Self::available`].
    pub key: Option<Chord>,
    /// Whether the action appears in the command palette at all.
    /// Legacy/alias actions may be key- or palette-only.
    pub in_palette: bool,
    /// Whether the footer may show this action as a primary hint.
    pub primary: bool,
    /// Current availability.
    pub available: fn(&ActionContext<'_>) -> Availability,
    /// Whether firing requires a confirmation overlay first.
    pub confirm: bool,
}

impl ActionSpec {
    /// Looks up a spec by id.
    #[must_use]
    pub fn find(id: ActionId) -> Option<&'static ActionSpec> {
        REGISTRY.iter().find(|spec| spec.id == id)
    }
}

// -- availability helpers -------------------------------------------------

const fn global(ctx: &ActionContext<'_>) -> Availability {
    if ctx.editing {
        Availability::No("text input is focused")
    } else {
        Availability::Yes
    }
}

fn is_home(ctx: &ActionContext<'_>) -> Availability {
    if matches!(ctx.route, Route::Home) {
        Availability::Yes
    } else {
        Availability::No("Home only")
    }
}

fn is_discover(ctx: &ActionContext<'_>) -> Availability {
    if matches!(ctx.route, Route::Discover { .. }) {
        Availability::Yes
    } else {
        Availability::No("Discover only")
    }
}

fn is_algorithm(ctx: &ActionContext<'_>) -> Availability {
    if matches!(ctx.route, Route::Algorithm(_)) {
        Availability::Yes
    } else {
        Availability::No("Algorithm workspace only")
    }
}

fn is_heuristic(ctx: &ActionContext<'_>) -> Availability {
    if matches!(ctx.route, Route::Heuristic(_)) {
        Availability::Yes
    } else {
        Availability::No("Heuristic workspace only")
    }
}

fn is_status(ctx: &ActionContext<'_>) -> Availability {
    if matches!(ctx.route, Route::Status) {
        Availability::Yes
    } else {
        Availability::No("Status only")
    }
}

fn alg_workspace(ctx: &ActionContext<'_>) -> Availability {
    // Tab actions must be reachable from every tab of the workspace.
    if ctx.editing {
        Availability::No("text input is focused")
    } else if matches!(ctx.route, Route::Algorithm(_)) {
        Availability::Yes
    } else {
        Availability::No("Algorithm workspace only")
    }
}

fn analysis_sub_avail(
    ctx: &ActionContext<'_>,
    sub: crate::tui::model::AnalysisSub,
) -> Availability {
    match ctx.route {
        Route::Algorithm(route)
            if route.tab == crate::tui::model::AlgorithmTab::Analysis && route.analysis == sub =>
        {
            Availability::Yes
        }
        Route::Algorithm(_) => Availability::No("different analysis view"),
        _ => Availability::No("Algorithm workspace only"),
    }
}

fn sub_source(ctx: &ActionContext<'_>) -> Availability {
    analysis_sub_avail(ctx, crate::tui::model::AnalysisSub::Source)
}

fn sub_spec(ctx: &ActionContext<'_>) -> Availability {
    analysis_sub_avail(ctx, crate::tui::model::AnalysisSub::Spec)
}

fn sub_max(ctx: &ActionContext<'_>) -> Availability {
    analysis_sub_avail(ctx, crate::tui::model::AnalysisSub::Max)
}

fn sub_io(ctx: &ActionContext<'_>) -> Availability {
    analysis_sub_avail(ctx, crate::tui::model::AnalysisSub::Io)
}

/// Statement tab only: the problem URL is a statement concern.
fn statement_tab(ctx: &ActionContext<'_>) -> Availability {
    match ctx.route {
        Route::Algorithm(route) if route.tab == crate::tui::model::AlgorithmTab::Statement => {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                Availability::Yes
            }
        }
        Route::Algorithm(_) => Availability::No("Statement tab only"),
        _ => Availability::No("Algorithm workspace only"),
    }
}

fn heur_workspace(ctx: &ActionContext<'_>) -> Availability {
    if ctx.editing {
        Availability::No("text input is focused")
    } else if matches!(ctx.route, Route::Heuristic(_)) {
        Availability::Yes
    } else {
        Availability::No("Heuristic workspace only")
    }
}

fn in_confirm(ctx: &ActionContext<'_>) -> Availability {
    if ctx.overlay_is(|overlay| matches!(overlay, Overlay::Confirm(_))) {
        Availability::Yes
    } else {
        Availability::No("no confirmation pending")
    }
}

// -- registry ---------------------------------------------------------------

/// Every action in the product, in definition order. Palette ties break
/// by this order; context-primary actions come first within each group.
static REGISTRY: &[ActionSpec] = &[
    // -- global ------------------------------------------------------------
    ActionSpec {
        id: UI_PALETTE,
        title: "Commands",
        aliases: &["palette", "command"],
        key: Some(Chord::ctrl('p')),
        in_palette: true,
        primary: true,
        available: global,
        confirm: false,
    },
    ActionSpec {
        id: UI_SIDEBAR,
        title: "Toggle sidebar",
        aliases: &["context", "panel"],
        key: Some(Chord::ctrl('b')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if matches!(ctx.route, Route::Algorithm(_) | Route::Heuristic(_)) {
                Availability::Yes
            } else {
                Availability::No("no sidebar on this screen")
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: UI_FOCUS_NEXT,
        title: "Focus next",
        aliases: &["tab"],
        key: Some(Chord::key(KeyCode::Tab)),
        in_palette: true,
        primary: false,
        available: global,
        confirm: false,
    },
    ActionSpec {
        id: UI_FOCUS_PREV,
        title: "Focus previous",
        aliases: &["shift tab"],
        key: Some(Chord::mod_key(KeyCode::Tab, KeyModifiers::SHIFT)),
        in_palette: true,
        primary: false,
        available: global,
        confirm: false,
    },
    ActionSpec {
        id: UI_CLOSE,
        title: "Close",
        aliases: &["escape", "back"],
        key: Some(Chord::key(KeyCode::Esc)),
        in_palette: true,
        primary: false,
        available: |ctx| {
            if matches!(ctx.overlay, Overlay::None) {
                Availability::No("nothing to close")
            } else {
                Availability::Yes
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: UI_QUIT,
        title: "Quit",
        aliases: &["exit"],
        key: Some(Chord::ctrl('c')),
        in_palette: true,
        primary: false,
        available: global,
        confirm: false,
    },
    ActionSpec {
        id: UI_HELP,
        title: "Help",
        aliases: &["keys", "shortcuts", "?"],
        key: Some(Chord::key(KeyCode::F(1))),
        in_palette: true,
        primary: false,
        available: global,
        confirm: false,
    },
    ActionSpec {
        id: UI_THEME,
        title: "Toggle theme",
        aliases: &["appearance", "dark", "light"],
        key: None,
        in_palette: true,
        primary: false,
        available: global,
        confirm: false,
    },
    // -- navigation ---------------------------------------------------------
    ActionSpec {
        id: NAV_HOME,
        title: "Go to Home",
        aliases: &["home", "start"],
        key: None,
        in_palette: true,
        primary: false,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if matches!(ctx.route, Route::Home) {
                Availability::No("already on Home")
            } else {
                Availability::Yes
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: NAV_DISCOVER,
        title: "Discover contests",
        aliases: &["find", "browse", "contest"],
        key: None,
        in_palette: true,
        primary: false,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if matches!(ctx.route, Route::Discover { .. }) {
                Availability::No("already on Discover")
            } else {
                Availability::Yes
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: NAV_STATUS,
        title: "Status & sign-in",
        aliases: &["status", "account", "sign in", "auth"],
        key: Some(Chord::char('i')),
        in_palette: true,
        primary: false,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if matches!(ctx.route, Route::Status) {
                Availability::No("already on Status")
            } else {
                Availability::Yes
            }
        },
        confirm: false,
    },
    // -- Home ---------------------------------------------------------------
    ActionSpec {
        id: HOME_GET_PROBLEM,
        title: "Get problem",
        aliases: &["problem", "task", "single problem"],
        key: Some(Chord::char('g')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if ctx.on_home() {
                Availability::Yes
            } else {
                Availability::No("Home only")
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: HOME_FIND,
        title: "Find contest",
        aliases: &["search", "new contest"],
        key: Some(Chord::char('c')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if ctx.on_home() {
                Availability::Yes
            } else {
                Availability::No("Home only")
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: HOME_OPEN_URL,
        title: "Open URL or contest ID",
        aliases: &["url", "open", "join by link"],
        key: Some(Chord::char('o')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if ctx.on_home() {
                Availability::Yes
            } else {
                Availability::No("Home only")
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: HOME_SESSIONS,
        title: "All sessions",
        aliases: &["sessions", "resume", "history"],
        key: None,
        in_palette: true,
        primary: false,
        available: is_home,
        confirm: false,
    },
    ActionSpec {
        id: HOME_REFRESH,
        title: "Refresh recents",
        aliases: &["reload", "recent"],
        key: Some(Chord::char('r')),
        in_palette: true,
        primary: false,
        available: is_home,
        confirm: false,
    },
    // -- Discover -----------------------------------------------------------
    ActionSpec {
        id: DISCOVER_SEARCH,
        title: "Search contests",
        aliases: &["filter", "query"],
        key: Some(Chord::char('/')),
        in_palette: true,
        primary: true,
        available: is_discover,
        confirm: false,
    },
    ActionSpec {
        id: DISCOVER_DETAILS,
        title: "View contest details",
        aliases: &["details", "open"],
        key: Some(Chord::key(KeyCode::Enter)),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if ctx.on_discover() && ctx.focus != Focus::Detail {
                Availability::Yes
            } else {
                Availability::No("select a contest in Discover")
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: DISCOVER_JOIN,
        title: "Join contest",
        aliases: &["join", "enter"],
        key: Some(Chord::key(KeyCode::Enter)),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if ctx.on_discover() && ctx.focus == Focus::Detail {
                Availability::Yes
            } else {
                Availability::No("select a contest and open its details first")
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: DISCOVER_REFRESH,
        title: "Refresh contests",
        aliases: &["reload", "sync"],
        key: Some(Chord::char('r')),
        in_palette: true,
        primary: false,
        available: is_discover,
        confirm: false,
    },
    // -- Algorithm workspace -------------------------------------------------
    ActionSpec {
        id: ALG_TAB_1,
        title: "Statement",
        aliases: &["problem", "task"],
        key: Some(Chord::char('1')),
        in_palette: true,
        primary: true,
        available: alg_workspace,
        confirm: false,
    },
    ActionSpec {
        id: ALG_TAB_2,
        title: "Tests",
        aliases: &["test", "cases"],
        key: Some(Chord::char('2')),
        in_palette: true,
        primary: true,
        available: alg_workspace,
        confirm: false,
    },
    ActionSpec {
        id: ALG_TAB_3,
        title: "Analysis",
        aliases: &["analyze", "spec", "max", "io"],
        key: Some(Chord::char('3')),
        in_palette: true,
        primary: true,
        available: alg_workspace,
        confirm: false,
    },
    ActionSpec {
        id: ALG_TAB_4,
        title: "Submissions",
        aliases: &["submit", "history"],
        key: Some(Chord::char('4')),
        in_palette: true,
        primary: true,
        available: alg_workspace,
        confirm: false,
    },
    ActionSpec {
        id: ALG_SUBTAB_PREV,
        title: "Previous analysis view",
        aliases: &["analysis back"],
        key: Some(Chord::char('[')),
        in_palette: true,
        primary: false,
        available: alg_workspace,
        confirm: false,
    },
    ActionSpec {
        id: ALG_SUBTAB_NEXT,
        title: "Next analysis view",
        aliases: &["analysis forward"],
        key: Some(Chord::char(']')),
        in_palette: true,
        primary: false,
        available: alg_workspace,
        confirm: false,
    },
    ActionSpec {
        id: ALG_EDIT,
        title: "Edit source",
        aliases: &["editor", "open source"],
        key: Some(Chord::char('e')),
        in_palette: true,
        primary: true,
        available: is_algorithm,
        confirm: false,
    },
    ActionSpec {
        id: ALG_TEST_RUN,
        title: "Run tests",
        aliases: &["test", "run", "judge"],
        key: Some(Chord::char('t')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if ctx.job_in_flight {
                Availability::No("a job is already running")
            } else {
                match ctx.route {
                    Route::Algorithm(route)
                        if route.tab == crate::tui::model::AlgorithmTab::Tests =>
                    {
                        Availability::Yes
                    }
                    Route::Algorithm(_) => Availability::No("switch to the Tests tab"),
                    _ => Availability::No("Algorithm workspace only"),
                }
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: ALG_TEST_RERUN,
        title: "Run tests again",
        aliases: &["rerun", "repeat test"],
        key: Some(Chord::char('r')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if ctx.job_in_flight {
                Availability::No("a job is already running")
            } else {
                match ctx.route {
                    Route::Algorithm(route)
                        if route.tab == crate::tui::model::AlgorithmTab::Tests =>
                    {
                        Availability::Yes
                    }
                    Route::Algorithm(_) => Availability::No("switch to the Tests tab"),
                    _ => Availability::No("Algorithm workspace only"),
                }
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: ALG_SUBMIT,
        title: "Submit",
        aliases: &["send", "upload"],
        key: Some(Chord::char('u')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                is_algorithm(ctx)
            }
        },
        // Preview→confirm→send: the confirm overlay opens when the
        // `submit.preview` response lands, not before it.
        confirm: false,
    },
    ActionSpec {
        id: ALG_BROWSER,
        title: "Open in browser",
        aliases: &["browser", "external", "official page"],
        key: Some(Chord::char('b')),
        in_palette: true,
        // Primary on the Statement tab so the footer surfaces the
        // official-view escape hatch (VR04).
        primary: true,
        available: statement_tab,
        confirm: false,
    },
    ActionSpec {
        id: ALG_COPY,
        title: "Copy",
        aliases: &["clipboard", "copy link"],
        key: Some(Chord::char('c')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                is_algorithm(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: ALG_SAMPLES,
        title: "Fetch samples",
        aliases: &["samples", "examples"],
        key: Some(Chord::char('g')),
        in_palette: true,
        primary: false,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                is_algorithm(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: ALG_REFRESH,
        title: "Refresh",
        aliases: &["reload"],
        key: Some(Chord::char('r')),
        in_palette: true,
        primary: false,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                match ctx.route {
                    Route::Algorithm(route)
                        if matches!(
                            route.tab,
                            crate::tui::model::AlgorithmTab::Statement
                                | crate::tui::model::AlgorithmTab::Submissions
                        ) =>
                    {
                        Availability::Yes
                    }
                    Route::Algorithm(route)
                        if route.tab == crate::tui::model::AlgorithmTab::Tests =>
                    {
                        Availability::No("use Run tests again on Tests")
                    }
                    Route::Algorithm(_) => Availability::No("the active view owns r"),
                    _ => Availability::No("Algorithm workspace only"),
                }
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: ALG_ANALYZE,
        title: "Run analysis",
        aliases: &["analyze", "source analysis"],
        key: Some(Chord::char('s')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if ctx.job_in_flight {
                Availability::No("a job is already running")
            } else {
                sub_source(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: ALG_SPEC_BUILD,
        title: "Build spec",
        aliases: &["spec", "parse"],
        key: Some(Chord::char('b')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                sub_spec(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: ALG_SPEC_RELOAD,
        title: "Reload spec",
        aliases: &["reload spec"],
        key: Some(Chord::char('r')),
        in_palette: true,
        primary: false,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                sub_spec(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: ALG_MAX_SOLVE,
        title: "Solve bound",
        aliases: &["max solve", "cost"],
        key: Some(Chord::key(KeyCode::Enter)),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("finish editing first")
            } else {
                sub_max(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: ALG_MAX_RESOLVE,
        title: "Resolve bound",
        aliases: &["resolve", "max resolve"],
        key: Some(Chord::char('r')),
        in_palette: true,
        primary: false,
        available: sub_max,
        confirm: false,
    },
    ActionSpec {
        id: ALG_IO_PREVIEW,
        title: "Preview generation",
        aliases: &["io preview", "generate"],
        key: Some(Chord::key(KeyCode::Enter)),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("finish editing first")
            } else {
                sub_io(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: ALG_IO_WRITE,
        title: "Write generated file",
        aliases: &["io write", "save"],
        key: Some(Chord::char('w')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                sub_io(ctx)
            }
        },
        confirm: true,
    },
    ActionSpec {
        id: ALG_JOB_CANCEL,
        title: "Cancel job",
        aliases: &["stop", "abort"],
        key: Some(Chord::char('x')),
        in_palette: true,
        primary: false,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if !ctx.job_in_flight {
                Availability::No("no cancellable job")
            } else {
                is_algorithm(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: ALG_FILTER,
        title: "Filter",
        aliases: &["bounds filter"],
        key: Some(Chord::char('f')),
        in_palette: true,
        primary: false,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                sub_source(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: ALG_SORT,
        title: "Sort",
        aliases: &["bounds sort", "order"],
        key: Some(Chord::char('o')),
        in_palette: true,
        primary: false,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                sub_source(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: ALG_SUBMISSION_DETAIL,
        title: "Show submission",
        aliases: &["submission", "detail"],
        key: Some(Chord::key(KeyCode::Enter)),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                match ctx.route {
                    Route::Algorithm(route)
                        if route.tab == crate::tui::model::AlgorithmTab::Submissions =>
                    {
                        Availability::Yes
                    }
                    Route::Algorithm(_) => Availability::No("switch to Submissions"),
                    _ => Availability::No("Algorithm workspace only"),
                }
            }
        },
        confirm: false,
    },
    // -- Heuristic workspace --------------------------------------------------
    ActionSpec {
        id: HEUR_TAB_1,
        title: "Overview",
        aliases: &["home", "toolset"],
        key: Some(Chord::char('1')),
        in_palette: true,
        primary: true,
        available: heur_workspace,
        confirm: false,
    },
    ActionSpec {
        id: HEUR_TAB_2,
        title: "Seeds",
        aliases: &["seed", "datasets"],
        key: Some(Chord::char('2')),
        in_palette: true,
        primary: true,
        available: heur_workspace,
        confirm: false,
    },
    ActionSpec {
        id: HEUR_TAB_3,
        title: "Evaluation",
        aliases: &["eval", "candidates"],
        key: Some(Chord::char('3')),
        in_palette: true,
        primary: true,
        available: heur_workspace,
        confirm: false,
    },
    ActionSpec {
        id: HEUR_TAB_4,
        title: "Compare",
        aliases: &["comparison", "leaderboard"],
        key: Some(Chord::char('4')),
        in_palette: true,
        primary: true,
        available: heur_workspace,
        confirm: false,
    },
    ActionSpec {
        id: HEUR_TAB_5,
        title: "Submissions",
        aliases: &["submit", "history"],
        key: Some(Chord::char('5')),
        in_palette: true,
        primary: true,
        available: heur_workspace,
        confirm: false,
    },
    ActionSpec {
        id: HEUR_PREPARE,
        title: "Prepare toolset",
        aliases: &["toolset", "setup"],
        key: None,
        in_palette: true,
        // Keyless setup action: stays in the palette but never occupies
        // footer space — it showed as a bare "Prepare toolset" hint even
        // when the toolset was already ready (AHC review).
        primary: false,
        available: is_heuristic,
        confirm: false,
    },
    ActionSpec {
        id: HEUR_SEEDS_DEFINE,
        title: "Define seed set",
        aliases: &["new seeds", "seed set"],
        key: Some(Chord::char('d')),
        in_palette: true,
        primary: false,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                is_heuristic(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: HEUR_EXPERIMENT_DEFINE,
        title: "New experiment",
        aliases: &["experiment", "define"],
        key: Some(Chord::char('n')),
        in_palette: true,
        primary: false,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                is_heuristic(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: HEUR_EVAL_RUN,
        title: "Evaluate",
        aliases: &["eval", "run evaluation"],
        key: Some(Chord::char('e')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if ctx.job_in_flight {
                Availability::No("an evaluation is already running")
            } else {
                is_heuristic(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: HEUR_EVAL_HOLDOUT,
        title: "Evaluate holdout",
        aliases: &["holdout", "eval holdout"],
        key: Some(Chord::char('E')),
        in_palette: true,
        primary: false,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if ctx.job_in_flight {
                Availability::No("an evaluation is already running")
            } else {
                is_heuristic(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: HEUR_EVAL_CANCEL,
        title: "Cancel evaluation",
        aliases: &["cancel eval", "stop"],
        key: Some(Chord::char('x')),
        in_palette: true,
        primary: false,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if !ctx.job_in_flight {
                Availability::No("no cancellable evaluation")
            } else {
                is_heuristic(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: HEUR_COMPARE,
        title: "Compare candidates",
        aliases: &["compare", "diff"],
        key: Some(Chord::char('c')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                is_heuristic(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: HEUR_PROMOTE,
        title: "Promote candidate",
        aliases: &["promote", "baseline"],
        key: Some(Chord::char('p')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                is_heuristic(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: HEUR_SUBMIT,
        title: "Submit candidate",
        aliases: &["submit", "send"],
        key: Some(Chord::char('u')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                is_heuristic(ctx)
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: HEUR_REFRESH,
        title: "Refresh",
        aliases: &["reload"],
        key: Some(Chord::char('r')),
        in_palette: true,
        primary: false,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else {
                is_heuristic(ctx)
            }
        },
        confirm: false,
    },
    // -- Status / auth ---------------------------------------------------------
    ActionSpec {
        id: STATUS_REFRESH,
        title: "Refresh status",
        aliases: &["reload", "recheck"],
        key: Some(Chord::char('r')),
        in_palette: true,
        primary: false,
        available: is_status,
        confirm: false,
    },
    ActionSpec {
        id: AUTH_OPEN,
        title: "Sign in",
        aliases: &["auth", "login", "import"],
        key: Some(Chord::char('i')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if matches!(ctx.overlay, Overlay::None) {
                is_status(ctx)
            } else {
                Availability::No("close the overlay first")
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: AUTH_BROWSER,
        title: "Browser sign-in",
        aliases: &["login", "browser", "official"],
        key: Some(Chord::key(KeyCode::Enter)),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if matches!(
                ctx.overlay,
                Overlay::Auth(crate::tui::model::AuthMode::Browser)
            ) {
                Availability::Yes
            } else {
                Availability::No("auth form is not open")
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: AUTH_PASTE,
        title: "Paste cookie (advanced)",
        aliases: &["cookie", "manual", "paste"],
        key: Some(Chord::char('a')),
        in_palette: true,
        primary: false,
        available: |ctx| {
            if matches!(
                ctx.overlay,
                Overlay::Auth(crate::tui::model::AuthMode::Browser)
            ) {
                Availability::Yes
            } else {
                Availability::No("auth form is not open")
            }
        },
        confirm: false,
    },
    ActionSpec {
        id: AUTH_IMPORT,
        title: "Import cookie",
        aliases: &["cookie", "credential", "paste"],
        key: Some(Chord::char('i')),
        in_palette: true,
        primary: true,
        available: |ctx| {
            if ctx.editing {
                Availability::No("text input is focused")
            } else if matches!(
                ctx.overlay,
                Overlay::Auth(crate::tui::model::AuthMode::Paste)
            ) {
                Availability::Yes
            } else {
                Availability::No("auth form is not open")
            }
        },
        confirm: false,
    },
    // -- overlay-internal ------------------------------------------------------
    ActionSpec {
        id: OVERLAY_CONFIRM,
        title: "Confirm",
        aliases: &["yes", "ok", "accept"],
        key: Some(Chord::key(KeyCode::Enter)),
        in_palette: false,
        primary: true,
        available: in_confirm,
        confirm: false,
    },
    ActionSpec {
        id: OVERLAY_DENY,
        title: "Cancel",
        aliases: &["no", "abort"],
        key: Some(Chord::char('n')),
        in_palette: false,
        primary: false,
        available: in_confirm,
        confirm: false,
    },
];

/// Resolves a chord to the first *available* action in registry order.
/// Returns `None` when editing (char chords are text) or when no spec
/// matches — callers then fall back to primitive navigation.
#[must_use]
pub fn resolve_chord(
    ctx: &ActionContext<'_>,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> Option<ActionId> {
    if ctx.editing {
        return None;
    }
    // `?` stays a Help alias alongside the F1 primary chord (VR08).
    let help_alias = code == KeyCode::Char('?')
        && modifiers == KeyModifiers::NONE
        && REGISTRY
            .iter()
            .any(|spec| spec.id == UI_HELP && matches!((spec.available)(ctx), Availability::Yes));
    if help_alias {
        return Some(UI_HELP);
    }
    REGISTRY.iter().find_map(|spec| {
        let key = spec.key?;
        if key.code == code
            && key.modifiers == modifiers
            && matches!((spec.available)(ctx), Availability::Yes)
        {
            Some(spec.id)
        } else {
            None
        }
    })
}

/// Palette search: case-folded match on title + aliases. Ranking is
/// exact → prefix → substring; ties keep registry order. Only actions
/// with [`Availability::Yes`] appear.
#[must_use]
pub fn search_palette(ctx: &ActionContext<'_>, query: &str) -> Vec<&'static ActionSpec> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return REGISTRY
            .iter()
            .filter(|spec| spec.in_palette && matches!((spec.available)(ctx), Availability::Yes))
            .filter(|spec| spec.primary)
            .chain(REGISTRY.iter().filter(|spec| {
                !spec.primary
                    && spec.in_palette
                    && matches!((spec.available)(ctx), Availability::Yes)
            }))
            .collect();
    }
    let mut ranked: Vec<(u8, &'static ActionSpec)> = Vec::new();
    for spec in REGISTRY {
        if !spec.in_palette || !matches!((spec.available)(ctx), Availability::Yes) {
            continue;
        }
        let mut best = None;
        for hay in std::iter::once(spec.title.to_lowercase())
            .chain(spec.aliases.iter().map(|a| (*a).to_lowercase()))
        {
            let r = if hay == needle {
                0
            } else if hay.starts_with(&needle) {
                1
            } else if hay.contains(&needle) {
                2
            } else {
                continue;
            };
            best = Some(best.map_or(r, |b: u8| b.min(r)));
        }
        if let Some(r) = best {
            ranked.push((r, spec));
        }
    }
    // Stable sort keeps registry order inside each rank.
    ranked.sort_by_key(|(r, _)| *r);
    ranked.into_iter().map(|(_, spec)| spec).collect()
}

/// Footer-relevant actions: available, marked primary, registry order.
#[must_use]
pub fn primary_actions(ctx: &ActionContext<'_>) -> Vec<&'static ActionSpec> {
    REGISTRY
        .iter()
        .filter(|spec| {
            spec.primary && spec.in_palette && matches!((spec.available)(ctx), Availability::Yes)
        })
        .collect()
}

/// Help content: every action with its chord, title and — for
/// unavailable ones — the reason. Includes non-palette actions so the
/// key migration table stays complete.
#[must_use]
pub fn search_help(
    ctx: &ActionContext<'_>,
    query: &str,
) -> Vec<(&'static ActionSpec, Availability)> {
    let needle = query.trim().to_lowercase();
    REGISTRY
        .iter()
        .filter(|spec| {
            spec.title.to_lowercase().contains(&needle)
                || spec
                    .aliases
                    .iter()
                    .any(|a| a.to_lowercase().contains(&needle))
        })
        .map(|spec| (spec, (spec.available)(ctx)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::model::{
        AlgorithmRoute, AlgorithmTab, AnalysisSub, HeuristicRoute, HeuristicTab, Route,
        SurfaceState,
    };
    use ac_session::session::SessionId;

    fn alg_route(tab: AlgorithmTab, sub: AnalysisSub) -> Route {
        Route::Algorithm(Box::new(AlgorithmRoute {
            session: SessionId::new("s-1"),
            problem: "C".to_owned(),
            tab,
            analysis: sub,
            problem_sel: 0,
            surface: SurfaceState::default(),
            statement_scroll: 0,
        }))
    }

    fn heur_route(tab: HeuristicTab) -> Route {
        Route::Heuristic(Box::new(HeuristicRoute {
            session: SessionId::new("s-2"),
            toolset: None,
            experiment: None,
            candidate: None,
            tab,
            sidebar_sel: 0,
            surface: SurfaceState::default(),
        }))
    }

    fn ctx<'a>(route: &'a Route, overlay: &'a Overlay) -> ActionContext<'a> {
        ActionContext {
            route,
            focus: Focus::Content,
            overlay,
            editing: false,
            job_in_flight: false,
        }
    }

    #[test]
    fn registry_ids_are_unique() {
        let mut ids: Vec<&str> = REGISTRY.iter().map(|s| s.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(
            ids.len(),
            REGISTRY.len(),
            "duplicate action ids in registry"
        );
    }

    #[test]
    fn no_chord_conflicts_among_available_actions() {
        let routes = [
            Route::Home,
            Route::Discover {
                query: String::new(),
                selection: 0,
                detail_scroll: 0,
            },
            alg_route(AlgorithmTab::Statement, AnalysisSub::Source),
            alg_route(AlgorithmTab::Tests, AnalysisSub::Source),
            alg_route(AlgorithmTab::Analysis, AnalysisSub::Source),
            alg_route(AlgorithmTab::Analysis, AnalysisSub::Spec),
            alg_route(AlgorithmTab::Analysis, AnalysisSub::Max),
            alg_route(AlgorithmTab::Analysis, AnalysisSub::Io),
            alg_route(AlgorithmTab::Submissions, AnalysisSub::Source),
            heur_route(HeuristicTab::Overview),
            heur_route(HeuristicTab::Seeds),
            heur_route(HeuristicTab::Evaluation),
            heur_route(HeuristicTab::Compare),
            heur_route(HeuristicTab::Submissions),
            Route::Status,
        ];
        let overlay = Overlay::None;
        for route in &routes {
            let ctx = ctx(route, &overlay);
            let mut seen: std::collections::HashMap<(KeyCode, KeyModifiers), ActionId> =
                std::collections::HashMap::new();
            for spec in REGISTRY {
                let Some(key) = spec.key else { continue };
                if !matches!((spec.available)(&ctx), Availability::Yes) {
                    continue;
                }
                let chord = (key.code, key.modifiers);
                if let Some(prev) = seen.insert(chord, spec.id) {
                    panic!(
                        "chord conflict on {route:?}: {prev} vs {} share {chord:?}",
                        spec.id
                    );
                }
            }
        }
    }

    #[test]
    fn resolve_chord_scopes_to_route() {
        let route = Route::Home;
        let overlay = Overlay::None;
        let ctx = ctx(&route, &overlay);
        assert_eq!(
            resolve_chord(&ctx, KeyCode::Char('c'), KeyModifiers::NONE),
            Some(HOME_FIND)
        );
        // 'e' is alg.edit / heur.eval — unavailable on Home.
        assert_eq!(
            resolve_chord(&ctx, KeyCode::Char('e'), KeyModifiers::NONE),
            None
        );
        assert_eq!(
            resolve_chord(&ctx, KeyCode::Char('p'), KeyModifiers::CONTROL),
            Some(UI_PALETTE)
        );
    }

    #[test]
    fn discover_enter_action_tracks_detail_focus() {
        let route = Route::Discover {
            query: String::new(),
            selection: 0,
            detail_scroll: 0,
        };
        let overlay = Overlay::None;
        let mut ctx = ctx(&route, &overlay);
        assert_eq!(
            resolve_chord(&ctx, KeyCode::Enter, KeyModifiers::NONE),
            Some(DISCOVER_DETAILS)
        );

        ctx.focus = Focus::Detail;
        assert_eq!(
            resolve_chord(&ctx, KeyCode::Enter, KeyModifiers::NONE),
            Some(DISCOVER_JOIN)
        );
    }

    #[test]
    fn palette_ranking_exact_prefix_substring() {
        let route = Route::Home;
        let overlay = Overlay::None;
        let ctx = ctx(&route, &overlay);
        let results = search_palette(&ctx, "quit");
        assert_eq!(results.first().map(|s| s.id), Some(UI_QUIT));
        let results = search_palette(&ctx, "stat");
        assert!(results.iter().any(|s| s.id == NAV_STATUS));
        assert!(search_palette(&ctx, "zzz-no-match").is_empty());
        let all = search_palette(&ctx, "");
        assert!(all.len() > 10);
        assert_eq!(all.first().map(|s| s.id), Some(UI_PALETTE));
    }

    #[test]
    fn editing_suspends_all_chords() {
        let route = Route::Home;
        let overlay = Overlay::None;
        let mut ctx = ctx(&route, &overlay);
        ctx.editing = true;
        assert_eq!(
            resolve_chord(&ctx, KeyCode::Char('c'), KeyModifiers::NONE),
            None
        );
        assert_eq!(
            resolve_chord(&ctx, KeyCode::Char('p'), KeyModifiers::CONTROL),
            None
        );
    }

    #[test]
    fn tab_keys_reachable_from_every_algorithm_tab() {
        for tab in AlgorithmTab::ALL {
            let route = alg_route(tab, AnalysisSub::Source);
            let overlay = Overlay::None;
            let ctx = ctx(&route, &overlay);
            for (id, key) in [
                (ALG_TAB_1, '1'),
                (ALG_TAB_2, '2'),
                (ALG_TAB_3, '3'),
                (ALG_TAB_4, '4'),
            ] {
                assert_eq!(
                    resolve_chord(&ctx, KeyCode::Char(key), KeyModifiers::NONE),
                    Some(id),
                    "tab key {key} unreachable on {tab:?}"
                );
            }
        }
    }

    #[test]
    fn r_chord_is_context_unique() {
        // 'r' must resolve to exactly one action per algorithm sub-surface.
        let cases: [(AlgorithmTab, AnalysisSub, Option<&str>); 7] = [
            (
                AlgorithmTab::Statement,
                AnalysisSub::Source,
                Some(ALG_REFRESH),
            ),
            (
                AlgorithmTab::Tests,
                AnalysisSub::Source,
                Some(ALG_TEST_RERUN),
            ),
            (AlgorithmTab::Analysis, AnalysisSub::Source, None),
            (
                AlgorithmTab::Analysis,
                AnalysisSub::Spec,
                Some(ALG_SPEC_RELOAD),
            ),
            (
                AlgorithmTab::Analysis,
                AnalysisSub::Max,
                Some(ALG_MAX_RESOLVE),
            ),
            (AlgorithmTab::Analysis, AnalysisSub::Io, None),
            (
                AlgorithmTab::Submissions,
                AnalysisSub::Source,
                Some(ALG_REFRESH),
            ),
        ];
        for (tab, sub, expected) in cases {
            let route = alg_route(tab, sub);
            let overlay = Overlay::None;
            let ctx = ctx(&route, &overlay);
            assert_eq!(
                resolve_chord(&ctx, KeyCode::Char('r'), KeyModifiers::NONE),
                expected,
                "r chord on {tab:?}/{sub:?}"
            );
        }
    }
}
