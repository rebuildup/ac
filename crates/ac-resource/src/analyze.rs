//! Program-level driver: per-function abstract interpretation with an
//! on-demand call graph and cost summaries (design doc §5.1, §6.2).
//!
//! [`Analyzer`] owns the [`ac_frontend::Program`], caches per-function
//! def-use maps and [`FnSummary`]s, and executes each function body via
//! [`crate::exec`]. Direct calls are inlined *as cost expressions*: the
//! callee's `arg{i}`-parameterized step/iteration exprs are substituted
//! with the caller's actual argument exprs, giving compositional cost
//! without re-executing the callee body.
//!
//! Recursion is detected structurally: a callee whose summary is still
//! being computed returns `None` from [`Analyzer::summary_of`], and the
//! call site falls back to unknown cost + may-diverge.
//!
//! # Budgets
//!
//! [`Analyzer::with_budget`] attaches an [`AnalysisBudget`](crate::budget::AnalysisBudget).
//! The interpreter charges every executed instruction against the
//! per-function and wall-clock limits; on exhaustion the in-flight
//! function's state is degraded (see [`AbsState::degrade`]) and
//! execution stops early. Degradation is always toward `Unknown`/
//! assumptions — never toward a narrower (unsound) bound.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use ac_frontend::{FunctionId, Program};

use crate::budget::AnalysisBudget;
use crate::exec::{DefMaps, exec_function};
use crate::state::{AbsState, FnSummary, Termination};

/// Analyzes one [`Program`], producing per-function summaries and the
/// final abstract states consumed by the report layer.
pub struct Analyzer<'a> {
    /// The program under analysis.
    pub program: &'a Program,
    /// Resource limits (see [`AnalysisBudget`]).
    pub budget: AnalysisBudget,
    /// Analysis start time; wall budget is `started.elapsed()`.
    started: Instant,
    /// Instructions executed in the function currently being analyzed
    /// (saved/restored across nested `analyze_function` calls).
    fn_instrs: u64,
    /// Instructions executed since the last state-wide expr sweep.
    since_sweep: u64,
    /// `None` marks an in-progress (recursive) summary.
    summaries: HashMap<FunctionId, Option<Rc<FnSummary>>>,
    /// Def-use maps per function.
    def_cache: HashMap<FunctionId, Rc<DefMaps>>,
    /// Final abstract states per function (for report emission).
    pub states: HashMap<FunctionId, AbsState>,
}

impl<'a> Analyzer<'a> {
    /// A fresh analyzer over `program` with [`AnalysisBudget::default`].
    #[must_use]
    pub fn new(program: &'a Program) -> Self {
        Self::with_budget(program, AnalysisBudget::default())
    }

    /// A fresh analyzer over `program` with an explicit budget.
    #[must_use]
    pub fn with_budget(program: &'a Program, budget: AnalysisBudget) -> Self {
        Self {
            program,
            started: Instant::now(),
            budget,
            fn_instrs: 0,
            since_sweep: 0,
            summaries: HashMap::new(),
            def_cache: HashMap::new(),
            states: HashMap::new(),
        }
    }

    /// The def-use map of `fid` (built lazily, cached).
    pub fn defs_of(&mut self, fid: FunctionId) -> Rc<DefMaps> {
        if let Some(defs) = self.def_cache.get(&fid) {
            return Rc::clone(defs);
        }
        let function = &self.program.functions[fid.0 as usize];
        let defs = Rc::new(DefMaps::build(function));
        self.def_cache.insert(fid, Rc::clone(&defs));
        defs
    }

    /// The summary of `fid`, analyzing it on demand. Returns `None` when
    /// the function is currently being analyzed (recursion) — callers
    /// must treat that as "unanalyzable".
    pub fn summary_of(&mut self, fid: FunctionId) -> Option<Rc<FnSummary>> {
        if let Some(slot) = self.summaries.get(&fid) {
            slot.clone()
        } else {
            self.analyze_function(fid);
            self.summaries.get(&fid).cloned().flatten()
        }
    }

    /// Analyzes `fid` (no-op if already done or in progress).
    pub fn analyze_function(&mut self, fid: FunctionId) {
        if self.summaries.contains_key(&fid) {
            return;
        }
        // Mark in-progress so recursive calls observe `None`.
        self.summaries.insert(fid, None);
        // Per-function instruction budget: save/restore across nested
        // callee analyses triggered by `summary_of`.
        let saved_instrs = self.fn_instrs;
        self.fn_instrs = 0;
        let state = exec_function(self, fid);
        self.fn_instrs = saved_instrs;
        let summary = Rc::new(summary_from_state(
            fid,
            &self.program.functions[fid.0 as usize],
            &state,
        ));
        self.states.insert(fid, state);
        self.summaries.insert(fid, Some(summary));
    }

    /// Analyzes every function in the program.
    pub fn analyze_all(&mut self) {
        for fid in 0..self.program.functions.len() {
            self.analyze_function(FunctionId(u32::try_from(fid).unwrap_or(u32::MAX)));
        }
    }

    /// Charges one executed abstract instruction against the budgets and
    /// degrades `state` when a limit is hit. Called from
    /// [`exec_block`](crate::exec::exec_block) for every instruction.
    ///
    /// Also enforces the state-entry cap and periodically sweeps stored
    /// expressions back under the node cap (backstop for exprs written
    /// outside the capped production sites).
    pub(crate) fn charge_instr(&mut self, state: &mut AbsState) {
        if state.analysis_aborted {
            return;
        }
        self.fn_instrs = self.fn_instrs.saturating_add(1);
        self.since_sweep = self.since_sweep.saturating_add(1);
        if self.fn_instrs > self.budget.max_instrs_per_function {
            state.degrade("per-function instruction budget exhausted");
            return;
        }
        if self.since_sweep >= 512 {
            self.since_sweep = 0;
            if self.started.elapsed() >= self.budget.max_wall_time {
                state.degrade("wall-clock budget exhausted");
                return;
            }
            if state.entries() > self.budget.max_state_entries {
                state.degrade("abstract-state entry budget exhausted");
                return;
            }
            state.sweep_expr_caps();
        }
    }

    /// Cheap per-instruction checks that do not need periodic batching:
    /// state-entry cap (O(1) `len()` reads) — called every instruction.
    pub(crate) fn check_state_size(&self, state: &mut AbsState) {
        if !state.analysis_aborted && state.entries() > self.budget.max_state_entries {
            state.degrade("abstract-state entry budget exhausted");
        }
    }
}

/// Builds the [`FnSummary`] reported for one function.
fn summary_from_state(
    fid: FunctionId,
    function: &ac_frontend::Function,
    state: &AbsState,
) -> FnSummary {
    let termination = if state.may_diverge {
        Termination::MayDiverge
    } else if state.conditional_termination {
        Termination::Conditional
    } else {
        Termination::Proven
    };
    FnSummary {
        name: function.name.clone(),
        id: fid,
        steps: state.steps.clone(),
        iters: state.iters.clone(),
        termination,
        unknown_cost: state.unknown_cost,
        cost_lower_suspect: state.cost_lower_suspect,
        assumptions: state.assumptions.clone(),
        coverage_gaps: state.coverage_gaps.clone(),
        recursive: state.saw_recursive_call,
        var_ranges: state.var_ranges.clone(),
        var_arg_deps: state.var_arg_deps.clone(),
    }
}
