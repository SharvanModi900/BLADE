use super::*;
use crate::definition::expression::BinOp;
use crate::definition::statement::MAX_DEPTH;
use crate::identity::{ObjId, fingerprint};

fn instr(op: Op) -> Instr {
    Instr { op, at: Loc::Whole }
}

fn sym(path: &str) -> SymbolId {
    fingerprint(path)
}

/// `stock - reserved`, the shape every arithmetic program has: two pushes and one operator.
fn arithmetic() -> Vec<Instr> {
    vec![
        instr(Op::Load(sym("shop.prop.product.stock"))),
        instr(Op::Load(sym("shop.prop.product.reserved"))),
        instr(Op::Binary(BinOp::Sub)),
    ]
}

#[test]
fn a_word_survives_its_own_encoding() {
    // The layout is a contract only if the decoder is the encoder's inverse. Twelve bytes, no padding,
    // little-endian: the same program encodes identically on every host.
    let program = Program::compile(&arithmetic()).expect("a valid chain compiles");
    let bytes = program.bytes();
    assert_eq!(bytes.len(), program.steps() * Word::SIZE);
    assert_eq!(Program::decode(&bytes).unwrap(), program.words());
}

#[test]
fn a_corrupt_program_is_refused_at_the_word_that_is_wrong() {
    let program = Program::compile(&arithmetic()).unwrap();
    let mut bytes = program.bytes();
    // A partial word: the stride is fixed, so a truncated buffer cannot be a program at all.
    bytes.truncate(Word::SIZE * 2 + 5);
    assert_eq!(
        Program::decode(&bytes).unwrap_err().detail,
        "29 bytes is not a whole number of 12-byte instructions"
    );
    let mut bytes = program.bytes();
    // An opcode the ISA does not name.
    bytes[0] = 99;
    assert_eq!(
        Program::decode(&bytes).unwrap_err().detail,
        "instruction 0 is not a word this runtime can execute"
    );
    let mut bytes = program.bytes();
    // The reserved byte must be zero, so a future field is never mistaken for an old one.
    bytes[1] = 1;
    assert!(Program::decode(&bytes).is_err());
}

#[test]
fn a_producing_word_cannot_address_the_reserved_register() {
    let word = Word {
        op: Opcode::Load,
        dst: Reg::NONE,
        a: Reg::NONE,
        b: Reg::NONE,
        operand: 0,
    };
    assert_eq!(word.to_bytes()[0], Opcode::Load.tag());
    assert_eq!(
        Word::from_bytes(&word.to_bytes()),
        None,
        "a load with nowhere to put its value"
    );
    // The same word without the destination constraint decodes, so it was the register that was refused.
    let written = Word {
        dst: Reg::new(3),
        ..word
    };
    assert_eq!(Word::from_bytes(&written.to_bytes()), Some(written));
}

#[test]
fn every_opcode_is_named_by_tag_and_by_mnemonic() {
    // The tag range is the encoder's, so a new opcode that `from_tag` does not know is caught here rather
    // than by a stored program that fails to load.
    for tag in Opcode::Pin.tag()..=Opcode::Members.tag() {
        let op =
            Opcode::from_tag(tag).unwrap_or_else(|| panic!("tag {tag} is one this runtime emits"));
        assert_eq!(op.tag(), tag);
        assert!(op.mnemonic().contains('.'), "{}", op.mnemonic());
    }
    assert_eq!(Opcode::from_tag(0), None, "zero is not an opcode");
    assert_eq!(
        Opcode::from_tag(Opcode::Members.tag() + 1),
        None,
        "the set is closed: nothing beyond the last opcode is decodable"
    );
    // Only a value-producing word needs a destination, which is what the decoder asserts above.
    assert!(!Opcode::Guard.produces() && !Opcode::Commit.produces());
    assert!(Opcode::Follow.produces() && Opcode::Column.produces());
    // Six instructions exist because a body can state them. Four compute nothing, and the two that do are
    // the reads a body lives on: what a slot holds, and the row a rule named.
    assert!(
        !(Opcode::Bind.produces()
            || Opcode::Stand.produces()
            || Opcode::Branch.produces()
            || Opcode::Refuse.produces())
            && Opcode::Local.produces()
            && Opcode::Find.produces(),
        "a branch's targets live in the slots a value would use"
    );
}

