//! Object and relationship memory: the two authoritative regions the journal is allowed to carry.
//!
//! # What this adds over [`LiveState`](crate::execution::LiveState)
//!
//! [`LiveState`](crate::execution::LiveState) proved that every instruction in the image has something to
//! stand on. This proves that the same graph can be *produced again from what was written down*, which needs
//! two more things and no more than two:
//!
//! * a second way in — [`Graph::fold`], which applies a [`Record`] and **refuses** one that does not fit the
//!   state so far, so that replaying damaged bytes stops instead of inventing rows; and
//! * a canonical byte image — [`Graph::encode`] — so that an integrity digest compares states rather than
//!   hash maps, and so that a snapshot is a checkpoint of something with a defined size.
//!
//! The two ways in are deliberately not one way. The live path is [`Host`]: the engine has already checked
//! the declaration, the effect and the capability, and a store that refused it afterwards would be
//! second-guessing the runtime from the wrong side of the boundary — so it stays infallible, exactly as
//! milestone 3's was. The replay path takes its orders from a file, which is the least trustworthy input this
//! crate has, so every reference in it is checked and a failure is an [`Error`].
//!
//! # The property that makes durability mean anything
//!
//! Both paths must arrive at the same graph. A store that journals what it did and then recovers something
//! *else* has not stored state, it has stored a story about state.
//! [`the_live_path_and_replay_reach_one_state`](Graph::fold) drives six mutations both ways and compares
//! digests, and [`Store::commit`](crate::memory::Store::commit) is where the same equality is checked across
//! a real file — which is the only test that can catch a record grammar that loses a fact.
//!
//! # Order is a fact
//!
//! Members are per-unit vectors in creation order and edges are per-relation vectors in link order, so
//! `count`, `sum` and a violation's first row are stable across machines, restarts and journal replays. The
//! maps below exist for lookup only: **nothing in this file iterates a hash map to produce output** —
//! [`Graph::encode`] sorts by identity first. That is what lets two processes that committed the same
//! transactions write the same bytes, and what makes a digest mismatch mean damage rather than a platform.
//!
//! # An edge attribute is keyed by its relation
//!
//! Two relations may join the same pair of instances, so `(from, to)` alone does not identify an attribute.
//! [`Host::write_edge`] takes the relation for exactly this reason, and the graph keys an edge cell by
//! `(relation, from, to, field)` — which is why [`two_relations_joining_one_pair`](Graph::field) is a test
//! here and in the state module rather than an assumption.
//!
//! # Allocation policy
//!
//! A sequence is handed out per unit, never globally, because identity is `(unit, sequence)`: two units each
//! having a first instance must both receive sequence 1. Folding a [`Record::Create`] *raises* the counter to
//! the sequence it carried, which is what stops a recovered store reissuing an identity the log already
//! minted. Erasing never lowers a counter: a deleted product's number is not handed to the next product,
//! because an identity that names two facts over the life of a store makes every journal written against the
//! first one a lie. One sequence is reusable, and only one: a staged create thrown away by
//! [`Store::abort`](crate::memory::Store::abort), which never became a committed fact.
//!
//! Replay enforces the same policy it reads, refusing a [`Record::Create`] whose identity is `0`, is already
//! live, or is at or below the mark its unit reached while not being live. The last case is the erased
//! identity: absence from the members is not evidence that its number came back round, and reviving it would
//! make the recovered state disagree with every record behind it. A sequence *past* the mark is accepted, so a
//! forward jump — a log spliced from a store that had allocated further, or an identity handed out by another
//! writer — still replays and spends everything it passed over.

use std::collections::{HashMap, HashSet};

use crate::diagnostic::Loc;
use crate::execution::host::{Focus, Host};
use crate::identity::{ObjId, SymbolId};
use crate::memory::codec::{MAX_ITEMS, Reader, Writer, fingerprint};
use crate::memory::error::{Error, Kind};
use crate::memory::record::{Record, Scope};
use crate::value::Value;

/// Leads a graph image, so that a buffer which is not one is refused instead of decoded into nonsense.
const MAGIC: u32 = 0x5541_4d47; // "UAMG"

/// The authoritative state: which instances exist, what their cells hold, and what is linked to what.
#[derive(Clone, Debug, Default)]
pub struct Graph {
    /// The sequence each unit has reached. Belongs to the unit, never to a name.
    next: HashMap<SymbolId, u64>,
    /// Which instances a unit holds, in creation order.
    members: HashMap<SymbolId, Vec<ObjId>>,
    /// Field values. An absent key *is* the absence; `Value::Missing` is never stored.
    fields: HashMap<(ObjId, SymbolId), Value>,
    /// Edges per relation, in link order.
    links: HashMap<SymbolId, Vec<(ObjId, ObjId)>>,
    /// Which edges exist, so a duplicate link is refused rather than silently counted twice by a `sum`.
    present: HashSet<(SymbolId, ObjId, ObjId)>,
    /// Edge attributes, keyed by the relation and the edge they belong to.
    edge_fields: HashMap<(SymbolId, ObjId, ObjId, SymbolId), Value>,
}

impl Graph {
    pub fn new() -> Self {
        Graph::default()
    }

    // ---- counts, for a report ----

    pub fn objects(&self) -> usize {
        self.members.values().map(Vec::len).sum()
    }

    pub fn links(&self) -> usize {
        self.links.values().map(Vec::len).sum()
    }

    pub fn cells(&self) -> usize {
        self.fields.len()
    }

    pub fn edge_cells(&self) -> usize {
        self.edge_fields.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects() == 0 && self.links() == 0
    }

    /// How many instances one unit holds.
    pub fn count(&self, unit: SymbolId) -> usize {
        self.members.get(&unit).map_or(0, Vec::len)
    }

    /// The sequence the next instance of `unit` would receive. Public because an integrity report says which
    /// identities a store has already spent, and a reader verifying a spliced log needs that number.
    pub fn next_sequence(&self, unit: SymbolId) -> u64 {
        self.next.get(&unit).copied().unwrap_or(0) + 1
    }

