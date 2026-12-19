//! Derived relationship memory: answers about the state, never facts in it.
//!
//! # What belongs here
//!
//! [`Graph`] stores the authoritative edges in the order they happened, which answers "what did this link"
//! directly and answers "what linked to this" only by a scan. The gap is where derived structures live, and
//! the region table already names it: [`Region::Reactive`] is *derived* and *rebuilt*. So this file holds
//! adjacency in both directions and a value-to-instance lookup, and holds no authority:
//!
//! | index | the question it answers | why the graph cannot |
//! |---|---|---|
//! | forward adjacency | which instances `from` links to over `relation` | it keeps edges in link order, so one lookup is a scan of that relation |
//! | reverse adjacency | which instances link to `to` over `relation` | the direction is not stored at all; the facts are stored once, on purpose |
//! | value lookup | which instances hold this value of this field | cells are keyed by instance, because that is how a read asks |
//!
//! Nothing is written to disk. That is the load-bearing decision in this file, and it is the reason
//! [`Indexes`] has no `open`: an index that is stored has to be trusted after a restart, and the first time
//! the derivation is wrong the store serves a graph that disagrees with its own log. Rebuilding costs a pass
//! over the cells and edges, which for a state this size is measured in microseconds, and it cannot be stale
//! by construction.
//!
//! # The boundary with milestone 6: a sibling, not a fourth section
//!
//! An earlier draft of this file predicted that cached derived values would "join this structure as another
//! section" once the Dependency Engine arrived. They did arrive, and they did not join: the answers now live in
//! [`Cache`](crate::dependency::Cache), which sits beside [`Indexes`] inside the same
//! [`Region::Reactive`]. Saying so here is better than leaving this file
//! promising a merge that [`Store`](crate::memory::Store) quietly does not do.
//!
//! The reason is one line of signatures. [`Indexes::build`] is a *pure function of the graph*: given the same
//! committed state it produces the same answer, in this process or any other, with nothing to inject. A derived
//! property value is a function of the graph **and of the definition's expressions** — which the memory engine
//! may not evaluate, because it holds records and not plans. Merging the two would therefore have to hand
//! `build` a caller-supplied evaluator, and the result would be a structure that is no longer a rebuild of the
//! state but a *report* about it from a layer above. That is precisely the property that makes an index safe to
//! distrust: an index can always be thrown away and computed again from bytes this subsystem already believes,
//! and an answer can only be recomputed by an engine that is not this one.
//!
//! So the cache inherits the *rules* rather than the structure, and each one is now enforced twice:
//! rebuilt on open (an empty [`Cache`](crate::dependency::Cache) — nothing to rebuild *from*), verified against
//! the authoritative regions ([`Store::verify`](crate::memory::Store::verify) proves both halves in one call),
//! and refused rather than repaired when the two disagree
//! ([`DEP_ANSWER_STALE`](crate::diagnostic::code::DEP_ANSWER_STALE) where an index would report
//! [`MEM_INDEX_DIVERGED`](crate::diagnostic::code::MEM_INDEX_DIVERGED)). "Nothing is written to disk" is the
//! claim all three share, and the cache adds a second reason to keep it: a stale index is rebuilt, while a
//! stale answer is read as the state by whoever asks next.
//!
//! # Milestone 8: a third structure, rebuilt from the log rather than from the graph
//!
//! [`Keys`] is the ledger of idempotency keys, and it is here rather than in
//! [`Store`](crate::memory::Store) for the same reason the adjacency tables are: it is derived, it is rebuilt,
//! and throwing it away costs a pass over bytes this subsystem already believes. What is new is *what it is
//! derived from*. The two tables above are functions of the committed graph; the keys themselves are authoritative
//! records in the log ([`Record::Executed`]), and a checkpoint holds no one of
//! them — a snapshot captures the state, not the traffic that made it. So the ledger is built by replaying the log
//! whole, at every version, whether or not a checkpoint was believed.
//!
//! The consequence is worth stating before the reader meets it in a report: a store whose log has been pruned
//! below the oldest key has *forgotten* that key, and a retry after that point will run again. That is a
//! retention policy question rather than a correctness question, and the retention policy belongs to the
//! lifecycle engine milestone 8 adds in `src/lifecycle/` — see the cross-reference at
//! [`STORE_FORMAT`](crate::memory::STORE_FORMAT)'s bump.