#[test]
fn registers_are_numbered_once_and_the_result_is_the_last_value() {
    let program = Program::compile(&arithmetic()).unwrap();
    assert_eq!(
        program.registers(),
        3,
        "nothing is reused, so every producer is unique"
    );
    assert_eq!(program.words()[2].dst, Reg::new(2));
    assert_eq!(program.words()[2].a, Reg::new(0));
    assert_eq!(program.words()[2].b, Reg::new(1));
    assert_eq!(program.result(), Some(Reg::new(2)));
    // An instruction that consumes the last value leaves the program with no answer to hand back.
    let mut code = arithmetic();
    code.push(instr(Op::Guard));
    let guarded = Program::compile(&code).unwrap();
    assert_eq!(
        guarded.result(),
        Some(Reg::new(2)),
        "the guard took the value, so the destination slot is what the VM reads back as empty"
    );
    assert_eq!(guarded.words()[3].dst, Reg::NONE);
    // A program that computes nothing at all says so.
    assert_eq!(
        Program::compile(&[instr(Op::Begin)]).unwrap().result(),
        None,
        "a frame opening is not a value"
    );
}

#[test]
fn a_scan_inside_a_chain_records_the_set_it_narrows() {
    // `rel:bought`, `unit:purchase`, `purchase.total` — the order the dependency engine emits and the
    // reason a scan cannot mean "the whole unit" whenever a set is already in scope.
    let code = vec![
        instr(Op::Follow(sym("shop.rel.bought"))),
        instr(Op::Scan(sym("shop.unit.purchase"))),
    ];
    let program = Program::compile(&code).unwrap();
    assert_eq!(program.words()[0].dst, Reg::new(0));
    assert_eq!(
        program.words()[1].a,
        Reg::new(0),
        "the word names the followed set, so the VM decides nothing at run time"
    );
    // The same scan alone is a whole-unit read.
    let alone = Program::compile(&[instr(Op::Scan(sym("shop.unit.product")))]).unwrap();
    assert_eq!(alone.words()[0].a, Reg::NONE);
    // What the program answers is settled here too, which is how a repaint tells a table bound to a unit
    // from a field bound element without running either of them.
    assert!(program.answers_set() && alone.answers_set());
    let value = Program::compile(&arithmetic()).unwrap();
    assert!(
        !value.answers_set(),
        "two reads and a subtraction answer one value"
    );
}

#[test]
fn a_program_the_encoder_cannot_make_is_refused_before_it_runs() {
    let column_without_a_set =
        Program::compile(&[instr(Op::Column(sym("shop.prop.product.price")))]).unwrap_err();
    assert_eq!(column_without_a_set.kind, Kind::StaleImage);
    assert_eq!(column_without_a_set.op, "MEM.COLUMN");
    assert!(
        column_without_a_set.detail.contains("no set is in scope"),
        "{}",
        column_without_a_set.detail
    );
    // A set is not a scalar: `MEM.STORE` writes one value, and the encoder knows the difference.
    let shaped_wrong = Program::compile(&[
        instr(Op::Scan(sym("shop.unit.product"))),
        instr(Op::Store(sym("shop.prop.product.stock"))),
    ])
    .unwrap_err();
    assert_eq!(shaped_wrong.op, "MEM.STORE");
    assert!(
        shaped_wrong.detail.contains("expected a value"),
        "{shaped_wrong}"
    );
    // An argument count the function's own arity forbids cannot be executed by either machine.
    let too_many = Program::compile(&[
        instr(Op::Constant(Value::Int(1))),
        instr(Op::Constant(Value::Int(2))),
        instr(Op::Apply {
            func: Func::Sum,
            args: 2,
        }),
    ])
    .unwrap_err();
    assert_eq!(too_many.op, "LOG.CALL");
    assert!(too_many.detail.contains("arity"), "{too_many}");
    // Nothing on the stack to consume.
    assert_eq!(
        Program::compile(&[instr(Op::Negate)]).unwrap_err().op,
        "LOG.NEG"
    );
}