    /// Whether an edge exists. The activation layer needs this before it may add a second one.
    pub fn linked(&self, relation: SymbolId, from: ObjId, to: ObjId) -> bool {
        self.present.contains(&(relation, from, to))
    }

    /// The instance cells currently held, sorted by identity so a dump is reproducible although the storage
    /// is not. This is the list a schema check walks and a report prints.
    pub fn listed_cells(&self) -> Vec<(ObjId, SymbolId, &Value)> {
        let mut out: Vec<_> = self
            .fields
            .iter()
            .map(|((obj, field), value)| (*obj, *field, value))
            .collect();
        out.sort_by_key(|(obj, field, _)| (*obj, *field));
        out
    }

    /// The edge attributes currently held, sorted the same way.
    pub fn listed_edge_cells(&self) -> Vec<(SymbolId, ObjId, ObjId, SymbolId, &Value)> {
        let mut out: Vec<_> = self
            .edge_fields
            .iter()
            .map(|((relation, from, to, field), value)| (*relation, *from, *to, *field, value))
            .collect();
        out.sort_by_key(|(relation, from, to, field, _)| (*relation, *from, *to, *field));
        out
    }

    /// Every unit that holds an instance, by identity order, with its members in creation order.
    pub fn listed_units(&self) -> Vec<(SymbolId, Vec<ObjId>)> {
        let mut out: Vec<_> = self
            .members
            .iter()
            .map(|(unit, list)| (*unit, list.clone()))
            .collect();
        out.sort_by_key(|(unit, _)| *unit);
        out
    }

    /// Every relation that has an edge, by identity order, with its edges in link order.
    pub fn listed_relations(&self) -> Vec<(SymbolId, Vec<(ObjId, ObjId)>)> {
        let mut out: Vec<_> = self
            .links
            .iter()
            .map(|(relation, edges)| (*relation, edges.clone()))
            .collect();
        out.sort_by_key(|(relation, _)| *relation);
        out
    }

    /// How far each unit's allocation has reached, by identity order.
    ///
    /// This is a section of the image rather than a fact derivable from the members, and the difference is the
    /// allocation policy: a unit whose last instance was erased still will not hand that sequence out again.
    /// Deriving the mark from live members would make the two recovery paths disagree — replaying the log keeps
    /// the high-water mark, while reading a checkpoint would forget it and mint an identity the log already
    /// used, which is precisely what [`Kind::IdentityReused`] exists to
    /// catch. Storing it is cheaper than being wrong in that particular way.
    pub fn listed_counters(&self) -> Vec<(SymbolId, u64)> {
        let mut out: Vec<_> = self
            .next
            .iter()
            .map(|(unit, high)| (*unit, *high))
            .collect();
        out.sort_by_key(|(unit, _)| *unit);
        out
    }

    /// The edges that must be written down before an erase of `obj` can be journaled: sorted by relation and
    /// then by endpoint, so that a cascade produces the same log on every machine.
    /// [`Store::erase`](crate::memory::Store::erase) records these before the erase, which is how a cascade
    /// becomes a fact about the past instead of a rule someone could later change.
    pub fn edges_lost_by(&self, obj: ObjId) -> Vec<(SymbolId, ObjId, ObjId)> {
        let mut dropped: Vec<_> = self
            .links
            .iter()
            .flat_map(|(relation, edges)| {
                edges
                    .iter()
                    .filter(move |(from, to)| *from == obj || *to == obj)
                    .map(move |(from, to)| (*relation, *from, *to))
            })
            .collect();
        dropped.sort_by_key(|(relation, from, to)| (*relation, *from, *to));
        dropped
    }

    // ---- replay ----