use std::collections::HashMap;

use crate::diagnostic::Loc;
use crate::identity::{ObjId, SymbolId};
use crate::memory::codec::{Writer, fingerprint};
use crate::memory::error::{Error, Kind};
use crate::memory::graph::Graph;
use crate::memory::record::{Binding, Record};
use crate::memory::region::Region;
use crate::memory::schema::Schema;
use crate::value::Value;

/// Leads an encoded index, so a buffer that is not one is refused rather than read as empty.
const MAGIC: u32 = 0x5541_4d49; // "UAMI"

/// The derived answers a store keeps in memory: adjacency both ways, and which instances hold a value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Indexes {
    /// `(relation, from)` → targets, in identity order.
    forward: HashMap<(SymbolId, ObjId), Vec<ObjId>>,
    /// `(relation, to)` → sources, in identity order. The direction the state does not store.
    reverse: HashMap<(SymbolId, ObjId), Vec<ObjId>>,
    /// `(field, value digest)` → instances holding it, in identity order.
    holders: HashMap<(SymbolId, u64), Vec<ObjId>>,
    /// The store version these answers were computed at.
    built_at: u64,
    /// The shape of the state at that version, kept so a staleness report can name what moved.
    objects: usize,
    links: usize,
    cells: usize,
}

impl Indexes {
    /// Compute every index from the authoritative regions.
    ///
    /// `version` is the store version the state was read at, which is what makes "is this index still
    /// current?" an answerable question instead of a hope.
    pub fn build(graph: &Graph, version: u64) -> Result<Self, Error> {
        let mut forward: HashMap<(SymbolId, ObjId), Vec<ObjId>> = HashMap::new();
        let mut reverse: HashMap<(SymbolId, ObjId), Vec<ObjId>> = HashMap::new();
        for (relation, edges) in graph.listed_relations() {
            for (from, to) in edges {
                forward.entry((relation, from)).or_default().push(to);
                reverse.entry((relation, to)).or_default().push(from);
            }
        }
        let mut holders: HashMap<(SymbolId, u64), Vec<ObjId>> = HashMap::new();
        // `listed_cells` arrives sorted by identity, so each bucket is built in order and needs no sort.
        for (obj, field, value) in graph.listed_cells() {
            let key = (field, key_of(value, "index")?);
            holders.entry(key).or_default().push(obj);
        }
        for list in forward.values_mut().chain(reverse.values_mut()) {
            list.sort_unstable();
            list.dedup();
        }
        for list in holders.values_mut() {
            list.sort_unstable();
            list.dedup();
        }
        Ok(Indexes {
            forward,
            reverse,
            holders,
            built_at: version,
            objects: graph.objects(),
            links: graph.links(),
            cells: graph.cells(),
        })
    }

    /// Which region this structure accelerates, for a report that has to say where a byte came from.
    pub fn region() -> Region {
        Region::Reactive
    }

    /// The store version these answers describe.
    pub fn version(&self) -> u64 {
        self.built_at
    }

    /// Whether these answers still describe the state at `version`.
    pub fn is_current(&self, version: u64) -> bool {
        self.built_at == version
    }

