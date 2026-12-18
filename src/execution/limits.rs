//! Execution limits — the bound that makes a call finish.
//!
//! # Why the limits are counted and never timed
//!
//! A wall-clock budget would make the result of a call depend on the machine that ran it, which breaks
//! the two properties the rest of the runtime is built on: two runs of one definition over one state
//! must agree, and a journaled call must replay to the same answer later. The shop example states the
//! same rule about data — a customer's `since` date is supplied rather than read from a clock because
//! "an ambient clock would break replay". Execution obeys it too, so every limit here is a **count of
//! work performed**, and the engine's behaviour is reproducible on any host.
//!
//! # Four budgets, because there are four ways to do too much work
//!
//! | limit | stops |
//! |---|---|
//! | `max_steps` | one call doing too much instruction work |
//! | `max_depth` | reads nesting deeper than the dependency graph promised |
//! | `max_rows` | a read reaching more instances than a caller may receive |
//! | `max_impact` | one write obliging more recomputation than the call may perform |
//!
//! The first three are metered by [`Meter`] as instructions retire. `max_impact` is not: a schedule is
//! decided *before* the recomputation instructions run, so the count it bounds is known at once rather than
//! accumulated. Handing it to [`DependencyGraph::schedule`](crate::dependency::DependencyGraph::schedule) is
//! what makes an oversized write set a refusal instead of a slow call, and a budget that can only be noticed
//! after the work has been done is not a bound.
//!
//! `max_depth` is deliberately looser than the compiler's static
//! [`MAX_DERIVATION_DEPTH`](crate::dependency::MAX_DERIVATION_DEPTH). That bound covers derivations
//! *declared in one definition*; this one covers derivations *actually traversed* by one call, which
//! includes hops across instances that the static graph does not chain. A call that exceeds it is
//! meeting a cycle nobody declared, so it is stopped rather than allowed to exhaust the stack.
//!
//! # What is not limited here
//!
//! Register pressure. That is a property of a compiled program rather than of a run, so it is known
//! before anything executes and is reported by [`Program::registers`](crate::execution::byte::Program)
//! instead of enforced mid-call.

use crate::diagnostic::Loc;
use crate::execution::trap::{Kind, Trap};

/// The budgets one activation gets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Limits {
    /// Instructions a single activation may retire, including the derivations it triggers.
    pub max_steps: u64,
    /// How far one read may nest into another derivation.
    pub max_depth: u32,
    /// The largest set a call may materialise.
    pub max_rows: u32,
    /// The largest set of *answers* one write set may oblige the runtime to rebuild, counted per instance across
    /// every derivation the closure reaches. This is [`max_rows`](Limits::max_rows)'s counterpart on the write
    /// side: a call may be allowed to read ten thousand rows and still be refused for changing one value that
    /// reaches them all.
    pub max_impact: u32,
}

impl Limits {
    /// Sized so that no definition the compiler accepts can reach it by accident: shop's entire image is
    /// 153 steps, and the deepest derivation it holds is two levels. A call that exhausts this budget is
    /// therefore not merely large but looping, which is exactly the case a limit exists to catch.
    pub const DEFAULT: Limits = Limits {
        max_steps: 100_000,
        max_depth: 64,
        max_rows: 10_000,
        // Shop's whole state is 3 customers, 3 purchases and 6 lines, so the widest write set its graph can
        // name reaches a dozen answers. A thousand is two orders of magnitude clear of that, and a call
        // needing more than a thousand rebuilds is one a developer wants asked about rather than charged for
        // silently.
        max_impact: 1_000,
    };

    /// A budget tight enough to trip, for the tests that prove a limit actually stops work rather than
    /// merely recording it.
    pub const TINY: Limits = Limits {
        max_steps: 4,
        max_depth: 1,
        max_rows: 1,
        max_impact: 1,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Limits::DEFAULT
    }
}

/// One activation's consumed budget. Counting lives here so that the interpreter and the bytecode VM
/// meter work identically, which is what lets their results be compared.
#[derive(Clone, Debug)]
pub struct Meter {
    pub limits: Limits,
    steps: u64,
    peak_depth: u32,
    rows: u32,
}

impl Meter {
    pub fn new(limits: Limits) -> Self {
        Meter {
            limits,
            steps: 0,
            peak_depth: 0,
            rows: 0,
        }
    }

    pub fn steps(&self) -> u64 {
        self.steps
    }

    /// The deepest nesting any activation *attempted*, whether or not it was allowed there. Peak rather than
    /// current, because the current depth belongs to the activation that is running and is carried by
    /// [`Frame`](crate::execution::call::Frame) as a plain value — see [`Meter::descend`]. A report that says
    /// "reached 64 of 64" only makes sense if the refused level is counted, since that is the number the
    /// reader has to raise.
    pub fn peak_depth(&self) -> u32 {
        self.peak_depth
    }

    pub fn rows(&self) -> u32 {
        self.rows
    }

    /// Charges one instruction. Every dispatch site calls this, including the derivations a read starts,
    /// so a plan cannot escape its budget by recursing.
    pub fn spend(&mut self, at: &Loc, op: &'static str) -> Result<(), Trap> {
        self.steps += 1;
        if self.steps > self.limits.max_steps {
            return Err(Trap::new(
                Kind::Steps,
                at.clone(),
                op,
                format!("call exceeded {} instructions", self.limits.max_steps),
            ));
        }
        Ok(())
    }

