def add [x: int, y: int] : nothing -> int {
  $x + $y
}

def configure [--count: int = 1, --verbose] {
  [$count, $verbose]
}

def optional-value [value?: string] {
  $value
}

def collect-names [...names: string] {
  $names
}

def short-flag [--count(-c): int = 1] {
  $count
}

def inferred-default [value = 3] {
  $value
}

let sum = add 1 2
let defaults = configure
let configured = configure --count 3 --verbose
let absent = optional-value
let present = optional-value "hello"
let names = collect-names "alice" "bob"
let short_count = short-flag -c 3
let inferred_value = inferred-default 4

# EXPECT-ERROR: x must be int.
let bad_add = add "one" 2

# EXPECT-ERROR: --count must be int.
let bad_flag = configure --count "many"

# EXPECT-ERROR: every rest argument must be string.
let bad_rest = collect-names "alice" 2

# EXPECT-ERROR: an annotated default must satisfy the flag's type.
def bad-default [--count: int = "many"] {
  $count
}

# EXPECT-ERROR: an unannotated parameter adopts its default value's type.
let bad_inferred_default = inferred-default "four"

# EXPECT-ERROR: a short flag value has the same type as its long form.
let bad_short_flag = short-flag -c "many"
