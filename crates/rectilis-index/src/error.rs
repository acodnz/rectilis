// SPDX-License-Identifier: MIT OR Apache-2.0
use std::fmt;
use std::io;
use std::path::PathBuf;

/// Everything that can go wrong building, opening or querying an index.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    /// The file system failed: a read, a write, a rename or a lock.
    #[error("I/O error: {0}")]
    Io(#[source] std::io::Error),
    /// The GDSII source could not be read.
    #[error("GDSII error: {0}")]
    Gds(#[from] rectilis_gds::GdsError),
    /// The OASIS source could not be read.
    #[error("OASIS error: {0}")]
    Oasis(#[from] rectilis_oasis::OasisError),
    /// The index does not say what an index says: a bad magic, a checksum that does not
    /// match, a length that points outside the file.
    #[error("corrupt index: {what} at offset {offset}")]
    Corrupt {
        /// Which table, or which part of the build, the message names.
        what: &'static str,
        /// Where in the index the trouble is.
        offset: u64,
    },
    /// The source has changed since the index was built, so the index describes a file that is
    /// no longer there. Rebuild it.
    #[error("index is stale: {reason}")]
    Stale {
        /// Which of the source's facts no longer matches.
        reason: &'static str,
    },
    /// The index was written to another version of this format. An index of another version
    /// is rebuilt, never read.
    #[error("unsupported index format version {found}")]
    FormatVersion {
        /// The version the index carries.
        found: u32,
    },
    /// The source defines one cell twice, so a reference to it has no single meaning.
    #[error("cell {0:?} is defined more than once")]
    DuplicateCell(String),
    /// A cell places itself, directly or through its children, so the hierarchy has no
    /// bottom.
    #[error("cell {0:?} instantiates itself")]
    CycleDetected(String),
    /// A cell was asked for by a name the layout does not define.
    #[error("unknown cell {0:?}")]
    UnknownCell(String),
    /// A cell was asked for by an id the index does not have. Every id the index reads from its
    /// own tables is checked against the cell count where it is read, so an id out of range here
    /// came from the caller.
    #[error("cell id {id} is not in this index, which has {count} cells; ids start at 0")]
    NoSuchCell {
        /// The id asked for.
        id: u32,
        /// How many cells the index has.
        count: u32,
    },
    /// A placement's transform puts a coordinate outside what the engine holds.
    #[error("coordinate overflow in cell {cell:?}")]
    CoordinateOverflow {
        /// The cell the trouble is in.
        cell: String,
    },
    /// One cell holds more instances than the build's limit allows.
    #[error("cell {cell:?} has {count} instances, over the limit of {limit}")]
    TooManyInstances {
        /// The cell the trouble is in.
        cell: String,
        /// How many instances it has.
        count: u64,
        /// The limit that was passed.
        limit: u64,
    },
    /// The source uses something this engine does not implement.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// A phase of the build needed more memory than its budget allows.
    #[error("budget exceeded: {what}")]
    BudgetExceeded {
        /// Which table, or which part of the build, the message names.
        what: &'static str,
    },
    /// Opening the index would hold more of its tables in memory than the budget allows.
    /// The message says which budget to pass instead.
    #[error(
        "the {what} need {}{need} bytes, over the {limit} bytes that a memory budget of \
         {budget} bytes allows for them; use a memory budget of at least {suggested} bytes",
        if *.more_than { "more than " } else { "" }
    )]
    TablesOverBudget {
        /// Which table, or which part of the build, the message names.
        what: &'static str,
        /// Set when the load stopped at the limit and the need is not known. (Not a string: the
        /// error is in every frame of the walk, so its size counts against the stack.)
        more_than: bool,
        /// How many bytes are needed.
        need: u64,
        /// The limit that was passed.
        limit: u64,
        /// The memory budget that was given.
        budget: u64,
        /// The budget to pass instead.
        suggested: u64,
    },
    /// The memory budget a caller gave is under
    /// [`MIN_MEMORY_BUDGET`](crate::build::MIN_MEMORY_BUDGET).
    #[error(
        "memory budget {budget} is under the minimum of {} bytes (64 MiB)",
        crate::build::MIN_MEMORY_BUDGET
    )]
    MemoryBudgetTooSmall {
        /// The budget given.
        budget: u64,
    },
    /// Walking the layout would hold more instance blocks at once than the budget allows.
    #[error(
        "walking this layout holds up to {need} bytes of instance blocks at once, over the \
         {ceiling} the memory budget allows; raise the memory budget (a 16th of it is allowed, \
         between 64 MiB and 512 MiB, so no budget allows more than 512 MiB)"
    )]
    HeldOverBudget {
        /// How many bytes are needed.
        need: u64,
        /// How many bytes the budget allows.
        ceiling: u64,
    },
    /// The hierarchy is deeper than the limit, which is what keeps a pathological file from
    /// exhausting the stack.
    #[error("hierarchy deeper than {limit} levels")]
    DepthExceeded {
        /// The limit that was passed.
        limit: u32,
    },
    /// Another process holds the index's lock, so writing would be writing over it.
    #[error("index {path:?} is locked by another process")]
    Locked {
        /// The index that is locked.
        path: PathBuf,
    },
    /// The build was ended by its [`CancelFlag`](crate::model::CancelFlag). Nothing was
    /// published and no work file is left.
    #[error("cancelled")]
    Cancelled,
    /// A setting read from the environment cannot be used as it is written, or the path given
    /// for an index names a file that is not one; the message names the variable or the file.
    /// Nothing was read or written.
    #[error("{0}")]
    InvalidSetting(String),
}

