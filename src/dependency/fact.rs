//! The vocabulary of change: what a declaration reads, and who must react.
//!
//! These three types are the contract between the checker and everything downstream. The checker
//! already resolved every name while it typed the expression, so it hands those resolutions over as
//! facts instead of letting a later pass re-resolve them. That is not an optimisation: two resolvers
//! drift apart, and a dependency graph that disagrees with the type checker about what a name meant
//! is a runtime that recomputes the wrong things and reports them as correct.

use std::fmt;

use crate::diagnostic::Loc;
use crate::identity::SymbolId;

/// A piece of authoritative state that a declaration can read.
///
/// The split is the whole point of the graph. Writing `product.stock` and adding a new `product`
/// are different events: the first changes a field, the second changes which fields exist. A model
/// with one "depends on product" edge recomputes aggregations on a field write that cannot have
/// affected them, and — worse — can miss a membership change because it looks like a field write.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Source {
    /// One property's value: a unit property or a relation attribute.
    Field(SymbolId),
    /// Which instances a unit has. Creation and deletion change this.
    Members(SymbolId),
    /// Which edges a relation has. Linking and unlinking change this.
    Links(SymbolId),
}

impl Source {
    /// The concept this source belongs to, whichever variant it is.
    pub fn symbol(self) -> SymbolId {
        match self {
            Source::Field(id) | Source::Members(id) | Source::Links(id) => id,
        }
    }

    pub fn family(self) -> &'static str {
        match self {
            Source::Field(_) => "field",
            Source::Members(_) => "members",
            Source::Links(_) => "links",
        }
    }

    pub fn is_field(self) -> bool {
        matches!(self, Source::Field(_))
    }

    pub fn is_members(self) -> bool {
        matches!(self, Source::Members(_))
    }

    pub fn is_links(self) -> bool {
        matches!(self, Source::Links(_))
    }
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (family, id) = match self {
            Source::Field(id) => ("field", id),
            Source::Members(id) => ("members", id),
            Source::Links(id) => ("links", id),
        };
        write!(f, "{family}:{id:#x}")
    }
}

/// A declaration that must be re-evaluated when one of its sources changes.
///
/// Three roles, and only three, because that is how many kinds of expression the surface format
/// admits: a value someone wrote down ([`Source`]) is read by a derivation, a rule, or a binding.
/// An operation's precondition is not an observer: it is evaluated inside the transaction that
/// supplied the values, so stale state cannot make it pass — the image re-verifies the constraints
/// of everything it writes instead.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Observer {
    /// A derived property. It also *produces* a [`Source::Field`], which is what turns the observer
    /// set into an ordered graph rather than a flat list.
    Derived(SymbolId),
    /// A constraint. Re-verified, never stored.
    Constraint(SymbolId),
    /// A view element binding. Re-rendered, never stored.
    Element(SymbolId),
}

impl Observer {
    pub fn symbol(self) -> SymbolId {
        match self {
            Observer::Derived(id) | Observer::Constraint(id) | Observer::Element(id) => id,
        }
    }

    pub fn role(self) -> &'static str {
        match self {
            Observer::Derived(_) => "derived",
            Observer::Constraint(_) => "constraint",
            Observer::Element(_) => "binding",
        }
    }

    pub fn is_derived(self) -> bool {
        matches!(self, Observer::Derived(_))
    }

    pub fn is_constraint(self) -> bool {
        matches!(self, Observer::Constraint(_))
    }

    pub fn is_element(self) -> bool {
        matches!(self, Observer::Element(_))
    }

    /// Whether re-evaluating this observer produces a value another observer may read.
    pub fn produces(self) -> Option<Source> {
        match self {
            Observer::Derived(id) => Some(Source::Field(id)),
            _ => None,
        }
    }
}

impl fmt::Display for Observer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.role(), self.symbol().short())
    }
}

/// One proved read, attributed to the declaration that performed it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Fact {
    pub observer: Observer,
    pub source: Source,
    /// The observer's declaration, so a cycle points at text rather than at two numbers.
    pub location: Loc,
}
