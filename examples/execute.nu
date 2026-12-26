# Run from the repository: cargo run -- --run --no-print examples/execute.nu
# Creates direct-ir-example.txt in the current directory.
def scale [factor: int] {
  $in | each {|value| $value * $factor}
}

let values = [1 2 3]
mut completed = false
let total = try {
  $values | scale 2 | math sum
} catch {
  0
} finally {
  $completed = true
}

$"total=($total), completed=($completed)" o> direct-ir-example.txt
open --raw 'direct-ir-example.txt'
