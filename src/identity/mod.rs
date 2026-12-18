//! Unified identity — the spine every subsystem shares.
//!
//! # The problem this solves
//!
//! The architecture requires that "every application concept must have a stable identity across its
//! definition, execution, memory, and experience representations." That single sentence is what
//! makes UAR more than a config loader. If the thing named `product.price` in the definition, the
//! instruction that loads it, the cell that stores it and the label that renders it are four
//! different identifiers, then any change to one of the four planes needs a translation table — and
//! translation tables are exactly the glue that makes layered stacks rot.
//!
//! Identity is therefore not owned by the definition engine or the memory engine: it is a leaf that
//! both name. Nothing in here may learn that a definition arrived as JSON or that state will be
//! journaled, because if it did, the two halves of the runtime would each grow their own idea of
//! "the same thing" — the split this project exists to remove.
//!
//! # The decision: identity is derived from meaning, not from allocation
//!
//! For *definitions* ([`concept`]) the identity is a content-addressed symbol: a 64-bit fingerprint
//! of the canonical path the author wrote. Nothing allocates it, so it cannot drift, and artifacts
//! can be compared, cached and invalidated by identity alone. For *live objects* ([`instance`]) a
//! fingerprint is wrong — two products are the same definition but different facts — so instance
//! identity is `(unit symbol, monotonic sequence)`.
//!
//! Two consequences are handled explicitly rather than hoped away:
//!
//! * **Hash collisions.** A 64-bit fingerprint of an attacker-influenced string will eventually
//!   collide, and a silent collision would merge two unrelated concepts. [`table`] stores the
//!   canonical string beside the fingerprint and *verifies* it: a collision is a rejected definition
//!   (`UAR110`), never an alias.
//! * **Fingerprint stability is a format promise.** `FNV-1a` is trivial and deterministic, but
//!   changing it invalidates every persisted journal, so the scheme carries a version
//!   ([`IDENTITY_SCHEME`]) that the memory engine records and refuses to mix.
//!
//! # Deliberate limitation
//!
//! Renaming a unit renames every symbol under it. With content-addressed identity that is a
//! *breaking* change to persisted state, not a cosmetic one — and it is why 8E's migration carries **names**
//! and nothing else. A property rename is a move of one cell's identity, so the instances survive it untouched;
//! a unit rename would mean minting an `ObjId` per instance and a mapping no declaration states, so the alias
//! table refuses it ([`UAR082`](crate::diagnostic::code::LIF_RENAME_UNSUPPORTED)) rather than inventing the pair.
//! It is called out here because designing identity without designing renaming is how runtimes end up with two
//! meanings for one name.

pub mod concept;
pub mod instance;
pub mod table;
pub mod version;

pub use concept::{IDENTITY_SCHEME, Kind, SymbolId, canonical, fingerprint};
pub use instance::{Id, ObjId};
pub use table::{InternError, SymbolTable};
pub use version::AppVersion;
