//! Diagnostic codes reserved by the runtime.
//!
//! Codes are grouped by the pass that can produce them, and a band belongs to exactly one
//! subsystem so that adding a diagnostic never renumbers an existing one. Adding is fine; changing
//! meaning or re-using a retired code is not — a caller branches on the literal string, and so does the
//! JSON a refused store emits (`uar memory` reports `failure.code`), which a person acts on later.
//!
//! | band | owner |
//! |---|---|
//! | UAR0xx | the runtime. Split by sub-range so one band still has one owner per subsystem: `00x`–`02x`
//!   the execution engine, `03x`–`04x` the memory engine, `05x` the transaction engine, `06x` the
//!   dependency engine, `07x` the experience engine. |
//! | UAR1xx | identity and surface format |
//! | UAR2xx | semantic analysis |
//! | UAR3xx | type validation |
//! | UAR4xx | constraints and capability rules |
//! | UAR5xx | operations |
//! | UAR6xx | experience |
//! | UAR7xx | expression syntax |
//! | UAR8xx | dependency analysis |
//! | UAR9xx | execution image |
//!
//! The runtime band sits at the head rather than after `UAR9xx` because the compiler already occupies
//! every three-digit band from 1 up, and a fourth digit would break the fixed width that lets a
//! diagnostic be aligned in a table. Position in this file carries no ordering meaning — codes are
//! matched as literal strings, so a band's place is only where a reader expects to find it.
//!
//! [`ALL`] lists every reserved code so that the audits in the test suite can partition the set by
//! band instead of maintaining a second copy of it by hand. Inside the runtime band the five owners are
//! listed as [`EXECUTION`], [`MEMORY`], [`TRANSACTION`], [`DEPENDENCY`] and [`EXPERIENCE`], because a prefix filter cannot tell
//! `UAR036` from `UAR016` or `UAR050` from `UAR005` — and an audit that guesses its own subsystem's codes is
//! not an audit.

// Identity / surface format.
pub const SURFACE_MALFORMED: &str = "UAR100";
pub const SURFACE_UNKNOWN_FIELD: &str = "UAR101";
pub const SURFACE_MISSING_FIELD: &str = "UAR102";
pub const SURFACE_BAD_VALUE: &str = "UAR103";
pub const FLOAT_LITERAL: &str = "UAR104";
pub const IDENTITY_CONFLICT: &str = "UAR110";
pub const IDENTITY_INVALID_NAME: &str = "UAR111";
pub const VERSION_INVALID: &str = "UAR112";

// Semantic analysis.
pub const UNKNOWN_UNIT: &str = "UAR200";
pub const UNKNOWN_PROPERTY: &str = "UAR201";
pub const UNKNOWN_RELATION: &str = "UAR202";
pub const UNKNOWN_OPERATION: &str = "UAR203";
pub const UNKNOWN_CAPABILITY: &str = "UAR204";
pub const UNKNOWN_ENUM_VARIANT: &str = "UAR205";
pub const RELATION_ENDPOINT_MISSING: &str = "UAR210";
pub const RELATION_ATTRIBUTE_CONFLICT: &str = "UAR211";
pub const EMPTY_UNIT: &str = "UAR212";
pub const SELF_RELATION_UNSUPPORTED: &str = "UAR213";
/// Deleting in a cycle never terminates, so a relation may not cascade both ways.
pub const RELATION_CASCADE_CYCLE: &str = "UAR214";

// Type validation.
pub const TYPE_MISMATCH: &str = "UAR300";
pub const TYPE_INCOMPATIBLE_OPERAND: &str = "UAR301";
pub const TYPE_NOT_BOOLEAN: &str = "UAR302";
pub const TYPE_AMBIGUOUS_NUMBER: &str = "UAR303";
pub const SCALE_EXCEEDED: &str = "UAR304";
pub const ENUM_EMPTY: &str = "UAR305";
pub const ENUM_DUPLICATE: &str = "UAR306";
pub const RANGE_INVALID: &str = "UAR307";
pub const PROPERTY_UNIQUE_UNSUPPORTED: &str = "UAR308";
pub const PROPERTY_DERIVED_DEFAULT: &str = "UAR309";

// Capability rules.
pub const CONSTRAINT_NOT_BOOLEAN: &str = "UAR400";
pub const CONSTRAINT_UNREFERENCED: &str = "UAR401";
pub const CONSTRAINT_ON_UNKNOWN: &str = "UAR402";
/// `this` needs an instance to mean anything.
pub const CONSTRAINT_SCOPE_MISSING: &str = "UAR403";

