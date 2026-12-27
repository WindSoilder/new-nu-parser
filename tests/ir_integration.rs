use new_nu_parser::{
    compiler::Compiler, lexer::lex, parser::Parser, resolver::Resolver, runtime,
    typechecker::Typechecker,
};
use nu_protocol::{
    IntoPipelineData, PipelineData, ShellError, Signature, Span, SyntaxShape, Value,
    debugger::WithoutDebug,
    engine::{Argument, Call, Command, EngineState, Stack, StateWorkingSet},
};

fn frontend(source: &str, engine: &EngineState) -> Compiler {
    let mut compiler = Compiler::with_engine(engine);
    compiler.add_file("integration.nu", source.as_bytes());
    let (tokens, error) = lex(source.as_bytes(), 0);
    assert!(error.is_ok(), "{source}: {error:?}");
    compiler = Parser::new(compiler, tokens).parse();
    if compiler.errors.is_empty() {
        let mut resolver = Resolver::new(&compiler);
        resolver.resolve();
        compiler.merge_name_bindings(resolver.to_name_bindings());
    }
    if compiler.errors.is_empty() {
        let mut checker = Typechecker::new(&compiler);
        checker.typecheck();
        compiler.merge_types(checker.to_types());
    }
    compiler
}

fn execute(source: &str, upstream: bool, mut engine: EngineState) -> Result<Value, String> {
    let mut stack = Stack::new().collect_value();
    let result = if upstream {
        // Parse the original source independently. Our AST never enters the oracle.
        let mut ws = StateWorkingSet::new(&engine);
        let block = nu_parser::parse(&mut ws, Some("oracle.nu"), source.as_bytes(), false);
        assert!(
            ws.parse_errors.is_empty(),
            "{source}: {:?}",
            ws.parse_errors
        );
        engine.merge_delta(ws.render()).unwrap();
        nu_engine::eval_block::<WithoutDebug>(&engine, &mut stack, &block, PipelineData::empty())
            .map_err(|error| error.to_string())?
    } else {
        let compiler = frontend(source, &engine);
        assert!(
            compiler.errors.is_empty(),
            "{source}: {:?}",
            compiler.errors
        );
        runtime::evaluate(
            &compiler,
            compiler.root.unwrap(),
            &mut engine,
            &mut stack,
            PipelineData::empty(),
        )
        .map_err(|error| error.to_string())?
    };
    let value = result
        .body
        .into_value(Span::unknown())
        .map_err(|error| error.to_string())?;
    nu_protocol::process::check_exit_status_future(result.exit)
        .map_err(|error| error.to_string())?;
    value.unwrap_error().map_err(|error| error.to_string())
}