/// What a layer that can only fail with an `io::Error` (a `Write`, a file copy) carries up when
/// the build is cancelled: [`IndexError::from`] turns it back into `Cancelled`.
#[derive(Debug)]
struct CancelMarker;

impl fmt::Display for CancelMarker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for CancelMarker {}

/// The `io::Error` that stands for a cancelled build.
pub(crate) fn cancelled_io() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, CancelMarker)
}

/// What an `io::Error` carries when a setting is wrong and no file was touched:
/// [`IndexError::from`] turns it into `InvalidSetting`, so it is not reported as the file system
/// failing.
#[derive(Debug)]
struct SettingMarker(String);

impl fmt::Display for SettingMarker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SettingMarker {}

/// The `io::Error` that stands for a setting that cannot be used.
pub(crate) fn setting_io(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, SettingMarker(message))
}

impl From<io::Error> for IndexError {
    fn from(e: io::Error) -> IndexError {
        let Some(inner) = e.get_ref() else {
            return IndexError::Io(e);
        };
        if inner.is::<CancelMarker>() {
            IndexError::Cancelled
        } else if let Some(setting) = inner.downcast_ref::<SettingMarker>() {
            IndexError::InvalidSetting(setting.0.clone())
        } else {
            IndexError::Io(e)
        }
    }
}

/// The command line's exit codes, every one of them: what a run that worked answers with, and the
/// class each failure belongs to. The Python and C surfaces carry a failure's number too, so a
/// caller there can sort failures the way a shell script does. `docs/errors.md` lists this table,
/// and a test holds the two to each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExitClass {
    /// The command worked.
    Success,
    /// The request is wrong: an argument, or something an argument names.
    Usage,
    /// The input could not be read or was refused: corrupt, unsupported or over a limit.
    Input,
    /// The system failed: the file system, a lock that is held, the GPU or the window, or the
    /// work was interrupted.
    Io,
    /// The run worked and the answer is not clean: `diff` found a difference, `check` a broken
    /// rule, `compare` a new violation. Not a failure, so no code is in this class; a gate reads
    /// it instead of the report.
    Verdict,
    /// The library itself went wrong. On the command line that is a panic, which exits with
    /// this number.
    Internal,
}

