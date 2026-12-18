//! Structured control flow — the one piece of state a branch adds to a dispatch loop.
//!
//! # Why a branch needs more than a program counter
//!
//! [`Op::Branch`](crate::compiler::image::Op::Branch) carries two forward targets: where the else arm starts
//! and where both arms meet. Taking the `then` arm means the program counter will run off the end of that arm
//! and walk straight into the *else* arm, which is exactly what must not happen. So the loop needs to know,
//! for each `if` it is currently inside, where that `if` ends and where to continue afterwards.
//!
//! That is this file: a stack of outstanding arm endings. It is one type shared by
//! [`interp`](crate::execution::interp) and [`vm`](crate::execution::vm) rather than one copy per machine,
//! because two independent implementations of the same control rule are two chances to disagree about which
//! instructions a call ran — and the two engines' agreement is the property the whole subsystem is built on.
//!
//! # Why this cannot loop forever
//!
//! An entry is only ever pushed with `end >= after`, and [`Regions::resolve`] only moves the program counter
//! to `after`, which is past the `end` it just consumed. The counter therefore never goes backwards, so no
//! program — including a hand-built artifact whose targets cross — can retire the same instruction twice
//! through this type. The bound that makes a call *finish* stays where it was, in
//! [`Meter::spend`](crate::execution::limits::Meter::spend); nothing here is a limit.
//!
//! # What is checked where
//!
//! Whether a program is *well formed* — arms nested rather than crossing, targets forward, both arms leaving
//! the same state — is settled once, in
//! [`Program::compile`](crate::execution::byte::Program::compile), before any instruction runs. This type
//! assumes that verdict and only advances the counter. A dispatch loop is the hottest code in the runtime and
//! is not where a definition's correctness gets re-litigated.
//!
//! The one thing a loop still refuses is a target it cannot get to: [`bounded`] asks whether two numbers are
//! forward arms of the program actually being run, and [`unstructured`] is the trap both engines raise when
//! they are not. That is not a second checker — it is the four comparisons that keep a
//! [decoded](crate::execution::byte::Program::decode) artifact from walking a program counter backwards,
//! written once so the two machines fail with the same sentence.

use crate::diagnostic::Loc;
use crate::execution::trap::{Kind, Trap};

/// The outstanding `if` arms a program counter is inside, innermost last.
#[derive(Clone, Debug, Default)]
pub struct Regions {
    /// `(last instruction of the arm, where to continue after it)`, innermost last.
    arms: Vec<(u16, u16)>,
}

impl Regions {
    pub fn new() -> Self {
        Regions::default()
    }

    /// How many `if`s this counter is currently nested inside.
    pub fn depth(&self) -> usize {
        self.arms.len()
    }

    /// Enter the arm of one branch: when the counter reaches `end`, continue at `after`.
    ///
    /// Only the taken `then` arm needs an entry. Skipping to the join *is* what a not-taken arm does, and the
    /// else arm runs to the join on its own, so pushing a region for it would be a boundary nobody crosses.
    pub fn enter(&mut self, end: u16, after: u16) {
        self.arms.push((end, after));
    }

    /// Where the counter has to go next, having left every arm that ends at or before `pc`.
    ///
    /// Several regions can close at one instruction — the innermost arm ends where the outer one does — so
    /// this pops until the innermost boundary is still ahead. Returning `pc` unchanged is the common case:
    /// most instructions retire in the middle of an arm.
    pub fn resolve(&mut self, mut pc: usize) -> usize {
        while let Some(&(end, after)) = self.arms.last() {
            if pc < end as usize {
                break;
            }
            self.arms.pop();
            pc = after as usize;
        }
        pc
    }
}

/// Whether two numbers are the arms of one `if` in a program of `limit` instructions, standing at `after`.
///
/// `after` is the instruction *after* the branch, which is where a taken `then` arm begins; a branch whose
/// then arm is empty has `to_else == after` and simply steps over it. `limit` is the program's length, so
/// `to_end == limit` is legal and means the join is the end of the code.
///
/// Kept as a predicate rather than a trap so each machine can name its own instruction location, and so the
/// rule is stated once for [`interp`](crate::execution::interp) and [`vm`](crate::execution::vm) — the two
/// engines disagreeing about which instructions a call ran would look like a data bug.
pub fn bounded(to_else: u16, to_end: u16, after: usize, limit: usize) -> bool {
    to_else as usize >= after && to_end >= to_else && to_end as usize <= limit
}