#[test]
fn a_variadic_call_carries_every_source_it_was_written_with() {
    // `coalesce(a, b)`: the two source slots of a word cannot hold a call with more arguments, which is
    // why the operand pool — and not the word — records them.
    let code = vec![
        instr(Op::Load(sym("shop.prop.product.price"))),
        instr(Op::Constant(Value::Int(0))),
        instr(Op::Apply {
            func: Func::Coalesce,
            args: 2,
        }),
    ];
    let program = Program::compile(&code).unwrap();
    let word = program.words()[2];
    assert_eq!(word.a, Reg::NONE, "the sources live in the operand");
    match program.operand(word.operand).unwrap() {
        Operand::Call { func, sources } => {
            assert_eq!(*func, Func::Coalesce);
            assert_eq!(
                sources,
                &[Reg::new(0), Reg::new(1)],
                "in the order they were written"
            );
        }
        other => panic!("a call word must carry its call operand, got {other:?}"),
    }
}

#[test]
fn each_operand_kind_is_reachable_by_index() {
    // One pool, one index per word: a fixed-size instruction is what lets the VM fetch without decoding.
    let code = vec![
        instr(Op::Pin(sym("shop.op.add_stock"))),
        instr(Op::Constant(Value::text("MUG-1"))),
        instr(Op::Check(sym("shop.cap.clerk"))),
        instr(Op::Verify(Observer::Constraint(sym(
            "shop.constraint.stock_covers_reservation",
        )))),
        instr(Op::Negate),
        instr(Op::Load(sym("shop.prop.product.stock"))),
        instr(Op::Constant(Value::Int(0))),
        instr(Op::Binary(BinOp::Ge)),
    ];
    let program = Program::compile(&code).unwrap();
    let kinds: Vec<_> = program
        .words()
        .iter()
        .map(|word| match program.operand(word.operand) {
            Some(Operand::None) => "none",
            Some(Operand::Symbol(_)) => "symbol",
            Some(Operand::Constant(_)) => "constant",
            Some(Operand::Binary(_)) => "binary",
            Some(Operand::Call { .. }) => "call",
            Some(Operand::Watch(_)) => "watch",
            None => "outside the pool",
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "symbol", "constant", "symbol", "watch", "none", "symbol", "constant", "binary"
        ]
    );
    assert!(
        program
            .words()
            .iter()
            .all(|word| program.operand(word.operand).is_some()),
        "no word points outside the pool"
    );
    assert_eq!(program.columns(), &[] as &[(SymbolId, Reg)]);
}

#[test]
fn a_column_projection_is_recorded_as_a_declared_output() {
    let program = Program::compile(&[
        instr(Op::Scan(sym("shop.unit.product"))),
        instr(Op::Column(sym("shop.prop.product.sku"))),
        instr(Op::Column(sym("shop.prop.product.price"))),
    ])
    .unwrap();
    // Both columns project the same scan, which is why the set survives the first one.
    assert_eq!(
        program.columns(),
        &[
            (sym("shop.prop.product.sku"), Reg::new(1)),
            (sym("shop.prop.product.price"), Reg::new(2)),
        ]
    );
    assert_eq!(program.words()[1].a, program.words()[2].a);
    assert_eq!(
        program.result(),
        Some(Reg::new(2)),
        "the last thing computed is the answer"
    );
}

// ---- what a body adds: the checks `compile` exists to make ----

fn stock() -> SymbolId {
    sym("shop.prop.product.stock")
}

fn product() -> SymbolId {
    sym("shop.unit.product")
}

fn row() -> SymbolId {
    sym("shop.local.row")
}