    /// Apply one journaled mutation, refusing anything the state so far does not support.
    pub fn fold(&mut self, record: &Record) -> Result<(), Error> {
        match record {
            Record::Create { obj } => {
                if obj.seq == 0 {
                    return Err(refused(
                        record,
                        Kind::IdentityReused,
                        "sequence 0 is never handed out, so this identity was not minted by a store",
                    ));
                }
                if self.exists(*obj) {
                    return Err(refused(
                        record,
                        Kind::IdentityReused,
                        "an instance is created twice, which means the log was spliced or a commit boundary \
                         was lost",
                    ));
                }
                // The mark, not the members, decide whether a sequence is available. An instance the log
                // erased is absent from the members and spent all the same, so a create carrying that number
                // is not a new fact: it is a replay reviving an identity whose cells, edges and every record
                // written against the original are still in the log behind it. Reading the mark rather than
                // entering it also keeps a refusal from leaving a zero mark, which the image cannot carry.
                let reached = self.next.get(&obj.unit).copied().unwrap_or(0);
                if obj.seq <= reached {
                    return Err(refused(
                        record,
                        Kind::IdentityReused,
                        &format!(
                            "sequence {} is at or below the {} this unit has already reached, so this \
                             identity was spent and the instance it minted is not live",
                            obj.seq, reached
                        ),
                    ));
                }
                self.next.insert(obj.unit, obj.seq);
                self.members.entry(obj.unit).or_default().push(*obj);
            }
            Record::Erase { obj } => {
                // An erase of something the log never minted is damage: the writer of that record had the
                // instance in front of it. Erasing twice is not refused, because the state's answer to "this
                // is gone" is the same the second time and no fact is invented to get there.
                if !self.exists(*obj) {
                    return Err(refused(
                        record,
                        Kind::Dangling,
                        "an instance is erased that this state never held",
                    ));
                }
                Host::erase(self, *obj);
            }
            Record::Link { relation, from, to } => {
                self.require_held(record, [*from, *to], "linked to")?;
                if self.linked(*relation, *from, *to) {
                    return Err(refused(
                        record,
                        Kind::IdentityReused,
                        "one edge is linked twice, so either the log was spliced or the writer recorded a \
                         change it never made",
                    ));
                }
                Host::connect(self, *relation, *from, *to);
            }
            Record::Unlink { relation, from, to } => {
                self.require_held(record, [*from, *to], "unlinked from")?;
                if !self.linked(*relation, *from, *to) {
                    return Err(refused(
                        record,
                        Kind::Dangling,
                        "an edge is removed that this state does not hold",
                    ));
                }
                Host::disconnect(self, *relation, *from, *to);
            }
            Record::Set { scope, value } => {
                self.require_held(record, scope.carriers(), "written on")?;
                if value.is_missing() {
                    // Reachable only from a record built inside this process — the format cannot carry one —
                    // and refusing here keeps that a fact about the graph rather than a hope about callers.
                    return Err(refused(
                        record,
                        Kind::ValueUnencodable,
                        "absence arrived as a value, which the format refuses to carry",
                    ));
                }
                match scope {
                    Scope::Instance { obj, field } => {
                        Host::write(self, *obj, *field, value.clone())
                    }
                    Scope::Edge {
                        relation,
                        from,
                        to,
                        field,
                    } => {
                        // The edge itself must exist and not merely its endpoints: an attribute of an edge
                        // that is not there is a cell nothing can reach, and the reader's `None` would look
                        // like absence rather than like damage.
                        if !self.linked(*relation, *from, *to) {
                            return Err(refused(
                                record,
                                Kind::Dangling,
                                "an attribute is written on an edge this state does not hold",
                            ));
                        }
                        Host::write_edge(self, *relation, *from, *to, *field, value.clone());
                    }
                }
            }
            Record::Unset { scope } => {
                self.require_held(record, scope.carriers(), "cleared on")?;
                match scope {
                    Scope::Instance { obj, field } => {
                        Host::write(self, *obj, *field, Value::Missing)
                    }
                    Scope::Edge {
                        relation,
                        from,
                        to,
                        field,
                    } => Host::write_edge(self, *relation, *from, *to, *field, Value::Missing),
                }
            }
            // A key is not a mutation, and this arm is the whole of what replay does with one. The graph holds
            // the state; the log holds the fact that a request was met, and the cells that request wrote are
            // their own records. Folding the key as a no-op is therefore not a gap in the fold — it is the
            // reason the two can share one file: a replay of a log with keys in it produces the graph a replay
            // without them would, so every digest, checkpoint and staged-write proof in the store still means
            // the state rather than the traffic that produced it.
            Record::Executed { .. } => {}
            // A version step folds the same way, and for the same reason in a different direction: it is a fact
            // about the file rather than about a cell. The graph this function builds is the state's *values*, and
            // which schema version those values are read under is the store's to fold
            // ([`Journal::effective`](crate::memory::Journal::effective)). Keeping the two folds separate is what
            // makes a migration's digest behave: the cells move as `Unset`/`Set` records and the step beside them
            // changes nothing, so `verify_staged` proves the same state with the step present as without it.
            Record::Upgraded { .. } => {}
        }
        Ok(())
    }

    /// Fold a whole committed transaction, in order, stopping at the first refusal.
    ///
    /// A refusal leaves the records that were already folded exactly as they were folded: the group is not
    /// rolled back, because rolling back would need an inverse for every mutation and the design's answer to a
    /// half-applied transaction is not to repair it but to refuse the log. Recovery therefore discards the
    /// whole graph when this returns `Err`, and [`Store`](crate::memory::Store) only folds a batch whose
    /// records it applied to its live half first. The count returned on success is what an integrity report
    /// says the transaction changed.
    pub fn fold_all<'a, I>(&mut self, records: I) -> Result<usize, Error>
    where
        I: IntoIterator<Item = &'a Record>,
    {
        let mut applied = 0;
        for record in records {
            self.fold(record)?;
            applied += 1;
        }
        Ok(applied)
    }

    fn require_held(
        &self,
        record: &Record,
        named: impl IntoIterator<Item = ObjId>,
        verb: &str,
    ) -> Result<(), Error> {
        for obj in named {
            if !self.exists(obj) {
                return Err(refused(
                    record,
                    Kind::Dangling,
                    &format!("a fact is {verb} an instance this state never held: {obj}"),
                ));
            }
        }
        Ok(())
    }

    // ---- the canonical image ----