// Operations.
pub const OPERATION_EFFECT_UNKNOWN: &str = "UAR500";
pub const OPERATION_UNPROTECTED: &str = "UAR501";
pub const OPERATION_OUTPUT_QUERY: &str = "UAR502";
pub const OPERATION_DUPLICATE_FIELD: &str = "UAR503";
pub const OPERATION_INPUT_UNUSED: &str = "UAR504";
pub const DIVISION_ROUNDING_REQUIRED: &str = "UAR505";
/// A body writes a unit or a relation its signature never granted. The runtime refuses the same thing as
/// [`EXEC_EFFECT_DENIED`]; refusing it here is what makes the footprint a promise an author can be held to
/// before a call ever happens.
pub const OPERATION_BODY_OUTSIDE_FOOTPRINT: &str = "UAR506";
/// A body reads state outside `reads`. Fires earlier than [`IMAGE_UNDECLARED_READ`], which is the same claim
/// seen from the graph and phrased for the person who wrote the dependency.
pub const OPERATION_BODY_UNDECLARED_READ: &str = "UAR507";
/// **Warning.** A command declares writes and has no body, so its plan reads, verifies and commits without
/// changing anything. Every definition written before milestone 8 is in this state, which is why the finding
/// is a warning: the declaration is not wrong, it is just not yet kept.
pub const OPERATION_MUTATES_WITHOUT_BODY: &str = "UAR508";
/// A body nests `if` deeper than [`crate::definition::statement::MAX_DEPTH`]. Bodies come from JSON, so the
/// depth is whoever wrote the file's choice and the lowering walks it recursively; refused rather than
/// truncated, because a truncated branch is a rule that quietly stopped applying.
pub const OPERATION_BODY_TOO_DEEP: &str = "UAR509";
/// A body returns values its signature does not declare, or fails to return values it does. A receipt the
/// caller cannot name a field of is worse than no receipt, because it looks like an answer.
pub const OPERATION_OUTPUT_UNBOUND: &str = "UAR510";
/// A statement consumes a name no earlier statement introduced. Scope in a body is lexical, so a row found
/// inside an `if` is not a row outside it — and a name spelled wrongly is the same refusal, said differently.
pub const OPERATION_BODY_UNKNOWN_NAME: &str = "UAR511";
/// A body writes a property the definition derives. Nothing at run time refuses it — `MEM.STORE` checks the
/// effect and the type, and the derivation is simply recomputed over the value afterwards — so the write would
/// be journalled, replayed, and then discarded. Only the compiler can see that.
pub const OPERATION_BODY_WRITES_DERIVED: &str = "UAR512";
/// A `find` states a rule one instruction cannot carry: `MEM.FIND` selects on exactly one field against one
/// value, which is what makes a found row provably one row.
pub const OPERATION_BODY_FIND_RULE: &str = "UAR513";

// Experience.
pub const VIEW_UNIT_UNKNOWN: &str = "UAR600";
pub const VIEW_BIND_UNRESOLVED: &str = "UAR601";
pub const VIEW_BIND_NOT_WRITABLE: &str = "UAR602";
pub const VIEW_DUPLICATE_FIELD: &str = "UAR603";
pub const WIDGET_UNSUPPORTED: &str = "UAR604";

// Expression syntax.
pub const EXPR_UNEXPECTED_TOKEN: &str = "UAR700";
pub const EXPR_UNTERMINATED: &str = "UAR701";
pub const EXPR_UNKNOWN_FUNCTION: &str = "UAR702";
pub const EXPR_ARITY: &str = "UAR703";
pub const EXPR_TOO_LONG: &str = "UAR704";

// Dependency analysis. These fire only after type validation succeeded, because a cycle between two
// well-typed derivations is not a typing error — it is a definition that has no evaluation order.
pub const DEP_CYCLE: &str = "UAR800";
pub const DEP_DEPTH_EXCEEDED: &str = "UAR801";
/// A recorded read or write that no declaration grounds. Reports a pass ordering mistake as a
/// rejection rather than as a panic in a later pass.
pub const DEP_SOURCE_UNGROUNDED: &str = "UAR802";