fn yes() -> Instr {
    instr(Op::Constant(Value::Bool(true)))
}

fn if_ready(to_else: u16, to_end: u16) -> Instr {
    instr(Op::Branch { to_else, to_end })
}

/// `if ready then stock := 7 else stock := 9 end` — each arm balanced, the join past both.
fn balanced() -> Vec<Instr> {
    vec![
        yes(),
        if_ready(4, 6),
        instr(Op::Constant(Value::Int(7))),
        instr(Op::Store(stock())),
        instr(Op::Constant(Value::Int(9))),
        instr(Op::Store(stock())),
    ]
}

/// `depth` branches, each inside the previous one's `then` arm, each with both arms empty at the bottom.
fn nested(depth: usize) -> Vec<Instr> {
    fn arms_of(code: &mut Vec<Instr>, depth: usize) {
        code.push(yes());
        let head = code.len();
        code.push(instr(Op::Begin));
        if depth > 1 {
            arms_of(code, depth - 1);
        }
        let join = code.len() as u16;
        code[head] = if_ready(join, join);
    }
    let mut code = Vec::new();
    arms_of(&mut code, depth);
    code
}

#[test]
fn a_branch_carries_both_boundaries_in_the_slots_a_value_would_use() {
    let program = Program::compile(&balanced()).unwrap();
    let word = program.words()[1];
    assert_eq!(word.op, Opcode::Branch);
    assert_eq!(word.a, Reg::new(0), "the condition it consumed");
    assert_eq!(
        word.dst,
        Reg::new(4),
        "the else arm starts at instruction 4"
    );
    assert_eq!(
        word.b,
        Reg::new(6),
        "and both arms meet past the end of the code"
    );
    assert_eq!(word.operand, 0, "a branch needs nothing from the pool");
    // The targets are part of the twelve-byte layout, which is what a stored-and-reloaded program needs.
    assert_eq!(Program::decode(&program.bytes()).unwrap(), program.words());
    // Arms that do nothing are legal here and merely useless in a definition.
    let empty = vec![yes(), if_ready(2, 2)];
    assert_eq!(Program::compile(&empty).unwrap().steps(), 2);
}

#[test]
fn an_arm_that_holds_a_value_is_refused_because_the_other_arm_never_got_it_a_register() {
    let mut code = balanced();
    // The `then` arm ends with two values on the stack instead of none.
    code[3] = instr(Op::Constant(Value::Int(8)));
    let trap = Program::compile(&code).unwrap_err();
    assert_eq!(trap.kind, Kind::StaleImage);
    assert_eq!(trap.op, "LOG.BRANCH");
    assert!(
        trap.detail.contains(
            "its then arm ends with 2 value(s) on the stack where the branch began with 0"
        ),
        "{}",
        trap.detail
    );
    assert!(
        trap.detail.contains("LOG.BIND"),
        "the message has to say what to do instead: {}",
        trap.detail
    );
    // The same rule on the other side, and it is stated per arm rather than as a difference between them:
    // two arms leaving one value each in two different registers is still unrepresentable.
    let mirrored = vec![
        yes(),
        if_ready(4, 7),
        instr(Op::Constant(Value::Int(7))),
        instr(Op::Store(stock())),
        instr(Op::Constant(Value::Int(9))),
        instr(Op::Constant(Value::Int(8))),
        instr(Op::Store(stock())),
    ];
    let trap = Program::compile(&mirrored).unwrap_err();
    assert!(
        trap.detail.contains("its else arm ends with 1 value(s)"),
        "{}",
        trap.detail
    );
}