    /// The instances `from` links to over `relation`, in identity order.
    pub fn targets(&self, relation: SymbolId, from: ObjId) -> &[ObjId] {
        self.forward
            .get(&(relation, from))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// The instances that link to `to` over `relation`, in identity order.
    pub fn sources(&self, relation: SymbolId, to: ObjId) -> &[ObjId] {
        self.reverse
            .get(&(relation, to))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Everything reachable from `from` over `relation` by one or more edges, following the derived
    /// adjacency rather than scanning the state.
    ///
    /// A cycle is walked once: an instance already reached is not expanded again, so a definition that links
    /// a unit to itself terminates with an answer instead of a hang. The result is in identity order, which
    /// is also why a traversal through a hash map is still reproducible.
    pub fn reached_from(&self, from: ObjId, relation: SymbolId) -> Vec<ObjId> {
        let mut seen: Vec<ObjId> = Vec::new();
        let mut queue: Vec<ObjId> = vec![from];
        while let Some(at) = queue.pop() {
            for next in self.targets(relation, at) {
                if !seen.contains(next) {
                    seen.push(*next);
                    queue.push(*next);
                }
            }
        }
        seen.sort_unstable();
        seen.dedup();
        seen
    }

    /// The instances holding `value` for `field`.
    ///
    /// "Holding" means holding it as the store wrote it: the key is a digest over the encoded bytes, so a
    /// price recorded as `12.50` is not found by asking for `12.5` even though the two are equal as
    /// decimals. That is deliberate — an index whose key needed a normalisation pass per query could not
    /// promise the same answer in two processes, which is the only property a derived answer has to have.
    ///
    /// A lookup by absence is refused rather than answered with an empty list: every instance that does *not*
    /// hold the field would match, which is the whole state, and the caller asking "who has no price" almost
    /// certainly meant something the definition can answer better than an index can.
    pub fn holders(&self, field: SymbolId, value: &Value) -> Result<&[ObjId], Error> {
        let key = key_of(value, "index")?;
        Ok(self
            .holders
            .get(&(field, key))
            .map(Vec::as_slice)
            .unwrap_or(&[]))
    }

    /// How many derived entries are held, which is the number a report shows next to the state's own counts.
    pub fn entries(&self) -> usize {
        self.forward
            .values()
            .chain(self.reverse.values())
            .chain(self.holders.values())
            .map(Vec::len)
            .sum()
    }

    /// How many keys each section holds. Public so `uar memory` can show the shape without a second rebuild.
    pub fn sections(&self) -> (usize, usize, usize) {
        (self.forward.len(), self.reverse.len(), self.holders.len())
    }

    /// The index as bytes, in key order.
    ///
    /// Only used to give a digest something to mean — nothing writes an index — but it is written as a format
    /// anyway, because the alternative is a digest over hash-map iteration order, which would differ between
    /// two runs of the same program and make [`Indexes::verify`] useless.
    ///
    /// It is fallible for the same reason [`Graph::encode`] is: a count that cannot be carried is a state that
    /// cannot be described, and quietly truncating it would produce a digest that two processes disagree about.
    ///
    /// [`Graph::encode`]: crate::memory::Graph::encode
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut out = Writer::new();
        out.u32(MAGIC);
        out.u64(self.built_at);
        out.len_prefix(self.objects, "index")?;
        out.len_prefix(self.links, "index")?;
        out.len_prefix(self.cells, "index")?;
        for (name, sections) in [(1u8, ordered(&self.forward)), (2u8, ordered(&self.reverse))] {
            out.u8(name);
            out.len_prefix(sections.len(), "index")?;
            for ((relation, anchor), list) in sections {
                out.symbol(relation);
                out.object(anchor);
                out.len_prefix(list.len(), "index")?;
                for obj in list {
                    out.object(obj);
                }
            }
        }
        let mut holder_keys: Vec<_> = self.holders.keys().copied().collect();
        holder_keys.sort_unstable();
        out.u8(3);
        out.len_prefix(holder_keys.len(), "index")?;
        for (field, key) in holder_keys {
            out.symbol(field);
            out.u64(key);
            let list = self
                .holders
                .get(&(field, key))
                .expect("the key came from the map");
            out.len_prefix(list.len(), "index")?;
            for obj in list.iter().copied() {
                out.object(obj);
            }
        }
        Ok(out.take())
    }

    /// A digest of the derived answers, stable across processes and rebuilds.
    pub fn digest(&self) -> Result<u64, Error> {
        Ok(fingerprint(&self.encode()?))
    }

    /// Recompute from the authoritative regions and refuse if the answer differs.
    ///
    /// This is what an integrity check calls. A disagreement is reported rather than repaired in place,
    /// because the caller deciding to rebuild silently would make a derivation bug invisible — and the only
    /// reason a derived index deserves trust is that somebody checked.
    pub fn verify(&self, graph: &Graph) -> Result<(), Error> {
        let fresh = Indexes::build(graph, self.built_at)?;
        if fresh.digest()? == self.digest()? {
            return Ok(());
        }
        Err(Error::new(
            Kind::IndexDiverged,
            Loc::field(["reactive", "index"]),
            "index",
            format!(
                "the derived index says {} objects, {} links and {} cells while the state says {}, {} and {}",
                self.objects, self.links, self.cells, fresh.objects, fresh.links, fresh.cells
            ),
        ))
    }

    /// Name the first two live instances that hold one value of a property the definition declared unique.
    ///
    /// This is the duplicate primitive the uniqueness rule is enforced with, and it makes no change to
    /// anything: it reads a graph and answers. That it takes a [`Graph`] rather than consulting [`holders`]
    /// of its own is the point — the caller passes whichever graph it is deciding about, so the committed
    /// state, the working state and a hypothetical future state are the same question asked three times.
    ///
    /// The three semantics of the declaration fall out of how the state is stored rather than needing a rule
    /// each:
    ///
    /// | the case | why no clash is reported |
    /// |---|---|
    /// | an optional property that is absent | absence is the *absence of a cell*, so there is no value here to compare |
    /// | an instance that was erased | erasing removes its cells, so the value stops being held by anybody |
    /// | two units declaring the same property name | the key is the field identity, which each declaration mints separately |
    ///
    /// Values are compared by the same digest [`build`] keys [`holders`] by, so "the same value" means here
    /// exactly what it means to an index lookup — including that a decimal recorded as `12.50` does
    /// not collide with `12.5`. The scan runs in the identity order `listed_cells` arrives in, so the pair
    /// reported is the same pair in every process.
    ///
    /// [`holders`]: Indexes::holders
    /// [`build`]: Indexes::build
    pub fn clash(graph: &Graph, schema: &Schema) -> Result<Option<Clash>, Error> {
        // One entry per contested value, holding whoever took it first. `listed_cells` arrives sorted, so the
        // first insertion is the lower identity and the second is the higher.
        let mut taken: HashMap<(SymbolId, u64), ObjId> = HashMap::new();
        for (obj, field, value) in graph.listed_cells() {
            let Some(declared) = schema.field(field) else {
                continue;
            };
            if !declared.unique {
                continue;
            }
            let key = key_of(value, "index")?;
            if let Some(first) = taken.insert((field, key), obj) {
                return Ok(Some(Clash {
                    field,
                    path: declared.path.clone(),
                    value: value.clone(),
                    holders: (first, obj),
                }));
            }
        }
        Ok(None)
    }
}

/// One property the definition declared unique, held by two live instances.
///
/// The pair rather than the count: a caller refusing a write has to say *which* instances already disagree, and
/// the first two is everything a person needs in order to go and change one of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clash {
    /// The field identity both instances hold the contested value under.
    pub field: SymbolId,
    /// The declaration path, carried so a report can name the property without the definition in hand — the
    /// same reason [`Declared::path`](crate::memory::Declared::path) exists.
    pub path: Box<str>,
    /// The value two instances hold.
    pub value: Value,
    /// The two live instances, in identity order.
    pub holders: (ObjId, ObjId),
}