// Execution image.
/// The lowered plan needs a fact the operation never declared, so executing it would read live
/// state behind the declaration's back. The footprint is a promise; this is the compiler holding it.
pub const IMAGE_UNDECLARED_READ: &str = "UAR900";
pub const IMAGE_STEP_LIMIT: &str = "UAR901";
/// A reference the type checker resolved but did not record, so code generation cannot reproduce it.
/// Reports a pass-ordering mistake as a rejection rather than as an instruction with a guessed operand.
pub const IMAGE_UNRESOLVED_REFERENCE: &str = "UAR902";

// Execution engine. These fire while an application runs, not while it is compiled, so they reach a
// caller as the outcome of a call rather than as a rejected definition.
/// A plan named a concept the loaded definition no longer declares. The artifact is stale: executing
/// it would treat whatever occupies that identity as the thing the plan meant.
pub const EXEC_STALE_IMAGE: &str = "UAR000";
pub const EXEC_LIMIT_STEPS: &str = "UAR001";
pub const EXEC_LIMIT_DEPTH: &str = "UAR002";
pub const EXEC_LIMIT_ROWS: &str = "UAR003";
/// A required argument was absent. Absence is never a default, so the call is refused before any
/// state is read.
pub const EXEC_ARGUMENT_MISSING: &str = "UAR010";
pub const EXEC_ARGUMENT_TYPE: &str = "UAR011";
pub const EXEC_CAPABILITY_DENIED: &str = "UAR012";
/// A declared precondition evaluated to false or to absence. Either way the caller's claim failed.
pub const EXEC_GUARD_FAILED: &str = "UAR013";
/// An operator met an operand of a shape it cannot take, or a value the checker had promised was
/// present turned out to be absent. Only a definition the checker should have refused can reach this.
pub const EXEC_TYPE_MISMATCH: &str = "UAR014";
pub const EXEC_ARITHMETIC: &str = "UAR015";
/// The state graph could not answer: no such instance, a field nobody owns, a relation between units
/// the definition never declared.
pub const EXEC_STATE_REFUSED: &str = "UAR016";
/// A write fell outside the footprint the operation declared. The footprint is a promise, and this is
/// the engine holding it at the moment the promise is broken rather than after the state is wrong.
pub const EXEC_EFFECT_DENIED: &str = "UAR017";
/// A declared invariant was false of the state as the call would have left it. Distinct from
/// [`EXEC_GUARD_FAILED`]: a precondition is what the caller promised, a constraint is what the
/// application requires, and the two are reported to different people.
pub const EXEC_CONSTRAINT_VIOLATION: &str = "UAR018";
/// The last guard. A subsystem inside the runtime panicked — a defective definition, a host that
/// misbehaves — and the call is failed instead of the process.
pub const EXEC_PANIC: &str = "UAR020";

