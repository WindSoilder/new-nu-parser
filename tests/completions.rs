use new_nu_parser::{
    compiler::Compiler,
    completions::{CompletionCandidate, CompletionKind, SiteKind, analyze, analyze_with_compiler},
    errors::InputCompleteness,
    lexer::lex,
    parser::{AstNode, Parser},
};

fn marked(source: &str) -> (String, usize) {
    let cursor = source.find("<TAB>").expect("cursor marker");
    (source.replacen("<TAB>", "", 1), cursor)
}

#[test]
fn completion_sites_cover_incomplete_repl_input() {
    for (source, kind, prefix) in [
        ("<TAB>", SiteKind::Command, ""),
        ("   <TAB>", SiteKind::Command, ""),
        ("str <TAB>", SiteKind::Argument, ""),
        ("str jo<TAB>", SiteKind::Argument, "jo"),
        ("print hi | <TAB>", SiteKind::Command, ""),
        ("print hi e>| <TAB>", SiteKind::Command, ""),
        ("print hi o+e>| <TAB>", SiteKind::Command, ""),
        ("print hi; <TAB>", SiteKind::Command, ""),
        ("ls --<TAB>", SiteKind::Flag, "--"),
        ("ls -<TAB>", SiteKind::Flag, "-"),
        ("cmd --output <TAB>", SiteKind::Argument, ""),
        ("cmd --output=pa<TAB>", SiteKind::Argument, "pa"),
        ("cmd -o=pa<TAB>", SiteKind::Argument, "pa"),
        ("$<TAB>", SiteKind::Variable, "$"),
        ("$na<TAB>", SiteKind::Variable, "$na"),
        ("$record.<TAB>", SiteKind::Member, ""),
        ("$record.na<TAB>", SiteKind::Member, "na"),
        ("print hi o> <TAB>", SiteKind::Redirection, ""),
        ("print hi o> pa<TAB>", SiteKind::Redirection, "pa"),
        ("cd \"pa<TAB>", SiteKind::Argument, "pa"),
        ("cd '<TAB>", SiteKind::Argument, ""),
        ("print (str jo<TAB>in)", SiteKind::Argument, "jo"),
        ("$\"(str jo<TAB>)\"", SiteKind::Argument, "jo"),
        ("print $\"(str jo<TAB>)\"", SiteKind::Argument, "jo"),
        ("do { |x| print $<TAB> }", SiteKind::Variable, "$"),
        ("$\"text($na<TAB>)\"", SiteKind::Variable, "$na"),
        ("$\"te<TAB>xt($na)\"", SiteKind::None, "te"),
        ("# he<TAB>llo", SiteKind::None, "# he"),
        ("print hi # com<TAB>ment", SiteKind::None, "# com"),
        ("[fo<TAB>o]", SiteKind::Argument, "fo"),
        ("def f [] {} <TAB>", SiteKind::Command, ""),
        (
            "$\"text(print hi # ) is comment\n$na<TAB>)\"",
            SiteKind::Variable,
            "$na",
        ),
        (
            "$\"text(print r#'a')b'# $na<TAB>)\"",
            SiteKind::Variable,
            "$na",
        ),
    ] {
        let (line, cursor) = marked(source);
        let analysis = analyze(&line, cursor);
        assert_eq!(analysis.site.kind, kind, "{source}: {:?}", analysis.site);
        assert_eq!(analysis.site.prefix, prefix, "{source}");
    }
}

#[test]
fn completion_edits_preserve_suffix_and_quotes() {
    for (source, expected, candidate) in [
        ("pri<TAB>nt hi", "print hi", "print"),
        (
            "print fo<TAB>older | lines",
            "print folder | lines",
            "folder",
        ),
        ("cd \"pa<TAB>th\"", "cd \"folder\"", "folder"),
        ("$record.na<TAB>me", "$record.name", "name"),
        ("cmd --output=pa<TAB>th", "cmd --output=folder", "folder"),
        ("cd r#'pa<TAB>th'#", "cd r#'folder'#", "folder"),
    ] {
        let (line, cursor) = marked(source);
        let analysis = analyze(&line, cursor);
        let edit = CompletionCandidate {
            replacement: candidate.into(),
            range: analysis.site.replacement,
            kind: CompletionKind::Value,
            description: None,
            append_whitespace: false,
        };
        assert_eq!(edit.apply(&line).as_deref(), Some(expected), "{source}");
    }
}

#[test]
fn editing_status_is_structured() {
    for (line, expected) in [
        ("print hi", InputCompleteness::Complete),
        ("$", InputCompleteness::Incomplete),
        ("$record.", InputCompleteness::Incomplete),
        ("cd \"folder", InputCompleteness::Incomplete),
        ("print hi |", InputCompleteness::Incomplete),
        ("def f [] {", InputCompleteness::Incomplete),
        ("[1 2", InputCompleteness::Incomplete),
        ("print hi o>", InputCompleteness::Incomplete),
        (")", InputCompleteness::Invalid),
    ] {
        assert_eq!(analyze(line, line.len()).completeness, expected, "{line}");
    }
}

