//! The kernel — what one operator means, decided once.
//!
//! # Why both machines call in here
//!
//! The [interpreter](crate::execution::interp) and the [bytecode VM](crate::execution::vm) differ in how
//! they name a value: a stack slot versus a register. They must not differ in *what a value does*. Every
//! rule in this file — how `int * decimal(2)` scales, whether absence propagates through `and`, what
//! `sum` of nothing equals — is reached from both dispatch loops through the same function, so their
//! agreement on semantics is structural rather than asserted. The differential test then has left to
//! prove only that the two machines wire the same operands into it, which is the part a register
//! allocator actually gets wrong.
//!
//! # Absence is never invented away
//!
//! `Value::Missing` propagates out of every operator that meets it instead of becoming `0`, `false` or
//! `""`. A runtime that reads an absent `discount` as zero does not report a missing fact, it contradicts
//! one — and the contradiction gets written into the ledger. Where absence must become a value the
//! definition says so with `coalesce(x, d)`; where it must be tested, with `is_set(x)`. Inside an
//! aggregate, absence is refused rather than skipped, because `sum` silently ignoring a hole is how a
//! report ends up plausible and wrong.
//!
//! # Scale follows the declaration, never the accident
//!
//! The result scale of each arithmetic operation is the one the type checker proved: an `int` against a
//! `decimal(2)` gives `decimal(2)`, and `decimal(2) * decimal(2)` gives `decimal(4)`. An engine that
//! widened or narrowed according to whichever rows it happened to find would make a business total depend
//! on storage accidents.

use std::cmp::Ordering;

use crate::definition::expression::{BinOp, Func};
use crate::diagnostic::Loc;
use crate::execution::regs::Cell;
use crate::execution::trap::{Kind, Trap};
use crate::value::{Decimal, MAX_DECIMAL_SCALE, Rounding, Type, Value};

/// The bool a guard, a `not` or a constraint needs.
///
/// Absence **fails** rather than trapping: a precondition that cannot be decided has not been met, and
/// saying so under `EXEC_GUARD_FAILED` tells the caller their call was refused instead of telling them
/// the runtime is broken.
pub fn decide(value: &Value, at: &Loc, op: &'static str) -> Result<bool, Trap> {
    match value {
        Value::Bool(b) => Ok(*b),
        Value::Missing => Err(Trap::new(
            Kind::GuardFailed,
            at.clone(),
            op,
            "it reads a value that is absent, so it cannot be decided",
        )),
        other => Err(refused(at, op, "a bool", other)),
    }
}

/// `LOG.NEG`. Absence propagates: negating a fact nobody recorded would mint one.
pub fn negate(value: Value, at: &Loc, op: &'static str) -> Result<Value, Trap> {
    match value {
        Value::Int(i) => i
            .checked_neg()
            .map(Value::Int)
            .ok_or_else(|| overflow(at, op, "negation")),
        Value::Decimal(d) => d
            .neg()
            .map(Value::Decimal)
            .ok_or_else(|| overflow(at, op, "negation")),
        Value::Missing => Ok(Value::Missing),
        other => Err(refused(at, op, "a number", &other)),
    }
}

/// `LOG.NOT` on a bool, with absence propagating.
pub fn logical_not(value: Value, at: &Loc, op: &'static str) -> Result<Value, Trap> {
    match value {
        Value::Bool(b) => Ok(Value::Bool(!b)),
        Value::Missing => Ok(Value::Missing),
        other => Err(refused(at, op, "a bool", &other)),
    }
}