/// The refusal both engines raise for targets [`bounded`] rejects.
///
/// [`Program::compile`](crate::execution::byte::Program::compile) proves the same shape statically and refuses
/// with [`StaleImage`](crate::execution::Kind::StaleImage), so reaching this trap means a program arrived from
/// somewhere other than the compiler.
pub fn unstructured(at: &Loc, to_else: u16, to_end: u16, after: usize, limit: usize) -> Trap {
    Trap::new(
        Kind::StaleImage,
        at.clone(),
        "LOG.BRANCH",
        format!(
            "it names else arm {to_else} and join {to_end}, which are not two arms at or after {after} inside \
             a program of {limit} instructions"
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_taken_arm_ends_at_the_join_and_not_at_the_else() {
        // `if a then [1] else [2]` compiled to one branch word at 0 with `else` 2 and `join` 3: the then arm
        // is instruction 1, and after it the else arm at 2 must be skipped rather than run.
        let mut regions = Regions::new();
        regions.enter(2, 3);
        assert_eq!(regions.resolve(1), 1, "still inside the arm");
        assert_eq!(
            regions.resolve(2),
            3,
            "the arm ended; the else arm was skipped"
        );
        assert_eq!(regions.depth(), 0);
    }

    #[test]
    fn an_empty_else_arm_joins_where_it_starts() {
        // `if a then [1]` with no else: `else` and `join` are both 2, so leaving the arm continues at 2 — which
        // is also the instruction a not-taken branch would have jumped to. One boundary, two paths, no gap.
        let mut regions = Regions::new();
        regions.enter(2, 2);
        assert_eq!(regions.resolve(2), 2);
        assert!(
            regions.arms.is_empty(),
            "a join that goes nowhere still has to be discharged"
        );
    }

    #[test]
    fn two_arms_closing_at_one_instruction_both_leave_the_arm() {
        // The last statement of an outer `if`'s then arm is itself an `if` with no arms of its own, so its join
        // (4) is the same instruction that ends the outer arm (4, continuing at 6). Leaving only the inner one
        // would run the outer's else arm as well — both branches taken from one condition.
        let mut regions = Regions::new();
        regions.enter(4, 6);
        regions.enter(4, 4);
        assert_eq!(regions.resolve(4), 6, "both boundaries discharged at once");
        assert_eq!(regions.depth(), 0);
        // A boundary still ahead is left alone, which is the case for every instruction that is not the last
        // of an arm.
        let mut nested = Regions::new();
        nested.enter(9, 12);
        nested.enter(6, 6);
        assert_eq!(nested.resolve(5), 5);
        assert_eq!(
            nested.resolve(6),
            6,
            "the inner arm ended, the outer one has not"
        );
        assert_eq!(nested.depth(), 1);
        assert_eq!(nested.resolve(9), 12);
    }

    #[test]
    fn a_branch_may_only_jump_forward_inside_the_program() {
        // Standing at instruction 3 of a ten-instruction program, with the branch's own arm starting at 4.
        assert!(
            bounded(4, 7, 4, 10),
            "both arms ahead, the join inside the code"
        );
        assert!(
            bounded(4, 4, 4, 10),
            "an empty then arm and an empty else arm"
        );
        assert!(
            bounded(4, 10, 4, 10),
            "the join may be the end of the program"
        );
        assert!(
            !bounded(3, 7, 4, 10),
            "a target at or behind the branch itself would be a loop"
        );
        assert!(
            !bounded(7, 5, 4, 10),
            "the join cannot precede the else arm"
        );
        assert!(
            !bounded(4, 11, 4, 10),
            "no instruction 11 exists to land on"
        );
        assert!(!bounded(11, 12, 4, 10), "nor an else arm");
    }

    #[test]
    fn a_crossing_target_is_refused_in_words_a_reader_can_use() {
        let trap = unstructured(&Loc::Whole, 9, 6, 4, 10);
        assert_eq!(trap.kind, Kind::StaleImage);
        assert_eq!(trap.op, "LOG.BRANCH");
        assert_eq!(
            trap.detail,
            "it names else arm 9 and join 6, which are not two arms at or after 4 inside a program of 10 \
             instructions"
        );
    }

    #[test]
    fn the_counter_only_ever_moves_forward() {
        // The property `resolve` must never violate, whatever targets an artifact handed it: a step back
        // through this type would be an infinite loop the meter would only notice at 100_000 instructions.
        // These two regions cross rather than nest — `Program::compile` refuses that as a definition error —
        // and even so the counter walks forward, because "cannot hang" should not depend on "was accepted".
        let mut regions = Regions::new();
        regions.enter(4, 6);
        regions.enter(2, 3);
        let mut pc = 0;
        let mut seen = Vec::new();
        for _ in 0..6 {
            pc = regions.resolve(pc);
            seen.push(pc);
            pc += 1;
        }
        // 0 and 1 are inside both arms; 2 closes the inner one onto 3; 4 closes the outer one onto 6, after
        // which nothing is outstanding and the counter simply walks.
        assert_eq!(seen, [0, 1, 3, 6, 7, 8]);
        assert!(
            seen.windows(2).all(|pair| pair[1] >= pair[0]),
            "a program counter that stepped backwards is a loop: {seen:?}"
        );
        assert_eq!(regions.depth(), 0, "every boundary was discharged");
    }
}