#[test]
fn editing_interpolation_retains_nested_expression_ownership() {
    for line in [
        r#"$"(echo "hi")""#,
        r#"$"(echo "(")""#,
        r#"$"(1 | into string)""#,
        r#"$"outer ($"inner (2)")""#,
    ] {
        let analysis = analyze(line, line.len());
        assert_eq!(analysis.completeness, InputCompleteness::Complete, "{line}");
        assert!(
            analysis.compiler.errors.is_empty(),
            "{line}: {:?}",
            analysis.compiler.errors
        );
    }
    for line in [r#"$"(echo "hi")"#, r#"$"(1 | into string"#] {
        assert_eq!(
            analyze(line, line.len()).completeness,
            InputCompleteness::Incomplete,
            "{line}"
        );
    }
}

#[test]
fn editing_ast_preserves_missing_member_and_attached_flag_ownership() {
    let analysis = analyze("$record.", 8);
    let target = analysis.site.member_target.expect("member target");
    assert_eq!(analysis.compiler.get_span_contents(target), b"$record");
    assert!(matches!(
        analysis.compiler.get_node(target),
        AstNode::Variable
    ));
    let analysis = analyze("cmd --output=", 13);
    assert!(analysis.site.preceding_flag.is_some());
    assert_eq!(analysis.site.part_index, Some(1));
    assert!(
        analysis
            .compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, AstNode::NamedValue { .. }))
    );
}

#[test]
fn editing_analysis_converts_global_spans_and_clamps_unicode_cursors() {
    let mut compiler = Compiler::new();
    compiler.add_file("older.nu", b"print old\n");
    let line = "print 'caf\u{e9}'";
    let cursor = line.find('\u{e9}').expect("unicode position") + 1;
    let analysis = analyze_with_compiler(compiler, line, cursor);
    assert_eq!(analysis.buffer_span.start, 10);
    assert_eq!(analysis.site.prefix, "caf");
    assert_eq!(analysis.site.replacement, 7..12);
    assert!(line.is_char_boundary(analysis.cursor));
    assert_eq!(analyze(line, usize::MAX).cursor, line.len());
}

#[test]
fn malformed_suffix_does_not_hide_an_earlier_site() {
    let (line, cursor) = marked("print fo<TAB>o; ) @");
    let analysis = analyze(&line, cursor);
    assert_eq!(analysis.site.kind, SiteKind::Argument);
    assert_eq!(analysis.site.prefix, "fo");
    assert_eq!(analysis.site.replacement, 6..9);
}

#[test]
fn strict_parser_keeps_its_original_error_behavior() {
    let source = b"$";
    let mut compiler = Compiler::new();
    compiler.add_file("strict.nu", source);
    let (tokens, err) = lex(source, 0);
    assert!(err.is_ok());
    let compiler = Parser::new(compiler, tokens).parse();
    assert!(!compiler.errors.is_empty());
    assert!(
        !compiler
            .ast_nodes
            .iter()
            .any(|node| matches!(node, AstNode::Variable))
    );
    assert!(lex(b"cd \"folder", 0).1.is_err());
}

#[test]
fn every_cursor_in_malformed_buffers_has_safe_edits() {
    for line in [
        "",
        "$",
        "$record.",
        "ls --",
        "cmd --out=",
        "print (str jo",
        "do { |x| $x.",
        "$\"text($record.",
        "$\"text($na)\"",
        "print hi o>",
        "def f [--flag(-f): string] {",
        "[1 2",
        "{a:",
        "[[a b]; [1]]",
        "print 'caf\u{e9}' ; )",
        "print # x\npri",
        "match $x { _ => { $",
        "try { print hi } catch { |err| $err.",
        "def f [)",
        "def f<x]",
        "[foo;]",
        "[;]",
        "ls -- )",
        "do { |) }",
    ] {
        for cursor in 0..=line.len() + 1 {
            let analysis = analyze(line, cursor);
            let range = analysis.site.replacement;
            assert!(
                range.start <= range.end && range.end <= line.len(),
                "{line:?} {cursor}"
            );
            assert!(line.is_char_boundary(range.start) && line.is_char_boundary(range.end));
        }
    }
}

#[test]
fn short_malformed_token_sequences_terminate_without_panicking() {
    let words = [
        "$", ".", "--", "{", "}", "[", "]", "(", ")", "|", ";", "a", " ", ":", "=",
    ];
    for first in words {
        for second in words {
            for third in words {
                let line = format!("{first}{second}{third}");
                let analysis = analyze(&line, line.len());
                let range = analysis.site.replacement;
                assert!(
                    range.start <= range.end && range.end <= line.len(),
                    "{line:?}"
                );
            }
        }
    }
}
