//! Execution budgets and run reports shared by machine hosts.

use crate::clock::MasterTick;

/// Caps how much work one run call may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExecutionBudget {
    pub max_cpu_cycles: u64,
}

impl ExecutionBudget {
    pub const UNLIMITED: ExecutionBudget = ExecutionBudget {
        max_cpu_cycles: u64::MAX,
    };
}

/// Why a run call returned. All are normal stops, not errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StopReason {
    Reached,
    BudgetExhausted,
    SinkFull,
}

/// Committed progress of a run call: every CPU cycle starting before `reached` is complete and
/// its events are delivered; nothing from the cycle starting at `reached` has happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RunReport {
    pub reached: MasterTick,
    pub stop: StopReason,
    pub cpu_cycles: u64,
    pub play_ticks_started: u64,
}