/// `LOG.BIN` — one binary operator over two fetched values.
pub fn binary(op: BinOp, lhs: Value, rhs: Value, at: &Loc) -> Result<Value, Trap> {
    let name = "LOG.BIN";
    // Absence propagates through every operator, the connectives included. Making `false and <absent>`
    // false would be defensible on its own, but then `and` and `or` answer differently about the same
    // absent fact and an author can no longer read their own rule.
    if lhs.is_missing() || rhs.is_missing() {
        return Ok(Value::Missing);
    }
    match op {
        BinOp::And | BinOp::Or => match (lhs, rhs) {
            (Value::Bool(a), Value::Bool(b)) => {
                Ok(Value::Bool(if op == BinOp::And { a && b } else { a || b }))
            }
            (a, b) => Err(incompatible(op, &a, &b, at)),
        },
        BinOp::Eq | BinOp::Ne => compared(op, &lhs, &rhs, at).map(|o| {
            let same = o.is_eq();
            Value::Bool(if op == BinOp::Eq { same } else { !same })
        }),
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => compared(op, &lhs, &rhs, at).map(|o| {
            Value::Bool(match op {
                BinOp::Lt => o.is_lt(),
                BinOp::Le => o.is_le(),
                BinOp::Gt => o.is_gt(),
                _ => o.is_ge(),
            })
        }),
        BinOp::Add | BinOp::Sub => arithmetic(op, &lhs, &rhs, at),
        // Multiplication is the one operator whose result scale is the *sum* of the operand scales,
        // which is why it is decided by `arithmetic`'s per-operand scales rather than by a wider-of-two
        // rule: `decimal(2) * decimal(2)` is `decimal(4)`, `int * decimal(2)` is `decimal(2)`.
        BinOp::Mul => arithmetic(op, &lhs, &rhs, at),
        // Unreachable from any compiled plan, because the checker refuses `/` outright. The engine refuses
        // it too: a compiled artifact is not the only way an instruction sequence can arrive.
        BinOp::Div => Err(Trap::new(
            Kind::Arithmetic,
            at.clone(),
            name,
            "'/' has no defined rounding; the definition must call div(a, b, scale)",
        )),
        BinOp::Mod => match (&lhs, &rhs) {
            (Value::Int(a), Value::Int(b)) if *b == 0 => Err(Trap::new(
                Kind::Arithmetic,
                at.clone(),
                name,
                "'%' by zero has no answer",
            )),
            (Value::Int(a), Value::Int(b)) => a
                .checked_rem(*b)
                .map(Value::Int)
                .ok_or_else(|| overflow(at, name, "remainder")),
            (a, b) => Err(incompatible(op, a, b, at)),
        },
    }
}

/// `LOG.AT` — index into a list, or reach one instance of a set.
///
/// Indexing past the end is **absence**, not an error: `[a][3]` records that nothing is there, which is
/// the same third state an optional property uses, so the caller's type check is what refuses it. An
/// index below zero is an error, because nothing in the value domain lives before the first item.
pub fn index(base: Cell, position: Value, at: &Loc, op: &'static str) -> Result<Value, Trap> {
    let position = match position {
        Value::Int(i) if i >= 0 => i as usize,
        Value::Int(i) => {
            return Err(Trap::new(
                Kind::Arithmetic,
                at.clone(),
                op,
                format!("index {i} is below zero"),
            ));
        }
        other => return Err(refused(at, op, "an integer index", &other)),
    };
    match base {
        Cell::Scalar(Value::List(items)) => {
            Ok(items.get(position).cloned().unwrap_or(Value::Missing))
        }
        Cell::Set(objects) => Ok(objects
            .get(position)
            .map(|o| Value::Ref(*o))
            .unwrap_or(Value::Missing)),
        Cell::Column { values, .. } => Ok(values.get(position).cloned().unwrap_or(Value::Missing)),
        Cell::Scalar(other) => Err(refused(at, op, "a collection to index", &other)),
        Cell::Empty => Err(consumed(at, op)),
    }
}

