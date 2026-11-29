//! Visualizations: references to rendered evaluation artifacts (H-06).
//!
//! Artifacts may be local files produced by the official visualizer or
//! generated views, or links to the official web visualizer as a fallback.
//! The artifact itself lives on disk; this record keeps the pointers and
//! the context needed to interpret it.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ids::{ExperimentId, TrialId};

/// Kind of visualization artifact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VisualizationKind {
    /// SVG output.
    Svg,
    /// HTML output.
    Html,
    /// Raster image (PNG etc.).
    Image,
    /// Official web visualizer (fallback when local rendering is
    /// unavailable).
    OfficialWeb,
}

/// A pointer to a rendered visualization with its evaluation context.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Visualization {
    /// Experiment the visualization belongs to, when experiment-scoped.
    pub experiment: Option<ExperimentId>,
    /// Trial the visualization shows, when trial-scoped.
    pub trial: Option<TrialId>,
    /// Seed being visualized, when seed-scoped.
    pub seed: Option<u64>,
    /// Artifact kind.
    pub kind: VisualizationKind,
    /// Local artifact path. `None` for [`VisualizationKind::OfficialWeb`].
    pub path: Option<PathBuf>,
    /// Official web URL, when the artifact is the online visualizer.
    pub url: Option<String>,
}
