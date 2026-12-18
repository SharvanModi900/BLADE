//! The grammar of what may be said durably.
//!
//! # Eight things, and no ninth
//!
//! A [`Record`] is one mutation of the authoritative regions, written down in the order it happened. The
//! design asks the journal to survive a crash, and the only way to do that without re-running a plan is for
//! each entry to state a *fact* rather than an intention:
//!
//! | record | says | region |
//! |---|---|---|
//! | [`Record::Create`] | this instance exists | object |
//! | [`Record::Erase`] | this instance no longer does | object |
//! | [`Record::Set`] | this cell holds this value | object or relationship |
//! | [`Record::Unset`] | this cell no longer holds anything | object or relationship |
//! | [`Record::Link`] | this edge exists | relationship |
//! | [`Record::Unlink`] | this edge no longer does | relationship |
//! | [`Record::Executed`] | this request was already answered, and this is what it answered | transaction |
//! | [`Record::Upgraded`] | this state's schema version moved from here to there | transaction |
//!
//! There is no `Recompute`, no `Because`, no `ExpectedVersion` and no `Rule` record, and each omission is a
//! decision. A derived value has no cell to store ([`Region::Reactive`] is derived, so it is *rebuilt* — see
//! [`Indexes`](crate::memory::Indexes)). A record that carried the reason a write happened would be a copy
//! of a plan whose definition may change, and replay would then answer a different question than the one the
//! application asked. A record that carried an expected version is the transaction engine's business
//! ([`crate::transaction`]), not the alphabet's. `Record::Upgraded` is *not* that record: it states which
//! version the state reached, which is a fact about what happened, and never an expectation about what a
//! writer believed.
//!
//! Milestone 6 is what made the first omission load-bearing rather than tidy, because it put a real structure
//! here that a `Recompute` record would have served: the store now holds a [`Cache`](crate::dependency::Cache)
//! of derived answers, and one record per recomputed value would let a reopen restore those answers without
//! evaluating anything. It has no such record, and the reason is not that nobody wanted one. A journaled answer
//! is a fact the log can no longer distinguish from the cells it was computed from — replay would hand back an
//! answer that was true of some earlier state and call it current, which is the one failure mode a cache must
//! not have. What the cache carries instead is a *basis*: the authoritative facts the answer was read from,
//! re-asked at the next question ([`Store::answer_at`](crate::memory::Store::answer_at)) and refused when they
//! have moved. Expiry lives in memory, so the alphabet never has to name a derived value at all, and the region
//! table's three journaled regions stay three.
//!
//! # The seventh record is about a call, not a cell
//!
//! [`Record::Executed`] is the first occupant of [`Region::Transaction`], and it is deliberately not a mutation:
//! folding it changes no instance, no cell and no edge, so a replay of a log holding one produces the same graph
//! as a replay of the log without it ([`Graph::fold`](crate::memory::Graph::fold) says so in its own arms). What
//! it states is that a *request* was met — the key, the operation, the arguments it was given and what it
//! answered — which is a fact about what happened rather than about what is stored, and therefore journalable on
//! exactly the same terms as the six above.
//!
//! The alternative was a cache of keys, and the alternative is what the milestone forbids. A key held in memory
//! answers the second call only until the process dies, which is the one moment an idempotency key is asked
//! about: a caller retrying after a lost response is retrying because it cannot tell whether the first call
//! reached the state. Making the key a durable record means the guarantee is a property of the file, so the test
//! for it is a restart rather than a re-run. The keys are authoritative and the *index over them* is derived
//! ([`Keys`](crate::memory::Keys)) — the same split [`Indexes`](crate::memory::Indexes) documents.
//!
//! # What happened, not what was meant
//!
//! An erase that took two links with it is journaled as two [`Record::Unlink`] then one [`Record::Erase`].
//! That is the whole reason the log can be replayed by a runtime that no longer agrees with the definition
//! about `on_delete`: the cascade was a decision made once, at the moment of the write, and the log records
//! its outcome. Replay is therefore a blind fold, which is what makes the recovered state equal to the state
//! that was committed rather than a fresh derivation of a rule someone may since have edited.
//!
//! # Keys are identities
//!
//! A cell is named by [`Scope`] — an [`ObjId`] plus the [`SymbolId`] of the declaration that owns the field —
//! which is the same key [`Host::write`](crate::execution::Host::write) takes. Nothing in this file spells a
//! name, so a journal written before a property was renamed still lands on the property that survived the
//! rename, and the store's schema pass ([`Store::verify`](crate::memory::Store::verify)) is what decides
//! whether the definition still accepts it.
//!
//! # Absence is a record, never a value
//!
//! [`Record::Set`] holds a [`Value`] that is never [`Value::Missing`], and the format enforces that by
//! refusing to encode one ([`Kind::ValueUnencodable`](crate::memory::Kind::ValueUnencodable)) rather than by
//! trusting a caller. Clearing a field is its own record, so a reader of the log can tell "this was erased"
//! from "this was never written" — which is the distinction the value domain exists to protect.
//!
//! # A key is the caller's text, not an identity
//!
//! [`Record::Executed`]'s key is opaque bytes: whatever `--key` was given, stored as it was given and bounded by
//! [`MAX_BLOB`](crate::memory::codec::MAX_BLOB) like any other field. Nothing here hashes it, shortens it or
//! parses it, because two spellings of one request are one request only in the caller's mind — and a runtime
//! that decided *which* spellings counted as the same would be inventing a rule the definition never declared.
//!
//! # The eighth record is about the state's own version
//!
//! [`Record::Upgraded`] states that this store's schema version moved. It belongs in the log and not in the
//! header above it because a migration is a *change of belief about the same facts*, and the header is the one
//! place in the file that a rewrite would make dangerous: a store whose header says one version and whose
//! records say another is a store that was half-migrated by a crash, and nothing below can tell that from a
//! store that was never migrated at all. Written as a record, the step is a fact with the same durability as
//! the cells it followed — appended in the same transaction as the rewrite that moved them, so either both are
//! on the log or neither is, and a failed migration leaves the file byte-identical because nothing was
//! appended.
//!
//! The cost is honest and small: the header keeps saying where the store was *created*, so the version a store
//! is at is a replayed fact rather than a constant one. [`Journal::effective`](crate::memory::Journal::effective)
//! is that fold, and every question about which version a directory holds goes through it.