/// `LOG.CALL` — one function of the closed set, over exactly the operands the program named.
///
/// The argument count is re-checked rather than trusted. A compiled plan cannot get it wrong, because the
/// checker counted the arguments — but a program also arrives from a test and from a body's own expression,
/// and a function reading past its operands would answer with someone else's value.
pub fn apply(func: Func, args: Vec<Cell>, at: &Loc) -> Result<Cell, Trap> {
    let op = "LOG.CALL";
    let (least, most) = func.arity();
    let given = args.len();
    if given < least || most.is_some_and(|max| given > max) {
        return Err(Trap::new(
            Kind::TypeMismatch,
            at.clone(),
            op,
            format!(
                "'{name}' takes {expected} arguments, the program supplied {given}",
                name = func.name(),
                expected = match most {
                    Some(max) if max == least => max.to_string(),
                    Some(max) => format!("{least}..{max}"),
                    None => format!("at least {least}"),
                }
            ),
        ));
    }
    let scalar = |cell: Cell| -> Result<Value, Trap> {
        match cell {
            Cell::Scalar(value) => Ok(value),
            other => Err(Trap::new(
                Kind::TypeMismatch,
                at.clone(),
                op,
                format!("'{}' needs a value and met {}", func.name(), other.shape()),
            )),
        }
    };
    match func {
        Func::Count => Ok(Cell::Scalar(Value::Int(length(&args[0], at, op)? as i64))),
        Func::Exists => Ok(Cell::Scalar(Value::Bool(length(&args[0], at, op)? > 0))),
        Func::IsSet => Ok(Cell::Scalar(Value::Bool(match &args[0] {
            Cell::Empty => false,
            Cell::Scalar(Value::Missing) => false,
            Cell::Scalar(_) => true,
            Cell::Set(items) => !items.is_empty(),
            Cell::Column { values, .. } => values.iter().any(|v| !v.is_missing()),
        }))),
        Func::Sum => {
            let cell = args.into_iter().next().unwrap();
            let (item, values) = match &cell {
                Cell::Column { item, values, .. } => (item.clone(), values.clone()),
                Cell::Set(_) => {
                    return Err(Trap::new(
                        Kind::TypeMismatch,
                        at.clone(),
                        op,
                        "'sum' needs the numbers and met instances: write sum(relation.field)",
                    ));
                }
                Cell::Scalar(Value::List(items)) => {
                    let item = items
                        .iter()
                        .find(|v| !v.is_missing())
                        .map(numeric_type)
                        .ok_or_else(|| {
                            Trap::new(
                                Kind::TypeMismatch,
                                at.clone(),
                                op,
                                "'sum' cannot tell what an empty list of numbers adds up to",
                            )
                        })?;
                    (item, items.to_vec())
                }
                Cell::Scalar(other) => return Err(refused(at, op, "a numeric collection", other)),
                Cell::Empty => return Err(consumed(at, op)),
            };
            if values.iter().any(Value::is_missing) {
                return Err(Trap::new(
                    Kind::TypeMismatch,
                    at.clone(),
                    op,
                    "'sum' met an absent value; write coalesce(value, 0) to say what absence costs",
                ));
            }
            // An empty collection is zero *at the declared scale*: `sum` of no purchases is `0.00`, and
            // an `0` that fails the property's own type would be a hole in the definition.
            let mut total = match &item {
                Type::Int => Value::Int(0),
                Type::Decimal(scale) => Value::Decimal(Decimal::zero(*scale)),
                other => {
                    return Err(Trap::new(
                        Kind::TypeMismatch,
                        at.clone(),
                        op,
                        format!("'sum' cannot add {}", other.label()),
                    ));
                }
            };
            for value in values {
                total = binary(BinOp::Add, total, value, at)?;
            }
            Ok(Cell::Scalar(total))
        }
        Func::Min | Func::Max => {
            let left = args[0].clone();
            let right = args[1].clone();
            let a = scalar(left)?;
            let b = scalar(right)?;
            let order = compared(BinOp::Lt, &a, &b, at)?;
            let take_right = match func {
                Func::Min => order.is_gt(),
                _ => order.is_lt(),
            };
            // The static result type is the wider of the two, so an `int` that beat a `decimal(2)` is
            // expressed at that scale rather than trapping on the write that follows. Read before the
            // winner moves.
            let scale = scale_of(&a).max(scale_of(&b));
            let winner = if take_right { b } else { a };
            Ok(Cell::Scalar(widen(winner, scale)))
        }
        Func::Abs => match scalar(args.into_iter().next().unwrap())? {
            Value::Int(i) => i
                .checked_abs()
                .map(Value::Int)
                .ok_or_else(|| overflow(at, op, "absolute value")),
            Value::Decimal(d) => Ok(Value::Decimal(Decimal::new(d.mantissa().abs(), d.scale()))),
            Value::Missing => Ok(Value::Missing),
            other => Err(refused(at, op, "a number", &other)),
        }
        .map(Cell::Scalar),
        Func::Round => match scalar(args.into_iter().next().unwrap())? {
            Value::Int(i) => Ok(Cell::Scalar(Value::Int(i))),
            Value::Decimal(d) => d
                .div(Decimal::new(1, 0), 0, Rounding::HalfUp)
                .and_then(|d| i64::try_from(d.mantissa()).ok())
                .map(|i| Cell::Scalar(Value::Int(i)))
                .ok_or_else(|| overflow(at, op, "rounding")),
            Value::Missing => Ok(Cell::Scalar(Value::Missing)),
            other => Err(refused(at, op, "a number", &other)),
        },
        Func::Len => {
            if let Cell::Scalar(Value::Text(text)) = &args[0] {
                // Bytes, because that is what a declared `text(n)` bounds. Counting characters here would
                // make one expression agree with the declaration only for ASCII.
                return Ok(Cell::Scalar(Value::Int(text.len() as i64)));
            }
            if let Cell::Scalar(Value::Bytes(bytes)) = &args[0] {
                return Ok(Cell::Scalar(Value::Int(bytes.len() as i64)));
            }
            Ok(Cell::Scalar(Value::Int(length(&args[0], at, op)? as i64)))
        }
        Func::Coalesce => {
            for cell in args {
                if let Cell::Scalar(value) = &cell {
                    if !value.is_missing() {
                        return Ok(Cell::Scalar(value.clone()));
                    }
                }
            }
            // Every argument absent: the fallback was not a fallback after all. Absence stays visible.
            Ok(Cell::Scalar(Value::Missing))
        }
        Func::Upper | Func::Lower => {
            let value = scalar(args.into_iter().next().unwrap())?;
            match &value {
                Value::Text(text) => Ok(Cell::Scalar(Value::text(if func == Func::Upper {
                    text.to_uppercase()
                } else {
                    text.to_lowercase()
                }))),
                Value::Missing => Ok(Cell::Scalar(Value::Missing)),
                other => Err(refused(at, op, "text", other)),
            }
        }
        Func::StartsWith => {
            let text = scalar(args[0].clone())?;
            let prefix = scalar(args[1].clone())?;
            match (&text, &prefix) {
                (Value::Text(a), Value::Text(b)) => {
                    Ok(Cell::Scalar(Value::Bool(a.starts_with(&**b))))
                }
                (Value::Missing, _) | (_, Value::Missing) => Ok(Cell::Scalar(Value::Missing)),
                _ => Err(incompatible(BinOp::Eq, &text, &prefix, at)),
            }
        }
        Func::Contains => {
            let haystack = args[0].clone();
            let needle = scalar(args[1].clone())?;
            if let Cell::Scalar(Value::Text(text)) = &haystack {
                let Value::Text(part) = &needle else {
                    return Err(refused(at, op, "text to look for inside text", &needle));
                };
                return Ok(Cell::Scalar(Value::Bool(text.contains(&**part))));
            }
            if needle.is_missing() {
                return Ok(Cell::Scalar(Value::Missing));
            }
            let mut found = false;
            for value in items(&haystack, at, op)? {
                if matches!(value.compare(&needle), Some(Ordering::Equal)) {
                    found = true;
                    break;
                }
            }
            Ok(Cell::Scalar(Value::Bool(found)))
        }
        Func::Div | Func::DivDown | Func::DivEven => {
            let mode = match func {
                Func::Div => Rounding::HalfUp,
                Func::DivDown => Rounding::Down,
                _ => Rounding::HalfEven,
            };
            let top = scalar(args[0].clone())?;
            let bottom = scalar(args[1].clone())?;
            let scale = match scalar(args[2].clone())? {
                Value::Int(i) if (0..=MAX_DECIMAL_SCALE as i64).contains(&i) => i as u8,
                Value::Int(i) => {
                    return Err(Trap::new(
                        Kind::Arithmetic,
                        at.clone(),
                        op,
                        format!("scale {i} is outside 0..{MAX_DECIMAL_SCALE}"),
                    ));
                }
                other => return Err(refused(at, op, "an integer scale", &other)),
            };
            if top.is_missing() || bottom.is_missing() {
                return Ok(Cell::Scalar(Value::Missing));
            }
            match (native(&top), native(&bottom)) {
                (Some(a), Some(b)) => a
                    .div(b, scale, mode)
                    .map(|d| Cell::Scalar(Value::Decimal(d)))
                    .ok_or_else(|| {
                        Trap::new(
                            Kind::Arithmetic,
                            at.clone(),
                            op,
                            format!("'{}' has no answer: division by zero", func.name()),
                        )
                    }),
                _ => Err(incompatible(BinOp::Div, &top, &bottom, at)),
            }
        }
    }
}

