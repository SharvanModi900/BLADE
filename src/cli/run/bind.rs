//! Resolving the command line's words into the identities and values the plan binds.
//!
//! Who is asking, which operation was named, and what each `name=value` means against the declaration that
//! owns it — all decided before an activation exists, so a mistake here is a bad command line (exit `2`)
//! rather than a verdict the engine reached. `ui --press` reaches the same three answers through the same
//! rules, which is why these live apart from the flow that runs one call.

use crate::cli::CliError;
use crate::definition::ir::{Mode, OperationIr};
use crate::execution::{Caller, Runtime};
use crate::identity::SymbolId;
use crate::memory::Binding;
use crate::value::Value;
use crate::value::literal;

use super::{Args, Invocation};

/// Who is asking, as the definition spells those names.
///
/// The command line's names, not the plan's identities: `ui --press` asks the same question about the same
/// `--as` list, and two callers that each decided what an unknown capability costs would say it in two ways.
pub(crate) fn bind_caller(
    json: bool,
    runtime: &Runtime,
    capabilities: &[&str],
) -> Result<Caller, CliError> {
    let mut held = Vec::with_capacity(capabilities.len());
    for name in capabilities {
        held.push(runtime.capability(name).ok_or_else(|| {
            CliError::new(
                json,
                format!(
                    "'{}' declares no capability named '{name}'",
                    runtime.ir.app.name
                ),
            )
        })?);
    }
    // An empty list is not "holds everything": it is the anonymous caller, and the plan's own `CAP.CHECK`
    // is what decides that it refuses one.
    Ok(Caller::holding(held))
}

/// Turn `name=value` into the identities and values the plan binds, checking each against the declaration
/// that owns it.
///
/// A name that is not an input is reported here rather than by the runtime because only the CLI knows what
/// *was* declared, and "no argument named 'qty'" without that list sends a person back to the definition
/// file. The runtime re-checks the same rule; this is the friendlier half of one decision, not a second one.
pub(super) fn bind_arguments<'a>(
    json: bool,
    runtime: &Runtime,
    invocation: &'a Invocation<'a>,
) -> Result<(SymbolId, Args<'a>), CliError> {
    let id = runtime.operation(invocation.operation).ok_or_else(|| {
        let declared = runtime
            .ir
            .operations
            .iter()
            .map(|operation| &*operation.name)
            .collect::<Vec<_>>()
            .join(", ");
        CliError::new(
            json,
            format!(
                "'{}' declares no operation named '{}'. It declares: {declared}",
                runtime.ir.app.name, invocation.operation
            ),
        )
    })?;
    let operation = runtime
        .ir
        .operation(id)
        .expect("an operation found by name is in the list");
    debug_assert_eq!(operation.id, id, "and it is the one the name resolved to");
    let arguments = bind_inputs(
        json,
        runtime,
        id,
        invocation.operation,
        &invocation.arguments,
    )?;
    Ok((id, arguments))
}

/// Bind `name=value` to one already-resolved operation.
///
/// Split from [`bind_arguments`] because `ui --press` resolves the operation from a view's button rather than from
/// a word on the command line, and a second spelling of these five rules — typable, single, declared, correctly
/// typed — is five chances for the two commands to refuse the same call differently. `spelled` is the name the
/// caller used, which is what each refusal quotes.
pub(crate) fn bind_inputs<'a>(
    json: bool,
    runtime: &Runtime,
    plan: SymbolId,
    spelled: &str,
    given: &[&'a str],
) -> Result<Args<'a>, CliError> {
    let operation = runtime
        .ir
        .operation(plan)
        .expect("a plan reached through an operation identity");

    // A required argument whose type has no textual form makes the call impossible to express here, and
    // saying so before anything runs beats reporting that a required argument is missing.
    for input in &operation.inputs {
        if input.required && !literal::is_typable(&input.type_) {
            return Err(CliError::new(
                json,
                format!(
                    "'{spelled}' requires '{}', and a {} cannot be given on a command line",
                    input.name,
                    input.type_.label()
                ),
            ));
        }
    }

    let mut named: Vec<(&'a str, &'a str)> = Vec::with_capacity(given.len());
    for text in given {
        let (name, raw) = text.split_once('=').ok_or_else(|| {
            CliError::new(
                json,
                format!("'{text}' is not an argument; an argument is written name=value"),
            )
        })?;
        if named.iter().any(|(previous, _)| *previous == name) {
            return Err(CliError::new(
                json,
                format!(
                    "'{name}' was given more than once, and one of them would be silently ignored"
                ),
            ));
        }
        named.push((name, raw));
    }

    let mut arguments: Args<'a> = Vec::with_capacity(named.len());
    for &(name, raw) in &named {
        let input = operation
            .inputs
            .iter()
            .find(|input| &*input.name == name)
            .ok_or_else(|| {
                CliError::new(
                    json,
                    format!(
                        "'{spelled}' takes no argument named '{name}'; it declares {}",
                        inputs_of(operation)
                    ),
                )
            })?;
        let value = literal::from_text(&input.type_, raw).map_err(|why| {
            CliError::new(
                json,
                format!(
                    "'{name}' of '{spelled}' is a {}: {why}",
                    input.type_.label()
                ),
            )
        })?;
        arguments.push((name, value));
    }
    Ok(arguments)
}