#[test]
fn assignment_ownership_and_register_reuse_match_upstream() {
    for source in [
        "def build [n: int] { mut xs = []; for i in 1..$n { $xs = $xs ++ [$i] }; $xs }; build 20",
        "let original = [1 2]; def f [arg: list] { mut xs = $arg; let copy = $xs; $xs = $xs ++ [3]; [$arg $copy $xs] }; [(f $original) $original]",
        "def f [] { mut xs = [1 2]; $xs = $xs ++ $xs; $xs }; f",
        "def f [] { mut xs = [1 2]; $xs = $xs ++ (echo $xs); $xs }; f",
        "def f [] { mut xs = [1 2]; alias read = echo $xs; $xs = $xs ++ (read); $xs }; f",
        "def f [] { mut xs = [1 2]; $xs = $xs ++ (if true { $xs } else { [] }); $xs }; f",
        "def f [] { mut n = 9; try { $n = $n // 0 } catch { 0 }; $n }; f",
        "def f [] { mut xs = [1]; try { $xs = $xs ++ [(1 // 0)] } catch { 0 }; $xs }; f",
        "mut n = 9; try { $n = $n // 0 } catch { 0 }; $n",
        "def f [x: int y: int] { ($x + $y) * (($x - $y) + ($x * $y)) }; f 9 4",
        "def f [x: int] { ($x + 1) + ($x + 2) + ($x + 3) + ($x + 4) + ($x + 5) + ($x + 6) + ($x + 7) + ($x + 8) }; f 10",
        "def f [x: int] { ($x + 1) + (1 / ($x - 2)) }; try { f 2 } catch { 99 }",
        "def f [x: int] { if $x > 0 { ($x + 1) * ($x + 2) } else { 0 } }; f 2",
        "def f [x: bool] { ($x and false) or true }; f true",
        "def f [x: int] { 1..($x + 3) }; f 2 | length",
    ] {
        let engine = runtime::default_context();
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
}

#[test]
fn proven_call_results_match_upstream_in_binary_operands() {
    for source in [
        "def double [x: int] { $x * 2 }; mut n = 0; for i in 1..20 { $n += 1 + (double $i) }; $n",
        "def f [x: int = 2 --plus: int = 3] { $x + $plus }; 1 + (f --plus 4)",
        "def f [...rest: int] { $rest }; [1] ++ (f 2 3)",
        "def f [x: int] { (($x * 2)) }; 1 + ((f 3))",
        "def yes [x: bool] { not $x }; true and (yes false)",
        "def bad [x: int] { 1 / $x }; false and ((bad 0) == 2)",
        "def bad [x: int] { 1 / $x }; try { 1 + (bad 0) } catch { 7 }",
        "def identity [x] { $x }; try { 1 + (identity 'a') } catch { 8 }",
        "def f [x: int] { $x * 2 }; alias a = f; 1 + (a 3)",
        "def f [x: int]: int -> int { $x * 2 }; 1 + (2 | f 3)",
        "def f [x: int] { return ($x * 2) }; 1 + (f 3)",
        "def f [x: int] { $x * 2 }; def outer [x: int] { try { 1 + (f $x) } finally { 0 } }; outer 3",
        "def printf [x: int] { $x * 2 }; 'a' + (^printf '%s' 'b' | into string)",
        "def text [] { ^printf '%s' 'b' | into string }; 'a' + (text)",
        "def identity [x] { $x }; (metadata (1 + (identity 3))).span | columns",
    ] {
        let engine = runtime::default_context();
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
}

#[test]
fn parameter_moves_match_upstream_for_values_effects_and_recovery() {
    for source in [
        "def add [xs: list] { $xs ++ [1] }; add (seq 1 10)",
        "def f [x: int = 4 --count: int = 2 ...rest: int] { [$x $count $rest] }; f --count 3 8 9 10",
        "def f [x: int] { if true { return $x }; 0 }; f 3",
        "def f [x: int] { try { let y = $x; 1 / 0 } catch { $x } }; f 3",
        "def f [x: int] { try { $x } finally { 0 } }; f 3",
        "def f [x: int] { if $x == 0 { return 1 }; f ($x - 1) }; f 3",
        "def f [x: int] { alias read = echo $x; let later = {|| read}; [(read) (do $later)] }; f 3",
        "def f [x: int] { def inner [] { $x }; def through [] { inner }; [$x (through)] }; f 3",
        "def f [x: int] { for i in 1..2 { $x }; $x }; f 3",
        "def f [x: list] { try { $x | length } catch { 99 } }; f [1 2 3]",
    ] {
        let engine = runtime::default_context();
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
}

#[test]
fn independent_upstream_parser_agrees_on_values_streams_errors_and_effects() {
    let cases = [
        r#"$"(1 | into string)""#,
        r#"$"(echo 1 | length)""#,
        r#"$"(1; 2)""#,
        r#"$"(echo "hi")""#,
        r#"$'('same quote')'"#,
        r#"$"literal \(yes\)""#,
        r##"$"(r#'a)b(c'#)""##,
        "$\"(# comment before the expression\n1 | into string)\"",
        r#"$"outer ($"inner (2)")""#,
        r#"mut n = 0; let text = $"( $n = $n + 1; $n | into string)"; [$text $n]"#,
        "1 + 2 * 3",
        "def add [\n x: int # first argument\n y: int = 2 # default\n] { $x + $y }; add 3",
        "def result []: [\n nothing\n -> int\n] { 4 }; result",
        "extern printf [\n format: string # format text\n ...args: string # extra values\n]; printf '%s' value",
        "def identity [x: record] { $x }; identity {a: 1}",
        "def identity [x: table] { $x }; identity [[a]; [1] [2]]",
        "let f = {|\n x: int # closure input\n| $x + 1}; do $f 2",
        "[1 2]\n# pipeline continuation\n| length",
        "[1 2] |\n# trailing pipe continuation\nlength",
        "let x = [1 2]\nlet y = 7\n$y",
        "[-device -recovery -1 -0.5 true null foo-bar a.b]",
        "{drm!: '2' cell-path: default}",
        "{first: '1' drm!: '2' cell-path: default}",
        "{# record comment\n cell-path: green_bold # value comment\n}",
        "@example 'works' { f } --result 1\nexport def f [] { 1 }; f",
        "mut n = 0; for i in 1..4 { if $i == 2 { continue }; $n += $i }; $n",
        "mut total = 0; for i in 1..100 { $total = $total + $i }; $total",
        "mut n = 0; while $n < 5 { $n = $n + 1 }; $n",
        "let xs = (1..4 | each {|x| $x * 2}); $xs | math sum",
        "mut xs = []; $xs = (1..3 | each {|x| $x}); $xs",
        "let xs = [1 2]; $xs ++ [3 4]",
        "(1..3 | math sum) + 4",
        "(1..3 | math sum) < (2..4 | math sum)",
        "def add [n: int = 3 --extra(-e): int = 2] { $n + $extra }; add -e 5",
        "let x = 7; let f = {|n| $x + $n}; do $f 2",
        "alias sum = math sum; [1 2 3] | sum",
        "1..100 | first 3 | each {|x| $x * 2}",
        "try { 1 / 0 } catch { 8 }",
        "match [1 4] { [1 $x] => $x, _ => 0 }",
        "mut r = {a: 1}; $r.b = 2; [$r.a $r.b]",
        "$env.DIRECT_IR_DIFFERENTIAL = 'test'; ^sh -c 'printf %s \"$DIRECT_IR_DIFFERENTIAL\"'",
        "^printf '%s' --name=hello",
        "let x = 'hello world'; ^printf '%s' --name=$x",
        "^printf '%s' --name=(echo hello)",
        "^printf '%s' --name='hello world'",
        "^sh -c 'exit 7' | complete",
    ];
    for source in cases {
        let engine = runtime::default_context();
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
    for source in ["1 / 0", "^sh -c 'exit 7'"] {
        let ours = execute(source, false, runtime::default_context()).unwrap_err();
        let oracle = execute(source, true, runtime::default_context()).unwrap_err();
        assert_eq!(ours, oracle, "{source}");
    }
}

#[test]
fn expression_else_catch_and_input_selected_types_match_upstream() {
    for source in [
        "if false { 1 } else 2 + 3",
        "let x = 'string'; if $x == string { 1 } else 2",
        "let x = 'x'; if $x == error { 1 } else 2",
        "if true { 1 } else error make {msg: 'must not run'}",
        "1 | if false { 2 } else $in",
        "mut x = 0; if false { $x = 1 } else { $x = 2 }; $x",
        "if false { 0 } else if false { 1 } else 2",
        "if false { 0 } else (1..3 | into value)",
        "try { 1 / 0 } catch {|err| $err.msg}",
        "let suffix = '!'; try { 1 / 0 } catch {|err| $err.msg + $suffix}",
        "def f [] { try { 1 / 0 } catch {|err| return $err.msg}; 'bad' }; f",
        "try { 1 / 0 } catch {|err| [$err.msg $in.msg]}",
        "def f [x] { $x + 2 }; f 3",
        "def f [x] { $x + 'b' }; f 'a'",
        "mut n = (do { 2 }) + 1; $n += 3; $n",
        "[1 2] | each {|x| ($x * 2 + 1) / 3}",
        "4.0 | math ln | into int",
        "[1.0 2.0] | math ln | length",
        "'x' | path join 'y' | str length",
        "'a' | fill -c a -w 3 | str length",
        "'abc' like 'a.*'",
        "'abc' not-like 'z.*'",
        "def test--double-dash [] { 5 }; test--double-dash",
        "alias add-two = math sum; [1 2] | add-two",
    ] {
        let engine = runtime::default_context();
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
    for source in ["1 + 'x'", "'x' + 1", "true + 1", "'x' | math ln"] {
        let engine = runtime::default_context();
        assert!(!frontend(source, &engine).errors.is_empty(), "{source}");
        let mut ws = StateWorkingSet::new(&engine);
        let _ = nu_parser::parse(&mut ws, None, source.as_bytes(), false);
        assert!(!ws.parse_errors.is_empty(), "{source}");
    }
}

#[test]
fn statement_discard_control_flow_and_effects_match_upstream() {
    for source in [
        "mut n = 0; for i in 1..5 { $n = $n + $i }; $n",
        "mut n = 0; for i in 1..5 { if $i == 2 { continue }; if $i == 5 { break }; $n += $i }; $n",
        "mut n = 0; while $n < 5 { $n += 1; }; $n",
        "let n = 2;",
        "try { if false { let n = 1 } else { error make {msg: 'discarded error'} }; 99 } catch { 7 }",
        "try { if false { let n = 1 } else { ^sh -c 'exit 7' }; 99 } catch { 7 }",
        "if false { let n = 1 } else { ^sh -c 'printf discarded' | into string }; 9",
        "mut n = 0; for i in 1..3 { try { if $i == 2 { continue }; $n += $i } catch { 99 } }; $n",
        "mut n = 0; for i in 1..3 { def local [] { 2 }; $n += (local) }; $n",
    ] {
        let engine = runtime::default_context();
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
}

#[test]
fn native_literals_unit_algebra_and_optional_paths_match_upstream() {
    for source in [
        "[1hr 6hr 1day 1wk 0b 1mb 1.5kb -1.5hr 1.5ns 0b101]",
        "[1e3mb 1.2e3mb 1.2e-3mb]",
        "[9223372036854775807ns -9223372036854775808ns 9223372036854775807b]",
        "[2024-01-01 2024-01-01T12:30:00+02:00]",
        "[0x[ff # bytes may be commented\n 01 AB 00] 0x[f] 0x[abc] 0x[]]",
        "[(1hr + 2hr) (1mb - 1kb) (2 * 1hr) (1hr / 2) (1hr // 2) (1hr mod 40min) (1hr / 30min) (1hr // 30min)]",
        "[(2024-01-02 - 2024-01-01) (2024-01-01 + 1day) (1day + 2024-01-01) (2024-01-02 - 1day) (1hr < 1day) (1mb > 1kb)]",
        "def hour [] { 1hr }; (hour) + (hour)",
        "def twice [x: duration]: nothing -> duration { $x * 2 }; twice 1hr",
        "type Time = duration; def twice [x: Time] { $x + $x }; twice 1hr",
        "def identity [x: duration = 1hr --size: filesize = 1mb] { [$x $size] }; identity",
        "let r = {duration: 1hr count: 3}; [($r.duration + 1hr) ($r.count + 2)]",
        "let r = {'x?': 1}; [$r.'x?' $r.x?]",
        "[{}.a? {}.a?.b [1].9? {a: {b: 2}}.a?.b]",
        "let r = {temp-dir: '/tmp' os-info: {name: 'test'}}; [$r.temp-dir $r.os-info.name]",
    ] {
        let engine = runtime::default_context();
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
}

#[test]
fn multiline_subexpressions_and_contextual_grammar_match_upstream() {
    for source in [
        "def values [a b --extra: int] { [$a $b $extra] }; (values\n 1\n # argument comment\n 2\n --extra 3\n)",
        "(1 +\n # operator comment\n 2 *\n 3)",
        "(true or\n false)",
        "('one'\n + 'two')",
        "[1 2] | each {|$item| $item + 1}",
        "[// ** == != $\"hello (2)\" $'three (3)']",
        "let x = (); [$x (())]",
        "def metadata [x] { 'shadowed' }; (%metadata 3) | describe",
        "def echo [...args] { 'shadowed' }; %echo first second",
        "def echo [...args] { 'shadowed' }; alias original = %echo; original first second",
        "let x = (1;\n 2); $x",
        "let x = [1 2]\nlet y = 7\n$y",
        "(echo first\n second); echo third",
        "let record = ({a: (echo 1)\n b: (echo 2)}); [$record.a $record.b]",
        "(do {let x = 1\n let y = 2\n $x + $y})",
        "(echo [1\n 2\n $\"value (3)\"])",
        "[--patch-strip(-p) prefix(1)suffix item(2)(3) -word]",
    ] {
        let engine = runtime::default_context();
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
}

#[test]
fn row_conditions_use_the_resolved_signature_and_lexical_scope() {
    for source in [
        "[{a: 1} {a: 2} {a: 3}] | where a > 1",
        "[{a: {b: 1}} {a: {b: 2}}] | where a.b == 2",
        "[{kind: file} {kind: dir}] | where kind == file",
        "[{a: true b: false} {a: true b: true}] | where a and not b",
        "[{a: 1} {a: 2}] | where not a == 1",
        "[1 2 3] | where $it > 1",
        "[{name: HELLO} {name: there}] | where ($it.name | str downcase) == hello",
        "let threshold = 1; [{a: 1} {a: 2}] | where a > $threshold",
        "def select [rows threshold] { $rows | where a > $threshold }; select [{a: 1} {a: 2}] 1",
        "let threshold = 1; def select [rows] { $rows | where a > $threshold }; select [{a: 1} {a: 2}]",
        "let condition = {|x| $x.a > 1}; [{a: 1} {a: 2}] | where $condition",
        "[{a: 1} {a: 2}] | where {|x| $x.a > 1}",
        "[{a: 1} {a: 2}] | any a > 1",
        "[{a: 1} {a: 2}] | all a >= 1",
        "[{a: 1} {a: 2} {a: 3}] | skip while a < 2",
        "[{a: 1} {a: 2} {a: 3}] | take while a < 3",
        "alias selected = any; [{a: 1} {a: 2}] | selected a > 1",
        "def any [...args] { $args }; any a > 1",
        "def options [--error-labels: int = 3] { $error_labels }; options",
        "def null-device [] { 'ok' }; null-device",
        "def false-command [] { 3 }; false-command",
        "[1 2] | collect {|rows| $rows | length}",
        "[1 2] | collect",
        "[1 2] | collect {|rows| [$in $rows]}",
        "[1 2] | collect --keep-env {|rows| $env.ROW_COLLECT_TEST = 3; $rows}; $env.ROW_COLLECT_TEST?",
        "alias 'core length' = length; def length [left right] { $left + $right }; [1 2] | core length",
        "def length [left right] { $left + $right }; alias 'local length' = length; local length 2 3",
        "[{a: 1} {a: 2}] | where ([1 2] | any $it > 1) and a == 2",
        "def field [r: record] { $r.year - 1 }; field {year: 2026}",
        "def dynamic [rows] { for row in $rows { $row } }; dynamic [1 2]",
        "if true { true }",
    ] {
        let engine = runtime::default_context();
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
}

#[test]
fn invalid_row_predicates_and_concrete_shapes_are_rejected() {
    for source in [
        "[{a: 1}] | where a >",
        "[{a: 1}] | any a == 1 extra",
        "[{a: 1}] | where a > $missing",
        "let r = {}; $r.year",
        "def rows [r: table<a: int>] { $r }; rows [{a: 'wrong'}]",
        "def rows [r: table<a: int>] { $r }; rows [1 2]",
    ] {
        let engine = runtime::default_context();
        let mut ws = StateWorkingSet::new(&engine);
        let _ = nu_parser::parse(&mut ws, Some("invalid-row.nu"), source.as_bytes(), false);
        // Some concrete runtime failures are deliberately deferred by Nu.
        let c = frontend(source, &engine);
        if c.errors.is_empty() {
            assert!(execute(source, false, engine.clone()).is_err(), "{source}");
        }
        if ws.parse_errors.is_empty() {
            assert!(execute(source, true, engine).is_err(), "oracle {source}");
        }
    }
}

#[test]
fn forced_builtins_bypass_persisted_engine_commands() {
    let mut engine = runtime::default_context();
    let mut ws = StateWorkingSet::new(&engine);
    let _block = nu_parser::parse(
        &mut ws,
        Some("shadow.nu"),
        b"def metadata [x] { 'shadowed' }",
        false,
    );
    assert!(ws.parse_errors.is_empty());
    engine.merge_delta(ws.render()).unwrap();
    let source = "(%metadata 3) | describe";
    assert_eq!(
        execute(source, false, engine.clone()),
        execute(source, true, engine)
    );
}

#[test]
fn signature_cell_paths_preserve_nested_quoted_and_dynamic_members() {
    for source in [
        "{a: {b: 2}} | get a.b",
        "{'a.b': 1 a: {b: 2}} | get 'a.b'",
        "let path = 'a.b'; {'a.b': 1 a: {b: 2}} | get $path",
        "[4 5 6] | get 1",
        "{a: {b: 2}} | get a.b?",
        "{} | get missing?",
        "{'a.b': {c: 3}} | get 'a.b'.c",
        "{a: {b: 2}} | get $.a.b",
        "def path [p: cell-path] { $p | describe }; path a.b",
        "def path [p: cell-path] { $p | describe }; path 'a.b'",
        "def path [p: cell-path = a.b] { $p | describe }; path",
        "def path [p: cell-path = 1] { $p | describe }; path",
        "type Path = cell-path; def path [p: Path = a.b] { $p | describe }; path",
        "let p = 'a.b'; def path [p: cell-path] { $p | describe }; path $p",
        "def path [--field: cell-path] { $field | describe }; path --field a.b",
        "const value = ({a: {b: 2}} | get a.b); $value",
        "let path = $.a.b; {a: {b: 3}} | get $path",
        "$.a.0.b? | describe",
        "$.0.1 | describe",
        "{a: 2} | update a 3",
        "{a: 2} | select a",
        "{a: 2} | reject a",
    ] {
        let engine = runtime::default_context();
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
}

#[test]
fn malformed_cell_paths_and_forced_builtins_report_errors() {
    for source in [
        "$.a..b",
        "$.a.'unterminated",
        "[1 2] | get -1",
        "%no_such_builtin 3",
    ] {
        let engine = runtime::default_context();
        let mut c = Compiler::with_engine(&engine);
        c.add_file("invalid-shape.nu", source.as_bytes());
        let (tokens, error) = lex(source.as_bytes(), 0);
        if error.is_err() {
            continue;
        }
        c = Parser::new(c, tokens).parse();
        if c.errors.is_empty() {
            let mut r = Resolver::new(&c);
            r.resolve();
            c.merge_name_bindings(r.to_name_bindings());
        }
        if c.errors.is_empty() {
            let mut t = Typechecker::new(&c);
            t.typecheck();
            c.merge_types(t.to_types());
        }
        if c.errors.is_empty() {
            let mut ws = StateWorkingSet::new(&engine);
            assert!(
                runtime::compile(&c, c.root.unwrap(), &mut ws).is_err(),
                "{source}"
            );
        }
    }
}

#[test]
fn expression_operators_guards_and_ranges_match_upstream() {
    for source in [
        "if not false { 1 } else { 0 }",
        "not 1 == 2",
        "not false and false",
        "not not true",
        "true and not false",
        "1 == '1'",
        "{a: 1} == null",
        "[(1 != '1') (null != {a: 1})]",
        "1 not-in [2 3]",
        "[1 2] has 2",
        "{a: 1} has 'a'",
        "'a' not-in {b: 2}",
        "[1 2] not-has 3",
        "'abc' starts-with 'a'",
        "'abc' not-starts-with 'b'",
        "'abc' ends-with 'c'",
        "'abc' not-ends-with 'a'",
        "2024-01-01 older-than 2025-01-01",
        "2025-01-01 newer-than 2024-01-01",
        "2020-01-01 older-than 1wk",
        "match 3 { $x if $x > 4 => 1, $y if $y > 2 => $y, _ => 0 }",
        "match 3 { $x if false => 1, $y if false => 2, _ => 9 }",
        "match 3 { $x if false => 1 }",
        "match 3 {\n# guard comment\n$x if $x == 3 => $x,\n# fallback\n_ => 0\n}",
        "let x = 99; let y = match 3 { $x if false => 1, $x if $x == 3 => $x }; [$x $y]",
        "let n = 2; match 3 { $x if (do { $x > $n }) => $x, _ => 0 }",
        "let x = match 3 { $x if false => {|| 0}, $y => {|| $y} }; do $x",
        "match 3 { $x if (do { false }) => 0, $y if (do { $y == 3 }) => $y, _ => 0 }",
        "match [1 4] { [1 $x] if $x == 4 => $x, _ => 0 }",
        "match 3 { 1..<4 => 8, _ => 0 }",
        "1..2..9 | into value",
        "1..<4 | into value",
        "1..=4 | into value",
        "..3 | into value",
        "..<3 | into value",
        "3.. | first 4",
        "3..< | first 4",
        "let xs = ..3; $xs | into value",
        "let xs = 3..; $xs | first 4",
        "1..3.. | first 4",
        "5..3..0 | into value",
        "0.5..1.5..4 | into value",
        "[`hello world` `foo-bar`]",
        "[= += -= *= /= ++ ++= == != < <= > >= !]",
        "def flags [--verbose(-?)] { $verbose }; flags -?",
    ] {
        let engine = runtime::default_context();
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
}

#[test]
fn list_rest_patterns_resolve_bindings_and_match_upstream() {
    for source in [
        "match [1 2 3] { [$first, ..$rest] => [$first $rest] }",
        "match [1] { [$first, ..$rest] => $rest }",
        "match [1 2 3 4] { [$first, ..$middle, $last] => [$first $middle $last] }",
        "match [1 2 3] { [.., $last] => $last }",
        "match [[1 2 3]] { [[$first, ..$rest]] => $rest }",
        "let rest = 99; let selected = match [1 2 3] { [1 ..$rest] if $rest == [4] => 0, [1 ..$rest] => $rest }; [$rest $selected]",
        "let f = match [1 2 3] { [1 ..$rest] => {|| $rest} }; do $f",
        "let field = ['a' 'b']; match $field { [_] => $field, [$root, ..$field] => [$root $field] }",
        "let field = ['a' 'b']; let value = match $field { [_] => 0, [$root, ..$field] => { let field = $field; [$root $field] } }; { ($field | first): $value }",
    ] {
        let engine = runtime::default_context();
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
    for source in [
        "match [1 2] { [..$left ..$right] => 0 }",
        "match [1] { [..$rest] => 1 }; $rest",
        "match 1 { ..$unknown => 0 }",
    ] {
        assert!(
            !frontend(source, &runtime::default_context())
                .errors
                .is_empty(),
            "{source}"
        );
    }
}

#[test]
fn unresolved_variable_typechecking_reports_diagnostic() {
    let source = "$missing";
    let mut compiler = Compiler::new();
    compiler.add_file("unresolved.nu", source.as_bytes());
    let (tokens, error) = lex(source.as_bytes(), 0);
    assert!(error.is_ok());
    let compiler = Parser::new(compiler, tokens).parse();
    let mut checker = Typechecker::new(&compiler);
    checker.typecheck();
    assert!(
        checker
            .to_types()
            .errors
            .iter()
            .any(|error| error.message.contains("Unresolved variable"))
    );
}

#[test]
fn malformed_ranges_terminate_with_diagnostics() {
    for source in ["1..2..3..4", "1..<2..3", "let xs = .."] {
        let engine = runtime::default_context();
        assert!(!frontend(source, &engine).errors.is_empty(), "{source}");
    }
}

#[test]
fn invalid_expression_operands_are_rejected() {
    for source in ["1 starts-with 'a'", "'a' + 3"] {
        let engine = runtime::default_context();
        assert!(!frontend(source, &engine).errors.is_empty(), "{source}");
        let mut ws = StateWorkingSet::new(&engine);
        let _ = nu_parser::parse(&mut ws, None, source.as_bytes(), false);
        assert!(!ws.parse_errors.is_empty(), "{source}");
    }
}

#[test]
fn deep_scalar_chain_preserves_numeric_inference() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let source = std::iter::repeat_n("1", 500)
                .collect::<Vec<_>>()
                .join(" + ");
            let engine = runtime::default_context();
            let ours = execute(&source, false, engine.clone());
            assert_eq!(ours, execute(&source, true, engine));
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn malformed_native_literals_are_rejected() {
    for source in [
        "9223372036854775808ns",
        "9223372036854775808b",
        "999999999999999999999999999999999999999hr",
        "0x[gg]",
        "2024-99-99",
    ] {
        let engine = runtime::default_context();
        let compiler = frontend(source, &engine);
        if compiler.errors.is_empty() {
            let mut working_set = StateWorkingSet::new(&engine);
            assert!(
                runtime::compile(&compiler, compiler.root.unwrap(), &mut working_set).is_err(),
                "{source}"
            );
        }
        let mut oracle = StateWorkingSet::new(&engine);
        let _ = nu_parser::parse(&mut oracle, None, source.as_bytes(), false);
        assert!(!oracle.parse_errors.is_empty(), "{source}");
    }
    assert!(
        !frontend("{a: {}}.a?.b", &runtime::default_context())
            .errors
            .is_empty()
    );
}

#[test]
fn leading_pipe_continuation_respects_statement_boundaries() {
    for source in ["[1 2];\n| length", "[1 2]\ndef x [] { 3 }\n| length"] {
        let engine = runtime::default_context();
        let ours = frontend(source, &engine);
        let mut upstream = StateWorkingSet::new(&engine);
        let _ = nu_parser::parse(&mut upstream, None, source.as_bytes(), false);
        assert!(!ours.errors.is_empty(), "{source}");
        assert!(!upstream.parse_errors.is_empty(), "{source}");
    }
    let engine = runtime::default_context();
    let source = "module foo-bar { export def value [] { 1 } }";
    assert!(frontend(source, &engine).errors.is_empty());
    let mut upstream = StateWorkingSet::new(&engine);
    let _ = nu_parser::parse(&mut upstream, None, source.as_bytes(), false);
    assert!(upstream.parse_errors.is_empty());
}

#[cfg(unix)]
#[test]
fn quoted_and_path_external_heads_execute_as_one_word() {
    use std::os::unix::fs::PermissionsExt;
    let directory = std::env::temp_dir().join(format!(
        "new-nu-external-head-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("safe tool");
    std::fs::write(&path, "#!/bin/sh\nprintf 'external-head-ok'\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let quoted = format!("^'{}'", path.display());
    let result = execute(&quoted, false, runtime::default_context());
    std::fs::remove_dir_all(&directory).unwrap();
    assert_eq!(result.unwrap().as_str(), Ok("external-head-ok"));
    assert_eq!(
        execute(
            "^/bin/sh -c 'printf path-head-ok'",
            false,
            runtime::default_context()
        )
        .unwrap()
        .as_str(),
        Ok("path-head-ok")
    );
}

#[test]
fn bare_path_arguments_remain_single_values_after_command_resolution() {
    assert_eq!(
        execute(
            "def echo-path [path: string] { $path }; echo-path file-123.txt",
            false,
            runtime::default_context(),
        )
        .unwrap()
        .as_str(),
        Ok("file-123.txt")
    );
    assert_eq!(
        execute(
            "def text [] { 'inside' }; $\"(text)\"",
            false,
            runtime::default_context(),
        )
        .unwrap()
        .as_str(),
        Ok("inside")
    );
}

#[test]
fn file_targets_are_literals_and_side_effects_match_upstream() {
    let directory =
        std::env::temp_dir().join(format!("direct-ir-integration-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("output.with.dots");
    let source = format!(
        "'first' o> {}; 'second' o>> {}; open --raw '{}'",
        path.display(),
        path.display(),
        path.display()
    );
    let ours = execute(&source, false, runtime::default_context()).unwrap();
    let oracle = execute(&source, true, runtime::default_context()).unwrap();
    assert_eq!(ours, oracle);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "firstsecond");
    let source = "'relative' o> ./relative.with.dots; open --raw './relative.with.dots'";
    for upstream in [false, true] {
        let mut engine = runtime::default_context();
        engine.add_env_var(
            "PWD".into(),
            Value::test_string(directory.to_string_lossy()),
        );
        assert_eq!(
            execute(source, upstream, engine).unwrap(),
            Value::test_string("relative")
        );
    }
    std::fs::remove_dir_all(directory).unwrap();
}

#[derive(Clone)]
struct ShortFlags;
impl Command for ShortFlags {
    fn name(&self) -> &str {
        "short-flags"
    }
    fn description(&self) -> &str {
        "Inspect short-only arguments"
    }
    fn signature(&self) -> Signature {
        let mut signature = Signature::build(self.name());
        signature.named.push(nu_protocol::Flag {
            long: String::new(),
            short: Some('q'),
            arg: None,
            required: false,
            desc: String::new(),
            var_id: None,
            default_value: None,
            completion: None,
        });
        signature.named.push(nu_protocol::Flag {
            long: String::new(),
            short: Some('n'),
            arg: Some(SyntaxShape::Int),
            required: false,
            desc: String::new(),
            var_id: None,
            default_value: None,
            completion: None,
        });
        signature
    }
    fn run(
        &self,
        _: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let values = call
            .arguments(stack)
            .iter()
            .map(|arg| match arg {
                Argument::Flag { data, short, .. } => {
                    Value::test_string(String::from_utf8_lossy(&data[*short]))
                }
                Argument::Named { val, .. } => val.clone(),
                _ => panic!("unexpected argument"),
            })
            .collect();
        Ok(Value::list(values, call.head).into_pipeline_data())
    }
}

#[test]
fn short_only_flags_preserve_indices_and_runtime_arguments() {
    let mut engine = runtime::default_context();
    let mut ws = StateWorkingSet::new(&engine);
    ws.add_decl(Box::new(ShortFlags));
    engine.merge_delta(ws.render()).unwrap();
    let source = "short-flags -q -n 4";
    assert_eq!(
        execute(source, false, engine.clone()).unwrap(),
        Value::test_list(vec![Value::test_string("q"), Value::test_int(4)])
    );
    assert_eq!(
        execute(source, false, engine.clone()),
        execute(source, true, engine.clone())
    );
    assert!(
        !frontend("short-flags -q -n wrong", &engine)
            .errors
            .is_empty()
    );
}

#[test]
fn mismatched_engines_and_unknown_blocks_return_errors() {
    let engine = runtime::default_context();
    let compiler = frontend("echo 3", &engine);
    let empty = EngineState::new();
    let mut ws = StateWorkingSet::new(&empty);
    let error = runtime::compile(&compiler, compiler.root.unwrap(), &mut ws).unwrap_err();
    assert!(error[0].message.contains("supplied engine"));
    assert!(
        runtime::evaluate_block(
            &empty,
            &mut Stack::new(),
            nu_protocol::BlockId::new(999),
            PipelineData::empty()
        )
        .is_err()
    );
    assert!(
        !frontend("mut r = {a: 1}; $r.a = 'wrong'", &engine)
            .errors
            .is_empty()
    );
}

#[test]
fn cli_streams_before_producer_finishes_and_stops_a_bounded_pipeline() {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
        sync::mpsc,
        time::Duration,
    };
    let directory =
        std::env::temp_dir().join(format!("direct-ir-cli-stream-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let gate = directory.join("continue");
    let script = directory.join("stream.nu");
    std::fs::write(&script, format!("^sh -c 'printf \"first\\n\"; while [ ! -f \"{}\" ]; do sleep 0.05; done; printf \"second\\n\"' | lines", gate.display())).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .args(["--run", "--no-print"])
        .arg(&script)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut lines = BufReader::new(stdout).lines();
        send.send(lines.next().transpose().unwrap()).unwrap();
        lines.collect::<Result<Vec<_>, _>>().unwrap()
    });
    let first = receive.recv_timeout(Duration::from_secs(10));
    // Always release the subprocess before asserting, including on failure.
    std::fs::write(&gate, "continue").unwrap();
    let rest = reader.join().unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(first.unwrap(), Some("first".into()));
    assert_eq!(rest, vec!["second"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::write(&script, "1..1000000000 | first 3").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .args(["--run", "--no-print"])
        .arg(&script)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "1\n2\n3\n");
    std::fs::write(&script, "null").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .args(["--run", "--no-print"])
        .arg(&script)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn external_bare_globs_expand_after_quoted_arguments_and_quotes_stay_literal() {
    let directory = std::env::temp_dir().join(format!("direct-ir-globs-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("one.txt"), "one").unwrap();
    std::fs::write(directory.join("two.txt"), "two").unwrap();
    for source in [
        "^printf '%s\\n' *.txt",
        "^printf '%s\\n' 'prefix' *.txt",
        "^printf '%s' '*.txt'",
        "^printf '%s' \"*.txt\"",
    ] {
        let mut engine = runtime::default_context();
        engine.add_env_var(
            "PWD".into(),
            Value::test_string(directory.to_string_lossy()),
        );
        assert_eq!(
            execute(source, false, engine.clone()),
            execute(source, true, engine),
            "{source}"
        );
    }
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn documented_cli_example_runs_with_mixed_language_features() {
    let directory = std::env::temp_dir().join(format!("direct-ir-example-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let script = directory.join("execute.nu");
    std::fs::write(&script, include_str!("../examples/execute.nu")).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_new-nu-parser"))
        .args(["--run", "--no-print"])
        .arg(&script)
        .current_dir(&directory)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "total=12, completed=true"
    );
    assert_eq!(
        std::fs::read_to_string(directory.join("direct-ir-example.txt")).unwrap(),
        "total=12, completed=true"
    );
    std::fs::remove_dir_all(directory).unwrap();
}