impl ExitClass {
    /// Every class, in the order the documentation lists them.
    pub const ALL: &'static [ExitClass] = &[
        ExitClass::Success,
        ExitClass::Usage,
        ExitClass::Input,
        ExitClass::Io,
        ExitClass::Verdict,
        ExitClass::Internal,
    ];

    /// The process exit code.
    pub const fn exit_code(self) -> u8 {
        match self {
            ExitClass::Success => 0,
            ExitClass::Usage => 1,
            ExitClass::Input => 2,
            ExitClass::Io => 3,
            ExitClass::Verdict => 4,
            ExitClass::Internal => 101,
        }
    }

    /// The name the documentation's table gives the class.
    pub const fn name(self) -> &'static str {
        match self {
            ExitClass::Success => "success",
            ExitClass::Usage => "usage",
            ExitClass::Input => "input",
            ExitClass::Io => "io",
            ExitClass::Verdict => "verdict",
            ExitClass::Internal => "internal",
        }
    }

    /// What the exit code says, in one sentence.
    pub const fn meaning(self) -> &'static str {
        match self {
            ExitClass::Success => "The command worked.",
            ExitClass::Usage => {
                "The request is wrong: an argument, or something an argument names."
            }
            ExitClass::Input => {
                "The input could not be read or was refused: corrupt, unsupported or over a limit."
            }
            ExitClass::Io => {
                "The system failed: the file system, a lock that is held, the GPU or the window, \
                 or the work was interrupted."
            }
            ExitClass::Verdict => {
                "Not a failure: `diff` found a difference, `check` a broken rule, `compare` a new \
                 violation, `replay` a call that did not reproduce, `rectilis-view --bench` a \
                 script that did not run to its end."
            }
            ExitClass::Internal => "The tool itself failed. On the command line this is a panic.",
        }
    }
}

macro_rules! error_codes {
    ($($variant:ident, $code:literal, $class:ident, $meaning:literal;)*) => {
        /// The machine code of a failure: one row of the one table every surface answers from.
        ///
        /// The command line prints it as `code` under `--json`, Python carries it as the
        /// exception's `code` and C returns it from `rectilis_error_code`. A code is never
        /// renamed or reused; a new failure gets a new row. `docs/errors.md` is this table, and
        /// a test holds the two to each other.
        #[non_exhaustive]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum ErrorCode {
            $(#[doc = $meaning] $variant,)*
        }

        impl ErrorCode {
            /// Every code, in the order the documentation lists them.
            pub const ALL: &'static [ErrorCode] = &[$(ErrorCode::$variant,)*];

            /// The code as every surface spells it.
            pub const fn as_str(self) -> &'static str {
                match self { $(ErrorCode::$variant => $code,)* }
            }

            /// The exit class the code belongs to.
            pub const fn class(self) -> ExitClass {
                match self { $(ErrorCode::$variant => ExitClass::$class,)* }
            }

            /// What the code means, in one sentence.
            pub const fn meaning(self) -> &'static str {
                match self { $(ErrorCode::$variant => $meaning,)* }
            }
        }
    };
}