// Memory engine. These fire while a state graph is written, recovered or checked. Like the execution codes
// they are runtime verdicts rather than rejected definitions; unlike them they arrive as their own failure
// (memory::Error), because a durability fault happens before an activation exists and there is no
// instruction for it to belong to.
/// The store could not be read: the path is not a file, or a read failed partway.
pub const MEM_UNREADABLE: &str = "UAR030";
/// The store could not be written: the log could not be created, appended or flushed.
pub const MEM_UNWRITABLE: &str = "UAR031";
/// A journal or snapshot whose format version this build does not know how to read. Refusing is the
/// correct answer; guessing at a layout is how a store serves back a corrupted graph and calls it data.
pub const MEM_FORMAT_UNSUPPORTED: &str = "UAR032";
/// Persisted under a different fingerprinting scheme, so every identity in the file means something else.
pub const MEM_SCHEME_MISMATCH: &str = "UAR033";
/// The state belongs to a different application. One process, one identity space: reading another app's
/// objects as this app's instances would merge two meanings into one.
pub const MEM_APP_MISMATCH: &str = "UAR034";
/// The state was written by a different application version. Since 8E a store can be *carried* across such a
/// gap, but only along a step the definition declares — so this is what a version difference reports when no
/// migration names the pair (see [`LIF_ALIAS_AMBIGUOUS`] and friends for what a declared one can still refuse),
/// and what it reports to the older build after the step has been taken.
pub const MEM_VERSION_MISMATCH: &str = "UAR035";
/// A record that claimed to be complete did not match its checksum or did not decode. Distinct from a
/// truncated tail, which is normal after a crash and is reported as an event rather than an error.
pub const MEM_RECORD_CORRUPT: &str = "UAR036";
/// A value that cannot be written down: an absent value, which is the absence of a cell and not a fact,
/// or a nesting depth the format will not carry.
pub const MEM_VALUE_UNENCODABLE: &str = "UAR037";
/// A record names a property or attribute the definition being recovered against never declared.
pub const MEM_FIELD_UNDECLARED: &str = "UAR038";
/// A record stores a property declared `derived`. A derived fact has no cell to write; storing one turns
/// a cache into state that a rule can then disagree with.
pub const MEM_DERIVED_STORED: &str = "UAR039";
/// Two create records mint the same instance identity, which means the log was spliced or a commit
/// boundary was lost. An identity names one fact for the life of the store.
pub const MEM_IDENTITY_REUSED: &str = "UAR040";
/// A record links, unlinks or annotates an edge with an endpoint that the state never held.
pub const MEM_EDGE_DANGLING: &str = "UAR041";
/// A digest that was promised does not match the bytes it covered: the snapshot or transaction is
/// internally inconsistent, so it cannot be trusted as a recovery point.
pub const MEM_DIGEST_MISMATCH: &str = "UAR042";
/// A stored value does not satisfy the declaration it was written against. Either the definition changed
/// under the state or the record was damaged; both are refused rather than rounded into compliance.
pub const MEM_TYPE_REFUSED: &str = "UAR043";
/// A derived index disagrees with a rebuild from the authoritative regions. Reported by an integrity
/// check, because a stale cache that nobody notices is worse than no cache.
pub const MEM_INDEX_DIVERGED: &str = "UAR044";
/// A single record exceeded the framing limit, so it could not be written without inventing a format
/// extension nobody has decided on.
pub const MEM_RECORD_TOO_LARGE: &str = "UAR045";
/// The state was last written by a build whose compiled definition differs from this one: same application, same
/// schema version, different behaviour. Reported as a warning and never as a refusal, because a record names a
/// cell rather than an instruction — an edited operation body leaves a store exactly as replayable as it was, and
/// refusing it would make every change to a body unopenable. This is the only code in the band that a caller may
/// ignore knowingly, which is why it is the one that is a fingerprint of a dump rather than of a declaration path.
pub const MEM_LOGIC_CHANGED: &str = "UAR046";
/// The store directory is inside another process's claim, so this one was not let in. The claim is a **held
/// file handle** and not a file whose existence means *someone is here*: the operating system closes it when
/// its owner returns, panics or is killed, so the refusal clears itself as soon as the other process is gone and
/// a caller that asks again is not guessing about a state it cannot see. See
/// [`memory::lock`](crate::memory::lock).
pub const MEM_STORE_LOCKED: &str = "UAR047";
/// This handle holds the store for reporting and was asked to change it. A read-only open is the honest way to
/// paint a frame or audit a directory, and the refusal is what stops that promise from being decorative: the
/// command that wants to write is the one that has to say so, and not the handle that already decided not to.
/// Distinct from [`MEM_STORE_LOCKED`], which is another process's doing and clears by asking again.
pub const MEM_READ_ONLY: &str = "UAR048";

// Transaction engine. These fire in the gap between an activation finishing and its records becoming the
// state: the call succeeded, and the commit is still refused. A conflict therefore reaches a caller as a
// transaction failure rather than as a trap (there is no instruction left to blame) or as a memory failure
// (nothing is damaged — the log is exactly what the last writer left).
/// The log had already moved past the version this transaction read from, so committing would overwrite a
/// change the call never saw. The one refusal in this band that asking again can clear.
pub const TX_VERSION_CONFLICT: &str = "UAR050";
/// A committed frame states the version it believed, and the sequence says no such version was ever current:
/// two writers reasoned from one state and both reached the file.
pub const TX_LOG_SPLICED: &str = "UAR051";
/// Committing, rolling back or asking for a verdict outside a transaction. An ordering mistake by the
/// coordinator, refused rather than treated as a decision the engine could infer.
pub const TX_NOT_OPEN: &str = "UAR052";
/// The log is shorter than the version this transaction read. The state was restored or truncated under a
/// handle that was still holding writes.
pub const TX_LOG_SHORT: &str = "UAR053";
/// Rolling a transaction back did not return the state to what the log had acknowledged. A write set that
/// cannot be undone in full, which is a defect in this build rather than an accident befalling a store.
pub const TX_UNDO_INCOMPLETE: &str = "UAR054";
/// An idempotency key was already used for a *different* call — another operation, or the same operation with
/// other arguments. Answering it from the stored outputs would be silently doing something else than was asked,
/// and running it would make the key a lie, so the request is refused and the caller has to pick a new key. The
/// refusal costs no version and writes no byte: the log still holds the one answer the key earned.
pub const TX_IDEMPOTENCY_CONFLICT: &str = "UAR055";
/// Two live instances would hold one value of a property the definition declared unique — a second `sku` of
/// `MUG-1`, say. Nothing about the log is wrong and nothing was damaged: the *write set* breaks a promise the
/// author made, so it is refused whole before a frame is appended and the caller has to change the value or
/// retire the instance holding it. Checked against the complete working graph, which is why it arrives from a
/// commit rather than from the instruction that wrote the cell: an insert and the row it collides with can be
/// two different instructions of one call.
/// Distinct from [`TX_VERSION_CONFLICT`], which means somebody else moved first and asking again may help; here
/// asking again gives the same answer until the state or the value changes.
pub const TX_UNIQUE_CONFLICT: &str = "UAR056";

