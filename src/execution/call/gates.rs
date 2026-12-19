//! The gates and the transaction markers: `CAP.CHECK`, `TX.GUARD`, `LOG.REFUSE`,
//! `TX.BEGIN` and `TX.COMMIT`.

use crate::diagnostic::Loc;
use crate::execution::kernel;
use crate::execution::trace::Trace;
use crate::execution::trap::{Kind, Trap};
use crate::identity::SymbolId;
use crate::value::Value;

use super::Frame;

impl<'a> Frame<'a> {
    /// `CAP.CHECK`.
    pub fn check(&self, capability: SymbolId, at: &Loc) -> Result<(), Trap> {
        if self.caller.holds(capability) {
            return Ok(());
        }
        Err(Trap::new(
            Kind::CapabilityDenied,
            at.clone(),
            "CAP.CHECK",
            format!(
                "the caller does not hold '{}'",
                self.runtime.ir.symbol_path(capability)
            ),
        ))
    }

    /// `TX.GUARD`.
    pub fn guard(&self, value: &Value, at: &Loc) -> Result<(), Trap> {
        match kernel::decide(value, at, "TX.GUARD") {
            Ok(true) => Ok(()),
            Ok(false) => Err(Trap::new(
                Kind::GuardFailed,
                at.clone(),
                "TX.GUARD",
                "the declared precondition is false",
            )),
            Err(trap) => Err(trap),
        }
    }

    /// `LOG.REFUSE` — the author's own refusal, in the author's own words.
    ///
    /// Reported as a failed guard and not as a new code: what a caller may *do* about an author's refusal is
    /// exactly what it may do about a declared precondition that came out false — change the call — and the
    /// location already names the statement that refused. Inventing a code to separate the two would be filling
    /// a number.
    pub fn refuse(&self, reason: &Value, at: &Loc) -> Trap {
        Trap::new(Kind::GuardFailed, at.clone(), "LOG.REFUSE", reason.render())
    }

    /// `TX.BEGIN` — open the transaction frame this activation commits or refuses inside.
    ///
    /// Only a command has one: a derivation is a read, and the dependency engine emits `TX.BEGIN` in plans
    /// alone. Meeting it inside a nested derivation therefore means the image and the definition disagree
    /// about which declaration is which, which is refused rather than papered over — the frame a derivation
    /// would need is its caller's, and rolling one read back independently would leave the write that
    /// triggered it standing on a state the read had rejected.
    ///
    /// Milestone 5 gave this its second job: retiring the instruction is what puts [`Trace::Began`] on the
    /// transcript, which is how [`Transaction`](crate::transaction::Transaction) can tell a write set that was
    /// bracketed as one transaction from one a caller assembled by hand. The engine does not *open* anything:
    /// it has no version to hold and no log to refuse, and deciding that is the coordinator's work.
    pub fn begin(&mut self, at: &Loc) -> Result<(), Trap> {
        if self.operation.is_none() {
            return Err(Trap::new(
                Kind::StaleImage,
                at.clone(),
                "TX.BEGIN",
                "a derivation opened a transaction frame, which only a command's plan has",
            ));
        }
        self.record(Trace::Began);
        Ok(())
    }

    /// `TX.COMMIT`.
    ///
    /// What is decided here is that the *engine* cannot commit a plan whose gates it did not pass, because it
    /// reaches this point only after every instruction before it retired. Milestone 5 added the record of that
    /// decision rather than the decision itself: [`Trace::Decided`] says the activation reached its commit
    /// point, and [`Transaction::commit`](crate::transaction::Transaction::commit) is what either appends the
    /// records or refuses them — because the thing being committed against is a version in a file, which this
    /// subsystem neither holds nor owns.
    pub fn commit(&mut self, at: &Loc) -> Result<(), Trap> {
        let _ = at;
        self.record(Trace::Decided);
        Ok(())
    }
}