#[test]
fn two_arms_may_bind_one_slot_only_to_one_shape() {
    // The `then` arm holds a count in `row`; the `else` arm holds the whole product set there.
    let code = vec![
        yes(),
        if_ready(4, 6),
        instr(Op::Constant(Value::Int(2))),
        instr(Op::Bind(row())),
        instr(Op::Scan(product())),
        instr(Op::Bind(row())),
    ];
    let trap = Program::compile(&code).unwrap_err();
    assert_eq!(trap.op, "LOG.BRANCH");
    assert!(
        trap.detail
            .contains("holds a value in one arm and a set in the other"),
        "{}",
        trap.detail
    );
    // One arm binds and the other does not, which the join answers by retiring the name rather than by
    // refusing the branch: a body may well create a row in only one arm. The fault belongs to the
    // instruction that still asks for the name, and that is the guard the straight-line walk applies.
    let lopsided = vec![
        yes(),
        if_ready(4, 6),
        instr(Op::Scan(product())),
        instr(Op::Bind(row())),
        instr(Op::Constant(Value::Int(9))),
        instr(Op::Store(stock())),
        instr(Op::Local(row())),
    ];
    let trap = Program::compile(&lopsided).unwrap_err();
    assert_eq!(trap.op, "LOG.LOCAL");
    assert!(
        trap.detail.contains("no LOG.BIND has named"),
        "{}",
        trap.detail
    );
    // Both arms binding the same name to the same shape is the case a body is written for, and the
    // registers behind it differ — which is exactly why the check is about names.
    let same = vec![
        yes(),
        if_ready(4, 6),
        instr(Op::Scan(product())),
        instr(Op::Bind(row())),
        instr(Op::Scan(sym("shop.unit.purchase"))),
        instr(Op::Bind(row())),
    ];
    let program = Program::compile(&same).unwrap();
    // Each arm is allocated its own registers, so an arm that never runs still leaves numbers behind.
    assert_eq!(
        program.registers(),
        3,
        "the condition and one scan per arm, numbered once each"
    );
}

#[test]
fn arms_that_stand_on_different_rows_move_the_refusal_to_the_write() {
    let mug = Value::Ref(ObjId::new(product(), 7));
    // One arm stands on the product it found; the other leaves the focus where the call put it, and a write
    // after the join cannot say which row it means. Refusing the *branch* would be wrong: it is the
    // instruction that needs the answer which is at fault, and a body that only reads after the join (or
    // writes inside each arm) is sound. `Standing::Split` is how the walk records that it no longer knows.
    let uneven = vec![
        yes(),
        if_ready(4, 6),
        instr(Op::Constant(mug.clone())),
        instr(Op::Stand(product())),
        instr(Op::Constant(Value::Int(1))),
        instr(Op::Store(stock())),
        instr(Op::Constant(Value::Int(2))),
        instr(Op::Store(stock())),
    ];
    let trap = Program::compile(&uneven).unwrap_err();
    assert_eq!(trap.op, "MEM.STORE");
    assert!(
        trap.detail
            .contains("left that on a different row in each arm"),
        "{}",
        trap.detail
    );
    // The same two arms, each doing its own write, meet cleanly at the join: nothing after it has to guess.
    let inside = vec![
        yes(),
        if_ready(6, 8),
        instr(Op::Constant(mug.clone())),
        instr(Op::Stand(product())),
        instr(Op::Constant(Value::Int(1))),
        instr(Op::Store(stock())),
        instr(Op::Constant(Value::Int(2))),
        instr(Op::Store(stock())),
    ];
    let program = Program::compile(&inside).unwrap();
    let standing = program.words()[3];
    assert_eq!(standing.a, Reg::new(1), "the reference it consumed");
    assert_eq!(standing.dst, Reg::NONE, "standing computes nothing");
    assert!(matches!(
        program.operand(standing.operand),
        Some(Operand::Symbol(id)) if *id == product()
    ));
}