// ---- shared rules ----

/// How many items a collection cell stands for.
fn length(cell: &Cell, at: &Loc, op: &'static str) -> Result<usize, Trap> {
    match cell {
        Cell::Set(_) | Cell::Column { .. } | Cell::Scalar(Value::List(_)) => Ok(cell.count()),
        Cell::Empty => Err(consumed(at, op)),
        Cell::Scalar(other) => Err(refused(at, op, "a collection", other)),
    }
}

/// The values a collection carries. A set of instances carries none, on purpose: projecting a field is
/// `MEM.COLUMN`'s job, and that is the instruction keeping `count(bought)` apart from `sum(bought.total)`.
fn items(cell: &Cell, at: &Loc, op: &'static str) -> Result<Vec<Value>, Trap> {
    match cell {
        Cell::Column { values, .. } => Ok(values.clone()),
        Cell::Scalar(Value::List(items)) => Ok(items.to_vec()),
        Cell::Set(_) => Err(Trap::new(
            Kind::TypeMismatch,
            at.clone(),
            op,
            "a set of instances has no values to search through: name a field",
        )),
        Cell::Scalar(other) => Err(refused(at, op, "a collection", other)),
        Cell::Empty => Err(consumed(at, op)),
    }
}

/// The numeric type a value's own shape implies, used only where no declaration is in reach.
fn numeric_type(value: &Value) -> Type {
    match value {
        Value::Decimal(d) => Type::Decimal(d.scale()),
        _ => Type::Int,
    }
}

