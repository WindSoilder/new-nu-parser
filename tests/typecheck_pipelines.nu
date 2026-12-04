def int-to-string [] : int -> string {
  "converted"
}

def overloaded [] : [int -> string, string -> int] {
  if true { 1 } else { "ordinary" }
}

def record-to-int [] : record<value: int> -> int {
  1
}

def string-to-bool [] : string -> bool {
  true
}

# The selected signature determines the call's output type.
let string_output: string = 1 | int-to-string
let overloaded_string: string = 1 | overloaded
let overloaded_int: int = "text" | overloaded
let record_output: int = {value: 1} | record-to-int

# EXPECT-ERROR: int-to-string does not accept string input.
let bad_input = "not an int" | int-to-string

# EXPECT-ERROR: overloaded accepts neither bool input.
let no_overload = true | overloaded

# EXPECT-ERROR: a command requiring int cannot be called with implicit nothing input.
let missing_input = int-to-string

# EXPECT-ERROR: record-to-int requires a record with value: int.
let wrong_record_input = {value: "one"} | record-to-int

# EXPECT-ERROR: the body output does not match the declared int output.
def wrong-body [] : nothing -> int {
  "not an int"
}
