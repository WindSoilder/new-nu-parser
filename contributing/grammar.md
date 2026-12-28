# Nushell Grammar in EBNF format

This is a descriptive, context-free grammar for the Nushell surface syntax targeted
by this repository. It is intentionally written in the reader-friendly EBNF style
used in [Crafting Interpreters](https://craftinginterpreters.com/parsing-expressions.html), rather than in executable PEG syntax.

Note that the rule name in this grammar does not map directly to [parser.rs](../src/parser.rs), still you can use it as a grammar reference.

## Notation

- `a → b` means “`a` is composed of `b`”.
- `a | b` means “choose one of `a` or `b`”.
- `x*`, `x+`, and `x?` mean zero-or-more, one-or-more, and optional `x`.
- Parentheses group alternatives.
- Quoted text is literal source text; uppercase names are lexer tokens.
- This grammar describes syntax only unless a rule is marked **parse-time semantic
  requirement** below.

## Program structure

```text
program        → statement_sequence? terminator* EOF ;
statement_sequence
               → "{"? statement (terminator+ statement)* "}"?;
terminator     → NEWLINE | ";" ;

statement      → declaration
               | loop_statement
               | flow_statement
               | pipeline_or_expression_or_assignment;
pipeline_or_expression_or_assignment
               → pipeline | pipe_element | assignment ;
pipeline_or_expression
               → pipeline | pipe_element ;
pipeline       → pipe_element (pipelike pipe_element)+ ;
pipe_element    → expression_command redirection* ;
pipelike       → "|" | "e>|" | "o+e>|" ;
redirection    → file_redirection expression ;
file_redirection
               → ">" | "o>" | ">>" | "o>>"
               | "e>" | "err>" | "e>>" | "err>>"
               | "out+err>" | "err+out>" | "o+e>" | "e+o>"
               | "out+err>>" | "err+out>>" | "o+e>>" | "e+o>>" ;
```

## Declarations, modules, and overlays

```text
declaration    → let_decl | mut_decl | const_decl | type_alias_decl | def_decl | extern_decl
               | alias_decl | module_decl | use_decl | source_decl
               | export_decl | export_env_decl | hide_decl | overlay_decl
               | plugin_use_decl ;

let_decl        → "let" binding "=" pipeline_or_expression ;
mut_decl        → "mut" binding "=" pipeline_or_expression ;
const_decl      → "const" binding "=" pipeline_or_expression ;
type_alias_decl → "type" IDENTIFIER "=" typename ;
binding        → variable_decl type_annotation? ;
variable_decl   → "$"? IDENTIFIER ;

def_decl        → attribute_prefix? "def" def_option* command_name type_params? signature_params
                 in_out_types? block ;
def_option      → "--env" | "--wrapped" ;
attribute_prefix
               → attribute NEWLINE (attribute NEWLINE)* ;
attribute       → "@" internal_call ;
extern_decl     → "extern" command_name signature_params ;
alias_decl       → "alias" command_name "=" pipeline ;

module_decl     → "module" module_name block | "module" module_path ;
use_decl        → "use" import_pattern ;
source_decl     → ("source" | "source-env") argument ;
run_expression  → "run" ("--full-reparse" | "-f")? "--"? argument argument* ;
export_decl     → "export" (exportable_declaration | "--help" | "-h")? ;
exportable_declaration
               → def_decl | extern_decl | alias_decl | const_decl | module_decl
               | type_alias_decl | use_decl ;
export_env_decl  → "export-env" block ;
hide_decl       → "hide" import_pattern ;

plugin_use_decl  → "plugin" "use" plugin_import_operand?
                  ("--plugin-config" ("="? plugin_import_operand))? ;
plugin_import_operand → expression ;
overlay_decl    → "overlay" (overlay_action | "--help" | "-h")? ;
overlay_action  → "use" overlay_use_option* argument ("as" argument)? overlay_use_option*
               | "hide" overlay_hide_option* command_name? overlay_hide_option*
               | "new" ("--reload" | "-r")* argument ("--reload" | "-r")* ;
overlay_use_option → "--prefix" | "-p" | "--reload" | "-r" ;
overlay_hide_option
               → "--keep-custom" | "-k" | ("--keep-env" | "-e") argument ;
```

## Statements and command calls

`const`, `type`, and `plugin use` have dedicated local AST forms. Constant
evaluation uses prior constant bindings and const-capable builtin adapters,
not ordinary runtime values. Type aliases capture the type scope at their
declaration and may appear in nested annotations. Plugin imports require the `plugin`
feature and preparation before resolution; a local multiword command named
`plugin use` retains the existing ordinary-call shadowing behavior. The plugin
registry flag may also precede the import operand, and `--help`/`-h` does not
load a registry. `module`, `use`, `hide`, `export`, and `export-env` now have
local AST nodes and ordered preparation/resolution. Export modifiers wrap their
existing declaration nodes; attributes before `export def` are preserved.
Inline modules accept declarations/imports, file modules use the bounded source
loader, and import patterns select public commands/constants/types/submodules.
Environment blocks run on activation, with standalone `export-env` executing at
its site. Top-level export wrappers are accepted. Overlay actions now have local
AST nodes and ordered lexical/committed scope effects. `overlay list` is an
ordinary runtime call. This is a surface description, not complete upstream
behavior parity.

```text
assignment     → cell_ref assign_op pipeline ;
assign_op       → "=" | "+=" | "++=" | "-=" | "*=" | "/=" ;

loop_statement  → for_statement | while_statement | loop_forever ;
for_statement   → "for" variable_decl "in" expression block ;
while_statement → "while" expression block ;
loop_forever    → "loop" block ;

flow_statement  → "return" expression? | "break" | "continue" ;

expression_command
               → environment_assignment* command ;
environment_assignment
               → ENV_NAME "=" (string | variable | bare_word) ;
command        → external_call | internal_call | expression ;
external_call   → "^" external_name external_argument* ;
external_name   → command_name | variable | string ;
external_argument
               → spread | expression | bare_word | string ;
internal_call   → call_name argument* ;
argument       → flag | spread | expression | bare_word ;
flag           → flag_long (("=" expression) | expression)?
               | short_flag (("=" expression) | expression)? ;
flag_long       → "--" flag_name;
short_flag      → "-" SHORT_FLAGS ;
spread         → "..." expression ;

command_name    → string | IDENTIFIER_ALLOW_DASH ;
flag_name      → IDENTIFIER_ALLOW_DASH ;
call_name
               → IDENTIFIER_ALLOW_DASH IDENTIFIER_ALLOW_DASH+ ;
```

**Command-name semantic requirement:** command heads are scope-sensitive. The
parser/resolver must select the longest name that is a command known in the current
parse-time scope, then parse the remaining words as arguments. The EBNF rule above
only admits the possible word sequence; it does not perform name resolution.

## Expressions and precedence

Each rule accepts its own precedence level and every tighter level below it. This
makes expressions such as `1 + 2 * 3` unambiguous without precedence metadata.
Binary repetition in the following rules is left-associative unless stated otherwise.

```text
expression     → range ;
range          → logical_or (range_op logical_or? (range_op logical_or?)?)?
               | range_op logical_or? ;
range_op        → ".." | "..<" ;

logical_or      → logical_xor ("or" logical_xor)* ;
logical_xor     → logical_and ("xor" logical_and)* ;
logical_and     → bit_or ("and" bit_or)* ;
bit_or          → bit_xor ("bit-or" bit_xor)* ;
bit_xor         → bit_and ("bit-xor" bit_and)* ;
bit_and         → comparison ("bit-and" comparison)* ;
comparison     → shift (compare_op shift)* ;
compare_op      → "==" | "!=" | "<" | "<=" | ">" | ">="
               | "=~" | "!~" | "in" | "not-in" | "has" | "not-has"
               | "like" | "not-like" | "starts-with" | "not-starts-with"
               | "ends-with" | "not-ends-with" | "++" ;
shift          → addition (("bit-shl" | "bit-shr") addition)* ;
addition       → multiply (("+" | "-") multiply)* ;
multiply       → power (("*" | "/" | "//" | "mod") power)* ;
power          → unary ("**" power)? ;  // right-associative
unary          → ("not" | "+" | "-") unary | postfix ;
postfix        → simple_expression cell_path? ;

simple_expression → if_expression | try_expression | match_expression | exit_expression
               | collect_expression | where_expression
               | literal | variable | cell_path_literal | table | list | closure
               | record | block | subexpression ;
subexpression  → "(" statement_sequence? ")" ;
block          → "{" statement_sequence? "}" ;
exit_expression → "exit" ("--abort" expression? | expression "--abort"?)? ;
collect_expression
               → "collect" ("--keep-env" closure_operand? | closure_operand "--keep-env"?)? ;
where_expression
               → "where" (closure_operand | row_condition) ;
closure_operand → closure | variable cell_path? | subexpression ;
row_condition  → row_expression ;
row_expression → row_operand (row_operator row_operand)* ;
row_operand    → "not" row_expression | simple_expression ;
row_operator   → compare_op | "+" | "-" | "*" | "/" | "//" | "mod" | "**"
               | "and" | "xor" | "or" ;
```

`collect` and `where` are implemented as dedicated local forms. `collect`
checks deferred stream statuses before invoking its optional closure once.
`where` parses row expressions with the normal binary precedence, with `not`
binding more tightly than logical conjunction/disjunction and less tightly
than comparisons. Bare fields in operator-left/logical positions refer to an
implicit row parameter; comparison right sides stay values. Explicit closures
and closure variables do not gain that parameter. Parenthesized expressions
use ordinary expression parsing, without bare-field expansion. Empty braces
in these closure positions denote an empty closure rather than a record.

`exit` is implemented as dedicated local syntax. It accepts at most one integer
expression and one `--abort` flag, in either order. It is non-returning unless
the interactive runtime warns about live jobs and defers exit. Local command
declarations cannot use `exit` or a multiword name beginning with `exit`;
words such as `exit-status`, data strings/record keys, and explicit external
calls with `^exit` remain available. Unlike the upstream builtin, this local
form is reserved syntax.

## Values, collections, and paths

```text
literal        → FILESIZE | DURATION | DATE | BINARY | interpolated_string
               | raw_string | string | FLOAT | INT | BOOL | "null" ;
string         → single_quoted_string | double_quoted_string | backtick_string ;
variable       → special_variable | "$" IDENTIFIER ;
special_variable
               → "$env" | "$in" | "$it" | "$nu"
               | "$NU_LIB_DIRS" | "$NU_PLUGIN_DIRS" ;

cell_ref        → variable cell_path? | cell_path_literal ;
cell_path_literal
               → "$" cell_path ;
cell_path       → cell_member+ ;
cell_member     → "." path_member "?"? ;
path_member     → string | INT | IDENTIFIER ;

list           → "[" list_item (separator? list_item)* separator? "]"
               | "[" "]" ;
list_item       → spread | expression | bare_word ;

table          → "[" table_header ";" table_row* "]" ;
table_header    → "[" table_header_name (separator? table_header_name)* separator? "]"
               | "[" "]" ;
table_header_name
               → string | IDENTIFIER ;
table_row       → "[" table_row_value (separator? table_row_value)* separator? "]"
               | "[" "]" ;
table_row_value  → expression | bare_word ;

record         → "{" record_item (separator? record_item)* separator? "}"
               | "{" "}" ;
record_item     → record_key ":" expression ;
record_key      → string | IDENTIFIER ;

closure        → "{" "|" closure_parameter ("," closure_parameter)* ","? "|"
                 statement_sequence? "}"
               | "{" "|" "|" statement_sequence? "}"
               | "{" statement_sequence? "}" ;
closure_parameter
               → IDENTIFIER type_annotation? ;
separator      → "," | NEWLINE | ";" ;
```

## Control expressions and patterns

```text
if_expression   → "if" expression block else_clause? ;
else_clause     → "else" if_expression | "else" match_expression | "else" block ;
try_expression  → "try" block catch_clause? finally_clause? ;
catch_clause    → "catch" (closure | block) ;
finally_clause  → "finally" block ;

match_expression
               → "match" expression "{" match_arm (separator match_arm)*
                 separator? "}" ;
match_arm       → pattern guard? "=>" (expression | block) ;
guard          → "if" expression ;
pattern        → single_pattern ("|" single_pattern)* ;
single_pattern  → "_" | literal | variable | list_pattern | record_pattern ;
list_pattern    → "[" pattern ("," pattern)* ","? "]" ;
record_pattern  → "{" record_pattern_item ("," record_pattern_item)* ","? "}" ;
record_pattern_item
               → record_key ":" pattern ;
```

## Signatures, types, imports

```text
signature_params
               → "[" signature_parameter (separator? signature_parameter)*
                 separator? "]" ;
signature_parameter
               → rest_parameter | flag_parameter |  positional_parameter ;
positional_parameter
               → IDENTIFIER "?"? type_annotation? default_value? ;
rest_parameter  → "..." IDENTIFIER type_annotation? ;
flag_parameter  → flag_long ("(" short_flag ")")? type_annotation? default_value? ;
default_value   → "=" expression ;
in_out_types    → ":" "[" in_out_type (separator? in_out_type)* separator? "]"
               | ":" in_out_type ;
in_out_type      → typename "->" typename ;
type_annotation → ":" typename ("@" command_name)? ;
typename       → ("record" | "table") "<" (record_type_field ("," record_type_field)* ","?)? ">" "?"?
               | IDENTIFIER type_args? "?"? ;
type_args      → "<" typename ("," typename)* ","? ">" ;
record_type_field
               → record_key type_annotation? ;
type_params     → "<" IDENTIFIER ("," IDENTIFIER)* ","? ">" ;

import_pattern  → module_ref import_members? ;
module_ref      → module_path | module_name ;
module_path     → PATH | string ;
module_name     → string | command_name ;
import_members  → "*" | command_name
               | "[" import_member (separator? import_member)* separator? "]"
               | "[" "]" ;
import_member   → "*" | string | command_name ;
```

## Lexer contracts

The lexer owns token boundaries, comments, escape decoding, and raw-string delimiter
matching. These are deliberately not expressed as ordinary context-free productions.

```text
line_comment    → "#" characters_until_newline ;
skip           → (space | tab | line_comment)* ;

single_quoted_string
               → "'" any_character_until("'") "'" ;
double_quoted_string
               → '"' (escape | character_except_quote_backslash_or_newline)* '"' ;
backtick_string → "`" any_character_until("`") "`" ;
interpolated_string
               → '$"' interpolation_part* '"'
               | "$'" interpolation_part* "'" ;
```

### Raw-string lexer algorithm

Nushell raw strings begin with one or more `#` characters and use the *same count*
in their closing delimiter:

```text
raw_string       → "r" raw_delimiter raw_content raw_closing_delimiter ;
raw_delimiter    → "#"+ "'" ;
```

The equality between the number of opening and closing `#` characters is not a
regular EBNF/PEG relationship. Implement it in the lexer:

1. After reading `r`, count consecutive `#` characters as `hash_count`. Require
   `hash_count >= 1` and then require an opening `'`.
2. Scan raw content without processing escapes or interpolation.
3. At each `'`, check whether it is immediately followed by `hash_count` `#`
   characters.
4. If so, consume that quote and those hashes and emit one `RAW_STRING` token.
   Otherwise, keep scanning; that quote belongs to the content.
5. If EOF is reached first, emit an unterminated-raw-string error whose span starts
   at the opening `r`.

Examples:

```text
r#'text with 'quotes''#            // one-hash delimiter
r###'r##'nested-looking text'##'### // three-hash delimiter
r##'a '# is content; '## closes'##  // only quote + two hashes closes
```

A PEG may retain a placeholder such as `RAW_STRING ← lexer_raw_string`, but it should
not use independent `'#'+` expressions for the opener and closer because that admits
mismatched delimiters.

## Parse-time semantic requirements (not PEG)

Nushell parses a complete source unit before ordinary evaluation. Some declarations
and commands therefore have syntax *and* parse-time effects. The PEG/EBNF should
accept their structure; a resolver/semantic pass must enforce the following rules in
source order.

### Parse-time declarations and scope

- `const name = expression` requires a constant-evaluable expression. Store the
  resulting value in the parse-time constant scope.
- `def`, `extern`, `alias`, `module`, and their `export` variants register names in
  the parse-time declaration/module scope when their declaration is processed.
- Parse-time scope determines multiword command resolution and which imported or
  overlaid names are available to subsequent source.

### Parse-time loading and mutation

- `source`, `source-env`, `use`, `overlay use`, and `plugin use` require arguments
  that the parser can resolve without ordinary runtime evaluation. Where Nushell
  permits computed inputs, they must be constant-evaluable.
- After syntax construction, strict preparation resolves module/script/plugin
  paths and locally parses file contents or imports signatures. Ordered resolution
  introduces declarations in the appropriate lexical scope. Editing requests
  inspect inline/cached metadata without preparing files or executing commands.
- `hide` and `overlay hide` operate on names/overlays that are known in that scope.
- Context checks are semantic: for example, `export` forms are valid only where the
  module/export context allows them.

### Diagnostics

The resolver should diagnose a non-constant parser-keyword argument at its argument
span, an unresolved path/name at the corresponding operand, and a source-order
failure with a note that Nushell resolves parser keywords before normal evaluation.

```nu
# Valid: `root` is known while this source unit is parsed.
const root = $nu.default-config-dir | path join "modules"
use $"($root)/tools.nu" *

# Invalid: ordinary `let` values do not exist until evaluation.
let root = $nu.default-config-dir
use $"($root)/tools.nu" *
```

This separation is required by Nushell's parse-then-evaluate execution model and its
restricted parse-time constant evaluation.

The local `source`, `source-env`, and `run` forms require a constant string path
or `null`. Source preparation precedes binding and uses the referring file's
directory, shell cwd, then visible constant/stack `NU_LIB_DIRS`. `source` extends
the caller's lexical scope at its statement; `source-env` isolates declarations
and propagates environment changes. `run` isolates declarations and environment,
passes pipeline input, and invokes `def main` when present. Its options stop at
the path, so later flags bind to main. `--full-reparse`/`-f` before the path
selects local runtime compilation instead of the prepared body. `null` is a
no-op for sourcing and input passthrough for `run`. File variables are restored
on success, error, and exit. Cycles, 64-file nesting, and files over 16 MiB are
rejected. Editing parses the same syntax without opening files. Keyword help,
main subcommands, and declaration options are not implemented.

## Deliberate omissions

This document does not enumerate every built-in command. Built-ins and subcommands
are accepted by `internal_call`/`command_name`; their command-specific signatures and
semantics belong in the command registry, not the grammar.

Overlay use options are `--prefix`/`-p` and `--reload`/`-r`; overlay new accepts
`--reload`/`-r`. Options may precede or follow the operand. Overlay hide accepts
`--keep-custom`/`-k` and `--keep-env`/`-e` followed by an expression evaluating to
a string list. `as` introduces a constant rename. Use accepts `null` as a no-op;
new/use/hide names otherwise require compile-time strings. The default overlay
cannot be hidden, and reactivation must retain its prefix/rename identity.
Changed file overlays are loaded only during strict preparation and use local
IR environment blocks at runtime. General keyword help and aliases of these
actions remain unsupported.