fn compared(op: BinOp, lhs: &Value, rhs: &Value, at: &Loc) -> Result<Ordering, Trap> {
    lhs.compare(rhs)
        .ok_or_else(|| incompatible(op, lhs, rhs, at))
}

/// `+`, `-` and `*`. Each operand is expressed at its own natural scale first, so the decimal
/// operations' own rules produce the declared result scale: `add` is exact at the wider scale, and
/// `mul` widens by summing them.
fn arithmetic(op: BinOp, lhs: &Value, rhs: &Value, at: &Loc) -> Result<Value, Trap> {
    let name = "LOG.BIN";
    if let (Value::Int(a), Value::Int(b)) = (lhs, rhs) {
        let answer = match op {
            BinOp::Add => a.checked_add(*b),
            BinOp::Sub => a.checked_sub(*b),
            BinOp::Mul => a.checked_mul(*b),
            _ => None,
        };
        return answer
            .map(Value::Int)
            .ok_or_else(|| overflow(at, name, "integer"));
    }
    match (native(lhs), native(rhs)) {
        (Some(a), Some(b)) => {
            let answer = match op {
                BinOp::Add => a.add(b),
                BinOp::Sub => a.sub(b),
                BinOp::Mul => a.mul(b),
                _ => None,
            };
            answer
                .map(Value::Decimal)
                .ok_or_else(|| overflow(at, name, "decimal"))
        }
        _ => Err(incompatible(op, lhs, rhs, at)),
    }
}

/// The scale a number answers at: a decimal's own, and zero for an integer.
fn scale_of(value: &Value) -> u8 {
    match value {
        Value::Decimal(d) => d.scale(),
        _ => 0,
    }
}

/// A number as a decimal at its own scale; `None` when the value is not a number at all.
fn native(value: &Value) -> Option<Decimal> {
    match value {
        Value::Int(i) => Some(Decimal::from_i64(*i)),
        Value::Decimal(d) => Some(*d),
        _ => None,
    }
}

/// Express a number at `scale`, for the case where an operator's static result type is the wider of its
/// operands and the value it kept is the narrower one.
fn widen(value: Value, scale: u8) -> Value {
    if scale == 0 {
        return value;
    }
    match value {
        Value::Int(i) => Decimal::from_i64(i)
            .rescale(scale)
            .map(Value::Decimal)
            .unwrap_or(Value::Int(i)),
        Value::Decimal(d) => d
            .rescale(scale)
            .map(Value::Decimal)
            .unwrap_or(Value::Decimal(d)),
        other => other,
    }
}

fn overflow(at: &Loc, op: &'static str, what: &str) -> Trap {
    Trap::new(
        Kind::Arithmetic,
        at.clone(),
        op,
        format!("{what} has no representable answer"),
    )
}

fn refused(at: &Loc, op: &'static str, wanted: &str, value: &Value) -> Trap {
    Trap::new(
        Kind::TypeMismatch,
        at.clone(),
        op,
        format!("it needs {wanted} and met {}", value.tag().label()),
    )
}

fn consumed(at: &Loc, op: &'static str) -> Trap {
    Trap::new(
        Kind::TypeMismatch,
        at.clone(),
        op,
        "an operand was already consumed by an earlier instruction",
    )
}

fn incompatible(op: BinOp, lhs: &Value, rhs: &Value, at: &Loc) -> Trap {
    Trap::new(
        Kind::TypeMismatch,
        at.clone(),
        "LOG.BIN",
        format!(
            "'{}' cannot combine {} with {}",
            op.as_str(),
            lhs.tag().label(),
            rhs.tag().label()
        ),
    )
}

