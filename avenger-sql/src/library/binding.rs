//! How callers supply each argument. Types, documentation and executable
//! bodies stay with the form or declaration that owns the parameter.
use super::{is_by, Arity, FormArg, Signature};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Value,
    Constant,
    Target,
    Table,
    Column,
    Columns,
    OutputName,
}

#[derive(Clone, Copy, Debug)]
pub struct Slot<'a> {
    pub name: &'a str,
    pub role: Role,
    pub positional: bool,
    pub named: bool,
    pub repeated: bool,
    pub required: bool,
    pub accepts_untyped_null: bool,
}

impl<'a> Slot<'a> {
    pub fn declared(name: &'a str, role: Role, optional: bool) -> Self {
        Self {
            name,
            role,
            positional: true,
            named: true,
            repeated: false,
            required: !optional,
            accepts_untyped_null: true,
        }
    }

    pub fn library(name: &str, arg: &'a FormArg) -> Self {
        let repeated = arg.arity == Arity::Repeated;
        let positional_only = is_by(name)
            || matches!(
                name,
                "CORR"
                    | "COVAR_POP"
                    | "COVAR_SAMP"
                    | "NTH_VALUE"
                    | "IEEE_DIVIDE"
                    | "IS_INF"
                    | "CBRT"
                    | "SAFE_ADD"
                    | "SAFE_SUBTRACT"
                    | "SAFE_MULTIPLY"
                    | "SAFE_NEGATE"
                    | "BIT_COUNT"
            )
            || (matches!(name, "BIT_AND" | "BIT_OR" | "BIT_XOR") && arg.param == "value");
        Self {
            name: &arg.param,
            role: if arg.writes {
                Role::Target
            } else {
                Role::Value
            },
            positional: !arg.named_only,
            named: !repeated && !positional_only,
            repeated,
            required: arg.arity == Arity::Required
                || (repeated
                    && matches!(
                        name,
                        "CONCAT" | "COALESCE" | "GREATEST" | "LEAST" | "ARRAY_CONCAT"
                    )),
            accepts_untyped_null: !(name == "ARRAY_CONCAT"
                || (name == "RANGE_BUCKET" && arg.param == "boundaries")),
        }
    }
}

impl Signature {
    pub fn slots<'a>(&'a self, name: &str) -> Vec<Slot<'a>> {
        self.args.iter().map(|a| Slot::library(name, a)).collect()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_form_exposes_its_parameters_in_declaration_order() {
        for function in crate::library::Library::shared().functions() {
            for form in &function.forms {
                let slots = form.signature.slots(&function.name);
                for (slot, arg) in slots.iter().zip(&form.signature.args) {
                    assert!(
                        slot.named || slot.positional,
                        "{}: {}",
                        function.name,
                        slot.name
                    );
                    assert_eq!(slot.name, arg.param);
                    assert!(!slot.repeated || !slot.named);
                    assert!(
                        function.param_named(slot.name).is_some(),
                        "{}: {}",
                        function.name,
                        slot.name
                    );
                }
            }
        }
    }
}