use std::fmt;

use crate::definition::ir::ApplicationIr;
use crate::identity::{AppVersion, ObjId, SymbolId};
use crate::memory::codec::{Reader, Writer};
use crate::memory::error::Error;
use crate::memory::region::Region;
use crate::value::Value;

// One tag per mutation. A new variant, or a changed number, is a journal format version bump: the frames an
// older build wrote are read back against these tags and nothing else.
const TAG_CREATE: u8 = 1;
const TAG_ERASE: u8 = 2;
const TAG_LINK: u8 = 3;
const TAG_UNLINK: u8 = 4;
const TAG_SET: u8 = 5;
const TAG_UNSET: u8 = 6;
const TAG_EXECUTED: u8 = 7;
const TAG_UPGRADED: u8 = 8;

// Two tags for where a cell lives. These mirror the two planes of the graph, not the two regions: a cell on
// an instance is object memory and a cell on an edge is relationship memory.
const SCOPE_INSTANCE: u8 = 1;
const SCOPE_EDGE: u8 = 2;

/// Which cell a record writes: one of an instance, or one of an existing edge.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    /// A property of an instance.
    Instance { obj: ObjId, field: SymbolId },
    /// An attribute of one relation's edge. The relation is spelled out rather than derived from the pair,
    /// because two relations may join the same two instances — a customer both `wishlist`s and `bought` a
    /// product — and the record has to say which edge it means. [`Host::write_edge`](crate::execution::Host::write_edge)
    /// names it for the same reason; a durable entry that two relations could each claim is not a fact.
    Edge {
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
        field: SymbolId,
    },
}

impl Scope {
    /// The region this cell belongs to, which is the only reason a value-carrying record knows its own
    /// durability class.
    pub fn region(&self) -> Region {
        match self {
            Scope::Instance { .. } => Region::Object,
            Scope::Edge { .. } => Region::Relationship,
        }
    }

    pub fn field(&self) -> SymbolId {
        match self {
            Scope::Instance { field, .. } | Scope::Edge { field, .. } => *field,
        }
    }

    /// The relation this cell needs, when it is an edge attribute. `None` for an instance property.
    pub fn relation(&self) -> Option<SymbolId> {
        match self {
            Scope::Instance { .. } => None,
            Scope::Edge { relation, .. } => Some(*relation),
        }
    }

    /// The instances whose existence this cell depends on. Checked against the graph before the cell is
    /// folded, which is what turns a spliced log into a refusal instead of an orphaned value.
    pub fn carriers(&self) -> Vec<ObjId> {
        match self {
            Scope::Instance { obj, .. } => vec![*obj],
            Scope::Edge { from, to, .. } => vec![*from, *to],
        }
    }

    fn encode(&self, out: &mut Writer) {
        match self {
            Scope::Instance { obj, field } => {
                out.u8(SCOPE_INSTANCE);
                out.object(*obj);
                out.symbol(*field);
            }
            Scope::Edge {
                relation,
                from,
                to,
                field,
            } => {
                out.u8(SCOPE_EDGE);
                out.symbol(*relation);
                out.object(*from);
                out.object(*to);
                out.symbol(*field);
            }
        }
    }

    fn decode(src: &mut Reader) -> Option<Scope> {
        Some(match src.u8()? {
            SCOPE_INSTANCE => Scope::Instance {
                obj: src.object()?,
                field: src.symbol()?,
            },
            SCOPE_EDGE => Scope::Edge {
                relation: src.symbol()?,
                from: src.object()?,
                to: src.object()?,
                field: src.symbol()?,
            },
            _ => return None,
        })
    }
}

/// One declared symbol and the value a call handed it.
///
/// [`Record::Executed`] carries two lists of these — what was asked and what was answered — and a pair rather
/// than a named struct is the honest size of the idea: the order is the record's own claim, and an entry can
/// only mean an argument or an output because the operation's declaration already says which.
pub type Binding = (SymbolId, Value);

