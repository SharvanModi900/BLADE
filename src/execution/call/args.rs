//! The arguments a caller supplied, and their validation: `MEM.ARG`, `SEM.DEMAND`,
//! `SEM.MATCH` and `ID.PIN`.

use crate::diagnostic::Loc;
use crate::execution::kernel;
use crate::execution::regs::Cell;
use crate::execution::trap::{Kind, Trap};
use crate::identity::SymbolId;
use crate::value::Value;

use super::Frame;

impl<'a> Frame<'a> {
    /// `MEM.ARG` — the value supplied for one declared input, or absence for one that was not.
    ///
    /// Cannot fail, and says so in its type: an argument the plan names but the caller did not supply is
    /// `Value::Missing`, which is the fact the plan has to be able to reason about. The instruction that
    /// turns absence into a failure is `SEM.DEMAND`, and it is in the program because the declaration said
    /// the argument was required.
    pub fn argument(&self, field: SymbolId) -> Cell {
        let value = self
            .args
            .iter()
            .find(|(id, _)| *id == field)
            .map(|(_, value)| value.clone())
            .unwrap_or(Value::Missing);
        Cell::Scalar(value)
    }

    /// `SEM.DEMAND` — a required argument must be present. Absence is never filled in.
    pub fn demand(&self, field: SymbolId, value: &Value, at: &Loc) -> Result<(), Trap> {
        if value.is_missing() {
            return Err(Trap::new(
                Kind::ArgumentMissing,
                at.clone(),
                "SEM.DEMAND",
                format!(
                    "'{}' is required and was not supplied",
                    self.argument_name(field)
                ),
            ));
        }
        Ok(())
    }

    /// `SEM.MATCH` — a supplied argument must be assignable to what the signature declared.
    pub fn sign(&self, field: SymbolId, value: &Value, at: &Loc) -> Result<(), Trap> {
        let input = self.runtime.input(self.operation, field).ok_or_else(|| {
            Trap::new(
                Kind::StaleImage,
                at.clone(),
                "SEM.MATCH",
                format!(
                    "the plan asserts an argument '{}' that this definition does not declare",
                    self.argument_name(field)
                ),
            )
        })?;
        let declared = input.type_.clone();
        if value.is_missing() {
            // An absent optional argument satisfies the declaration; absence is the third state the type
            // exists to allow, and `Type::assigns` refuses it only because storage must never hold one.
            if declared.is_optional() {
                return Ok(());
            }
            return Err(Trap::new(
                Kind::ArgumentMissing,
                at.clone(),
                "SEM.MATCH",
                format!("'{}' has no value to check", self.argument_name(field)),
            ));
        }
        if !declared.assigns(value) {
            return Err(Trap::new(
                Kind::ArgumentType,
                at.clone(),
                "SEM.MATCH",
                format!(
                    "'{}' is declared {} and was given {}",
                    self.argument_name(field),
                    declared.label(),
                    value.tag().label()
                ),
            ));
        }
        // The type is half of what a signature declares. `min` and `max` are the other half, and refusing an
        // argument outside them here is what makes the bound a rule rather than a comment — an author who
        // also wrote a precondition over the same argument gets the argument check first, which names the
        // parameter instead of an expression.
        if let Err(mut trap) = kernel::bounded(
            input.min.as_ref(),
            input.max.as_ref(),
            value,
            at,
            "SEM.MATCH",
        ) {
            // The kernel reports a range breach as an invariant the state broke. For an argument it is the
            // caller who is wrong, and a code that sends them looking for bad data costs an incident:
            // `UAR011` says re-supply the argument, which is the only action available.
            trap.kind = Kind::ArgumentType;
            trap.detail = format!("argument '{}': {}", self.argument_name(field), trap.detail);
            return Err(trap);
        }
        Ok(())
    }

    fn argument_name(&self, field: SymbolId) -> String {
        self.runtime
            .input(self.operation, field)
            .map(|input| (*input.name).to_string())
            .unwrap_or_else(|| self.runtime.ir.symbol_path(field).to_string())
    }

    /// `ID.PIN` — assert that the concept this plan was compiled against is still declared.
    ///
    /// This is the whole of what identity pinning can mean at run time, and it is the reason the operand is
    /// an identity rather than a name: a plan that names a concept the definition no longer declares is
    /// refused at its first instruction instead of running with that slot filled by whatever came after.
    /// Renaming something is exactly that case, because a rename changes the fingerprint.
    pub fn pin(&self, concept: SymbolId, at: &Loc) -> Result<(), Trap> {
        if self.runtime.ir.symbols.is_declared(concept) {
            return Ok(());
        }
        Err(Trap::new(
            Kind::StaleImage,
            at.clone(),
            "ID.PIN",
            format!(
                "the plan pins '{}' ({}), which the loaded definition does not declare",
                self.runtime.ir.symbol_path(concept),
                concept
            ),
        ))
    }
}
