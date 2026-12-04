# Arithmetic and numeric promotion.
let int_sum = 1 + 2
let float_sum = 1 + 2.5
let difference = 5 - 2
let product = 3 * 4
let quotient = 5 / 2
let floor_quotient = 5 // 2
let remainder = 5 mod 2
let power = 2 ** 3

# String, comparison, equality, boolean, membership, regex, and append operators.
let string_sum = "nu" + "shell"
let comparison = 1 < 2.5
let equality = 1 == 1.0
let boolean_result = true and false
let membership = 2 in [1, 2, 3]
let regex_result = "nushell" =~ "nu.*"
let appended = [1, 2] ++ [3.5]

# EXPECT-ERROR: unsupported operand combinations.
let bad_add = "value" + 1
let bad_subtract = "value" - 1
let bad_multiply = "value" * 2
let bad_divide = true / 2
let bad_floor_divide = 5 // "two"
let bad_modulo = false mod 2
let bad_power = 2 ** "three"
let bad_boolean = 1 and true
let bad_membership = "two" in [1, 2, 3]
let bad_comparison = 1 < "two"
let bad_regex = "nushell" =~ 42
let bad_append = [1, 2] ++ "three"
