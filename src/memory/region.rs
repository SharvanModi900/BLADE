//! The logical regions of application memory, and what each one is allowed to cost.
//!
//! # Why name regions at all when there is one graph
//!
//! The architecture lists eight regions, and the tempting objection is that they are a naming exercise:
//! everything the store holds is instances, cells and edges, so why pretend there are eight places?
//!
//! Because the eight differ on the one question a storage layer cannot answer twice the same way — *is
//! this the truth, or an opinion about the truth?* — and a runtime that cannot tell is a runtime that
//! restores an opinion and serves it as a fact. A derived cache, an index, a compiled program and a UI
//! tree are all *answers about* state. Persist them, and after a restart they are also *inputs to* state,
//! which is how a stale "available" figure outlives the stock change that should have invalidated it.
//!
//! So the distinction is modeled once, here, as data rather than as a comment: [`Authority`] says whether a
//! region is a fact or an opinion, [`Durability`] says how it comes back after a restart, and
//! [`Region::journaled`] is the only list the writer is permitted to consult. A region whose durability is
//! anything other than `Journaled` cannot be written to the log, and a test says so.
//!
//! # The mapping to the design
//!
//! | region | authority | durability | why |
//! |---|---|---|---|
//! | Definition | authoritative | `Reloaded` | the IR is the source of truth for *meaning*, and it is re-read from the author's file. Journaling it would create a second copy of a definition that can disagree with the first. |
//! | Execution | derived | `Reloaded` | plans, entries and register programs are a function of the artifact. Rebuilding them is instant and cannot be wrong twice. |
//! | Object | authoritative | `Journaled` | instances and their field values: what the application says exists. |
//! | Relationship | authoritative | `Journaled` | edges and their attributes: what the application says is connected. |
//! | Transaction | authoritative | `Journaled` | the log itself, its commit sequence and the write set awaiting it. This is the only region that is authoritative *about* the others. |
//! | Reactive | derived | `Rebuilt` | both of the store's derived structures: the [`Indexes`](crate::memory::Indexes) built from the graph, and since milestone 6 the [`Cache`](crate::dependency::Cache) of derived answers the store holds but cannot compute. Neither is written, and a reopen starts both from nothing. |
//! | Experience | derived | `Rebuilt` | a UI tree is a rendering of state plus declarations. Nothing in it is a fact; the experience engine may throw it away at any moment. |
//! | Temporary | derived | `Transient` | one activation's working cells and register file. It dies with the call, which is what makes a rolled-back call leave nothing behind. |
//!
//! `Definition` being authoritative but not journaled is the subtle line. It is a fact — the runtime must
//! agree with itself about what was declared — but it is *not state*: it does not change as the application
//! runs, so a journal would be a cache of the author's file wearing a journal's clothes. The store therefore
//! records the definition's *identity* ([`Store::matches`](crate::memory::Store::matches) refuses a journal
//! written by a different application or version) without storing a copy of it.
//!
//! # The Reactive region has two occupants and one rule
//!
//! [`Indexes`](crate::memory::Indexes) and [`Cache`](crate::dependency::Cache) are separate structures held
//! side by side in [`Store`](crate::memory::Store), not sections of one another — see
//! [`index`](crate::memory::index) for the signature-level reason. What they share is this row's durability,
//! and the row is the reason the dependency engine could not have made an answer durable even though it had the
//! file format to do it in: [`Region::journaled`] admits three regions and no fourth, so a
//! [`Record`](crate::memory::Record) naming a cached value is unexpressible here rather than merely unwise.
//!
//! The claim is tested rather than asserted: the region table's `Rebuilt` is what
//! [`Store::open`](crate::memory::Store::open) honours by starting the cache empty, and the journal's byte
//! length is unchanged by everything the cache is told. The stronger half is *why* it stays
//! unwritten. An index that disagreed with the log can be rebuilt from it and the repair is invisible;
//! a derived answer that disagreed would be read back as the state by the next caller who trusted it — the
//! exact failure the design's reactive-cache rule exists to prevent, and the reason [`verify`](crate::memory::Store::verify)
//! reports a disagreement instead of healing one.

use std::fmt;

/// Whether a region holds a fact, or an answer about a fact.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Authority {
    /// The application's own state: restoring it is the whole point.
    Authoritative,
    /// Computable from authoritative regions. Losing it costs time; trusting it after a restart costs
    /// correctness.
    Derived,
}

/// How a region comes back after the process ends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Durability {
    /// Written to, and read from, the journal. The only durability a record may claim.
    Journaled,
    /// Produced again by loading the definition or compiling it.
    Reloaded,
    /// Produced again by computing it from authoritative regions.
    Rebuilt,
    /// Lives inside one activation and is gone when that activation ends.
    Transient,
}

/// One of the eight logical regions of application memory.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Region {
    Definition,
    Execution,
    Object,
    Relationship,
    Transaction,
    Reactive,
    Experience,
    Temporary,
}

