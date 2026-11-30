// SPDX-License-Identifier: MIT OR Apache-2.0
//! How the `--memory-budget` is divided between the viewer's parts. The budget bounds the live
//! heap of the process; every cache is bounded in bytes by its share.

/// The smallest budget the viewer accepts: 1 GiB. Below about that the queries share (an eighth)
/// cannot hold one tile query and the scene it builds (an index query alone takes `PENDING_BYTES`
/// of 32 MiB and its held blocks), so no tile would draw. At 1 GiB the share is 128 MiB. The
/// headless engine (index build, preview) keeps its own, lower floor, which is not the viewer's.
pub const MIN_BUDGET: u64 = 1 << 30;

/// The default budget.
pub const DEFAULT_BUDGET: u64 = 2 << 30;

/// The shares of one memory budget, in bytes. Each is rounded down, so they sum to at most `total`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewerBudget {
    /// The whole budget, which the shares below divide.
    pub total: u64,
    /// The background index build: 1/2.
    pub build: u64,
    /// Tile scenes: 1/8.
    pub scenes: u64,
    /// GPU buffers and textures: 1/8.
    pub gpu: u64,
    /// Queries in flight, scene building included: 1/8.
    pub queries: u64,
    /// The shared index query cache: 1/16.
    pub query_cache: u64,
    /// The skeleton (cells, placements, snapshot structure, preview cache): 1/16.
    pub skeleton: u64,
}

impl ViewerBudget {
    /// Divides `total`, or says why it is too small.
    pub fn split(total: u64) -> Result<ViewerBudget, String> {
        if total < MIN_BUDGET {
            return Err(format!(
                "--memory-budget must be at least {MIN_BUDGET} bytes (1 GiB) for the viewer to \
                 draw, not {total}"
            ));
        }
        Ok(ViewerBudget::divide(total))
    }

    /// The same shares with no floor, for the headless paths that exercise the document and the
    /// engine at budgets the viewer would refuse (tests of the skeleton and the build at 256 MiB).
    /// Nothing that draws uses it.
    #[doc(hidden)]
    pub fn split_unchecked(total: u64) -> ViewerBudget {
        ViewerBudget::divide(total)
    }

    fn divide(total: u64) -> ViewerBudget {
        ViewerBudget {
            total,
            build: total / 2,
            scenes: total / 8,
            gpu: total / 8,
            queries: total / 8,
            query_cache: total / 16,
            skeleton: total / 16,
        }
    }
}
