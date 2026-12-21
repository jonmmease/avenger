//! The variables that widgets set: the check of a value that a widget set against the type of
//! its variable, which the hosts that run a script again with the value share.

use arrow::datatypes::DataType;
use datafusion_common::ScalarValue;

/// Whether the types `found` and `declared` hold the same values: they are equal, or they are
/// lists or structs of such types, whatever the names of the items of the lists and whatever
/// the types say of nulls.
fn same_values(found: &DataType, declared: &DataType) -> bool {
    match (found, declared) {
        (DataType::List(found), DataType::List(declared)) => {
            same_values(found.data_type(), declared.data_type())
        }
        (DataType::Struct(found), DataType::Struct(declared)) => {
            found.len() == declared.len()
                && (found.iter().zip(declared)).all(|(found, declared)| {
                    found.name() == declared.name()
                        && same_values(found.data_type(), declared.data_type())
                })
        }
        (
            DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View,
            DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View,
        ) => true,
        (found, declared) => found == declared,
    }
}

/// `value`, which a widget set, as a value of its variable, whose type is `declared`, or `None`
/// for a value of another type: a widget sets values of the type of its variable, and no run
/// casts one. Types of the same values differ only in the names of the items of their lists and
/// in what they say of nulls, and a value of such a type takes the type of the variable.
pub fn variable_value(value: &ScalarValue, declared: &DataType) -> Option<ScalarValue> {
    let found = value.data_type();
    if !same_values(&found, declared) {
        return None;
    }
    match &found == declared {
        true => Some(value.clone()),
        false => value.cast_to(declared).ok(),
    }
}
