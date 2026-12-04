# Numeric range bounds are valid.
let bounded = 1..10
let start = 1
let end = 10
let variable_bounded = $start..$end

# EXPECT-ERROR: every range bound must be numeric.
let bad_start = "one"..10
