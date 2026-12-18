//! The value domain — what an application is allowed to mean by a fact.
//!
//! Types and values live together on purpose. A declared `Type` and a stored `Value` are two views
//! of one rule: a value either satisfies its declaration or it never existed. Keeping the two in
//! separate modules is how runtimes end up with a schema checker that disagrees with the storage
//! layer about what `decimal(2)` accepts, and that disagreement is only discovered against live
//! state.
//!
//! # Why the value set is closed
//!
//! UAR claims one representation for definition, execution and state. That only holds if a value is
//! *self-describing and finite* — the compiler must be able to decide, without consulting anything
//! outside the definition, whether an operation may touch a property. So [`Type`] is a closed enum,
//! not an open registry: no user-defined struct type, no `Any`, no host object handles. New type
//! constructors are added by the same change that teaches the ISA, the memory engine and the renderer
//! about them. That is intentionally expensive, because a type that only the definition layer
//! understands is a bug waiting to be persisted.
//!
//! Three properties hold everywhere in here:
//!
//! * **Exactness.** No float is representable, so money and measured quantities keep their digits
//!   and their scale ([`Decimal`]). Scale is part of the type, not a formatting choice.
//! * **Absence is explicit.** A missing value is not `null`, not zero and not an empty string;
//!   [`Type::Optional`] says a value may be absent, [`Value::Missing`] says it is, and an
//!   expression must say which it means. `null` in the surface format means *not declared*, and
//!   neither is a stored value: field absence is `Option<Value>`. Silently coercing absence to zero
//!   is the most common way a declarative runtime invents data.
//! * **Identity travels with the value.** A reference names a unit by its concept identity, so a
//!   value cannot outlive the definition that made it meaningful.
//!
//! # Modules
//!
//! [`lattice`] holds the declaration-side rules, [`data`] the stored facts, [`decimal`] and
//! [`calendar`] the two types whose behaviour is large enough to be a contract of its own, and
//! [`literal`] the single reading of a declared type from text.

pub mod calendar;
pub mod data;
pub mod decimal;
pub mod lattice;
pub mod literal;

pub use calendar::{Date, Timestamp};
pub use data::{TypeTag, Value};
pub use decimal::{Decimal, MAX_DECIMAL_SCALE, Rounding};
pub use lattice::Type;