// Dependency engine, at runtime. These are *not* the `UAR8xx` codes: a cycle or an over-long chain means the
// author declared derivations with no evaluation order, which a compiler can find in a document. These five
// mean the runtime's own decisions went wrong on live state — which instances a write reached, and whether an
// answer it cached is still an answer. Nothing here can be seen from the definition alone.
/// A write set's closure needs more recomputation than the call's `--max-impact` allows. Reported rather than
/// truncated: a silently skipped derivation is a stale value with a success exit code.
pub const DEP_IMPACT_LIMIT: &str = "UAR060";
/// A plan asked for a recomputation whose inputs the dependency graph does not schedule before it. The plan
/// and the graph it carries came from different definitions, so the artifact is stale in a way `UAR000` cannot
/// show: every symbol still exists, and only the order disagrees.
pub const DEP_ORDER_DISAGREES: &str = "UAR061";
/// A cached derived answer's basis no longer holds — a cell it was computed from moved. The answer is refused
/// and recomputed, because serving it is exactly the quiet staleness the Reactive region exists to prevent.
pub const DEP_ANSWER_STALE: &str = "UAR062";
/// The basis still holds and re-evaluation disagrees anyway. A defect in this build rather than an accident
/// befalling a state: two ways of computing one declaration produced two answers.
pub const DEP_ANSWER_DIVERGED: &str = "UAR063";
/// An answer was offered for caching while the version it was computed from had not been acknowledged. A
/// derivation over an activation's own staging state is a hypothesis, not a fact, and a cache holds facts.
pub const DEP_ANSWER_UNCOMMITTED: &str = "UAR064";

// Experience engine, at runtime. Only two codes, and that is the point: the renderer *formats* answers the other
// engines already decided, so a failure here is something the frame genuinely cannot honour. A subsystem that
// lays out text does not need a band of its own verdicts, and inventing refusals to fill one would be the exact
// mistake milestone 7 exists to avoid — see `tests/experience.rs`, which audits that neither of these belongs
// anywhere else.
/// The frame cannot fit the columns the view declares into the width asked for, even at the smallest legal
/// column. Refused rather than squeezed: a silent truncation of a whole table reads as data that happens to be
/// short.
pub const UI_FRAME_TOO_WIDE: &str = "UAR070";
/// The selected row is not among the rows this frame shows. Distinct from a mistake in the invocation: the frame
/// decides what it shows, and since milestone 7 a write reaches rows rather than a whole unit.
pub const UI_SELECT_STALE: &str = "UAR071";

