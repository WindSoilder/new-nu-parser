def int-to-string [] : int -> string {
  "converted"
}

def overloaded [] : [int -> oneof<int, string>] {
  3
}

def record-to-int [] : record<value: int> -> int {
  "xx"
}

def string-to-bool [] : string -> bool {
  true
}