/// The one answer the log proves for one idempotency key.
///
/// `arguments` travel with `outputs` because the key is only half the request: the guarantee milestone 8 makes is
/// that *this call* cannot happen twice, and a comparison that could see only the key would answer a retry that
/// asked for something else. Carrying both halves makes that comparison a reading of the file rather than of a
/// process that may have died.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Answer {
    /// The operation the key was claimed against.
    pub operation: SymbolId,
    /// What it was asked, in declaration order.
    pub arguments: Vec<Binding>,
    /// What it answered, in declaration order. Empty exactly when the operation declared no outputs.
    pub outputs: Vec<Binding>,
}

/// The derived ledger of idempotency keys: which requests the log proves were answered, and with what.
///
/// Nothing here is written. The keys are the records; this is a lookup over them, rebuilt on open exactly as
/// [`Indexes`] is rebuilt — with the one difference stated in this file's module doc, that its source is the log
/// rather than the graph, because a key is a fact that no checkpoint captures.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keys {
    /// The key as the caller spelled it, unchanged: two spellings are two requests until a definition says
    /// otherwise.
    entries: HashMap<Box<[u8]>, Answer>,
    /// Key records the ledger was built from, which is the larger number whenever a log holds a key twice.
    records: usize,
    /// The version the log had reached when this was built. Held for a report that has to say which state the
    /// ledger describes, for the same reason the index records the version it was computed at.
    built_at: u64,
}