/// The four facts a [`Record::Executed`] states, borrowed from the record that holds them.
///
/// A view rather than a tuple because the record carries four things that belong together and a caller reading
/// them off position would have to remember which of the two pair lists was which. `key` is the caller's spelling,
/// unchanged, and the two lists are in the operation's declaration order — which is what makes one record's claim
/// comparable to the next request's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Executed<'a> {
    /// The request's name, as the caller typed it.
    pub key: &'a [u8],
    /// The operation it was made against.
    pub operation: SymbolId,
    /// What was asked.
    pub arguments: &'a [Binding],
    /// What the call answered.
    pub outputs: &'a [Binding],
}

/// One durable mutation of the object or relationship region.
#[derive(Clone, PartialEq, Debug)]
pub enum Record {
    /// The instance exists. Its identity is carried rather than derived, because replaying a log must mint
    /// the same facts the original process did — not the next free ones.
    Create { obj: ObjId },
    /// The instance is gone. Whatever the definition's cascade rules said, the links that went with it are
    /// separate records, written before this one.
    Erase { obj: ObjId },
    /// An edge exists between two instances of the relation's declared units.
    Link {
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
    },
    /// An edge is gone, with its attributes.
    Unlink {
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
    },
    /// A cell holds a value.
    Set { scope: Scope, value: Value },
    /// A cell is cleared. Distinct from `Set(Missing)`, which the format refuses: this is an event, that
    /// would be a fact about nothing.
    Unset { scope: Scope },
    /// A request was met, and this is what it met it with. The Transaction region's only occupant, and the one
    /// record that states a fact about a *call* rather than about the state: folding it moves nothing
    /// ([`Graph::fold`](crate::memory::Graph::fold) treats it as a no-op), which is what lets a log carry an
    /// idempotency key without the key ever being mistaken for a cell.
    ///
    /// `arguments` are carried alongside the outputs for one reason: the guarantee being made is that *this
    /// request* was answered, and a key alone cannot say so after a restart. Replaying `--key R-7` with a
    /// different `quantity` must not hand back the first sale's total, so the record holds what was asked as
    /// well as what was returned, and the comparison is a fact read back from the file rather than a promise
    /// held in a process that has since exited.
    Executed {
        key: Box<[u8]>,
        operation: SymbolId,
        arguments: Vec<Binding>,
        outputs: Vec<Binding>,
    },
    /// This state's schema version moved from `from` to `to`, as its definition declared. The Transaction
    /// region's second occupant, and the second record that moves no cell: the rewrite a rename needs is
    /// written as [`Unset`](Record::Unset) and [`Set`](Record::Set) pairs, and this record is the fact that
    /// those cells were moved *as a step* rather than as a loss.
    ///
    /// Both versions are carried and not just the destination, because the pair is what a later reader
    /// reconciles: a log holding `Upgraded { 1.0.0, 1.1.0 }` under a header that says 1.0.0 is a store that was
    /// migrated, and one whose header says 1.1.0 is a store that was *created* there. The header is never
    /// rewritten, so this record is the only route between the two.
    Upgraded { from: AppVersion, to: AppVersion },
}

impl Record {
    pub fn create(obj: ObjId) -> Self {
        Record::Create { obj }
    }

    pub fn erase(obj: ObjId) -> Self {
        Record::Erase { obj }
    }

    pub fn link(relation: SymbolId, from: ObjId, to: ObjId) -> Self {
        Record::Link { relation, from, to }
    }

    pub fn unlink(relation: SymbolId, from: ObjId, to: ObjId) -> Self {
        Record::Unlink { relation, from, to }
    }

    pub fn set(scope: Scope, value: Value) -> Self {
        Record::Set { scope, value }
    }

    pub fn unset(scope: Scope) -> Self {
        Record::Unset { scope }
    }

    /// The record of a call the log is about to make unrepeatable. The pairs are in declaration order, which is
    /// what makes the bytes canonical and the comparison meaningful.
    pub fn executed(
        key: &[u8],
        operation: SymbolId,
        arguments: Vec<Binding>,
        outputs: Vec<Binding>,
    ) -> Self {
        Record::Executed {
            key: key.to_vec().into_boxed_slice(),
            operation,
            arguments,
            outputs,
        }
    }

    /// The record of a step a store was carried across. `from` is the version the state claimed before the
    /// step and `to` the one this definition declares, so the pair names a migration rather than a number.
    pub fn upgraded(from: AppVersion, to: AppVersion) -> Self {
        Record::Upgraded { from, to }
    }