impl Region {
    /// Every region, in the order the design lists them.
    pub const ALL: [Region; 8] = [
        Region::Definition,
        Region::Execution,
        Region::Object,
        Region::Relationship,
        Region::Transaction,
        Region::Reactive,
        Region::Experience,
        Region::Temporary,
    ];

    pub fn authority(self) -> Authority {
        match self {
            Region::Definition | Region::Object | Region::Relationship | Region::Transaction => {
                Authority::Authoritative
            }
            Region::Execution | Region::Reactive | Region::Experience | Region::Temporary => {
                Authority::Derived
            }
        }
    }

    pub fn durability(self) -> Durability {
        match self {
            Region::Object | Region::Relationship | Region::Transaction => Durability::Journaled,
            Region::Definition | Region::Execution => Durability::Reloaded,
            Region::Reactive | Region::Experience => Durability::Rebuilt,
            Region::Temporary => Durability::Transient,
        }
    }

    pub fn is_authoritative(self) -> bool {
        self.authority() == Authority::Authoritative
    }

    /// The subsystem that owns this region, as it is named in the module map. Used in reports, so that a
    /// person reading "which region held that byte" is sent to a directory that exists.
    pub fn owner(self) -> &'static str {
        match self {
            Region::Definition => "Application Definition Engine",
            Region::Execution => "Execution Engine",
            Region::Object => "Memory Engine",
            Region::Relationship => "Memory Engine",
            Region::Transaction => "Memory Engine",
            Region::Reactive => "Dependency Engine",
            Region::Experience => "Experience Engine",
            Region::Temporary => "Execution Engine",
        }
    }

    /// The regions the journal may carry. Nothing else is expressible as a [`Record`](crate::memory::Record).
    pub fn journaled() -> [Region; 3] {
        [Region::Object, Region::Relationship, Region::Transaction]
    }

    /// A short name for a report column.
    pub fn as_str(self) -> &'static str {
        match self {
            Region::Definition => "definition",
            Region::Execution => "execution",
            Region::Object => "object",
            Region::Relationship => "relationship",
            Region::Transaction => "transaction",
            Region::Reactive => "reactive",
            Region::Experience => "experience",
            Region::Temporary => "temporary",
        }
    }
}

impl fmt::Display for Region {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_eight_regions_are_the_eight_the_design_names() {
        // The list is the contract. Adding a ninth, or re-ordering, is a design change and this says so.
        let names: Vec<&str> = Region::ALL.iter().map(|r| r.as_str()).collect();
        assert_eq!(
            names,
            [
                "definition",
                "execution",
                "object",
                "relationship",
                "transaction",
                "reactive",
                "experience",
                "temporary"
            ]
        );
    }

    #[test]
    fn only_facts_are_journaled() {
        // The single rule this subsystem is built to keep: a derived region must never reach the log, or a
        // restart turns an opinion about state back into an input to it.
        for region in Region::ALL {
            let journaled = region.durability() == Durability::Journaled;
            assert_eq!(
                journaled,
                Region::journaled().contains(&region),
                "{region} disagrees with itself about whether it is written down"
            );
            assert_eq!(
                Region::journaled().len(),
                3,
                "object, relationship and the log itself"
            );
            if journaled {
                assert!(
                    region.is_authoritative(),
                    "{region} is journaled but is not a fact"
                );
            }
        }
    }

    #[test]
    fn a_derived_region_is_never_authoritative_and_never_transient_by_accident() {
        // Derived does not mean disposable-in-memory: the index is derived and *rebuilt*, which is a
        // different promise from a register cell that dies with its activation.
        for region in Region::ALL {
            match region.authority() {
                Authority::Derived => assert_ne!(region.durability(), Durability::Journaled),
                Authority::Authoritative => assert!(
                    matches!(
                        region.durability(),
                        Durability::Journaled | Durability::Reloaded
                    ),
                    "{region} is a fact with an unrestoreable durability"
                ),
            }
        }
        assert_eq!(Region::Temporary.durability(), Durability::Transient);
        assert_eq!(Region::Reactive.durability(), Durability::Rebuilt);
    }

    #[test]
    fn the_definition_is_authoritative_without_being_state() {
        // Journaling the definition would put a second copy of the author's file where the first one is
        // read from. It is reloaded, and the store keeps only its identity.
        assert_eq!(Region::Definition.authority(), Authority::Authoritative);
        assert_eq!(Region::Definition.durability(), Durability::Reloaded);
        assert!(!Region::journaled().contains(&Region::Definition));
    }

    #[test]
    fn every_region_names_a_subsystem_that_exists() {
        // An owner string that points at a directory nobody has built would be a claim about the
        // architecture rather than a description of it.
        for region in Region::ALL {
            let owner = region.owner();
            assert!(
                matches!(
                    owner,
                    "Application Definition Engine"
                        | "Execution Engine"
                        | "Memory Engine"
                        | "Dependency Engine"
                        | "Experience Engine"
                ),
                "{region} is owned by {owner}, which the module map does not list"
            );
        }
    }
}
