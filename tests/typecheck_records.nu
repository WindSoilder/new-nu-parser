def accept-person [person: record<name: string, age: int>] {
  $person
}

def accept-contact [contact: record<name: string, email?: string>] {
  $contact
}

# Exact record type.
let exact = accept-person {name: "Nu", age: 4}

# Width subtyping: extra fields are allowed.
let with_extra = accept-person {name: "Nu", age: 4, height: "5-9"}

# Optional fields may be absent or present with their declared type.
let without_email = accept-contact {name: "Nu"}
let with_email = accept-contact {name: "Nu", email: "nu@example.com"}

# EXPECT-ERROR: the required age field is missing.
let missing_age = accept-person {name: "Nu"}

# EXPECT-ERROR: the required name field is missing. This exercises end-of-field-list handling.
let missing_name = accept-person {age: 4}

# EXPECT-ERROR: age has the wrong type.
let wrong_age = accept-person {name: "Nu", age: "four"}

# EXPECT-ERROR: a present optional field must satisfy its declared type.
let wrong_email = accept-contact {name: "Nu", email: 4}
