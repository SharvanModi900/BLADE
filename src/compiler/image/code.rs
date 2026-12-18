//! Lowering a declared expression into instructions — without resolving a single name.
//!
//! # Where the operand information comes from
//!
//! The [`Analysis`] handed over by the checker already says what every written path denoted, because
//! deciding that was type checking. This module reads that record and never consults the scope rules:
//! a second resolver here would eventually disagree with the type checker about an optional, an
//! aggregate or a traversal, and the disagreement would show up as a derived value that was never
//! recomputed. That is the entire reason the checker records reads while it infers.
//!
//! # Why the sequence has this shape
//!
//! A path's sources are stored in the order the runtime needs them, so the instructions come out as a
//! dataflow chain: `GR.FOLLOW` before the `MEM.COLUMN` that projects it, `MEM.SCAN` before the column
//! taken across the scan. The result is a stack program with no jumps, no names, and nothing left to
//! decide at execution time.
//!
//! # What a body's name adds
//!
//! A reference rooted at a name the body itself introduced (`row.count`) denotes a field of *one* instance,
//! and no source can say which: the answer is the [slot](super::super::check::Analysis) the checker recorded beside
//! the sources. Fetching it is three instructions — put the instance back, stand on it, read it — and the row
//! is stood on only when a field is read off it, because a bare `row` *is* the instance and standing on it
//! would move the focus for a statement that never asked.

use super::isa::{Instr, Op};
use crate::compiler::check::{Access, Analysis, Reader};
use crate::definition::expression::{Expr, ExprKind};
use crate::definition::ir::{ApplicationIr, FieldOwner};
use crate::dependency::Source;
use crate::diagnostic::{Diagnostics, Loc, code};
use crate::identity::SymbolId;

/// Lower one expression onto `out`.
///
/// A recorded read is a precondition of code generation, not a hint. If a path resolved during type
/// checking and left no access behind, the definition was accepted on an inference this pass cannot
/// reproduce: that is `UAR902`, reported once and answered by emitting nothing, rather than an
/// instruction that fetches whatever occupies the slot at run time.
pub(super) fn lower(
    ir: &ApplicationIr,
    analysis: &Analysis,
    reader: Reader,
    expr: &Expr,
    decl: &Loc,
    diagnostics: &mut Diagnostics,
    out: &mut Vec<Instr>,
) {
    match &expr.kind {
        ExprKind::Lit(value) => push(out, Op::Constant(value.clone()), decl),
        ExprKind::Path(path) => {
            let joined = path.joined();
            let Some(access) = read(analysis, reader, &joined, decl, diagnostics) else {
                return;
            };
            emit(ir, access, out);
        }
        ExprKind::Not(inner) => {
            lower(ir, analysis, reader, inner, decl, diagnostics, out);
            push(out, Op::Not, decl);
        }
        ExprKind::Neg(inner) => {
            lower(ir, analysis, reader, inner, decl, diagnostics, out);
            push(out, Op::Negate, decl);
        }
        ExprKind::Bin { op, lhs, rhs } => {
            lower(ir, analysis, reader, lhs, decl, diagnostics, out);
            lower(ir, analysis, reader, rhs, decl, diagnostics, out);
            push(out, Op::Binary(*op), decl);
        }
        ExprKind::Call { func, args, .. } => {
            for arg in args {
                lower(ir, analysis, reader, arg, decl, diagnostics, out);
            }
            // The arity travels with the opcode. The checker already rejected a wrong argument count, so
            // recording the one the source wrote costs nothing and leaves the engine nothing to infer.
            push(
                out,
                Op::Apply {
                    func: *func,
                    args: args.len() as u16,
                },
                decl,
            );
        }
        ExprKind::Index { base, index } => {
            lower(ir, analysis, reader, base, decl, diagnostics, out);
            lower(ir, analysis, reader, index, decl, diagnostics, out);
            push(out, Op::At, decl);
        }
    }
}

/// The read one declaration proved for one written name, which is the whole of what code generation needs.
///
/// Statements ask this question of their own names (`erase row`, `set row.note`), where there is no expression
/// to walk, and the answer had better be the checker's: a name resolved twice by two passes is a name whose two
/// meanings meet only at run time.
pub(super) fn read<'a>(
    analysis: &'a Analysis,
    reader: Reader,
    path: &str,
    decl: &Loc,
    diagnostics: &mut Diagnostics,
) -> Option<&'a Access> {
    let found = analysis.access(reader, path);
    if found.is_none() {
        diagnostics.error_once(
            code::IMAGE_UNRESOLVED_REFERENCE,
            decl.clone(),
            format!("'{path}' was never resolved for this declaration"),
        );
    }
    found
}

