# Homogeneous and numeric-widened lists.
let ints = [1, 2, 3]
let numbers = [1, 2.5]

# The common element type should be record<a: int>.
let records = [{a: 1}, {a: 2, b: "extra"}]

# The element type should eventually be oneof<int, string>, not any.
let mixed = [1, "two"]

# Infer column types, including unions for mixed columns.
let table = [[a, b]; [1, "one"], [2, "two"]]
let table_mixed_type = [[a, b]; [1, 3], [2, "two"]]

# check against the expected type.
let invalid_ints: list<int> = [1, "str"]
let invalid_record: record<a: int, b: string> = {a: 1, b: 2}
# EXPECT-ERROR: the second row has the wrong type in column b.
let invalid_table: table<a: int, b: string> = [[a, b]; [1, "one"], [2, 3]]
# EXPECT-ERROR: required column b is missing.
let invalid_table_columns: table<a: int, b: string> = [[a, c]; [1, "one"]]