    /// What this record proves was asked, for a caller deciding whether a key matches a request.
    pub fn as_executed(&self) -> Option<Executed<'_>> {
        match self {
            Record::Executed {
                key,
                operation,
                arguments,
                outputs,
            } => Some(Executed {
                key,
                operation: *operation,
                arguments,
                outputs,
            }),
            _ => None,
        }
    }

    /// Which region this fact belongs to. Every answer is journaled, which is the claim
    /// [`Region::journaled`] exists to be checked against — and which the test in this file makes.
    pub fn region(&self) -> Region {
        match self {
            Record::Create { .. } | Record::Erase { .. } => Region::Object,
            Record::Link { .. } | Record::Unlink { .. } => Region::Relationship,
            Record::Set { scope, .. } | Record::Unset { scope } => scope.region(),
            Record::Executed { .. } | Record::Upgraded { .. } => Region::Transaction,
        }
    }

    pub fn is_instance_fact(&self) -> bool {
        matches!(self, Record::Create { .. } | Record::Erase { .. })
    }

    /// The instances whose presence this record presupposes. A fold checks these before applying, so a log
    /// that names a fact about something it never created stops recovery rather than inventing a row.
    pub fn presumes(&self) -> Vec<ObjId> {
        match self {
            Record::Create { .. } => Vec::new(),
            Record::Erase { obj } => vec![*obj],
            Record::Link { from, to, .. } | Record::Unlink { from, to, .. } => vec![*from, *to],
            Record::Set { scope, .. } | Record::Unset { scope } => scope.carriers(),
            // A key belongs to no instance. Naming one would make the record depend on a row the call may
            // legitimately have erased, and a replay would then refuse a fact about a request that was made.
            Record::Executed { .. } => Vec::new(),
            // The same for a step: which version a state was at is a fact about the file, and no cell in it is
            // what the fact rests on.
            Record::Upgraded { .. } => Vec::new(),
        }
    }

    /// Whether this record is about one particular instance, used by a report that lists what a transaction
    /// changed.
    pub fn touches(&self, obj: ObjId) -> bool {
        let mut named = self.presumes();
        if let Record::Create { obj: made } = self {
            named.push(*made);
        }
        named.contains(&obj)
    }

    /// The record's own encoding, without a length prefix. Kept public so that a size report and a digest
    /// can be computed over exactly the bytes that will be written, rather than over a copy that might drift.
    pub fn encoded(&self, site: &'static str) -> Result<Vec<u8>, Error> {
        let mut writer = Writer::new();
        self.encode(&mut writer, site)?;
        Ok(writer.take())
    }

    /// The record as the definition spells it. [`Display`](std::fmt::Display) can only print fingerprints, which is right for a
    /// log line and useless for a person recovering a shop: this is the form that says
    /// `set product-3.price = 12.50`, and the one `uar memory` reports with.
    ///
    /// A symbol the loaded definition no longer declares renders as the checker's own
    /// `<uninterned symbol>`, which is the point — a journal whose definition moved under it should look
    /// strange rather than plausible.
    pub fn describe(&self, ir: &ApplicationIr) -> String {
        let named = |id: SymbolId| last_segment(ir.symbol_path(id));
        let obj = |id: ObjId| format!("{}-{}", last_segment(ir.symbol_path(id.unit)), id.seq);
        let scope = |scope: &Scope| match scope {
            Scope::Instance { obj: owner, field } => format!("{}.{}", obj(*owner), named(*field)),
            Scope::Edge {
                relation,
                from,
                to,
                field,
            } => format!(
                "{}-{}->{}.{}",
                obj(*from),
                named(*relation),
                obj(*to),
                named(*field)
            ),
        };
        match self {
            Record::Create { obj: made } => format!("create {}", obj(*made)),
            Record::Erase { obj: gone } => format!("erase {}", obj(*gone)),
            Record::Link { relation, from, to } => {
                format!("link {}-{}->{}", obj(*from), named(*relation), obj(*to))
            }
            Record::Unlink { relation, from, to } => {
                format!("unlink {}-{}->{}", obj(*from), named(*relation), obj(*to))
            }
            Record::Set { scope: cell, value } => {
                format!("set {} = {}", scope(cell), shown(value))
            }
            Record::Unset { scope: cell } => format!("unset {}", scope(cell)),
            Record::Executed {
                key,
                operation,
                outputs,
                ..
            } => {
                let answered = outputs
                    .iter()
                    .map(|(field, value)| format!("{}={}", named(*field), shown(value)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let answered = if answered.is_empty() {
                    String::new()
                } else {
                    format!(" -> {answered}")
                };
                // The arguments are left out of the line on purpose: the key is what the caller chose as the
                // name of the request, and the record's own identity is the pair. A person who needs the
                // arguments asks the store, which has them.
                format!("executed {} as {}{answered}", named(*operation), keyed(key))
            }
            // No identity appears here: a step is stated in the two versions a person reads in the definition.
            Record::Upgraded { from, to } => format!("migrate {from} -> {to}"),
        }
    }

    pub(crate) fn encode(&self, out: &mut Writer, site: &'static str) -> Result<(), Error> {
        match self {
            Record::Create { obj } => {
                out.u8(TAG_CREATE);
                out.object(*obj);
            }
            Record::Erase { obj } => {
                out.u8(TAG_ERASE);
                out.object(*obj);
            }
            Record::Link { relation, from, to } => {
                out.u8(TAG_LINK);
                out.symbol(*relation);
                out.object(*from);
                out.object(*to);
            }
            Record::Unlink { relation, from, to } => {
                out.u8(TAG_UNLINK);
                out.symbol(*relation);
                out.object(*from);
                out.object(*to);
            }
            Record::Set { scope, value } => {
                out.u8(TAG_SET);
                scope.encode(out);
                out.value(value, 0, site)?;
            }
            Record::Unset { scope } => {
                out.u8(TAG_UNSET);
                scope.encode(out);
            }
            Record::Executed {
                key,
                operation,
                arguments,
                outputs,
            } => {
                out.u8(TAG_EXECUTED);
                // Bounded by the format like any other field: an oversized key is a caller's mistake about a
                // record, not a journal this build can no longer read.
                out.blob(key, site)?;
                out.symbol(*operation);
                pairs(arguments, out, site)?;
                pairs(outputs, out, site)?;
            }
            Record::Upgraded { from, to } => {
                out.u8(TAG_UPGRADED);
                // Fixed width, like every other field: the two versions are the record, and a step that could
                // be spelled two ways would make a digest over it meaningless.
                out.u32(from.major);
                out.u32(from.minor);
                out.u32(from.patch);
                out.u32(to.major);
                out.u32(to.minor);
                out.u32(to.patch);
            }
        }
        Ok(())
    }

    pub(crate) fn decode(src: &mut Reader) -> Option<Record> {
        Some(match src.u8()? {
            TAG_CREATE => Record::Create { obj: src.object()? },
            TAG_ERASE => Record::Erase { obj: src.object()? },
            TAG_LINK => Record::Link {
                relation: src.symbol()?,
                from: src.object()?,
                to: src.object()?,
            },
            TAG_UNLINK => Record::Unlink {
                relation: src.symbol()?,
                from: src.object()?,
                to: src.object()?,
            },
            TAG_SET => Record::Set {
                scope: Scope::decode(src)?,
                value: src.value(0)?,
            },
            TAG_UNSET => Record::Unset {
                scope: Scope::decode(src)?,
            },
            TAG_EXECUTED => Record::Executed {
                key: src.blob()?.into_boxed_slice(),
                operation: src.symbol()?,
                arguments: pairs_of(src)?,
                outputs: pairs_of(src)?,
            },
            TAG_UPGRADED => {
                let version = |src: &mut Reader| {
                    Some(AppVersion {
                        major: src.u32()?,
                        minor: src.u32()?,
                        patch: src.u32()?,
                    })
                };
                Record::Upgraded {
                    from: version(src)?,
                    to: version(src)?,
                }
            }
            _ => return None,
        })
    }
}

/// One of an [`Record::Executed`]'s pair lists: a count, then identity-and-value per entry.
///
/// Written as a function rather than inline twice so that the two lists a key record carries — what was asked
/// and what was answered — cannot end up with different grammars while still decoding alike.
fn pairs(pairs: &[Binding], out: &mut Writer, site: &'static str) -> Result<(), Error> {
    out.len_prefix(pairs.len(), site)?;
    for (symbol, value) in pairs {
        out.symbol(*symbol);
        out.value(value, 0, site)?;
    }
    Ok(())
}

fn pairs_of(src: &mut Reader) -> Option<Vec<Binding>> {
    // The count is refused when the buffer cannot hold that many bytes, so no length a damaged record claims
    // turns into an allocation the record's own bytes do not support.
    let count = src.len_prefix()?;
    let mut pairs = Vec::new();
    for _ in 0..count {
        let symbol = src.symbol()?;
        pairs.push((symbol, src.value(0)?));
    }
    Some(pairs)
}

/// A key as a person can read it. The bytes are the caller's, so they are shown lossily and short: the line has
/// to name the request without becoming a dump of whatever was typed into it. Shared with the layers that refuse
/// a key or report one, so that the same request is spelled the same way wherever a person can meet it.
pub(crate) fn keyed(key: &[u8]) -> String {
    const LIMIT: usize = 32;
    let text = String::from_utf8_lossy(key);
    let spelled = text.chars().take(LIMIT).collect::<String>();
    if text.chars().count() <= LIMIT {
        format!("\"{spelled}\"")
    } else {
        format!("\"{spelled}\"\u{2026}")
    }
}

/// A value short enough to print. A record may legally carry a field up to the format's ceiling, and a log
/// report that echoed it whole would bury the sentence the reader came for.
fn shown(value: &Value) -> String {
    let text = value.render();
    const LIMIT: usize = 48;
    if text.chars().count() <= LIMIT {
        return text;
    }
    let kept: String = text.chars().take(LIMIT).collect();
    format!("{kept}\u{2026}")
}

impl fmt::Display for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Record::Create { obj } => write!(f, "create {obj}"),
            Record::Erase { obj } => write!(f, "erase {obj}"),
            Record::Link { relation, from, to } => {
                write!(f, "link {from}-{relation:x}->{to}")
            }
            Record::Unlink { relation, from, to } => {
                write!(f, "unlink {from}-{relation:x}->{to}")
            }
            Record::Set { scope, value } => write!(f, "set {scope} = {}", shown(value)),
            Record::Unset { scope } => write!(f, "unset {scope}"),
            Record::Executed { key, operation, .. } => {
                write!(f, "executed {operation:x} as {}", keyed(key))
            }
            Record::Upgraded { from, to } => write!(f, "migrate {from} -> {to}"),
        }
    }
}

