# Typechecking examples

The files named `tests/typecheck_*.nu` form a focused typechecking corpus. They are adapted from
the upstream Nushell typechecking tests, especially:

- `tests/repl/test_type_check.rs`
- `tests/repl/test_custom_commands.rs`
- `tests/repl/test_signatures.rs`

They are intentionally smaller than the upstream tests and avoid depending on command execution.
The parser's snapshot test runs every file and records the inferred node types and diagnostics.

This typechecker is bidirectional, with subtyping and inference variables. It is not a classic
Hindley-Milner implementation. `typecheck_expr(node, expected)` receives a type from the context
(checking direction), infers a type from the expression (synthesis direction), and then constrains
the inferred type to be a subtype of the expected type. Generic command type parameters are
explicitly declared and instantiated with fresh inference variables at each call. There is no
Hindley-Milner-style automatic generalization of every `let` binding.

## Recommended implementation order

### 1. Expected types and scalar expressions

Start with `tests/typecheck_bidirectional.nu`.

- Literal expressions synthesize their natural types.
- A type annotation supplies an expected type to its initializer.
- `int` is accepted where `number` is expected.
- A mismatched annotation produces a diagnostic on the initializer.
- Empty collections need their element type from the expected type.

Expected diagnostics:

- `let bad_text: string = 42` is an error.
- `let bad_items: list<int> = [1, "two"]` is an error.

### 2. Collection inference

Continue with `tests/typecheck_collections.nu`.

- `[1, 2]` should infer `list<int>`.
- `[1, 2.5]` should widen to `list<number>`.
- A list of compatible records should infer their common record supertype.
- Truly disjoint element types should infer a union element type rather than `any`.
- A table should infer a type for each column.

The current typechecker still falls back to `list<any>` for disjoint list elements and does not
typecheck table nodes. Those are deliberate roadmap cases in this corpus.

### 3. Record width and field subtyping

Use `tests/typecheck_records.nu`.

A record with extra fields is a subtype of a record requiring fewer fields:

```nu
record<name: string, age: int, height: string>
    <: record<name: string, age: int>
```

The reverse is not true. In particular, the `missing_age` and `missing_name` calls must fail. The
second example guards an important edge case: after walking the sorted fields, the subtype
algorithm must verify that every required supertype field was found. Otherwise it can accept a
record when its missing field sorts after all of the provided fields.

### 4. Explicit generic commands

Use `tests/typecheck_generics.nu`.

At every call to a command declared with `<T>`, instantiate `T` with a fresh inference variable.
Arguments tighten its lower bound and the declared output type carries the solved variable to the
call result. Two calls to `identity` must not share the same inference variable.

Because this type system has unions, `same-type 1 "two"` may infer `T` as
`oneof<int, string>`. Requiring the result to be `int` makes the constraints inconsistent and must
produce an error.

### 5. Command arguments

Use `tests/typecheck_commands.nu`.

This covers required and optional positional parameters, typed flags, boolean switches, defaults,
and rest parameters. It is adapted from upstream custom-command tests. A complete checker should
consume the resolver's bound-argument information instead of comparing the raw call parts with the
raw parameter list positionally.

Expected typechecker diagnostics:

- `add "one" 2` has the wrong type for `x`.
- `configure --count "many"` has the wrong flag value type.
- `collect-names "alice" 2` has the wrong rest-item type.

Missing required arguments are rejected by the resolver before the typechecker runs, so they are
covered by resolver tests rather than this file.

### 6. Pipeline signatures and overloads

Use `tests/typecheck_pipelines.nu` last.

For each pipeline element, synthesize the preceding element's output type and select a compatible
input/output pair from the next command's signature. The selected pair determines the next output
type. Do not simply union every declared output.

Expected diagnostics:

- `"not an int" | int-to-string` has no compatible signature.
- `true | overloaded` has no compatible signature.
- `wrong-body` declares an `int` output but its body returns `string`.

### 7. Variable propagation and scopes

Use `tests/typecheck_variables.nu`.

This file follows types through initializer expressions, variable-to-variable assignments,
annotations, branches, loop bindings, and shadowed names. Each variable reference should use the
type of the `VarId` selected by the resolver, not the type of another variable with the same text.

### 8. Operators

Use `tests/typecheck_operators.nu`.

Each operator supplies expectations to its operands and synthesizes a result type. The examples
cover numeric and string addition, numeric promotion, comparisons, equality, boolean operators,
membership, regular-expression matching, and list append. The invalid examples are useful for
checking both error placement and recovery.

### 9. Control flow

Use `tests/typecheck_control_flow.nu`.

This covers branch joins, `if` without `else`, boolean loop conditions, `for` item inference, and
match-arm result unions. A loop body is checked as a statement context, while an `if` or `match`
used as an initializer must synthesize a value type.

### 10. Closures

Use `tests/typecheck_closures.nu`.

Typed closure parameters should constrain the body. Untyped parameters and closure input/output
signatures are still roadmap items in the current implementation. The invalid closure demonstrates
that errors inside the closure body must not be hidden by the outer `closure` type.

### 11. Unions, `any`, and `nothing`

Use `tests/typecheck_unions.nu`.

These examples distinguish an explicitly declared union from an inferred branch union and show how
`any`, `nothing`, numeric subtyping, and single-member `oneof` types interact.

### 12. Mutation

Use `tests/typecheck_mutation.nu`.

Assignments must preserve the declared variable type. Compound assignments additionally apply the
corresponding operator rule. The current checker traverses assignments but does not yet enforce
these constraints, so the expected failures are important roadmap examples.

### 13. Nested types

Use `tests/typecheck_nested_types.nu`.

Nested lists and records exercise recursive expected-type propagation and diagnostics at inner
values. A mismatch deep inside a value should not be erased by an outer `any` fallback.

### 14. Function contracts

Use `tests/typecheck_functions.nu`.

These examples check parameter types, inferred call results, explicit output contracts, and body
validation. Argument checking and definition-body checking are separate obligations: a correct call
does not prove that the command implementation satisfies its declared output type.

## Coverage map

| Area | Example file |
| --- | --- |
| Expected-type propagation | `typecheck_bidirectional.nu` |
| Variables and scopes | `typecheck_variables.nu` |
| Lists, records, tables | `typecheck_collections.nu` |
| Nested structural types | `typecheck_nested_types.nu` |
| Record width subtyping | `typecheck_records.nu` |
| Operators | `typecheck_operators.nu` |
| Branches, loops, matches | `typecheck_control_flow.nu` |
| Closures | `typecheck_closures.nu` |
| Unions and gradual typing | `typecheck_unions.nu` |
| Mutation | `typecheck_mutation.nu` |
| Generic commands | `typecheck_generics.nu` |
| Function contracts | `typecheck_functions.nu` |
| Optional, flag, and rest arguments | `typecheck_commands.nu` |
| Pipeline signatures | `typecheck_pipelines.nu` |

## Reading the snapshots

Run:

```sh
cargo test test_node_output
```

The snapshots are useful for inspecting all inferred node types, but snapshot acceptance alone does
not establish semantic correctness. Compare diagnostics against the expectations above. A missing
expected diagnostic is just as important as an unexpected diagnostic.