#[test]
fn a_focus_both_arms_reach_survives_the_join() {
    // Both arms end standing on the same unit, so a write after the join means one thing whichever path ran
    // — which is the whole test of the rule, and the reason the join compares rather than withdraws.
    let mug = Value::Ref(ObjId::new(product(), 7));
    let even = vec![
        yes(),
        if_ready(4, 6),
        instr(Op::Constant(mug.clone())),
        instr(Op::Stand(product())),
        instr(Op::Constant(mug.clone())),
        instr(Op::Stand(product())),
        instr(Op::Constant(Value::Int(3))),
        instr(Op::Store(stock())),
    ];
    let program = Program::compile(&even).unwrap();
    assert_eq!(program.words()[7].op, Opcode::Store);
    // Reading a field of the row both arms reached needs no restatement either: the focus crossed the join,
    // which is what lets a body find a row in an arm and then work on it.
    let reads = vec![
        yes(),
        if_ready(4, 6),
        instr(Op::Constant(mug.clone())),
        instr(Op::Stand(product())),
        instr(Op::Constant(mug)),
        instr(Op::Stand(product())),
        instr(Op::Load(stock())),
    ];
    assert_eq!(
        Program::compile(&reads).unwrap().words()[6].op,
        Opcode::Load
    );
}

#[test]
fn a_target_must_be_forward_and_inside_the_branch_that_holds_it() {
    for (to_else, to_end) in [(0, 6), (4, 3), (4, 99), (9, 9)] {
        let mut code = balanced();
        code[1] = if_ready(to_else, to_end);
        let trap = Program::compile(&code).unwrap_err();
        assert_eq!(
            trap.kind,
            Kind::StaleImage,
            "{to_else}/{to_end} was accepted"
        );
        assert_eq!(trap.op, "LOG.BRANCH");
        assert!(
            trap.detail.contains("is not two arms"),
            "{to_else}/{to_end}: {}",
            trap.detail
        );
    }
    // An inner branch that reaches past the outer one's join is crossing rather than nested, and the
    // message names the arms it was measured against.
    let crossing = vec![
        yes(),
        if_ready(6, 8), // outer: then arm [2..6), else arm [6..8)
        yes(),
        if_ready(5, 9), // inner: stands at 4, inside an arm that ends at 6
        instr(Op::Constant(Value::Int(1))),
        instr(Op::Store(stock())),
        instr(Op::Constant(Value::Int(2))),
        instr(Op::Store(stock())),
    ];
    let trap = Program::compile(&crossing).unwrap_err();
    assert!(
        trap.detail
            .contains("inside the 2 instructions it belongs to"),
        "{}",
        trap.detail
    );
}

#[test]
fn branches_nest_as_deep_as_a_body_can_state_and_no_deeper() {
    // The same bound the checker states as `UAR509`, so the artifact cannot out-argue the definition.
    Program::compile(&nested(MAX_DEPTH)).expect("a body may state this many ifs");
    let trap = Program::compile(&nested(MAX_DEPTH + 1)).unwrap_err();
    assert_eq!(trap.op, "LOG.BRANCH");
    assert!(trap.detail.contains("branches nest"), "{}", trap.detail);
    assert!(
        trap.detail.contains(&MAX_DEPTH.to_string()),
        "{}",
        trap.detail
    );
}

#[test]
fn a_bound_slot_hands_back_the_shape_it_was_bound_with() {
    // `row` holds the scan's set, so a column may still be taken across it after the name was bound. If
    // `LOG.BIND` flattened its slot to "a value", this program would be refused for want of a set.
    let code = vec![
        instr(Op::Scan(product())),
        instr(Op::Bind(row())),
        instr(Op::Local(row())),
        instr(Op::Column(sym("shop.prop.product.sku"))),
    ];
    let program = Program::compile(&code).unwrap();
    assert_eq!(
        program.columns(),
        &[(sym("shop.prop.product.sku"), Reg::new(2))]
    );
    assert_eq!(program.words()[2].dst, Reg::new(1), "the read of the slot");
    assert!(Opcode::Local.produces());
    assert_eq!(
        program.result(),
        Some(Reg::new(2)),
        "the column taken across it is the answer"
    );
    // Reading a name nothing bound is the artifact fault it looks like.
    let trap = Program::compile(&[instr(Op::Local(row()))]).unwrap_err();
    assert_eq!(trap.op, "LOG.LOCAL");
    assert!(
        trap.detail.contains("no LOG.BIND has named"),
        "{}",
        trap.detail
    );
    // And binding nothing has nothing to name.
    let trap = Program::compile(&[instr(Op::Bind(row()))]).unwrap_err();
    assert_eq!(trap.op, "LOG.BIND");
    assert!(
        trap.detail.contains("the program has none"),
        "{}",
        trap.detail
    );
}