/// The part of an identity a person wrote, which is what the definition can still show them. Used by
/// [`Record::describe`], where the point is to say *which* property changed in the author's own spelling.
pub fn last_segment(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Scope::Instance { obj, field } => write!(f, "{obj}.{field:x}"),
            Scope::Edge {
                relation,
                from,
                to,
                field,
            } => write!(f, "{from}-{relation:x}->{to}.{field:x}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::fingerprint as symbol;
    use crate::memory::Kind;

    fn records() -> Vec<Record> {
        let (unit, other, price, relation, rank) = (
            symbol("shop.unit.product"),
            symbol("shop.unit.customer"),
            symbol("shop.prop.price"),
            symbol("shop.rel.wishlist"),
            symbol("shop.attr.rank"),
        );
        let mug = ObjId::new(unit, 1);
        let cup = ObjId::new(unit, 2);
        let person = ObjId::new(other, 1);
        vec![
            Record::create(mug),
            Record::create(cup),
            Record::erase(cup),
            Record::link(relation, person, mug),
            Record::unlink(relation, person, mug),
            Record::set(
                Scope::Instance {
                    obj: mug,
                    field: price,
                },
                Value::decimal(1250, 2),
            ),
            Record::unset(Scope::Instance {
                obj: mug,
                field: price,
            }),
            Record::set(
                Scope::Edge {
                    relation,
                    from: person,
                    to: mug,
                    field: rank,
                },
                Value::Int(3),
            ),
            Record::unset(Scope::Edge {
                relation,
                from: person,
                to: mug,
                field: rank,
            }),
            Record::executed(
                b"R-7",
                symbol("shop.op.record_purchase"),
                vec![(price, Value::Int(2))],
                vec![(price, Value::decimal(2500, 2))],
            ),
            Record::upgraded(at("1.0.0"), at("1.1.0")),
        ]
    }

    fn framed(record: &Record) -> Vec<u8> {
        record.encoded("test").expect("the record is encodable")
    }

    fn at(text: &str) -> AppVersion {
        AppVersion::parse(text).expect("a version a person could have written")
    }

    #[test]
    fn every_record_names_a_region_the_journal_may_carry() {
        // The one rule [`Region`] exists to state, applied to every entry the writer can be handed. If a
        // derived region ever became expressible as a record, a restart would restore an opinion as a fact.
        for record in records() {
            assert!(
                Region::journaled().contains(&record.region()),
                "{record} would journal the {} region",
                record.region()
            );
        }
    }

    #[test]
    fn a_record_becomes_bytes_and_back_without_losing_a_field() {
        for record in records() {
            let bytes = framed(&record);
            let mut reader = Reader::new(&bytes);
            let back = Record::decode(&mut reader).expect("the bytes decode");
            assert!(reader.is_empty(), "the record's bytes were not fully read");
            assert_eq!(back, record, "{record} did not survive the round trip");
            assert_eq!(
                framed(&back),
                bytes,
                "the encoding is canonical, so a digest over it means the same on every machine"
            );
        }
    }

    #[test]
    fn the_transaction_region_is_no_longer_empty() {
        // [`Region::Transaction`] was declared authoritative and journaled with nothing in it, and a region
        // nothing occupies is a claim nobody has to keep. This is the test that says the claim is now live.
        let kinds = records()
            .iter()
            .map(|record| record.region())
            .collect::<Vec<_>>();
        assert!(kinds.contains(&Region::Object));
        assert!(kinds.contains(&Region::Relationship));
        assert!(
            kinds.contains(&Region::Transaction),
            "the alphabet names no fact in the transaction region"
        );
        assert!(Region::journaled().contains(&Region::Transaction));
        // And exactly the two records that state a fact about the transaction rather than about a cell speak for
        // it, so a report can attribute a frame's non-mutating records to the region without a second look.
        let named = records()
            .iter()
            .filter(|record| record.region() == Region::Transaction)
            .count();
        assert_eq!(named, 2);
    }

    #[test]
    fn a_key_record_carries_the_request_that_was_answered_and_the_answer() {
        // The replay decision compares all three parts, so the round trip must not lose one: a record that
        // forgot its arguments would answer a different call, and one that forgot its outputs would be a
        // reason to refuse a retry without a way to satisfy it.
        let record = Record::executed(
            b"R-7",
            symbol("shop.op.record_purchase"),
            vec![
                (symbol("purchase.in.quantity"), Value::Int(2)),
                (symbol("purchase.in.sku"), Value::text("MUG-1")),
            ],
            vec![(symbol("purchase.out.total"), Value::decimal(2500, 2))],
        );
        let bytes = framed(&record);
        let mut reader = Reader::new(&bytes);
        let back = Record::decode(&mut reader).expect("the key record decodes");
        assert_eq!(back, record);
        assert!(reader.is_empty());
        let met = back.as_executed().expect("it is a key record");
        assert_eq!(met.key, b"R-7");
        assert_eq!(met.operation, symbol("shop.op.record_purchase"));
        assert_eq!(met.arguments.len(), 2);
        assert_eq!(met.outputs.len(), 1);
        // A key differing by one byte is a different request, and the encoding has to say so.
        assert_ne!(
            framed(&Record::executed(
                b"R-8",
                met.operation,
                met.arguments.to_vec(),
                met.outputs.to_vec(),
            )),
            bytes
        );
        // An empty key is the caller's business, not the format's: nothing is asked of the bytes.
        let blank = Record::executed(b"", met.operation, Vec::new(), Vec::new());
        let blank_bytes = framed(&blank);
        let mut reader = Reader::new(&blank_bytes);
        assert_eq!(
            Record::decode(&mut reader).expect("a blank key decodes"),
            blank
        );
        assert!(
            records()
                .iter()
                .filter(|record| !matches!(**record, Record::Executed { .. }))
                .all(|record| record.as_executed().is_none()),
            "only the key record answers this"
        );
    }

    #[test]
    fn a_step_record_states_the_move_and_nothing_else() {
        // The eighth record carries a pair of versions and no identity, so the round trip has exactly two ways to
        // be wrong: it loses a version, or it starts meaning an expectation instead of a fact.
        let record = Record::upgraded(at("1.0.0"), at("1.1.0"));
        let bytes = framed(&record);
        let mut reader = Reader::new(&bytes);
        let back = Record::decode(&mut reader).expect("the step decodes");
        assert_eq!(back, record);
        assert!(reader.is_empty(), "the step's bytes were not fully read");
        assert_eq!(framed(&back), bytes, "the pair is encoded once, in order");
        assert_eq!(record.to_string(), "migrate 1.0.0 -> 1.1.0");
        // A step is not about an instance, and cannot be mistaken for one.
        assert!(
            record.presumes().is_empty(),
            "which version a state was at rests on no cell"
        );
        assert!(!record.is_instance_fact());
        assert!(!record.touches(ObjId::new(symbol("shop.unit.product"), 1)));
        assert!(record.as_executed().is_none());
        // Every part of the pair is carried, because the two ends are what distinguish a migrated store from one
        // created at the destination — and a step differing by one component must differ by bytes.
        for other in ["2.0.0", "1.2.0", "1.1.1"] {
            assert_ne!(
                framed(&Record::upgraded(at(other), at("1.1.0"))),
                bytes,
                "{other} -> 1.1.0 is not 1.0.0 -> 1.1.0"
            );
            assert_ne!(
                framed(&Record::upgraded(at("1.0.0"), at(other))),
                bytes,
                "1.0.0 -> {other} is not 1.0.0 -> 1.1.0"
            );
        }
        // A step that goes nowhere is still encodable: refusing it is the lifecycle engine's question about a
        // declaration, never the alphabet's about a fact it was handed.
        let still = framed(&Record::upgraded(at("1.1.0"), at("1.1.0")));
        let mut reader = Reader::new(&still);
        assert_eq!(
            Record::decode(&mut reader).expect("a no-op step is still a record"),
            Record::upgraded(at("1.1.0"), at("1.1.0"))
        );
    }

    #[test]
    fn a_key_record_names_no_instance_and_changes_nothing_it_presumes() {
        let record = Record::executed(
            b"R-7",
            symbol("shop.op.record_purchase"),
            Vec::new(),
            Vec::new(),
        );
        assert!(
            record.presumes().is_empty(),
            "a key outlives the rows the call wrote, so it cannot depend on one"
        );
        assert!(!record.is_instance_fact());
        assert!(!record.touches(ObjId::new(symbol("shop.unit.product"), 1)));
        let line = record.to_string();
        assert!(line.starts_with("executed "), "{line}");
    }

    #[test]
    fn a_key_longer_than_a_report_line_is_elided_not_echoed() {
        let record = Record::executed(
            &b"k".repeat(200),
            symbol("shop.op.record_purchase"),
            Vec::new(),
            vec![(symbol("purchase.out.total"), Value::decimal(2500, 2))],
        );
        let line = record.to_string();
        assert!(!line.contains(&"k".repeat(40)), "{line}");
        assert!(
            line.contains('\u{2026}'),
            "a shortened key says it was shortened"
        );
        // The whole key is still durable, which is the point: the report is short, the fact is not.
        let back =
            Record::decode(&mut Reader::new(&framed(&record))).expect("the whole key survives");
        let met = back.as_executed().expect("it is a key record");
        assert_eq!(met.key.len(), 200);
    }

    #[test]
    fn an_edge_scope_names_the_relation_and_the_other_one_does_not() {
        let (relation, other) = (symbol("shop.rel.wishlist"), symbol("shop.rel.bought"));
        let (person, mug) = (ObjId::new(symbol("c"), 1), ObjId::new(symbol("p"), 1));
        let wish = Scope::Edge {
            relation,
            from: person,
            to: mug,
            field: symbol("rank"),
        };
        let purchase = Scope::Edge {
            relation: other,
            from: person,
            to: mug,
            field: wish.field(),
        };
        assert_eq!(wish.relation(), Some(relation));
        assert_eq!(purchase.relation(), Some(other));
        assert_eq!(
            Scope::Instance {
                obj: mug,
                field: symbol("p.prop.sku"),
            }
            .relation(),
            None,
            "a property of an instance belongs to no relation"
        );
        // Same pair, same attribute identity, different relation: the two records must not share bytes, or
        // the journal could not tell a wish's rank from a purchase's quantity.
        let a = framed(&Record::set(wish, Value::Int(4)));
        let b = framed(&Record::set(purchase, Value::Int(4)));
        assert_ne!(a, b);
        assert_eq!(wish.carriers(), vec![person, mug]);
        assert_eq!(wish.region(), Region::Relationship);
    }

    #[test]
    fn two_records_that_differ_by_one_field_differ_by_bytes() {
        // A digest is only as good as the encoding's injectivity. These differ only in the sequence number,
        // and a format that aliased them would make two instances one fact.
        let unit = symbol("shop.unit.product");
        let field = symbol("shop.prop.price");
        let a = Record::set(
            Scope::Instance {
                obj: ObjId::new(unit, 1),
                field,
            },
            Value::Int(7),
        );
        let mut b = a.clone();
        if let Record::Set {
            scope: Scope::Instance { obj, .. },
            ..
        } = &mut b
        {
            *obj = ObjId::new(unit, 2);
        }
        assert_ne!(framed(&a), framed(&b));
        let mut c = a.clone();
        if let Record::Set { value, .. } = &mut c {
            *value = Value::Int(8);
        }
        assert_ne!(framed(&a), framed(&c));
        assert_ne!(a, c);
    }

    #[test]
    fn absence_cannot_be_written_as_a_value_even_inside_a_record() {
        // The grammar allows a `Set` of any value, so the *format* is where the rule lives: encoding refuses,
        // which means no caller can persist an absence by constructing the variant by hand.
        let record = Record::set(
            Scope::Instance {
                obj: ObjId::new(symbol("u"), 1),
                field: symbol("u.prop.x"),
            },
            Value::Missing,
        );
        let error = record
            .encoded("test")
            .expect_err("absence is not a fact to store");
        assert_eq!(error.kind, Kind::ValueUnencodable);
    }

    #[test]
    fn a_tampered_tag_and_a_truncated_body_are_refused_not_guessed() {
        let bytes = framed(&Record::create(ObjId::new(symbol("u"), 4)));
        assert!(
            Record::decode(&mut Reader::new(&[])).is_none(),
            "an empty frame is not a record"
        );
        let mut unknown = bytes.clone();
        unknown[0] = 77;
        assert!(Record::decode(&mut Reader::new(&unknown)).is_none());
        // One byte short of an identity: the decoder must not answer with a half object.
        assert!(Record::decode(&mut Reader::new(&bytes[..bytes.len() - 1])).is_none());
    }

    #[test]
    fn an_unscoped_tag_inside_a_set_is_corruption() {
        let mut bytes = vec![TAG_SET, 9];
        bytes.extend_from_slice(&ObjId::new(symbol("u"), 1).to_bytes());
        bytes.extend_from_slice(&symbol("u.prop.x").0.to_le_bytes());
        assert!(Record::decode(&mut Reader::new(&bytes)).is_none());
    }

    #[test]
    fn a_record_knows_which_instances_it_presupposes() {
        // Replay checks this list before applying, so the erase path and the link path cannot silently
        // create a fact about something the log never made.
        let unit = symbol("shop.unit.product");
        let other = symbol("shop.unit.customer");
        let mug = ObjId::new(unit, 1);
        let person = ObjId::new(other, 1);
        assert_eq!(Record::create(mug).presumes(), Vec::<ObjId>::new());
        assert_eq!(Record::erase(mug).presumes(), vec![mug]);
        assert_eq!(
            Record::link(symbol("r"), person, mug).presumes(),
            vec![person, mug]
        );
        assert!(
            Record::create(mug).touches(mug),
            "a create is about its own instance"
        );
        assert!(
            Record::set(
                Scope::Edge {
                    relation: symbol("r"),
                    from: person,
                    to: mug,
                    field: symbol("r.attr.x"),
                },
                Value::Bool(true),
            )
            .touches(person)
        );
        assert!(!Record::link(symbol("r"), person, mug).touches(ObjId::new(unit, 9)));
        assert!(Record::is_instance_fact(&Record::erase(mug)));
        assert!(Record::is_instance_fact(&Record::create(mug)));
        assert!(!Record::is_instance_fact(&Record::link(
            symbol("r"),
            person,
            mug
        )));
    }

    #[test]
    fn a_line_says_what_changed_without_echoing_a_whole_field() {
        let long = "x".repeat(200);
        let record = Record::set(
            Scope::Instance {
                obj: ObjId::new(symbol("shop.unit.product"), 3),
                field: symbol("shop.unit.product.prop.name"),
            },
            Value::text(long),
        );
        let line = record.to_string();
        assert!(line.starts_with("set "), "{line}");
        assert!(line.chars().count() < 120, "{line}");
        assert!(
            !line.contains(&"x".repeat(60)),
            "a report line must not echo a field it was given: {line}"
        );
        assert!(
            line.contains('\u{2026}'),
            "an elided value says it was elided"
        );
        assert_eq!(
            Record::create(ObjId::new(symbol("u"), 1)).to_string(),
            format!("create {}", ObjId::new(symbol("u"), 1))
        );
        assert!(
            Record::link(
                symbol("a.rel.b"),
                ObjId::new(symbol("a"), 1),
                ObjId::new(symbol("b"), 1)
            )
            .to_string()
            .contains("link")
        );
    }
}