impl Keys {
    /// Rebuild the ledger from every record the log proved, in the log's own order.
    pub fn build<'a>(records: impl Iterator<Item = &'a Record>, built_at: u64) -> Self {
        let mut keys = Keys::default();
        for record in records {
            keys.note(record, built_at);
        }
        keys
    }

    /// Fold one record in, ignoring every record that is not about a key.
    ///
    /// Called for each record of a commit as it becomes durable, so the live ledger and a rebuilt one are built
    /// by the same code rather than by two rules that have to be kept equal.
    pub fn note(&mut self, record: &Record, built_at: u64) {
        self.built_at = built_at;
        let Some(met) = record.as_executed() else {
            return;
        };
        self.records += 1;
        // The first answer is kept. A log holding one key twice means a writer that did not consult the ledger —
        // through [`Store::commit`](crate::memory::Store::commit), which is the uncoordinated form — and the
        // answer the state was built from is the one that was earned, not the later copy.
        self.entries
            .entry(met.key.into())
            .or_insert_with(|| Answer {
                operation: met.operation,
                arguments: met.arguments.to_vec(),
                outputs: met.outputs.to_vec(),
            });
    }

    /// What the log proves this key was answered with.
    ///
    /// A lookup rather than an opinion: the answer is what the log said, so two processes that have read the same
    /// file agree about it without agreeing about anything else.
    pub fn answer(&self, key: &[u8]) -> Option<&Answer> {
        self.entries.get(key)
    }

    /// Distinct keys the log proves.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Key records the ledger read, which differs from [`len()`](Self::len) only for a log that wrote one key
    /// twice.
    pub fn records(&self) -> usize {
        self.records
    }

    pub fn built_at(&self) -> u64 {
        self.built_at
    }
}

/// A value's lookup key: a digest over exactly the bytes the store would have written for it.
///
/// Taking the encoded bytes rather than the value's own `Hash` is what makes a lookup reproducible across
/// processes, and it is why asking for an absent value refuses here as it does in the format.
fn key_of(value: &Value, site: &'static str) -> Result<u64, Error> {
    let mut out = Writer::new();
    out.value(value, 0, site)?;
    Ok(fingerprint(out.bytes()))
}