    /// The whole state as bytes, in identity order and self-describing.
    ///
    /// Five counted sections — allocation marks, units, relations, instance cells, edge attributes — each
    /// written in the order the state keeps it, which for members and edges is the order the facts happened.
    /// Two stores that committed the same transactions produce the same bytes, so a snapshot's digest and a
    /// live store's digest are comparable across machines.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut out = Writer::new();
        out.u32(MAGIC);
        let counters = self.listed_counters();
        out.len_prefix(counters.len(), "graph")?;
        for (unit, high) in counters {
            out.symbol(unit);
            out.u64(high);
        }
        let units = self.listed_units();
        out.len_prefix(units.len(), "graph")?;
        for (unit, list) in units {
            out.symbol(unit);
            out.len_prefix(list.len(), "graph")?;
            for obj in list {
                out.object(obj);
            }
        }
        let relations = self.listed_relations();
        out.len_prefix(relations.len(), "graph")?;
        for (relation, edges) in relations {
            out.symbol(relation);
            out.len_prefix(edges.len(), "graph")?;
            for (from, to) in edges {
                out.object(from);
                out.object(to);
            }
        }
        let cells = self.listed_cells();
        out.len_prefix(cells.len(), "graph")?;
        for (obj, field, value) in cells {
            out.object(obj);
            out.symbol(field);
            out.value(value, 0, "graph")?;
        }
        let attributes = self.listed_edge_cells();
        out.len_prefix(attributes.len(), "graph")?;
        for (relation, from, to, field, value) in attributes {
            out.symbol(relation);
            out.object(from);
            out.object(to);
            out.symbol(field);
            out.value(value, 0, "graph")?;
        }
        Ok(out.take())
    }

    /// Read back an [`encode`](Graph::encode) image.
    ///
    /// Every section is bounded by what the buffer actually holds, and a repeated identity, an instance
    /// stored under the wrong unit or beyond the mark its unit reached, a cell on an instance that is not
    /// there or leftover trailing bytes all refuse. `None` means the image is not a state; the caller reports
    /// it as damage rather than serving a half graph as data.
    pub fn decode(bytes: &[u8]) -> Option<Graph> {
        let mut src = Reader::new(bytes);
        if src.u32()? != MAGIC {
            return None;
        }
        let mut graph = Graph::new();
        // The marks come first, because every member below has to be checked against the one its unit reached.
        for _ in 0..bounded(src.len_prefix()?)? {
            let unit = src.symbol()?;
            let high = src.u64()?;
            if high == 0 || graph.next.contains_key(&unit) {
                return None;
            }
            graph.next.insert(unit, high);
        }
        for _ in 0..bounded(src.len_prefix()?)? {
            let unit = src.symbol()?;
            let count = src.len_prefix()?;
            // A unit with members must have reached them: an image that lists instances with no mark is
            // damage, and one that lists an empty unit is a writer that did not produce this format.
            let high = graph.next.get(&unit).copied()?;
            if count == 0 || graph.members.contains_key(&unit) {
                return None;
            }
            let mut list = Vec::with_capacity(count.min(1024));
            for _ in 0..count {
                let obj = src.object()?;
                if obj.unit != unit || obj.seq == 0 || obj.seq > high || list.contains(&obj) {
                    return None;
                }
                list.push(obj);
            }
            graph.members.insert(unit, list);
        }
        for _ in 0..bounded(src.len_prefix()?)? {
            let relation = src.symbol()?;
            let count = src.len_prefix()?;
            let mut edges = Vec::with_capacity(count.min(1024));
            for _ in 0..count {
                let from = src.object()?;
                let to = src.object()?;
                if !graph.exists(from) || !graph.exists(to) || graph.linked(relation, from, to) {
                    return None;
                }
                graph.present.insert((relation, from, to));
                edges.push((from, to));
            }
            graph.links.insert(relation, edges);
        }
        for _ in 0..bounded(src.len_prefix()?)? {
            let obj = src.object()?;
            let field = src.symbol()?;
            let value = src.value(0)?;
            if value.is_missing() || !graph.exists(obj) || graph.fields.contains_key(&(obj, field))
            {
                return None;
            }
            graph.fields.insert((obj, field), value);
        }
        for _ in 0..bounded(src.len_prefix()?)? {
            let relation = src.symbol()?;
            let from = src.object()?;
            let to = src.object()?;
            let field = src.symbol()?;
            let value = src.value(0)?;
            let key = (relation, from, to, field);
            if value.is_missing()
                || !graph.linked(relation, from, to)
                || graph.edge_fields.contains_key(&key)
            {
                return None;
            }
            graph.edge_fields.insert(key, value);
        }
        src.is_empty().then_some(graph)
    }

    /// The state's integrity digest: a fingerprint over the canonical image.
    pub fn digest(&self) -> Result<u64, Error> {
        Ok(fingerprint(&self.encode()?))
    }
}

/// A section count that would ask for more records than the buffer could possibly hold, or than the format
/// carries, is refused before it becomes an allocation.
fn bounded(count: usize) -> Option<usize> {
    (count <= MAX_ITEMS).then_some(count)
}

/// One replay refusal, located in the region the record belongs to so that a report says which file half of
/// the store the damaged entry came from.
fn refused(record: &Record, kind: Kind, detail: &str) -> Error {
    Error::new(
        kind,
        Loc::field([record.region().as_str()]),
        "replay",
        format!("{record}: {detail}"),
    )
}

impl Host for Graph {
    fn field(&self, focus: Focus, field: SymbolId) -> Option<Value> {
        match focus {
            // A field of "the whole unit" has no answer that is not a guess about which row was meant.
            Focus::Whole => None,
            Focus::Instance(obj) => self.exists(obj).then(|| {
                self.fields
                    .get(&(obj, field))
                    .cloned()
                    .unwrap_or(Value::Missing)
            }),
            Focus::Edge { relation, from, to } => self.linked(relation, from, to).then(|| {
                self.edge_fields
                    .get(&(relation, from, to, field))
                    .cloned()
                    .unwrap_or(Value::Missing)
            }),
        }
    }

    fn exists(&self, obj: ObjId) -> bool {
        self.members
            .get(&obj.unit)
            .is_some_and(|list| list.contains(&obj))
    }

    fn members(&self, unit: SymbolId) -> Vec<ObjId> {
        self.members.get(&unit).cloned().unwrap_or_default()
    }

    fn reach(&self, from: Option<ObjId>, relation: SymbolId) -> Vec<ObjId> {
        let Some(edges) = self.links.get(&relation) else {
            return Vec::new();
        };
        match from {
            Some(from) => edges
                .iter()
                .filter(|(a, _)| *a == from)
                .map(|(_, b)| *b)
                .collect(),
            None => edges.iter().map(|(_, b)| *b).collect(),
        }
    }

    fn edges(&self, relation: SymbolId) -> Vec<(ObjId, ObjId)> {
        self.links.get(&relation).cloned().unwrap_or_default()
    }

    fn create(&mut self, unit: SymbolId) -> ObjId {
        let counter = self.next.entry(unit).or_default();
        *counter += 1;
        let obj = ObjId::new(unit, *counter);
        self.members.entry(unit).or_default().push(obj);
        obj
    }

    fn write(&mut self, obj: ObjId, field: SymbolId, value: Value) {
        debug_assert!(
            self.exists(obj),
            "a field was written to an instance that does not exist"
        );
        if value.is_missing() {
            // Absence is the absence of a cell, never a cell holding `Missing`.
            self.fields.remove(&(obj, field));
            return;
        }
        self.fields.insert((obj, field), value);
    }

    fn write_edge(
        &mut self,
        relation: SymbolId,
        from: ObjId,
        to: ObjId,
        field: SymbolId,
        value: Value,
    ) {
        debug_assert!(
            self.linked(relation, from, to),
            "an attribute was written on an edge that does not exist"
        );
        if value.is_missing() {
            self.edge_fields.remove(&(relation, from, to, field));
            return;
        }
        self.edge_fields.insert((relation, from, to, field), value);
    }