/// The fetch instructions for one resolved reference, in the order the values become available.
///
/// A body's own name is the one case where the recorded sources are not all fetchable. `LOG.LOCAL` answers the
/// instance the statement holds, and the membership recorded beside it says *which unit* that instance belongs
/// to — a claim about the footprint, which is what [`crate::compiler::check`] compares against the declared
/// effects. Running `MEM.SCAN` for it would answer every instance of the unit rather than the one the name
/// holds, which is the difference between erasing a row and erasing a table.
pub(super) fn emit(ir: &ApplicationIr, access: &Access, out: &mut Vec<Instr>) {
    let at = &access.location;
    if let Some(slot) = access.slot {
        out.push(Instr {
            op: Op::Local(slot.local),
            at: at.clone(),
        });
        // Only a reference that reads *off* the row stands on it. `Standing` is a fact about the activation
        // rather than a value, so a bare name — the operand of `erase`, `link` and `unlink` — is answered by
        // the instance alone.
        if let Some(field) = stored_field(access) {
            out.push(Instr {
                op: Op::Stand(slot.unit),
                at: at.clone(),
            });
            // Never a set: a binding holds one instance, which is the whole reason a body may read and write
            // it. `fetch` is asked with `false` rather than `access.set` to keep that promise in the word.
            out.push(Instr {
                op: fetch(ir, false, Source::Field(field)),
                at: at.clone(),
            });
        }
        return;
    }
    for &source in &access.sources {
        let op = fetch(ir, access.set, source);
        out.push(Instr {
            op,
            at: access.location.clone(),
        });
    }
}

/// The instance one of a body's names holds, put on the stack and stood on, plus the field its path ended at.
///
/// A write target needs this rather than [`emit`]: the value to store is what the stack already holds, so
/// reading the row's own field onto it would write the old value back to itself. `MEM.STORE` is focus-bound,
/// which is why the pair is `LOG.LOCAL` then `MEM.STAND` and not the reference alone — and why the field's
/// identity is handed back to the caller instead of being fetched.
pub(super) fn stood_on(access: &Access, out: &mut Vec<Instr>) -> Option<SymbolId> {
    let slot = access.slot?;
    let field = stored_field(access)?;
    let at = access.location.clone();
    out.push(Instr {
        op: Op::Local(slot.local),
        at: at.clone(),
    });
    out.push(Instr {
        op: Op::Stand(slot.unit),
        at,
    });
    Some(field)
}

/// The single stored property a body's reference ended at, when it ended at one.
///
/// One shape and not a search, because the checker records either the instance or one field of it: a binding
/// holds exactly one row, so a path through a name cannot reach a column.
pub(super) fn stored_field(access: &Access) -> Option<SymbolId> {
    match access.sources.as_slice() {
        [Source::Field(field)] => Some(*field),
        _ => None,
    }
}

/// The column a `find`'s rule searches, taken from the read the checker recorded for its field side.
///
/// The identity and nothing else: see the note in [`plan`](super::plan) about a row that does not exist yet.
/// The last field of the sources is the one that names a cell, since a projection records the membership first
/// — the order the runtime needs them in.
pub(super) fn searched(
    analysis: &Analysis,
    reader: Reader,
    expr: &Expr,
    decl: &Loc,
    diagnostics: &mut Diagnostics,
) -> Option<SymbolId> {
    let ExprKind::Path(path) = &expr.kind else {
        // `names_field` only ever answers for a path, so reaching here means the rule was never the shape
        // `UAR513` requires.
        return None;
    };
    let joined = path.joined();
    let access = read(analysis, reader, &joined, decl, diagnostics)?;
    access.sources.iter().rev().find_map(|source| match source {
        Source::Field(field) => Some(*field),
        _ => None,
    })
}

/// The one instruction that fetches `source`, given whether the reference yielded a set.
///
/// Nothing stores the shape of an access: it follows from what the source is and who owns it. A field
/// with no owner is an operation argument, a field of a relation is read off the edge, and a field
/// reached across a set is a column of that set.
fn fetch(ir: &ApplicationIr, set: bool, source: Source) -> Op {
    match source {
        Source::Members(unit) => Op::Scan(unit),
        Source::Links(relation) => Op::Follow(relation),
        Source::Field(field) => match ir.field_owner(field) {
            None => Op::Argument(field),
            Some(_) if set => Op::Column(field),
            Some(FieldOwner::Relation(..)) => Op::Edge(field),
            Some(FieldOwner::Unit(..)) => Op::Load(field),
        },
    }
}