    /// Enters one nesting level, returning the depth the nested activation runs at.
    ///
    /// Depth travels **by value** with the activation that owns it rather than as a shared counter with
    /// an RAII guard. A guard has to be held across the nested run, which makes it borrow the meter for
    /// that whole time — so the nested activation cannot borrow the same meter to charge its steps, and the
    /// only way around that is to weaken the accounting. A value on the Rust stack cannot be leaked on an
    /// error path either: returning *is* leaving the level, which is the property the guard existed for.
    /// The peak stays monotone, so a report can still say how close the call came to the bound.
    pub fn descend(&mut self, from: u32, at: &Loc, op: &'static str) -> Result<u32, Trap> {
        let next = from + 1;
        self.peak_depth = self.peak_depth.max(next);
        if next > self.limits.max_depth {
            return Err(Trap::new(
                Kind::Depth,
                at.clone(),
                op,
                format!(
                    "reads nested past {} derivations deep",
                    self.limits.max_depth
                ),
            ));
        }
        Ok(next)
    }

    /// Records that a read materialised `count` instances. Checked against the total rather than per
    /// read, because a plan that scans a unit twice has still returned the rows twice.
    pub fn charge_rows(&mut self, count: usize, at: &Loc, op: &'static str) -> Result<(), Trap> {
        self.rows = self.rows.saturating_add(count as u32);
        if self.rows > self.limits.max_rows {
            return Err(Trap::new(
                Kind::Rows,
                at.clone(),
                op,
                format!("a read reached more than {} rows", self.limits.max_rows),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_budget_is_spent_by_work_and_not_by_time() {
        let mut meter = Meter::new(Limits {
            max_steps: 3,
            ..Limits::DEFAULT
        });
        let at = Loc::Whole;
        for _ in 0..3 {
            assert!(meter.spend(&at, "LOG.CONST").is_ok());
        }
        let trap = meter.spend(&at, "LOG.CONST").unwrap_err();
        assert_eq!(trap.kind, Kind::Steps);
        // The charge stands even though the call failed, so a report can say how much was spent.
        assert_eq!(meter.steps(), 4);
        assert_eq!(trap.op, "LOG.CONST");
    }

    #[test]
    fn nesting_is_counted_and_the_limit_bites() {
        // Depth is a value the nested activation receives, so there is no counter to leave behind on an
        // error path: the case this test used to prove with a guard is now impossible by construction.
        let mut meter = Meter::new(Limits {
            max_depth: 2,
            ..Limits::DEFAULT
        });
        let at = Loc::Whole;
        let one = meter.descend(0, &at, "TX.RECOMPUTE").unwrap();
        let two = meter.descend(one, &at, "TX.RECOMPUTE").unwrap();
        assert_eq!((one, two), (1, 2));
        let trap = meter.descend(two, &at, "TX.RECOMPUTE").unwrap_err();
        assert_eq!(trap.kind, Kind::Depth);
        assert_eq!(trap.op, "TX.RECOMPUTE");
        assert_eq!(
            meter.peak_depth(),
            3,
            "the peak records the nesting the call attempted, including the level it was refused"
        );
    }

    #[test]
    fn a_failed_descent_still_reports_the_nesting_it_refused() {
        // The peak is updated before the check, because a report that says "reached 64 of 64" after
        // refusing the 65th level is the difference between a limit that is understood and one that is
        // simply hit.
        let mut meter = Meter::new(Limits {
            max_depth: 1,
            ..Limits::DEFAULT
        });
        assert!(meter.descend(1, &Loc::Whole, "TX.RECOMPUTE").is_err());
        assert_eq!(meter.peak_depth(), 2);
    }

    #[test]
    fn rows_accumulate_across_reads_rather_than_per_read() {
        let mut meter = Meter::new(Limits {
            max_rows: 4,
            ..Limits::DEFAULT
        });
        let at = Loc::Whole;
        assert!(meter.charge_rows(3, &at, "MEM.SCAN").is_ok());
        let trap = meter.charge_rows(2, &at, "MEM.SCAN").unwrap_err();
        assert_eq!(trap.kind, Kind::Rows);
        assert_eq!(meter.rows(), 5);
    }

    #[test]
    fn the_default_budget_is_looser_than_the_tiniest_runnable_call() {
        // `TINY` exists so a test can prove a limit stops work rather than merely recording it; `DEFAULT`
        // exists so that no definition the compiler accepts trips it by accident. Both must hold or one of
        // the two uses is theatre.
        let mut meter = Meter::new(Limits::TINY);
        let at = Loc::Whole;
        assert!(meter.descend(0, &at, "TX.RECOMPUTE").is_ok());
        assert!(meter.descend(1, &at, "TX.RECOMPUTE").is_err());
        let mut roomy = Meter::new(Limits::DEFAULT);
        assert!(
            roomy
                .charge_rows(Limits::TINY.max_rows as usize, &at, "MEM.SCAN")
                .is_ok()
        );
    }

    #[test]
    fn an_impact_budget_is_carried_and_never_spent_by_the_meter() {
        // `max_impact` bounds a *decision* — the closure `TX.RECOMPUTE` asks the dependency engine for — so the
        // meter has to hand it over exactly as the deployment set it and must not nibble it as instructions
        // retire. One that was also charged per step would make `--max-impact` mean something different at every
        // call depth. Where the number itself bites is proven by a call rather than by a comparison: see
        // `tests/execution.rs`, which refuses a write set under a budget of one answer.
        let mut meter = Meter::new(Limits {
            max_impact: 2,
            ..Limits::DEFAULT
        });
        let at = Loc::Whole;
        meter.spend(&at, "TX.RECOMPUTE").unwrap();
        meter.descend(0, &at, "TX.RECOMPUTE").unwrap();
        meter.charge_rows(1, &at, "MEM.SCAN").unwrap();
        assert_eq!(
            meter.limits.max_impact, 2,
            "a step, a level and a row are three charges, none of them the impact budget"
        );
    }
}
