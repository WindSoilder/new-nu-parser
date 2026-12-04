mut count: int = 0

# EXPECT-ERROR: a mutable variable's initializer must satisfy its annotation.
mut bad_initial_count: int = "zero"

# Valid simple and compound assignments.
$count = 1
$count += 2
$count *= 3

# EXPECT-ERROR: assignment must preserve the variable's int type.
$count = "one"

# EXPECT-ERROR: += must apply numeric addition for an int variable.
$count += "two"

# EXPECT-ERROR: -= must apply numeric subtraction for an int variable.
$count -= "two"

# EXPECT-ERROR: /= produces float, which cannot be stored back into int.
$count /= 2

mut names: list<string> = ["alice"]
$names ++= ["bob"]

# EXPECT-ERROR: append assignment must preserve list<string>.
$names ++= [1]
