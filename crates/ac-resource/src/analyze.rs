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

use std::collections::HashMap;
use std::rc::Rc;

use ac_frontend::{FunctionId, Program};

use crate::exec::{DefMaps, exec_function};
use crate::state::{AbsState, FnSummary, Termination};

/// Analyzes one [`Program`], producing per-function summaries and the
/// final abstract states consumed by the report layer.
pub struct Analyzer<'a> {
    /// The program under analysis.
    pub program: &'a Program,
    /// `None` marks an in-progress (recursive) summary.
    summaries: HashMap<FunctionId, Option<Rc<FnSummary>>>,
    /// Def-use maps per function.
    def_cache: HashMap<FunctionId, Rc<DefMaps>>,
    /// Final abstract states per function (for report emission).
    pub states: HashMap<FunctionId, AbsState>,
}

impl<'a> Analyzer<'a> {
    /// A fresh analyzer over `program`.
    #[must_use]
    pub fn new(program: &'a Program) -> Self {
        Self {
            program,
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
        let state = exec_function(self, fid);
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
        assumptions: state.assumptions.clone(),
        coverage_gaps: state.coverage_gaps.clone(),
        recursive: state.saw_recursive_call,
    }
}