fn inputs_of(operation: &OperationIr) -> String {
    if operation.inputs.is_empty() {
        return "nothing".to_string();
    }
    operation
        .inputs
        .iter()
        .map(|input| format!("{}: {}", input.name, input.type_.label()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether the definition allows this call to be named by a key.
///
/// Two halves, both the author's to decide. `mode` says whether there is an effect to keep from happening
/// twice — a query has none — and `idempotent` says whether repeating it would be one fact or two, which is a
/// business question that `add_stock`'s doc answers by refusing it. A key the declaration rejects is a mistake
/// in the command line, so it exits `2` like an unknown operation rather than reporting a verdict the engine
/// never reached.
pub(super) fn bind_key(
    json: bool,
    runtime: &Runtime,
    invocation: &Invocation<'_>,
    plan: SymbolId,
) -> Result<(), CliError> {
    let Some(key) = invocation.key else {
        return Ok(());
    };
    let operation = runtime
        .ir
        .operation(plan)
        .expect("the plan was resolved from a declared operation");
    if operation.mode != Mode::Command {
        return Err(CliError::new(
            json,
            format!(
                "'{}' is a query, so '--key {key}' has no effect to keep from happening twice",
                invocation.operation
            ),
        ));
    }
    if !operation.idempotent {
        return Err(CliError::new(
            json,
            format!(
                "'{}' does not declare itself idempotent, so '--key {key}' is refused: whether the same call \
                 twice is one fact or two is the definition's decision, not the command line's",
                invocation.operation
            ),
        ));
    }
    Ok(())
}

/// The call's arguments as the log stores them: one entry per declared input, in declaration order.
///
/// The command line's order is whoever typed it's, and two spellings of one request have to claim one key —
/// otherwise `sku=MUG-1 quantity=2` and `quantity=2 sku=MUG-1` are two requests, and the retry a key exists for
/// arrives as a `UAR055` about a caller who did nothing wrong.
pub(super) fn declared(
    runtime: &Runtime,
    plan: SymbolId,
    arguments: &[(&str, Value)],
) -> Vec<Binding> {
    let Some(operation) = runtime.ir.operation(plan) else {
        return Vec::new();
    };
    operation
        .inputs
        .iter()
        .filter_map(|input| {
            arguments
                .iter()
                .find(|(name, _)| *name == &*input.name)
                .map(|(_, value)| (input.id, value.clone()))
        })
        .collect()
}

/// Read a budget. A number that does not parse is a bad command line rather than a value to default:
/// quietly using the built-in limit for `--max-steps ten` would run a call the author meant to bound.
///
/// Shared with `ui` for the same reason [`unusable`](crate::cli::unusable) is: `--select ten` and
/// `--max-rows ten` are one mistake spelled twice, and the sentence it is answered with must not depend on which
/// parser caught it.
pub(crate) fn count<T>(json: bool, flag: &str, text: &str) -> Result<T, CliError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    text.parse::<T>()
        .map_err(|error| CliError::new(json, format!("'{text}' is not a valid {flag}: {error}")))
}
