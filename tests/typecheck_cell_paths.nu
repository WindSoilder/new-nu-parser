let nested_record = {items: [{value: 1}]}

# These paths should retain their nested static types.
let items: list<record<value: int>> = $nested_record.items
let first_item: record<value: int> = $nested_record.items.0
let value: int = $nested_record.items.0.value

# EXPECT-ERROR: the selected record field is int, not string.
let wrong_value: string = $nested_record.items.0.value

# EXPECT-ERROR: the selected field is list<record<value: int>>, not string.
let wrong_items: string = $nested_record.items