    fn erase(&mut self, obj: ObjId) {
        if let Some(list) = self.members.get_mut(&obj.unit) {
            list.retain(|other| *other != obj);
        }
        self.fields.retain(|(other, _), _| *other != obj);
        // Whether an endpoint *may* be deleted is the relation's declared rule, applied by the activation
        // layer. What is not a policy decision is that a graph may not keep an edge pointing at nothing, so
        // every edge touching the instance goes with it, and so do the attributes that belonged to those
        // edges and to no other edge.
        let dropped = self.edges_lost_by(obj);
        for (relation, from, to) in dropped {
            Host::disconnect(self, relation, from, to);
        }
    }

    fn connect(&mut self, relation: SymbolId, from: ObjId, to: ObjId) {
        if self.linked(relation, from, to) {
            return;
        }
        self.links.entry(relation).or_default().push((from, to));
        self.present.insert((relation, from, to));
    }

    fn disconnect(&mut self, relation: SymbolId, from: ObjId, to: ObjId) {
        if let Some(edges) = self.links.get_mut(&relation) {
            edges.retain(|edge| *edge != (from, to));
        }
        self.present.remove(&(relation, from, to));
        self.edge_fields
            .retain(|(other, a, b, _), _| !(*other == relation && *a == from && *b == to));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::fingerprint as symbol;

    fn ids<const N: usize>(names: [&str; N]) -> [SymbolId; N] {
        names.map(symbol)
    }

    /// The shop's own identities, so that a test about two relations over one pair reads like the
    /// definition rather than like `a`, `b`, `c`.
    fn schema() -> [SymbolId; 7] {
        ids([
            "shop.unit.product",
            "shop.unit.customer",
            "shop.unit.product.prop.sku",
            "shop.rel.wishlist",
            "shop.attr.wishlist.rank",
            "shop.rel.bought",
            "shop.attr.bought.quantity",
        ])
    }

    #[test]
    fn identities_start_at_one_and_belong_to_their_unit() {
        let [product, customer] = [schema()[0], schema()[1]];
        let mut graph = Graph::new();
        let first = graph.create(product);
        let second = graph.create(product);
        let one = graph.create(customer);
        assert_eq!((first.seq, second.seq, one.seq), (1, 2, 1));
        assert_eq!(graph.next_sequence(product), 3);
        assert_eq!(graph.next_sequence(customer), 2);
        assert_eq!(graph.next_sequence(symbol("shop.unit.nobody")), 1);
        assert_eq!(graph.count(product), 2);
        assert_eq!(graph.count(symbol("shop.unit.nobody")), 0);
    }

    #[test]
    fn a_key_record_replays_as_the_state_that_was_already_there() {
        // Milestone 8's guarantee, stated as a fact about the graph: the log may carry the request alongside its
        // effects, and folding that record must move no cell, no edge and no digest. Everything that proves a
        // commit replays — [`Store::verify_staged`], a checkpoint comparison, the offline audit — rests on this
        // arm being a no-op rather than on nobody ever calling it with a key.
        let [product, _, sku, ..] = schema();
        let stock = symbol("shop.unit.product.prop.stock");
        let mut graph = Graph::new();
        let mug = graph.create(product);
        let before = graph.digest().expect("a state is digestible");
        let key = Record::executed(
            b"R-7",
            symbol("shop.op.record_purchase"),
            vec![(sku, Value::text("MUG-1"))],
            vec![(stock, Value::decimal(2500, 2))],
        );
        graph.fold_all(&[key]).expect("a key record folds");
        assert_eq!(
            graph.digest().expect("and the state is still digestible"),
            before,
            "the key named no cell, so the state digests exactly as it did before the key was read"
        );
        graph
            .fold_all(&[Record::set(
                Scope::Instance {
                    obj: mug,
                    field: stock,
                },
                Value::Int(3),
            )])
            .expect("and a mutation still folds after a key");
        assert_eq!(
            Host::field(&graph, Focus::Instance(mug), stock),
            Some(Value::Int(3)),
            "the records that do move the state are unaffected by the one that does not"
        );
    }

    #[test]
    fn the_live_path_and_replay_reach_one_state() {
        // The claim durability rests on: what the store did and what the log says it did must be one graph.
        let [product, customer, sku, wishlist, rank, bought, quantity] = schema();
        let price = symbol("shop.unit.product.prop.price");
        let mut live = Graph::new();
        let mut replay = Graph::new();
        let mut log = Vec::new();

        let mug = live.create(product);
        log.push(Record::create(mug));
        let person = live.create(customer);
        log.push(Record::create(person));
        live.write(mug, sku, Value::text("MUG-1"));
        log.push(Record::set(
            Scope::Instance {
                obj: mug,
                field: sku,
            },
            Value::text("MUG-1"),
        ));
        live.connect(wishlist, person, mug);
        log.push(Record::link(wishlist, person, mug));
        live.write_edge(wishlist, person, mug, rank, Value::Int(4));
        log.push(Record::set(
            Scope::Edge {
                relation: wishlist,
                from: person,
                to: mug,
                field: rank,
            },
            Value::Int(4),
        ));
        // A cell that was never written is cleared anyway: the plan may erase an optional field, and the log
        // has to say so without the replay inventing a value to remove.
        live.write(mug, price, Value::Missing);
        log.push(Record::unset(Scope::Instance {
            obj: mug,
            field: price,
        }));
        // And an erase that carried a link with it, journaled as the unlink first.
        live.connect(bought, person, mug);
        log.push(Record::link(bought, person, mug));
        live.write_edge(bought, person, mug, quantity, Value::Int(2));
        log.push(Record::set(
            Scope::Edge {
                relation: bought,
                from: person,
                to: mug,
                field: quantity,
            },
            Value::Int(2),
        ));
        for (relation, from, to) in live.edges_lost_by(mug) {
            log.push(Record::unlink(relation, from, to));
        }
        log.push(Record::erase(mug));
        Host::erase(&mut live, mug);

        replay.fold_all(&log).expect("the log replays");
        assert_eq!(
            live.digest(),
            replay.digest(),
            "a journal must recover the state it was written from"
        );
        assert_eq!(live.objects(), 1);
        assert_eq!(live.links(), 0);
        assert_eq!(live.cells(), 0);
        assert_eq!(live.edge_cells(), 0);
        assert_eq!(
            replay.next_sequence(product),
            2,
            "a spent sequence stays spent, even for an instance the log erased"
        );
    }

    #[test]
    fn replay_refuses_a_second_create_of_one_identity() {
        let [product, _, sku] = [schema()[0], schema()[1], schema()[2]];
        let mut graph = Graph::new();
        let mug = graph.create(product);
        let error = graph
            .fold(&Record::create(mug))
            .expect_err("the same identity cannot be minted twice");
        assert_eq!(error.kind, Kind::IdentityReused);
        assert_eq!(error.site, "replay");
        assert!(error.detail.contains(&mug.to_string()), "{error}");
        graph
            .fold(&Record::set(
                Scope::Instance {
                    obj: mug,
                    field: sku,
                },
                Value::Int(1),
            ))
            .expect("a cell on an instance the state does hold is placeable");
        assert_eq!(graph.cells(), 1);
    }

    #[test]
    fn replay_refuses_a_zero_sequence() {
        let [product] = [schema()[0]];
        let mut graph = Graph::new();
        let error = graph
            .fold(&Record::create(ObjId::new(product, 0)))
            .expect_err("sequence 0 was never handed out by anything");
        assert_eq!(error.kind, Kind::IdentityReused);
    }

    #[test]
    fn replay_refuses_an_erased_identity_coming_back() {
        // Finding A. The log minted a product, erased it, and then minted it again. The first two records make
        // the third a lie: the number was spent, and the instance it named went away with its cells, its edges
        // and every fact recorded against it. Before this check the fold accepted the revival, so a spliced or
        // duplicated frame resurrected a deleted row and the store opened serving an object its own history
        // said was gone.
        let [product, _, sku] = [schema()[0], schema()[1], schema()[2]];
        let mug = ObjId::new(product, 1);
        let mut graph = Graph::new();
        let error = graph
            .fold_all(&[
                Record::create(mug),
                Record::set(
                    Scope::Instance {
                        obj: mug,
                        field: sku,
                    },
                    Value::text("MUG-1"),
                ),
                Record::erase(mug),
                Record::create(mug),
            ])
            .expect_err("a spent sequence is not handed out again, replayed or not");
        assert_eq!(error.kind, Kind::IdentityReused);
        assert_eq!(error.site, "replay");
        assert!(error.detail.contains("already reached"), "{error}");
        assert_eq!(graph.count(product), 0, "the revival did not happen");
        assert_eq!(graph.cells(), 0, "and no erased cell came back with it");
        assert_eq!(
            graph.next_sequence(product),
            2,
            "the mark is what the refusal was measured against, so it stays where the erase left it"
        );
    }

    #[test]
    fn replay_accepts_a_new_identity_after_an_erase() {
        // The refusal above must not cost the store its ability to delete and then add. A row is erased, and
        // the next row is a different instance carrying the *next* sequence: that folds, and it folds into a
        // state that holds one product and not the two the log mentions.
        let [product, customer, sku] = [schema()[0], schema()[1], schema()[2]];
        let mut graph = Graph::new();
        let mug = ObjId::new(product, 1);
        let cup = ObjId::new(product, 2);
        let ann = ObjId::new(customer, 1);
        graph
            .fold_all(&[
                Record::create(mug),
                Record::create(ann),
                Record::set(
                    Scope::Instance {
                        obj: mug,
                        field: sku,
                    },
                    Value::text("MUG-1"),
                ),
                Record::erase(mug),
                Record::create(cup),
                Record::set(
                    Scope::Instance {
                        obj: cup,
                        field: sku,
                    },
                    Value::text("CUP-1"),
                ),
            ])
            .expect("a create past the mark is a new fact, whoever came before it");
        assert_eq!(graph.count(product), 1);
        assert_eq!(
            graph.members(product),
            vec![cup],
            "the surviving product is the new one, not the erased one"
        );
        assert_eq!(
            Host::field(&graph, Focus::Instance(cup), sku),
            Some(Value::text("CUP-1")),
            "and its own cells are there"
        );
        assert!(!graph.exists(mug), "the erased identity stayed erased");
        assert_eq!(graph.next_sequence(product), 3);
    }

    #[test]
    fn replay_permits_a_forward_jump_and_spends_what_it_skipped() {
        // A create may name a sequence further ahead than the mark — the log came from a store that had
        // allocated further, or an identity arrived from a writer this graph had not seen. Accepting it and
        // raising the mark is what stops the next local create colliding with it, so the jump has to spend
        // every number it passed over.
        let [product] = [schema()[0]];
        let mut graph = Graph::new();
        graph
            .fold(&Record::create(ObjId::new(product, 1)))
            .expect("the first instance");
        graph
            .fold(&Record::create(ObjId::new(product, 7)))
            .expect("and one that jumps ahead of it");
        assert_eq!(graph.count(product), 2);
        assert_eq!(
            graph.next_sequence(product),
            8,
            "sequences two through six are spent, although no record named them"
        );
        assert_eq!(
            graph.create(product).seq,
            8,
            "so the next local identity is past them"
        );
        let error = graph
            .fold(&Record::create(ObjId::new(product, 4)))
            .expect_err("and a create landing inside the jumped gap is a reused identity");
        assert_eq!(error.kind, Kind::IdentityReused);
    }

    #[test]
    fn the_mark_survives_an_erase_and_a_replay() {
        // Requirement 6, on the route the recovery paths actually take. A checkpoint image carries the mark
        // rather than deriving it from the members, and a replay onto that image must therefore refuse the
        // erased identity and accept the one after it. Both halves matter: derive the mark from the survivors
        // and the first create below would be refused while the second silently reissued a spent number.
        let [product] = [schema()[0]];
        let mut graph = Graph::new();
        let first = graph.create(product);
        let second = graph.create(product);
        let third = graph.create(product);
        graph.erase(third);
        let mut back =
            Graph::decode(&graph.encode().expect("a state encodes")).expect("and decodes");
        assert_eq!(back.count(product), 2);
        assert_eq!(
            back.members(product),
            vec![first, second],
            "the image kept the two survivors and dropped the one it should have"
        );
        assert_eq!(
            back.next_sequence(product),
            4,
            "the image remembered the instance it no longer holds"
        );
        let error = back
            .fold(&Record::create(third))
            .expect_err("so a replay against the image refuses what the log erased");
        assert_eq!(error.kind, Kind::IdentityReused);
        assert_eq!(
            third.seq, 3,
            "and the identity refused here is the erased one"
        );
        back.fold(&Record::create(ObjId::new(product, 4)))
            .expect("while the next identity is a fact the image supports");
        assert_eq!(back.count(product), 3);
        assert_eq!(back.next_sequence(product), 5);
    }

    #[test]
    fn replay_refuses_a_fact_about_something_it_never_made() {
        let [product, customer, sku, wishlist] =
            [schema()[0], schema()[1], schema()[2], schema()[3]];
        let mut graph = Graph::new();
        let person = graph.create(customer);
        let ghost = ObjId::new(product, 7);
        for record in [
            Record::erase(ghost),
            Record::link(wishlist, person, ghost),
            Record::unlink(wishlist, person, ghost),
            Record::set(
                Scope::Instance {
                    obj: ghost,
                    field: sku,
                },
                Value::text("x"),
            ),
            Record::unset(Scope::Instance {
                obj: ghost,
                field: sku,
            }),
        ] {
            let error = graph
                .fold(&record)
                .expect_err(&format!("{record} must be refused"));
            assert_eq!(
                error.kind,
                Kind::Dangling,
                "{record} refused for the wrong reason"
            );
        }
        assert_eq!(graph.objects(), 1, "a refused record leaves nothing behind");
        assert_eq!(graph.links(), 0);
    }

    #[test]
    fn replay_refuses_an_attribute_of_an_edge_that_is_not_there() {
        let [product, customer, _, wishlist, rank, ..] = schema();
        let mut graph = Graph::new();
        let person = graph.create(customer);
        let mug = graph.create(product);
        let attribute = Record::set(
            Scope::Edge {
                relation: wishlist,
                from: person,
                to: mug,
                field: rank,
            },
            Value::Int(2),
        );
        let error = graph
            .fold(&attribute)
            .expect_err("the wish has to exist before the wish can be ranked");
        assert_eq!(error.kind, Kind::Dangling);
        graph
            .fold(&Record::link(wishlist, person, mug))
            .expect("so link it, then rank it");
        graph
            .fold(&attribute)
            .expect("and the attribute lands on the edge that exists");
        assert_eq!(graph.edge_cells(), 1);
    }

    #[test]
    fn replay_refuses_absence_arriving_as_a_value() {
        let [product, _, sku] = [schema()[0], schema()[1], schema()[2]];
        let mut graph = Graph::new();
        let mug = graph.create(product);
        let error = graph
            .fold(&Record::set(
                Scope::Instance {
                    obj: mug,
                    field: sku,
                },
                Value::Missing,
            ))
            .expect_err("the format would not have carried one, so this is a bug and not damage");
        assert_eq!(error.kind, Kind::ValueUnencodable);
        assert_eq!(graph.cells(), 0);
    }

    #[test]
    fn an_erased_instance_leaves_no_edge_and_no_attribute() {
        let [product, customer, _, wishlist, rank, ..] = schema();
        let mut graph = Graph::new();
        let person = graph.create(customer);
        let mug = graph.create(product);
        graph.connect(wishlist, person, mug);
        graph.write_edge(wishlist, person, mug, rank, Value::Int(1));
        assert_eq!(graph.edges_lost_by(mug), vec![(wishlist, person, mug)]);
        Host::erase(&mut graph, mug);
        assert_eq!(graph.links(), 0);
        assert_eq!(graph.edge_cells(), 0);
        assert_eq!(graph.objects(), 1);
        assert_eq!(graph.edges_lost_by(mug), Vec::new());
        assert_eq!(
            graph.next_sequence(product),
            2,
            "erasing does not free an identity"
        );
        assert_eq!(
            graph.create(product).seq,
            2,
            "and the next product is a new instance, not the resurrected old one"
        );
    }

    #[test]
    fn a_replayed_create_spends_the_identity_it_carried() {
        // The recovered store must not hand out a sequence the log already used, or two facts share one
        // identity and every journal written before that point is a lie about which object is which.
        let [product] = [schema()[0]];
        let mut graph = Graph::new();
        graph
            .fold(&Record::create(ObjId::new(product, 9)))
            .expect("a create from the log");
        assert_eq!(graph.next_sequence(product), 10);
        assert_eq!(graph.create(product).seq, 10);
    }

    #[test]
    fn a_checkpoint_carries_the_identities_that_were_spent_and_not_only_the_ones_surviving() {
        // The two recovery paths have to agree about allocation. Replaying the log never lowers a mark, so an
        // image that derived its mark from living members would hand an erased instance's identity out again
        // after a restart from a snapshot — and the journal already says that identity was used.
        let [product] = [schema()[0]];
        let mut graph = Graph::new();
        let first = graph.create(product);
        let second = graph.create(product);
        assert_eq!((first.seq, second.seq), (1, 2));
        graph.erase(second);
        let mut back =
            Graph::decode(&graph.encode().expect("a state encodes")).expect("and decodes");
        assert_eq!(back.count(product), 1, "the erased instance stays erased");
        assert_eq!(
            back.next_sequence(product),
            3,
            "but its number stays spent, which is the whole reason the mark is stored"
        );
        assert_eq!(
            back.create(product).seq,
            3,
            "so a restart from the image mints the same identity a restart from the log would"
        );
    }

    #[test]
    fn two_relations_joining_one_pair_keep_their_attributes_apart() {
        let [product, customer, _, wishlist, rank, bought, quantity] = schema();
        let mut graph = Graph::new();
        let person = graph.create(customer);
        let mug = graph.create(product);
        graph.connect(wishlist, person, mug);
        graph.connect(bought, person, mug);
        graph.write_edge(wishlist, person, mug, rank, Value::Int(4));
        graph.write_edge(bought, person, mug, quantity, Value::Int(2));
        let wish = Focus::Edge {
            relation: wishlist,
            from: person,
            to: mug,
        };
        let purchase = Focus::Edge {
            relation: bought,
            from: person,
            to: mug,
        };
        assert_eq!(graph.field(wish, rank), Some(Value::Int(4)));
        assert_eq!(graph.field(purchase, quantity), Some(Value::Int(2)));
        assert_eq!(graph.field(wish, quantity), Some(Value::Missing));
        graph.disconnect(bought, person, mug);
        assert_eq!(
            graph.field(wish, rank),
            Some(Value::Int(4)),
            "unlinking one relation does not erase the other's fact"
        );
    }

    #[test]
    fn an_edge_attribute_is_unreachable_once_the_edge_is_gone() {
        let [product, customer, _, wishlist, rank, ..] = schema();
        let mut graph = Graph::new();
        let person = graph.create(customer);
        let mug = graph.create(product);
        graph.connect(wishlist, person, mug);
        graph.write_edge(wishlist, person, mug, rank, Value::Int(3));
        let edge = Focus::Edge {
            relation: wishlist,
            from: person,
            to: mug,
        };
        assert_eq!(graph.field(edge, rank), Some(Value::Int(3)));
        graph.disconnect(wishlist, person, mug);
        assert_eq!(
            graph.field(edge, rank),
            None,
            "the edge is gone, so the store cannot answer about its attribute"
        );
    }

    #[test]
    fn the_canonical_image_round_trips_and_refuses_damage() {
        let [product, customer, sku, wishlist, rank, ..] = schema();
        let mut graph = Graph::new();
        let mug = graph.create(product);
        let person = graph.create(customer);
        graph.write(mug, sku, Value::text("MUG-1"));
        graph.connect(wishlist, person, mug);
        graph.write_edge(wishlist, person, mug, rank, Value::Int(3));
        let bytes = graph.encode().expect("the graph is encodable");
        let back = Graph::decode(&bytes).expect("and decodable");
        assert_eq!(graph.digest(), back.digest());
        assert_eq!(back.members(product), vec![mug]);
        assert_eq!(back.edges(wishlist), vec![(person, mug)]);
        assert_eq!(
            back.next_sequence(product),
            2,
            "the counter is part of the state"
        );
        assert_eq!(
            back.field(
                Focus::Edge {
                    relation: wishlist,
                    from: person,
                    to: mug
                },
                rank
            ),
            Some(Value::Int(3))
        );

        assert!(
            Graph::decode(&[]).is_none(),
            "an empty image is not a state"
        );
        assert!(
            Graph::decode(&bytes[..bytes.len() - 1]).is_none(),
            "a short image is damage"
        );
        let mut worse = bytes.clone();
        worse.push(0);
        assert!(
            Graph::decode(&worse).is_none(),
            "trailing bytes are not quietly ignored"
        );
        let mut nonsense = bytes.clone();
        nonsense[0] ^= 0xff;
        assert!(
            Graph::decode(&nonsense).is_none(),
            "the magic leads for a reason"
        );
    }

    #[test]
    fn two_graphs_that_agree_about_facts_agree_about_bytes() {
        // The hash maps are filled in a different interleaving here, and the digests still match: what is
        // stored is the order of the *facts*, not the order of the hashing.
        let [product, customer, sku] = [schema()[0], schema()[1], schema()[2]];
        let mut first = Graph::new();
        let mut second = Graph::new();
        let a = first.create(product);
        let b = first.create(customer);
        // The other graph allocates in the opposite interleaving, which is the point: an identity belongs to
        // its unit and its own history, not to the order the caller happened to ask in.
        let c = second.create(customer);
        let p = second.create(product);
        assert_eq!((a, b), (p, c));
        first.write(a, sku, Value::text("A"));
        second.write(p, sku, Value::text("A"));
        assert_eq!(first.digest(), second.digest());
    }

    #[test]
    fn reads_answer_the_way_the_contract_promises() {
        let [product, _, sku, wishlist] = [schema()[0], schema()[1], schema()[2], schema()[3]];
        let mut graph = Graph::new();
        let mug = graph.create(product);
        let cup = graph.create(product);
        graph.write(mug, sku, Value::text("MUG-1"));
        graph.connect(wishlist, cup, mug);
        assert_eq!(graph.field(Focus::Whole, sku), None);
        assert_eq!(graph.field(Focus::Instance(cup), sku), Some(Value::Missing));
        assert_eq!(
            graph.field(Focus::Instance(ObjId::new(product, 99)), sku),
            None,
            "there is no such instance to answer about"
        );
        assert_eq!(graph.members(product), vec![mug, cup]);
        assert_eq!(graph.reach(Some(cup), wishlist), vec![mug]);
        assert_eq!(graph.reach(None, wishlist), vec![mug]);
        assert_eq!(graph.reach(Some(mug), wishlist), Vec::<ObjId>::new());
        assert_eq!(graph.edges(symbol("shop.rel.nobody")), Vec::new());
        assert_eq!(
            graph.field(Focus::Instance(mug), sku),
            Some(Value::text("MUG-1"))
        );
    }

    #[test]
    fn a_refused_group_stops_at_the_record_that_could_not_be_placed() {
        // What a stopped group looks like, pinned rather than hoped: the records before the bad one are
        // folded, the records after it are not, and the refusal says which promise broke. Recovery's next
        // move is to discard this graph, so partial application here is a report rather than a state.
        let [product, customer, _, wishlist] = [schema()[0], schema()[1], schema()[2], schema()[3]];
        let mut graph = Graph::new();
        let mug = graph.create(product);
        let person = graph.create(customer);
        let stranger = ObjId::new(product, 50);
        let error = graph
            .fold_all(&[
                Record::link(wishlist, person, mug),
                Record::erase(stranger),
                Record::link(wishlist, mug, person),
            ])
            .expect_err("the second record erases a stranger");
        assert_eq!(error.kind, Kind::Dangling);
        assert_eq!(graph.links(), 1, "the record before it was folded");
        assert!(graph.linked(wishlist, person, mug));
        assert!(
            !graph.linked(wishlist, mug, person),
            "and the one after it was not"
        );
        assert!(graph.exists(mug) && graph.exists(person) && !graph.exists(stranger));
    }
}