// Lifecycle engine. These fire before an activation exists, which is why they are neither an instruction's failure
// (UAR02x) nor a file's damage (UAR03x): the store is whole, and what is wrong is the *pair* — this directory and
// this definition — seen by a process that has to decide what to do about it.
/// A store was asked to be carried into this build, and the gap is in the storage format rather than in the
/// schema. A migration changes what the records mean; it cannot change what the bytes are, so the two failures
/// need saying apart: `UAR035` means "declare the migration and I can read this", `UAR080` means "nothing can
/// read this, migrate or not". Only the Lifecycle Engine is ever asked to carry a store across a version, which
/// is why this code belongs to it and not to the Memory Engine that found the number.
pub const LIF_FORMAT_UNMIGRATABLE: &str = "UAR080";
/// A declared migration cannot be walked because the alias it would walk is not unique. Four shapes reach it: two
/// steps out of the same version (the walk forks), two renames landing on one identity (the state cannot say which
/// of them a stored cell came from), a rename whose target is another rename's source (is `a` now `b` or `c`?), and
/// a rename whose source this version still declares (a cell could have arrived by the rename or been written
/// under the surviving name, and the log cannot tell). Ambiguity is refused rather than resolved by order, because
/// the order would be this build's invention and the author declared none.
pub const LIF_ALIAS_AMBIGUOUS: &str = "UAR081";
/// An alias is unique and this build still cannot move state along it. A unit rename is the load-bearing case:
/// [`ObjId`](crate::identity::ObjId) embeds the unit symbol, so preserving the instances would mean minting new
/// identities and a mapping table — a different design rather than a smaller one. A rename crossing its owner or
/// its kind, and a stored value the target's declaration rejects (which is a type change wearing a rename), reach
/// the same code with a different reason, because the remedy is the same: declare a migration this build can carry.
pub const LIF_RENAME_UNSUPPORTED: &str = "UAR082";
/// The declared renames were applied and the state that resulted is not one this definition authorises. A step
/// that moved three of the four identities a store holds, leaving the fourth undeclared, is the ordinary way to
/// reach this: the migration is *incomplete* rather than wrong, and the transaction carrying it is refused, so the
/// log keeps the state the author can still read. Distinct from [`MEM_FIELD_UNDECLARED`], which is the Memory
/// Engine reporting the same fact about a state nobody was migrating.
pub const LIF_MIGRATION_INCOMPLETE: &str = "UAR083";