error_codes! {
    InvalidArgument, "invalid_argument", Usage,
        "An argument, an option or a combination of them is wrong; the message says which.";
    NullArgument, "null_argument", Usage,
        "A pointer that must not be null was null (C only).";
    UnknownCell, "unknown_cell", Usage,
        "A cell was asked for by a name the layout does not define.";
    NoTopCell, "no_top_cell", Usage,
        "The layout has no top cell and none was named.";
    SeveralTopCells, "several_top_cells", Usage,
        "The layout has several top cells and none was named.";
    RuleTooSmall, "rule_too_small", Usage,
        "A rule measures less than the grid can tell apart, so it would report nothing.";
    HaloOutOfRange, "halo_out_of_range", Usage,
        "A rule cannot be read around a region at the edge of the coordinate range.";
    RoundedPlacement, "rounded_placement", Usage,
        "A placement puts geometry off the database grid, so the walk asked for cannot be exact.";
    TablesOverBudget, "tables_over_budget", Usage,
        "Opening the index would hold more of its tables than the memory budget allows.";
    HeldOverBudget, "held_over_budget", Usage,
        "Walking the layout would hold more instance blocks at once than the memory budget allows.";
    MemoryBudgetTooSmall, "memory_budget_too_small", Usage,
        "The memory budget is under the least accepted, or cannot hold the image asked for.";
    InvalidFindingsLine, "invalid_findings_line", Usage,
        "A line of a findings or waivers file is not a finding or a waiver; the message names the line.";
    PlaceNotFound, "place_not_found", Usage,
        "A place asked for by name is no cell placed under the top and no text label there, or none was found within the search's limit; the message says which.";
    SeveralPlaces, "several_places", Usage,
        "A place asked for names several places and none was picked; the error lists them.";
    InvalidInput, "invalid_input", Input,
        "A file the request names could not be understood; the message says why.";
    InvalidGds, "invalid_gds", Input,
        "The GDSII source is malformed.";
    InvalidOasis, "invalid_oasis", Input,
        "The OASIS source is malformed.";
    InputOverLimit, "input_over_limit", Input,
        "Reading the source would pass one of the reader's limits.";
    CorruptIndex, "corrupt_index", Input,
        "The index file is damaged.";
    StaleIndex, "stale_index", Input,
        "The source has changed since the index was built.";
    IndexFormatVersion, "index_format_version", Input,
        "The index was written to another version of the format.";
    DuplicateCell, "duplicate_cell", Input,
        "The source defines one cell twice.";
    CellCycle, "cell_cycle", Input,
        "A cell places itself, directly or through its children.";
    CoordinateOverflow, "coordinate_overflow", Input,
        "A coordinate is outside what the engine holds.";
    TooManyInstances, "too_many_instances", Input,
        "One cell holds more instances than the build allows.";
    DepthExceeded, "depth_exceeded", Input,
        "The hierarchy is deeper than the limit.";
    BudgetExceeded, "budget_exceeded", Input,
        "One piece of the work needs more memory than its share of the budget.";
    Unsupported, "unsupported", Input,
        "The source uses something the engine does not implement.";
    UnitMismatch, "unit_mismatch", Input,
        "Two files measure in database units of different size, so they cannot be compared.";
    NotRectilinear, "not_rectilinear", Input,
        "Geometry with an edge that is neither horizontal nor vertical reached the rectilinear engine.";
    NotOctilinear, "not_octilinear", Input,
        "Geometry with an edge off the forty-five degree directions reached the octilinear engine.";
    AnswerSummarised, "answer_summarised", Input,
        "A query answered with a summary where shapes were needed.";
    Io, "io", Io,
        "The file system failed: a read, a write, a rename or a missing file.";
    IndexLocked, "index_locked", Io,
        "Another process holds the index's lock.";
    Cancelled, "cancelled", Io,
        "The work was cancelled before it finished.";
    NoGpuAdapter, "no_gpu_adapter", Io,
        "No GPU adapter was found to draw with (the viewer only).";
    NoWindow, "no_window", Io,
        "The window could not be opened (the viewer only).";
    Internal, "internal", Internal,
        "The library itself failed; the call did nothing. Report it.";
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The limit a failure hit, as numbers a caller can act on without reading the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limit {
    /// Which limit, by a stable name.
    pub name: &'static str,
    /// The value the limit had.
    pub limit: u64,
    /// What the work needed, where the engine knows.
    pub need: Option<u64>,
    /// Set when the work stopped at the limit, so `need` is a floor and not the whole need.
    pub need_at_least: bool,
    /// The memory budget to pass instead, where raising one is the remedy.
    pub suggested: Option<u64>,
}

impl Limit {
    /// A limit that was passed, with nothing known about the need.
    pub const fn of(name: &'static str, limit: u64) -> Limit {
        Limit {
            name,
            limit,
            need: None,
            need_at_least: false,
            suggested: None,
        }
    }
}

impl IndexError {
    /// The machine code of this failure.
    pub fn code(&self) -> ErrorCode {
        match self {
            IndexError::Io(_) => ErrorCode::Io,
            IndexError::Gds(e) => gds_code(e),
            IndexError::Oasis(e) => oasis_code(e),
            IndexError::Corrupt { .. } => ErrorCode::CorruptIndex,
            IndexError::Stale { .. } => ErrorCode::StaleIndex,
            IndexError::FormatVersion { .. } => ErrorCode::IndexFormatVersion,
            IndexError::DuplicateCell(_) => ErrorCode::DuplicateCell,
            IndexError::CycleDetected(_) => ErrorCode::CellCycle,
            IndexError::UnknownCell(_) => ErrorCode::UnknownCell,
            IndexError::NoSuchCell { .. } => ErrorCode::InvalidArgument,
            IndexError::CoordinateOverflow { .. } => ErrorCode::CoordinateOverflow,
            IndexError::TooManyInstances { .. } => ErrorCode::TooManyInstances,
            IndexError::Unsupported(_) => ErrorCode::Unsupported,
            IndexError::BudgetExceeded { .. } => ErrorCode::BudgetExceeded,
            IndexError::TablesOverBudget { .. } => ErrorCode::TablesOverBudget,
            IndexError::HeldOverBudget { .. } => ErrorCode::HeldOverBudget,
            IndexError::MemoryBudgetTooSmall { .. } => ErrorCode::MemoryBudgetTooSmall,
            IndexError::DepthExceeded { .. } => ErrorCode::DepthExceeded,
            IndexError::Locked { .. } => ErrorCode::IndexLocked,
            IndexError::Cancelled => ErrorCode::Cancelled,
            IndexError::InvalidSetting(_) => ErrorCode::InvalidArgument,
        }
    }

    /// The limit this failure hit, when it is one.
    pub fn limit(&self) -> Option<Limit> {
        match self {
            IndexError::Gds(e) => gds_limit(e),
            IndexError::Oasis(e) => oasis_limit(e),
            IndexError::TooManyInstances { count, limit, .. } => Some(Limit {
                need: Some(*count),
                ..Limit::of("instances_per_cell", *limit)
            }),
            IndexError::TablesOverBudget {
                more_than,
                need,
                limit,
                suggested,
                ..
            } => Some(Limit {
                need: Some(*need),
                need_at_least: *more_than,
                suggested: Some(*suggested),
                ..Limit::of("table_bytes", *limit)
            }),
            IndexError::HeldOverBudget { need, ceiling } => Some(Limit {
                need: Some(*need),
                ..Limit::of("held_bytes", *ceiling)
            }),
            IndexError::MemoryBudgetTooSmall { budget } => Some(Limit {
                need: Some(crate::build::MIN_MEMORY_BUDGET),
                suggested: Some(crate::build::MIN_MEMORY_BUDGET),
                ..Limit::of("memory_budget", *budget)
            }),
            IndexError::DepthExceeded { limit } => Some(Limit::of("depth", u64::from(*limit))),
            IndexError::Io(_)
            | IndexError::Corrupt { .. }
            | IndexError::Stale { .. }
            | IndexError::FormatVersion { .. }
            | IndexError::DuplicateCell(_)
            | IndexError::CycleDetected(_)
            | IndexError::UnknownCell(_)
            | IndexError::NoSuchCell { .. }
            | IndexError::CoordinateOverflow { .. }
            | IndexError::Unsupported(_)
            | IndexError::BudgetExceeded { .. }
            | IndexError::Locked { .. }
            | IndexError::Cancelled
            | IndexError::InvalidSetting(_) => None,
        }
    }
}

/// The limit a GDSII reading failure hit, when it is one.
pub fn gds_limit(e: &rectilis_gds::GdsError) -> Option<Limit> {
    e.limit().map(|(name, limit)| Limit::of(name, limit))
}

/// The machine code of a GDSII reading failure: over a limit when it carries one, malformed
/// otherwise.
pub fn gds_code(e: &rectilis_gds::GdsError) -> ErrorCode {
    match gds_limit(e) {
        Some(_) => ErrorCode::InputOverLimit,
        None => ErrorCode::InvalidGds,
    }
}

/// The limit an OASIS reading failure hit, when it is one.
pub fn oasis_limit(e: &rectilis_oasis::OasisError) -> Option<Limit> {
    e.limit().map(|(name, limit)| Limit::of(name, limit))
}

/// The machine code of an OASIS reading failure: over a limit when it carries one, malformed
/// otherwise.
pub fn oasis_code(e: &rectilis_oasis::OasisError) -> ErrorCode {
    match oasis_limit(e) {
        Some(_) => ErrorCode::InputOverLimit,
        None => ErrorCode::InvalidOasis,
    }
}

/// The machine code of a refusal by a boolean engine.
pub fn boolean_code(e: &rectilis_geom::BooleanError) -> ErrorCode {
    use rectilis_geom::BooleanError as E;
    match e {
        E::NotManhattan { .. } => ErrorCode::NotRectilinear,
        E::NotOctilinear { .. } => ErrorCode::NotOctilinear,
        E::CoordinateOutOfRange { .. } => ErrorCode::CoordinateOverflow,
    }
}
