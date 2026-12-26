/// Active overlay/modal context.
#[derive(Clone, Debug, PartialEq)]
pub enum Overlay {
    /// Normal dashboard.
    None,
    /// Command Palette (`Ctrl+P` / `:`).
    Palette {
        /// Fuzzy filter text.
        query: String,
        /// Selected item index.
        index: usize,
    },
    /// Settings overlay (`,`).
    Settings {
        /// Selected section index.
        section: usize,
        /// Selected item index within the section.
        item: usize,
    },
    /// Join contest modal (`J`).
    Join {
        /// Contest id input buffer.
        input: String,
    },
    /// Waiting for official submit form details.
    SubmitPreparing {
        /// Correlates the result with its opening action.
        request: u64,
        /// Target displayed while verification runs.
        target: String,
    },
    /// Submit confirmation with a pinned problem, source and official language.
    SubmitConfirm(std::sync::Arc<crate::commands::submit::SubmitPlan>),
    /// Submission stopped or needs an official-page check.
    SubmitFeedback {
        /// Explanation and next step.
        message: String,
        /// Official page that the user may open.
        browser_url: Option<String>,
    },
    /// Doctor diagnostics modal (`d` / palette).
    Doctor,
    /// Preview and confirm changes to one contest's generated Rust files.
    RustUpdate {
        request: u64,
        contest: String,
        result: Option<Result<crate::rust_env::update::Report, String>>,
        scroll: u16,
    },
    /// Keybindings help overlay (`?`).
    Help,
    /// Contests overlay (`c` / header chip / palette): workspace
    /// switcher + active/upcoming list + direct join.
    Contests {
        /// Selected section (0 workspace, 1 remote, 2 join).
        section: usize,
        /// Selected row within the section.
        item: usize,
        /// Direct-join input buffer.
        input: String,
    },
    /// Profile overlay (`u` / account chip / palette): rating
    /// history, recent submissions, offline rate calculator.
    Profile {
        /// Active tab (0 overview, 1 submissions, 2 calculator).
        tab: usize,
        /// Selected row within the scrollable tabs.
        item: usize,
        /// Calculator performance input buffer (tab 2).
        input: String,
    },
}