/// A map's entries in key order, so an encoding never depends on where a hash landed.
fn ordered(map: &HashMap<(SymbolId, ObjId), Vec<ObjId>>) -> Vec<((SymbolId, ObjId), Vec<ObjId>)> {
    let mut out: Vec<_> = map.iter().map(|(key, list)| (*key, list.clone())).collect();
    out.sort_unstable_by_key(|(key, _)| *key);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution::Host;
    use crate::identity::fingerprint as symbol;
    use crate::memory::Durability;
    use crate::memory::record::Scope;
    use std::collections::HashSet;

    fn product() -> SymbolId {
        symbol("shop.unit.product")
    }

    fn customer() -> SymbolId {
        symbol("shop.unit.customer")
    }

    fn sku() -> SymbolId {
        symbol("shop.unit.product.prop.sku")
    }

    fn price() -> SymbolId {
        symbol("shop.unit.product.prop.price")
    }

    fn wishlist() -> SymbolId {
        symbol("shop.rel.wishlist")
    }

    fn bought() -> SymbolId {
        symbol("shop.rel.bought")
    }

    /// A shop with two customers, three products, and one product everybody wants.
    fn shop() -> Graph {
        let mut graph = Graph::new();
        let mug = graph.create(product());
        let cup = graph.create(product());
        let pan = graph.create(product());
        let ann = graph.create(customer());
        let bo = graph.create(customer());
        graph.write(mug, sku(), Value::text("MUG-1"));
        graph.write(cup, sku(), Value::text("CUP-1"));
        graph.write(pan, sku(), Value::text("MUG-1"));
        graph.write(mug, price(), Value::decimal(1250, 2));
        graph.connect(wishlist(), ann, mug);
        graph.connect(wishlist(), bo, mug);
        graph.connect(wishlist(), ann, cup);
        graph.connect(bought(), ann, pan);
        graph
    }

    #[test]
    fn a_rebuilt_index_answers_the_way_the_authoritative_state_does() {
        // The claim that makes a derived structure legal: same questions, same answers. Anything else is a bug
        // in the derivation, and this is the test that says so.
        let graph = shop();
        let index = Indexes::build(&graph, 1).expect("the index builds");
        let mug = ObjId::new(product(), 1);
        let cup = ObjId::new(product(), 2);
        let ann = ObjId::new(customer(), 1);
        let bo = ObjId::new(customer(), 2);
        assert_eq!(index.targets(wishlist(), ann), vec![mug, cup]);
        assert_eq!(
            index.targets(wishlist(), ann),
            graph.reach(Some(ann), wishlist()),
            "a derived answer must agree with the state's own one-hop answer"
        );
        assert_eq!(index.targets(wishlist(), bo), vec![mug]);
        assert_eq!(index.targets(bought(), ann), vec![ObjId::new(product(), 3)]);
        assert!(
            index.targets(wishlist(), cup).is_empty(),
            "a product that wishes for nothing has an empty answer, not a missing one"
        );
        assert!(
            !index.is_current(2),
            "the index knows which version it describes"
        );
    }

    #[test]
    fn reverse_answers_are_the_ones_the_state_does_not_keep() {
        let graph = shop();
        let index = Indexes::build(&graph, 4).expect("the index builds");
        let mug = ObjId::new(product(), 1);
        let ann = ObjId::new(customer(), 1);
        let bo = ObjId::new(customer(), 2);
        assert_eq!(index.sources(wishlist(), mug), vec![ann, bo]);
        assert_eq!(
            index.sources(wishlist(), ObjId::new(product(), 2)),
            vec![ann],
            "identity order, so two processes list the same admirers"
        );
        assert!(index.sources(bought(), mug).is_empty());
        assert_eq!(index.version(), 4);
    }

    #[test]
    fn a_cycle_is_walked_once_and_still_answered() {
        // A definition may relate a unit to itself, and a traversal that trusts its data structure would loop
        // forever. The index is where that is decided.
        let mut graph = Graph::new();
        let first = graph.create(product());
        let second = graph.create(product());
        graph.connect(wishlist(), first, second);
        graph.connect(wishlist(), second, first);
        graph.connect(wishlist(), second, second);
        let index = Indexes::build(&graph, 1).expect("the index builds");
        let reached = index.reached_from(first, wishlist());
        assert_eq!(
            reached,
            vec![first, second],
            "both are reachable from `first`, including by going round"
        );
        assert_eq!(
            reached.len(),
            HashSet::<ObjId>::from_iter(reached.iter().copied()).len()
        );
        assert!(
            index
                .reached_from(ObjId::new(product(), 99), wishlist())
                .is_empty()
        );
    }

    #[test]
    fn a_lookup_by_value_finds_every_instance_holding_it() {
        let graph = shop();
        let index = Indexes::build(&graph, 1).expect("the index builds");
        assert_eq!(
            index
                .holders(sku(), &Value::text("MUG-1"))
                .expect("a lookup key"),
            vec![ObjId::new(product(), 1), ObjId::new(product(), 3)],
            "two products share a sku, and identity order does not depend on which was created first"
        );
        assert_eq!(
            index
                .holders(sku(), &Value::text("CUP-1"))
                .expect("a lookup key"),
            vec![ObjId::new(product(), 2)]
        );
        assert!(
            index
                .holders(sku(), &Value::text("GONE-1"))
                .expect("a lookup key")
                .is_empty(),
            "no instance holds it, which is an answer and not a failure"
        );
        assert_eq!(
            index
                .holders(price(), &Value::decimal(1250, 2))
                .expect("a lookup key"),
            vec![ObjId::new(product(), 1)],
            "scale is part of the value: 12.50 is not 12.5"
        );
        assert_ne!(
            index
                .holders(price(), &Value::decimal(125, 1))
                .expect("a lookup key")
                .len(),
            index
                .holders(price(), &Value::decimal(1250, 2))
                .expect("a lookup key")
                .len(),
            "a differently scaled decimal is a different key"
        );
    }

    #[test]
    fn absence_is_not_a_key_anyone_may_ask_for() {
        let graph = shop();
        let index = Indexes::build(&graph, 1).expect("the index builds");
        let error = index
            .holders(sku(), &Value::Missing)
            .expect_err("who has no sku is everybody, which is not what an index is for");
        assert_eq!(error.kind, Kind::ValueUnencodable);
    }

    #[test]
    fn a_stale_index_is_caught_before_it_can_be_believed() {
        let mut graph = shop();
        let index = Indexes::build(&graph, 9).expect("the index builds");
        index
            .verify(&graph)
            .expect("a fresh index agrees with its state");
        graph.connect(
            bought(),
            ObjId::new(customer(), 2),
            ObjId::new(product(), 1),
        );
        let error = index
            .verify(&graph)
            .expect_err("an index that has not been rebuilt must not pass");
        assert_eq!(error.kind, Kind::IndexDiverged);
        assert!(error.detail.contains("links"), "{}", error.detail);
        let rebuilt = Indexes::build(&graph, 9).expect("rebuilding fixes it");
        rebuilt.verify(&graph).expect("and the rebuild agrees");
    }

    #[test]
    fn an_index_is_canonical_even_though_the_state_keeps_the_order_facts_arrived() {
        // The authoritative graph records what happened in what order — members in creation order, edges in link
        // order — and its digest covers that order, because replaying the log in a different order is a different
        // history. A derived answer may not inherit that: it is keyed by identity, so the same links arriving in
        // another interleaving are the same answer and must digest alike. If they did not, a rebuild after a
        // restart would report divergence that never happened.
        let one = shop();
        let mut two = Graph::new();
        let mug = two.create(product());
        let cup = two.create(product());
        let pan = two.create(product());
        let ann = two.create(customer());
        let bo = two.create(customer());
        two.connect(bought(), ann, pan);
        two.connect(wishlist(), ann, cup);
        two.connect(wishlist(), bo, mug);
        two.connect(wishlist(), ann, mug);
        two.write(mug, price(), Value::decimal(1250, 2));
        two.write(pan, sku(), Value::text("MUG-1"));
        two.write(cup, sku(), Value::text("CUP-1"));
        two.write(mug, sku(), Value::text("MUG-1"));
        assert_ne!(
            one.digest().expect("the first state is digestible"),
            two.digest().expect("the second state is digestible"),
            "the states differ only in the order their links were made, which is the whole point of the case"
        );
        let first = Indexes::build(&one, 3).expect("the first index");
        let second = Indexes::build(&two, 3).expect("the second index");
        assert_eq!(
            first.digest().expect("the first digest"),
            second.digest().expect("the second digest")
        );
        assert_eq!(first, second);
        assert_eq!(first.entries(), second.entries());
    }

    #[test]
    fn an_index_rebuilt_from_a_decoded_image_is_the_same_index() {
        // The recovery path in one assertion: bytes out, bytes in, same derived answers — which is what lets
        // `Store` throw the index away on close instead of persisting it.
        let graph = shop();
        let before = Indexes::build(&graph, 5).expect("built from the live state");
        let back = Graph::decode(&graph.encode().expect("encoded")).expect("a state decodes");
        let after = Indexes::build(&back, 5).expect("built from the image");
        assert_eq!(
            before.digest().expect("the live digest"),
            after.digest().expect("the image digest")
        );
        assert_eq!(before.sections(), after.sections());
        assert_eq!(
            before.encode().expect("the live encoding"),
            after.encode().expect("the image encoding")
        );
    }

    #[test]
    fn an_index_is_derived_and_says_so_to_a_report() {
        let graph = shop();
        let index = Indexes::build(&graph, 2).expect("the index builds");
        assert_eq!(Indexes::region(), Region::Reactive);
        assert_eq!(Indexes::region().durability(), Durability::Rebuilt);
        assert!(
            !Region::journaled().contains(&Indexes::region()),
            "nothing in this file is written to the log"
        );
        assert_eq!(index.version(), 2);
        assert!(index.entries() > 0, "the shop has facts to accelerate");
        assert!(index.sections().0 > 0 && index.sections().1 > 0 && index.sections().2 > 0);
    }

    #[test]
    fn the_ledger_reads_keys_out_of_the_log_and_ignores_every_other_record() {
        let operation = symbol("shop.op.record_purchase");
        let total = symbol("shop.op.record_purchase.out.total");
        let quantity = symbol("shop.op.record_purchase.in.quantity");
        let records = [
            Record::create(ObjId::new(product(), 1)),
            Record::executed(
                b"R-7",
                operation,
                vec![(quantity, Value::Int(2))],
                vec![(total, Value::decimal(2500, 2))],
            ),
            Record::set(
                Scope::Instance {
                    obj: ObjId::new(product(), 1),
                    field: sku(),
                },
                Value::text("MUG-1"),
            ),
            Record::executed(b"R-8", operation, Vec::new(), Vec::new()),
        ];
        let keys = Keys::build(records.iter(), 4);
        assert_eq!(keys.len(), 2);
        assert_eq!(keys.records(), 2);
        assert_eq!(keys.built_at(), 4);
        let answer = keys.answer(b"R-7").expect("the log proved this request");
        assert_eq!(answer.operation, operation);
        assert_eq!(answer.arguments, vec![(quantity, Value::Int(2))]);
        assert_eq!(answer.outputs, vec![(total, Value::decimal(2500, 2))]);
        // A key the log never wrote has no answer, which is what makes "run it" the right response to a first
        // call rather than a guess that there was one.
        assert!(keys.answer(b"R-9").is_none());
        assert!(
            keys.answer(b"R-7 ").is_none(),
            "the bytes are compared whole"
        );
        // A second call with no outputs at all is still a call that was answered.
        assert_eq!(
            keys.answer(b"R-8").expect("the second key").outputs,
            Vec::new()
        );
        assert!(Keys::default().is_empty());
        assert_eq!(
            Keys::build(records.iter(), 4),
            keys,
            "the ledger is a function of the log, so rebuilding it answers the same questions"
        );
    }

    #[test]
    fn a_key_written_twice_keeps_the_answer_the_state_was_built_from() {
        // Reachable only through `Store::commit`, which is the uncoordinated form and does not consult the
        // ledger. The rule has to be one or the other, and choosing the first answer is choosing the fact that
        // was there when the later writes were reasoned from it.
        let (first, second) = (
            Record::executed(
                b"R-7",
                symbol("a.op"),
                Vec::new(),
                vec![(symbol("o"), Value::Int(1))],
            ),
            Record::executed(
                b"R-7",
                symbol("a.op"),
                Vec::new(),
                vec![(symbol("o"), Value::Int(2))],
            ),
        );
        let keys = Keys::build([&first, &second].into_iter(), 9);
        assert_eq!(keys.len(), 1, "one key, however often it was written");
        assert_eq!(keys.records(), 2);
        assert_eq!(
            keys.answer(b"R-7").expect("the key").outputs,
            vec![(symbol("o"), Value::Int(1))]
        );
    }

    #[test]
    fn an_empty_key_is_a_key_and_a_blank_request_is_a_request() {
        let record = Record::executed(b"", symbol("a.op"), Vec::new(), Vec::new());
        let keys = Keys::build([record].iter(), 1);
        assert_eq!(keys.len(), 1);
        assert_eq!(
            keys.answer(b"")
                .expect("the blank key is believed")
                .operation,
            symbol("a.op")
        );
    }
}