fn push(out: &mut Vec<Instr>, op: Op, at: &Loc) {
    out.push(Instr { op, at: at.clone() });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::check::Slot;
    use crate::definition::expression::parse;
    use crate::dependency::{Observer, Source};
    use crate::identity::SymbolId;

    /// The definition every case lowers against, kept to one stored property so that a failure names
    /// the missing record and nothing else.
    fn ir() -> ApplicationIr {
        let source = r#"{"format":"uar/1","app":{"name":"t","version":"0.1.0"},
            "units":[{"name":"thing","properties":[
                {"name":"count","type":"int","required":true}]}]}"#;
        let mut diagnostics = Diagnostics::new();
        crate::compiler::lower::build(source, &mut diagnostics).expect("the fixture must lower")
    }

    /// One recorded read, as the checker hands it over: as the author wrote it, with the sources resolution
    /// proved for it, and with the slot when the path was rooted at a name the body introduced.
    fn recorded(
        reader: Reader,
        path: &str,
        sources: Vec<Source>,
        set: bool,
        slot: Option<Slot>,
    ) -> Analysis {
        Analysis {
            facts: Vec::new(),
            accesses: vec![Access {
                reader,
                path: path.into(),
                sources,
                set,
                slot,
                location: Loc::Whole,
            }],
        }
    }

    /// Lower `source` — the expression whose read `analysis` records — and report what came out.
    fn lowered(
        ir: &ApplicationIr,
        analysis: &Analysis,
        reader: Reader,
        source: &str,
    ) -> (Vec<Op>, Diagnostics) {
        let expr = parse(source).expect("a fixture path parses");
        let mut diagnostics = Diagnostics::new();
        let mut out = Vec::new();
        lower(
            ir,
            analysis,
            reader,
            &expr,
            &Loc::Whole,
            &mut diagnostics,
            &mut out,
        );
        (out.into_iter().map(|instr| instr.op).collect(), diagnostics)
    }

    #[test]
    fn a_path_the_checker_never_recorded_is_refused_rather_than_guessed() {
        // UAR902 is unreachable from any document an author could write — only a pass-ordering bug gets
        // here, so the bug is handed over directly. Refusing is the whole behaviour: an instruction built
        // on a guessed operand would look like a finished plan and fetch whatever lived at that identity.
        let reader = Reader::State(Observer::Derived(SymbolId::NIL));
        let empty = Analysis {
            facts: Vec::new(),
            accesses: Vec::new(),
        };
        let (ops, diagnostics) = lowered(&ir(), &empty, reader, "count");
        assert!(
            ops.is_empty(),
            "nothing may be emitted without provenance: {ops:?}"
        );
        assert!(
            diagnostics
                .items()
                .iter()
                .any(|d| d.code == code::IMAGE_UNRESOLVED_REFERENCE),
            "{:?}",
            diagnostics.items()
        );
    }

    #[test]
    fn one_stored_field_of_one_instance_loads() {
        let ir = ir();
        let count = ir.units[0].property("count").unwrap().id;
        let reader = Reader::State(Observer::Derived(SymbolId::NIL));
        let (ops, diagnostics) = lowered(
            &ir,
            &recorded(reader, "count", vec![Source::Field(count)], false, None),
            reader,
            "count",
        );
        assert_eq!(ops, vec![Op::Load(count)]);
        assert!(!diagnostics.has_errors(), "{:?}", diagnostics.items());
    }

    #[test]
    fn a_projection_over_a_set_scans_before_it_takes_the_column() {
        // The order is the dataflow: `MEM.COLUMN` reads the set the preceding instruction pushed, so a
        // plan that projected first would be a plan that reads the wrong thing every time.
        let ir = ir();
        let thing = ir.units[0].id;
        let count = ir.units[0].property("count").unwrap().id;
        let reader = Reader::State(Observer::Derived(SymbolId::NIL));
        let sources = vec![Source::Members(thing), Source::Field(count)];
        let (ops, diagnostics) = lowered(
            &ir,
            &recorded(reader, "thing.count", sources, true, None),
            reader,
            "thing.count",
        );
        assert_eq!(ops, vec![Op::Scan(thing), Op::Column(count)]);
        assert!(!diagnostics.has_errors(), "{:?}", diagnostics.items());
    }

    #[test]
    fn a_field_with_no_owner_is_an_argument_not_a_column() {
        // An operation input shares the field vocabulary but has no unit behind it, so fetching it means
        // reading the call, not the state.
        let ir = ir();
        let orphan = SymbolId(0x0000_5555_0000_0001);
        let reader = Reader::Guard(orphan);
        let (ops, diagnostics) = lowered(
            &ir,
            &recorded(reader, "other", vec![Source::Field(orphan)], false, None),
            reader,
            "other",
        );
        assert_eq!(ops, vec![Op::Argument(orphan)]);
        assert!(!diagnostics.has_errors(), "{:?}", diagnostics.items());
    }

    #[test]
    fn a_body_name_fetches_the_row_it_holds_and_not_the_whole_unit() {
        // The membership recorded beside a slot says *which unit* the instance belongs to, which is a claim
        // about the footprint rather than something to fetch. Emitting `MEM.SCAN` for it would answer every row
        // of the table, so `erase row` would erase the unit and report success. A field of the row is the one
        // case that stands on it, and only because `MEM.LOAD` is focus-bound.
        let ir = ir();
        let thing = ir.units[0].id;
        let count = ir.units[0].property("count").unwrap().id;
        let row = SymbolId(0x0000_7777_0000_0001);
        let reader = Reader::Body {
            operation: SymbolId::NIL,
            statement: 0,
        };
        let slot = Some(Slot {
            local: row,
            unit: thing,
        });

        let (ops, diagnostics) = lowered(
            &ir,
            &recorded(reader, "row", vec![Source::Members(thing)], false, slot),
            reader,
            "row",
        );
        assert_eq!(ops, vec![Op::Local(row)]);
        assert!(!diagnostics.has_errors(), "{:?}", diagnostics.items());

        let (ops, diagnostics) = lowered(
            &ir,
            &recorded(reader, "row.count", vec![Source::Field(count)], false, slot),
            reader,
            "row.count",
        );
        assert_eq!(ops, vec![Op::Local(row), Op::Stand(thing), Op::Load(count)]);
        assert!(!diagnostics.has_errors(), "{:?}", diagnostics.items());
    }

    #[test]
    fn a_write_target_stands_on_the_row_without_reading_its_field() {
        // `set row.count to …` must not put the old value on the stack: `MEM.STORE` writes what the stack
        // holds, so reading the field first would store a row's own value back onto itself and call that an
        // update. The field's identity is handed back instead, to become the word's operand.
        let ir = ir();
        let thing = ir.units[0].id;
        let count = ir.units[0].property("count").unwrap().id;
        let row = SymbolId(0x0000_7777_0000_0002);
        let access = Access {
            reader: Reader::Body {
                operation: SymbolId::NIL,
                statement: 1,
            },
            path: "row.count".into(),
            sources: vec![Source::Field(count)],
            set: false,
            slot: Some(Slot {
                local: row,
                unit: thing,
            }),
            location: Loc::Whole,
        };
        let mut out = Vec::new();
        assert_eq!(stood_on(&access, &mut out), Some(count));
        assert_eq!(
            out.into_iter().map(|instr| instr.op).collect::<Vec<_>>(),
            vec![Op::Local(row), Op::Stand(thing)]
        );
    }

    #[test]
    fn a_write_target_with_no_slot_is_refused_rather_than_stood_on_by_guessing() {
        // A path rooted at a unit names a collection, and writing through a collection is the loop this
        // grammar refuses to have. Were the checker ever to record one, the image has to say so: `MEM.STORE`
        // cannot name an instance, so a guessed focus would write one row of the set and none of the rest.
        let ir = ir();
        let count = ir.units[0].property("count").unwrap().id;
        let access = Access {
            reader: Reader::State(Observer::Derived(SymbolId::NIL)),
            path: "thing.count".into(),
            sources: vec![Source::Members(ir.units[0].id), Source::Field(count)],
            set: true,
            slot: None,
            location: Loc::Whole,
        };
        let mut out = Vec::new();
        assert_eq!(stood_on(&access, &mut out), None);
        assert!(
            out.is_empty(),
            "nothing may be emitted for a target: {out:?}"
        );
    }
}