/// Every code this build reserves, in band order.
///
/// The audits in the test suite partition `ALL` by these lists, one audit per producer: `tests/compile.rs`
/// requires every compiler-band code to be triggered by a document case or explained, `tests/execution.rs`
/// requires every code in [`EXECUTION`] to be triggered by a call, `tests/memory.rs` requires every code in
/// [`MEMORY`] to be triggered by a store operation, `tests/transaction.rs` requires every code in
/// [`TRANSACTION`] to be triggered by a commit decision, and `tests/dependency.rs` requires every code in
/// [`DEPENDENCY`] to be triggered by a real change to the state — and each refuses a scenario that reports a
/// code belonging to another subsystem. A constant added anywhere therefore cannot escape an audit.
pub const ALL: &[&str] = &[
    // Execution engine.
    EXEC_STALE_IMAGE,
    EXEC_LIMIT_STEPS,
    EXEC_LIMIT_DEPTH,
    EXEC_LIMIT_ROWS,
    EXEC_ARGUMENT_MISSING,
    EXEC_ARGUMENT_TYPE,
    EXEC_CAPABILITY_DENIED,
    EXEC_GUARD_FAILED,
    EXEC_TYPE_MISMATCH,
    EXEC_ARITHMETIC,
    EXEC_STATE_REFUSED,
    EXEC_EFFECT_DENIED,
    EXEC_CONSTRAINT_VIOLATION,
    EXEC_PANIC,
    // Memory engine.
    MEM_UNREADABLE,
    MEM_UNWRITABLE,
    MEM_FORMAT_UNSUPPORTED,
    MEM_SCHEME_MISMATCH,
    MEM_APP_MISMATCH,
    MEM_VERSION_MISMATCH,
    MEM_RECORD_CORRUPT,
    MEM_VALUE_UNENCODABLE,
    MEM_FIELD_UNDECLARED,
    MEM_DERIVED_STORED,
    MEM_IDENTITY_REUSED,
    MEM_EDGE_DANGLING,
    MEM_DIGEST_MISMATCH,
    MEM_TYPE_REFUSED,
    MEM_INDEX_DIVERGED,
    MEM_RECORD_TOO_LARGE,
    MEM_LOGIC_CHANGED,
    MEM_STORE_LOCKED,
    MEM_READ_ONLY,
    // Transaction engine.
    TX_VERSION_CONFLICT,
    TX_LOG_SPLICED,
    TX_NOT_OPEN,
    TX_LOG_SHORT,
    TX_UNDO_INCOMPLETE,
    TX_IDEMPOTENCY_CONFLICT,
    TX_UNIQUE_CONFLICT,
    // Dependency engine, at runtime.
    DEP_IMPACT_LIMIT,
    DEP_ORDER_DISAGREES,
    DEP_ANSWER_STALE,
    DEP_ANSWER_DIVERGED,
    DEP_ANSWER_UNCOMMITTED,
    // Experience engine, at runtime.
    UI_FRAME_TOO_WIDE,
    UI_SELECT_STALE,
    // Lifecycle engine.
    LIF_FORMAT_UNMIGRATABLE,
    LIF_ALIAS_AMBIGUOUS,
    LIF_RENAME_UNSUPPORTED,
    LIF_MIGRATION_INCOMPLETE,
    // Identity and surface format.
    SURFACE_MALFORMED,
    SURFACE_UNKNOWN_FIELD,
    SURFACE_MISSING_FIELD,
    SURFACE_BAD_VALUE,
    FLOAT_LITERAL,
    IDENTITY_CONFLICT,
    IDENTITY_INVALID_NAME,
    VERSION_INVALID,
    // Semantic analysis.
    UNKNOWN_UNIT,
    UNKNOWN_PROPERTY,
    UNKNOWN_RELATION,
    UNKNOWN_OPERATION,
    UNKNOWN_CAPABILITY,
    UNKNOWN_ENUM_VARIANT,
    RELATION_ENDPOINT_MISSING,
    RELATION_ATTRIBUTE_CONFLICT,
    EMPTY_UNIT,
    SELF_RELATION_UNSUPPORTED,
    RELATION_CASCADE_CYCLE,
    // Type validation.
    TYPE_MISMATCH,
    TYPE_INCOMPATIBLE_OPERAND,
    TYPE_NOT_BOOLEAN,
    TYPE_AMBIGUOUS_NUMBER,
    SCALE_EXCEEDED,
    ENUM_EMPTY,
    ENUM_DUPLICATE,
    RANGE_INVALID,
    PROPERTY_UNIQUE_UNSUPPORTED,
    PROPERTY_DERIVED_DEFAULT,
    // Capability rules.
    CONSTRAINT_NOT_BOOLEAN,
    CONSTRAINT_UNREFERENCED,
    CONSTRAINT_ON_UNKNOWN,
    CONSTRAINT_SCOPE_MISSING,
    // Operations.
    OPERATION_EFFECT_UNKNOWN,
    OPERATION_UNPROTECTED,
    OPERATION_OUTPUT_QUERY,
    OPERATION_DUPLICATE_FIELD,
    OPERATION_INPUT_UNUSED,
    DIVISION_ROUNDING_REQUIRED,
    OPERATION_BODY_OUTSIDE_FOOTPRINT,
    OPERATION_BODY_UNDECLARED_READ,
    OPERATION_MUTATES_WITHOUT_BODY,
    OPERATION_BODY_TOO_DEEP,
    OPERATION_OUTPUT_UNBOUND,
    OPERATION_BODY_UNKNOWN_NAME,
    OPERATION_BODY_WRITES_DERIVED,
    OPERATION_BODY_FIND_RULE,
    // Experience.
    VIEW_UNIT_UNKNOWN,
    VIEW_BIND_UNRESOLVED,
    VIEW_BIND_NOT_WRITABLE,
    VIEW_DUPLICATE_FIELD,
    WIDGET_UNSUPPORTED,
    // Expression syntax.
    EXPR_UNEXPECTED_TOKEN,
    EXPR_UNTERMINATED,
    EXPR_UNKNOWN_FUNCTION,
    EXPR_ARITY,
    EXPR_TOO_LONG,
    // Dependency analysis.
    DEP_CYCLE,
    DEP_DEPTH_EXCEEDED,
    DEP_SOURCE_UNGROUNDED,
    // Execution image.
    IMAGE_UNDECLARED_READ,
    IMAGE_STEP_LIMIT,
    IMAGE_UNRESOLVED_REFERENCE,
];

/// The codes the two dispatch machines report, in `UAR00x`–`UAR02x` order.
///
/// Listed rather than filtered by prefix because `UAR036` and `UAR016` share four characters and belong to
/// different subsystems: an audit over this band would otherwise blame the execution engine for a journal
/// failure it never saw.
pub const EXECUTION: &[&str] = &[
    EXEC_STALE_IMAGE,
    EXEC_LIMIT_STEPS,
    EXEC_LIMIT_DEPTH,
    EXEC_LIMIT_ROWS,
    EXEC_ARGUMENT_MISSING,
    EXEC_ARGUMENT_TYPE,
    EXEC_CAPABILITY_DENIED,
    EXEC_GUARD_FAILED,
    EXEC_TYPE_MISMATCH,
    EXEC_ARITHMETIC,
    EXEC_STATE_REFUSED,
    EXEC_EFFECT_DENIED,
    EXEC_CONSTRAINT_VIOLATION,
    EXEC_PANIC,
];

