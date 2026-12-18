//! Execution Engine — one declared expression, run two ways that must agree.
//!
//! # The problem this subsystem solves
//!
//! Milestone 2 produced an [image](crate::compiler::image): plans and entries whose operands are
//! already identities, already in dependency order, already gated. Everything decidable without live
//! state was decided there. What is left genuinely needs a machine, because it needs an answer from
//! state: what is this product's stock, does this caller hold this capability, is the guard true.
//!
//! The architecture asks for *hybrid* execution — an interpreter for dynamic operations and a typed
//! bytecode VM for stable ones. Those are not two features but one requirement stated twice: the same
//! semantics, reached by two routes. So this subsystem is built as **one kernel and two dispatch
//! loops**. [`interp`] walks the image's stack program directly, which is what makes a definition
//! debuggable while it is still changing. [`vm`] runs a [register program](crate::execution::byte)
//! compiled from the same instructions, which is what a stable plan settles into. Both call the same
//! function for every operator, so their agreement is structural and the differential test in
//! `tests/execution.rs` proves the remaining part — the plumbing — is honest.
//!
//! Neither machine is reachable only from a test binary: `uar run` activates an [artifact](crate::Artifact)
//! and executes one plan on the machine the caller names, which is what makes this milestone runnable from
//! a terminal rather than merely buildable.
//!
//! # What decides which one runs
//!
//! Nothing at run time. Choosing per-call would make the answer depend on a policy the definition
//! never declared, which is exactly how a runtime acquires a heisenbug in production. A plan is
//! interpreted while it is hot and compiled once it is not; the equivalence is what allows that
//! decision to be made on performance grounds alone.
//!
//! # The boundary with the state it reads
//!
//! The engine does not own memory. It asks a [`Host`] for a field by its
//! [`SymbolId`](crate::identity::SymbolId) and the host decides what storing it costs. That keeps the
//! Execution Engine and the Memory Engine separate subsystems over one identity space instead of one data
//! structure — and it is why every instruction here was already testable against
//! [`LiveState`] before allocation policy, journaling or snapshots existed, and
//! why taking `--state` changes the host without changing one line of the machine.
//!
//! The engine does own one thing about durability, and only one: the *transcript*. Every answer the host gave
//! is recorded ([`Trace`]) and handed back on [`Outcome::trace`], because the transaction engine cannot decide
//! whether a write set is still true without knowing what it was built from. Recording is not deciding — no
//! version, read set or conflict appears anywhere in this subsystem.
//!
//! Milestone 6 added a second thing the host may be asked, and it is asked the same way: a derived answer may be
//! served from a cache the host holds ([`Cached`]) rather than recomputed. The engine neither owns that cache nor
//! decides when an answer expires — it asks, and a host that holds nothing says so. What the engine does decide
//! is *when not to ask*: an activation that has written anything in this call has an answer the log has not
//! acknowledged, and offering that to be cached is the one thing a cache must never accept
//! ([`UAR064`](crate::diagnostic::code::DEP_ANSWER_UNCOMMITTED)).
//!
//! # Files
//!
//! | file | owns |
//! |---|---|
//! | [`trap`] | what a failed instruction says, and where it points |
//! | [`limits`] | the bound that makes a call finish |
//! | [`flow`] | where the program counter may go next, which is all a branch is allowed to change |
//! | [`regs`] | the register model — what a compiled instruction reads and writes |
//! | [`kernel`] | the semantics of one operator, used by both machines |
//! | [`host`] | the contract between the engine and whatever holds state, including its derived answers |
//! | [`state`] | a live state graph, keyed by the same identities as the definition |
//! | [`byte`] | the typed bytecode encoding, and the stack-to-register allocation |
//! | [`interp`] | the interpreter |
//! | [`vm`] | the bytecode VM |
//! | [`call`] | one whole activation: arguments, guard, effects, verdict |
//! | [`trace`] | what the activation asked the state, in the order it asked — and what a cached answer expires against |

pub mod byte;
pub mod call;
pub mod flow;
pub mod host;
pub mod interp;
pub mod kernel;
pub mod limits;
pub mod regs;
pub mod state;
pub mod trace;
pub mod trap;
pub mod vm;

pub use byte::{Opcode, Program, Word};
pub use call::{Caller, Engine, Frame, Outcome, Repaint, Request, Runtime, Shows};
pub use flow::Regions;
pub use host::{Cached, Focus, Host};
pub use interp::Stack;
pub use limits::{Limits, Meter};
pub use regs::{Cell, Reg, Registers};
pub use state::LiveState;
pub use trace::Trace;
pub use trap::{Kind, Trap};