#[test]
fn a_refusal_needs_no_operand_but_a_branch_needs_a_bool_shaped_one() {
    // `LOG.REFUSE` ends the call from the pool's literal alone, so it has no register at all.
    let code = vec![
        yes(),
        instr(Op::Refuse(Value::text("stock is already covered"))),
    ];
    let program = Program::compile(&code).unwrap();
    let word = program.words()[1];
    assert_eq!(word.a, Reg::NONE, "it reads nothing");
    assert_eq!(word.dst, Reg::NONE, "and writes nothing");
    assert!(matches!(
        program.operand(word.operand),
        Some(Operand::Constant(Value::Text(_)))
    ));
    // A branch's condition is consumed like a guard's: no value, and the register it needed is gone.
    let trap = Program::compile(&[if_ready(2, 2)]).unwrap_err();
    assert_eq!(trap.op, "LOG.BRANCH");
    assert!(
        trap.detail.contains("the program has none"),
        "{}",
        trap.detail
    );
}

#[test]
fn a_find_consumes_the_set_it_searched() {
    // `find row from products where product.sku = "MUG-07"` — the scan, the key, the narrowing, then the
    // name it is kept under. Both operands are spent: the row a find answers is read again by the next
    // statement through its slot, and a set still on the stack would be a value only one arm of an `if`
    // left behind.
    let code = vec![
        instr(Op::Scan(product())),
        instr(Op::Constant(Value::text("MUG-07"))),
        instr(Op::Find(Some(sym("shop.prop.product.sku")))),
        instr(Op::Bind(row())),
    ];
    let program = Program::compile(&code).unwrap();
    let word = program.words()[2];
    assert_eq!(word.op, Opcode::Find);
    assert_eq!(word.a, Reg::new(0), "the set it searched");
    assert_eq!(word.b, Reg::new(1), "the value it searched for");
    assert_eq!(word.dst, Reg::new(2), "and the row it answered with");
    assert!(matches!(
        program.operand(word.operand),
        Some(Operand::Symbol(id)) if *id == sym("shop.prop.product.sku")
    ));
    assert_eq!(program.result(), Some(Reg::new(2)));
    // A find that states no rule searches the set alone, so it takes no key and names no field — the one
    // instruction whose operand slot legitimately holds nothing.
    let unruly = vec![instr(Op::Scan(product())), instr(Op::Find(None))];
    let program = Program::compile(&unruly).unwrap();
    let word = program.words()[1];
    assert_eq!(word.b, Reg::NONE, "it takes no key");
    assert_eq!(word.operand, NO_OPERAND, "and names no field");
    // Meeting no set is the artifact fault it looks like: the read was never declared.
    let trap = Program::compile(&[instr(Op::Find(None))]).unwrap_err();
    assert_eq!(trap.op, "MEM.FIND");
    assert!(
        trap.detail.contains("no set is in scope"),
        "{}",
        trap.detail
    );
    // And the set does not outlive the search, which is the difference between a body's step and a read
    // chain: a plan may project one scan at five fields, and a statement may not re-search a collection
    // it already narrowed to one row.
    let spent = vec![
        instr(Op::Scan(product())),
        instr(Op::Constant(Value::text("MUG-07"))),
        instr(Op::Find(Some(sym("shop.prop.product.sku")))),
        instr(Op::Column(sym("shop.prop.product.sku"))),
    ];
    let trap = Program::compile(&spent).unwrap_err();
    assert_eq!(trap.op, "MEM.COLUMN");
    assert!(
        trap.detail.contains("no set is in scope"),
        "{}",
        trap.detail
    );
}