/// Whether a computed value may be written where `declared` was promised.
///
/// This is the runtime half of "a value either satisfies its declaration or it never existed". The
/// checker proved the expression's type statically; this is the same rule applied to the fact that came
/// out of live state, and a disagreement means the definition and the state contradict each other.
pub fn fits(declared: &Type, value: &Value, at: &Loc, op: &'static str) -> Result<(), Trap> {
    if declared.assigns(value) {
        return Ok(());
    }
    Err(Trap::new(
        Kind::TypeMismatch,
        at.clone(),
        op,
        format!(
            "the definition declares {declared} but evaluation produced {}",
            if value.is_missing() {
                "absence".to_string()
            } else {
                value.tag().label().to_string()
            }
        ),
    ))
}

/// The declared range a value must also fall inside. Enforced at the write rather than at the read,
/// because a derived value only exists at run time and the checker ever saw the declaration.
pub fn bounded(
    min: Option<&Value>,
    max: Option<&Value>,
    value: &Value,
    at: &Loc,
    op: &'static str,
) -> Result<(), Trap> {
    for (bound, name, below_is_wrong) in [(min, "minimum", true), (max, "maximum", false)] {
        let Some(bound) = bound else { continue };
        let Some(ordering) = value.compare(bound) else {
            return Err(refused(
                at,
                op,
                "a value comparable with its own bound",
                value,
            ));
        };
        let outside = if below_is_wrong {
            ordering.is_lt()
        } else {
            ordering.is_gt()
        };
        if outside {
            return Err(Trap::new(
                Kind::ConstraintViolated,
                at.clone(),
                op,
                format!("{name} is {bound}, the value is {value}"),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{ObjId, SymbolId};

    fn at() -> Loc {
        Loc::field(["units", "product", "properties", "available"])
    }

    fn number(i: i64) -> Cell {
        Cell::Scalar(Value::Int(i))
    }

    #[test]
    fn or_and_and_are_not_the_same_operator() {
        assert_eq!(
            binary(BinOp::And, Value::Bool(true), Value::Bool(false), &at()).unwrap(),
            Value::Bool(false)
        );
        assert_eq!(
            binary(BinOp::Or, Value::Bool(true), Value::Bool(false), &at()).unwrap(),
            Value::Bool(true)
        );
    }

    #[test]
    fn int_against_decimal_keeps_the_declared_scale() {
        // `quantity * unit_price` is the shop's own case: an integer count against money at two places
        // must stay at two places, or the receipt cannot be stored where the ledger says it goes.
        let price = Value::decimal(19_99, 2);
        let times = binary(BinOp::Mul, Value::Int(3), price.clone(), &at()).unwrap();
        assert_eq!(times, Value::decimal(59_97, 2));
        let total = binary(BinOp::Add, Value::Int(1), price, &at()).unwrap();
        assert_eq!(total, Value::decimal(20_99, 2));
        // Two decimals widen to the wider scale, and multiplication sums them.
        let both = binary(
            BinOp::Mul,
            Value::decimal(15, 2),
            Value::decimal(4, 2),
            &at(),
        )
        .unwrap();
        assert_eq!(both, Value::decimal(60, 4));
    }

    #[test]
    fn absence_propagates_instead_of_becoming_a_zero() {
        for op in [BinOp::Add, BinOp::Gt, BinOp::And, BinOp::Eq] {
            let result = binary(op, Value::Missing, Value::Int(1), &at()).unwrap();
            assert!(result.is_missing(), "{op:?} turned absence into {result}");
        }
    }

    #[test]
    fn a_guard_that_cannot_be_decided_is_a_failed_guard() {
        // Absence must not read as `false` (which would let an unrecorded fact pass silently) and must not
        // read as an engine fault either: the caller's precondition simply was not met.
        let trap = decide(&Value::Missing, &at(), "TX.GUARD").unwrap_err();
        assert_eq!(trap.kind, Kind::GuardFailed);
        assert!(!decide(&Value::Bool(false), &at(), "TX.GUARD").unwrap());
        let trap = decide(&Value::Int(1), &at(), "TX.GUARD").unwrap_err();
        assert_eq!(trap.kind, Kind::TypeMismatch);
    }

    #[test]
    fn comparing_unlike_facts_is_refused_rather_than_answered() {
        let trap = binary(BinOp::Gt, Value::Int(1), Value::text("x"), &at()).unwrap_err();
        assert_eq!(trap.kind, Kind::TypeMismatch);
        assert!(trap.detail.contains("cannot combine"), "{}", trap.detail);
        // Mixed numbers are comparable, because scale is not kind.
        assert_eq!(
            binary(BinOp::Ge, Value::Int(2), Value::decimal(1_50, 2), &at()).unwrap(),
            Value::Bool(true)
        );
    }

    #[test]
    fn integer_overflow_traps_instead_of_wrapping() {
        let trap = binary(BinOp::Add, Value::Int(i64::MAX), Value::Int(1), &at()).unwrap_err();
        assert_eq!(trap.kind, Kind::Arithmetic);
        let trap = binary(BinOp::Mod, Value::Int(7), Value::Int(0), &at()).unwrap_err();
        assert_eq!(trap.kind, Kind::Arithmetic);
    }

    #[test]
    fn division_always_says_how_it_rounds() {
        // `/` is refused even though it is a legal `BinOp` in the enum, so a hand-written or
        // future-emitted program cannot sneak an unrounded division past the checker.
        let trap = binary(BinOp::Div, Value::Int(1), Value::Int(3), &at()).unwrap_err();
        assert_eq!(trap.kind, Kind::Arithmetic);
        let rounded = apply(Func::Div, vec![number(1), number(3), number(2)], &at()).unwrap();
        assert_eq!(rounded, Cell::Scalar(Value::decimal(33, 2)));
        let truncated = apply(Func::DivDown, vec![number(2), number(3), number(2)], &at()).unwrap();
        assert_eq!(truncated, Cell::Scalar(Value::decimal(66, 2)));
        let trap = apply(Func::Div, vec![number(1), number(0), number(2)], &at()).unwrap_err();
        assert_eq!(trap.kind, Kind::Arithmetic);
    }

    #[test]
    fn sum_of_nothing_is_zero_at_the_declared_scale() {
        let field = SymbolId(0x0000_0000_0000_0001);
        let empty = Cell::Column {
            field,
            item: Type::Decimal(2),
            values: Vec::new(),
        };
        let sum = apply(Func::Sum, vec![empty], &at()).unwrap();
        assert_eq!(sum, Cell::Scalar(Value::decimal(0, 2)));
        assert!(
            Type::Decimal(2).assigns(sum.scalar().unwrap()),
            "an empty total still fits the property it is written to"
        );
    }

    #[test]
    fn sum_refuses_a_hole_in_the_collection() {
        let column = Cell::Column {
            field: SymbolId(0x0000_0000_0000_0001),
            item: Type::Int,
            values: vec![Value::Int(3), Value::Missing],
        };
        let trap = apply(Func::Sum, vec![column], &at()).unwrap_err();
        assert_eq!(trap.kind, Kind::TypeMismatch);
        assert!(trap.detail.contains("coalesce"), "{}", trap.detail);
    }

    #[test]
    fn a_set_of_instances_is_not_a_column_of_values() {
        // `count(bought)` is legal and `sum(bought)` is not: summing identities is not a business answer.
        let unit = SymbolId(0x0000_0000_0000_00aa);
        let set = Cell::Set(vec![ObjId::new(unit, 1), ObjId::new(unit, 2)]);
        assert_eq!(
            apply(Func::Count, vec![set.clone()], &at()).unwrap(),
            Cell::Scalar(Value::Int(2))
        );
        assert_eq!(
            apply(Func::Exists, vec![Cell::Set(Vec::new())], &at()).unwrap(),
            Cell::Scalar(Value::Bool(false))
        );
        let trap = apply(Func::Sum, vec![set.clone()], &at()).unwrap_err();
        assert_eq!(trap.kind, Kind::TypeMismatch);
        let trap = apply(Func::Contains, vec![set, number(1)], &at()).unwrap_err();
        assert!(trap.detail.contains("name a field"), "{}", trap.detail);
    }

    #[test]
    fn coalesce_and_is_set_keep_absence_visible() {
        let missing = Cell::Scalar(Value::Missing);
        assert_eq!(
            apply(Func::Coalesce, vec![missing.clone(), number(7)], &at()).unwrap(),
            Cell::Scalar(Value::Int(7))
        );
        assert_eq!(
            apply(
                Func::Coalesce,
                vec![missing.clone(), missing.clone()],
                &at()
            )
            .unwrap(),
            Cell::Scalar(Value::Missing),
            "coalesce of only absences is absence, not a zero"
        );
        assert_eq!(
            apply(Func::IsSet, vec![missing], &at()).unwrap(),
            Cell::Scalar(Value::Bool(false))
        );
        assert_eq!(
            apply(Func::IsSet, vec![number(0)], &at()).unwrap(),
            Cell::Scalar(Value::Bool(true)),
            "a stored zero is present"
        );
    }

    #[test]
    fn indexing_past_the_end_is_absence_and_below_it_is_an_error() {
        let list = Cell::Scalar(Value::List(vec![Value::Int(4)].into()));
        assert_eq!(
            index(list.clone(), Value::Int(3), &at(), "LOG.AT").unwrap(),
            Value::Missing
        );
        assert_eq!(
            index(list, Value::Int(-1), &at(), "LOG.AT")
                .unwrap_err()
                .kind,
            Kind::Arithmetic
        );
    }

    #[test]
    fn the_write_validates_the_declaration_not_the_convenience() {
        let declared = Type::Decimal(2);
        assert!(fits(&declared, &Value::decimal(10_00, 2), &at(), "MEM.STORE").is_ok());
        let trap = fits(&declared, &Value::Int(10), &at(), "MEM.STORE").unwrap_err();
        assert_eq!(trap.kind, Kind::TypeMismatch);
        assert!(trap.detail.contains("decimal(2)"), "{}", trap.detail);
        // Absence says so in its own words rather than reporting a type tag nobody wrote.
        let trap = fits(&declared, &Value::Missing, &at(), "MEM.STORE").unwrap_err();
        assert!(trap.detail.contains("absence"), "{}", trap.detail);
    }

    #[test]
    fn a_declared_range_is_enforced_when_the_value_arrives() {
        let min = Value::Int(0);
        let max = Value::Int(999);
        assert!(bounded(Some(&min), Some(&max), &Value::Int(5), &at(), "MEM.STORE").is_ok());
        let trap = bounded(
            Some(&min),
            Some(&max),
            &Value::Int(1000),
            &at(),
            "MEM.STORE",
        )
        .unwrap_err();
        assert_eq!(trap.kind, Kind::ConstraintViolated);
        assert!(trap.detail.contains("maximum"), "{}", trap.detail);
    }

    #[test]
    fn text_measures_and_searches_in_bytes_like_its_bound() {
        assert_eq!(
            apply(Func::Len, vec![Cell::Scalar(Value::text("café"))], &at()).unwrap(),
            Cell::Scalar(Value::Int(5)),
            "`text(5)` bounds bytes, so len must agree with it"
        );
        assert_eq!(
            apply(
                Func::StartsWith,
                vec![
                    Cell::Scalar(Value::text("ABC-1")),
                    Cell::Scalar(Value::text("ABC"))
                ],
                &at()
            )
            .unwrap(),
            Cell::Scalar(Value::Bool(true))
        );
        assert_eq!(
            apply(
                Func::Contains,
                vec![
                    Cell::Column {
                        field: SymbolId(1),
                        item: Type::Int,
                        values: vec![Value::Int(1), Value::Int(2)],
                    },
                    number(2)
                ],
                &at()
            )
            .unwrap(),
            Cell::Scalar(Value::Bool(true))
        );
    }

    #[test]
    fn min_and_max_land_on_the_wider_declared_scale() {
        let max = apply(
            Func::Max,
            vec![number(3), Cell::Scalar(Value::decimal(2_50, 2))],
            &at(),
        )
        .unwrap();
        assert_eq!(max, Cell::Scalar(Value::decimal(3_00, 2)));
    }

    #[test]
    fn a_program_with_the_wrong_operand_count_is_refused() {
        // The compiler cannot emit this, but a hand-built program can, and reading the next instruction's
        // operand as this call's second argument is the quietest possible bug.
        let trap = apply(Func::Abs, vec![number(1), number(2)], &at()).unwrap_err();
        assert_eq!(trap.kind, Kind::TypeMismatch);
        assert!(trap.detail.contains("takes 1"), "{}", trap.detail);
        let trap = apply(
            Func::Coalesce,
            vec![
                number(1),
                number(2),
                number(3),
                number(4),
                number(5),
                number(6),
                number(7),
                number(8),
                number(9),
            ],
            &at(),
        )
        .unwrap_err();
        assert!(trap.detail.contains("2..8"), "{}", trap.detail);
    }
}