/// The codes the Memory Engine reports, in `UAR03x`–`UAR04x` order.
pub const MEMORY: &[&str] = &[
    MEM_UNREADABLE,
    MEM_UNWRITABLE,
    MEM_FORMAT_UNSUPPORTED,
    MEM_SCHEME_MISMATCH,
    MEM_APP_MISMATCH,
    MEM_VERSION_MISMATCH,
    MEM_RECORD_CORRUPT,
    MEM_VALUE_UNENCODABLE,
    MEM_FIELD_UNDECLARED,
    MEM_DERIVED_STORED,
    MEM_IDENTITY_REUSED,
    MEM_EDGE_DANGLING,
    MEM_DIGEST_MISMATCH,
    MEM_TYPE_REFUSED,
    MEM_INDEX_DIVERGED,
    MEM_RECORD_TOO_LARGE,
    MEM_LOGIC_CHANGED,
    MEM_STORE_LOCKED,
    MEM_READ_ONLY,
];

/// The codes the Transaction Engine reports, in `UAR05x` order.
///
/// None of these arrive from an instruction. They arrive from the decision about a write set, which is why the
/// band exists at all: a call that ran perfectly and may still not be allowed to become the state needs a
/// failure type of its own, and `tests/transaction.rs` is the audit that keeps this list honest.
pub const TRANSACTION: &[&str] = &[
    TX_VERSION_CONFLICT,
    TX_LOG_SPLICED,
    TX_NOT_OPEN,
    TX_LOG_SHORT,
    TX_UNDO_INCOMPLETE,
    TX_IDEMPOTENCY_CONFLICT,
    TX_UNIQUE_CONFLICT,
];

/// The codes the Dependency Engine reports about *changes*, in `UAR06x` order.
///
/// Two of these reach a caller as a trap, because they are met while an instruction is deciding what to
/// recompute; three reach it as [`crate::dependency::Error`], because an integrity check runs where no
/// instruction exists to blame. They share a band because they share a subject — what a write invalidated and
/// whether a cached answer still stands — and `tests/dependency.rs` is the audit that keeps this list honest.
pub const DEPENDENCY: &[&str] = &[
    DEP_IMPACT_LIMIT,
    DEP_ORDER_DISAGREES,
    DEP_ANSWER_STALE,
    DEP_ANSWER_DIVERGED,
    DEP_ANSWER_UNCOMMITTED,
];

/// The codes the Experience Engine reports, in `UAR07x` order.
///
/// Two, because a renderer decides nothing about state: it refuses the two asks it cannot satisfy. Every other
/// complaint a frame can carry — a binding that no longer exists, an answer the machine refused to compute — is
/// another engine's verdict, and reporting it under `07x` would blame the layout for the data.
pub const EXPERIENCE: &[&str] = &[UI_FRAME_TOO_WIDE, UI_SELECT_STALE];

/// The codes the Lifecycle Engine reports, in `UAR08x` order.
///
/// One, because almost everything that can go wrong while bringing a store up is the Memory Engine's finding —
/// a header that contradicts a definition, a file that cannot be read — and lifecycle carries those reports
/// rather than renaming them. `UAR081`–`UAR083` joined in 8E, when a definition gained a way to *declare* a
/// migration and lifecycle gained decisions of its own to make about one; the audit in `tests/lifecycle.rs` is what
/// makes an unreserved or unfired code impossible to land quietly.
pub const LIFECYCLE: &[&str] = &[
    LIF_FORMAT_UNMIGRATABLE,
    LIF_ALIAS_AMBIGUOUS,
    LIF_RENAME_UNSUPPORTED,
    LIF_MIGRATION_INCOMPLETE,
];

/// Whether a code belongs to the runtime rather than to a compiler pass.
///
/// The two are audited against different evidence: a compiler code by a definition an author could
/// write, a runtime code by a call against live state.
pub fn is_runtime(code: &str) -> bool {
    code.starts_with("UAR0")
}
