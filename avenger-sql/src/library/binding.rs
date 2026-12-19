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
                "ARRAY_SORT"
                    | "DATE_BUCKET"
                    | "DATETIME_BUCKET"
                    | "TIMESTAMP_BUCKET"
                    | "GENERATE_DATE_ARRAY"
                    | "GENERATE_TIMESTAMP_ARRAY"
                    | "CORR"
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
/// Argument positions are in source order, including an implicit receiver.
/// A slot may receive several positions when it is repeated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub slots: Vec<usize>,
    pub arguments: Vec<Vec<usize>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    AfterNamed(usize),
    Unknown(usize),
    PositionalOnly(usize),
    Duplicate(usize, usize),
    Extra(usize),
    Missing(usize),
}

impl Failure {
    pub fn argument(self) -> Option<usize> {
        match self {
            Self::AfterNamed(i)
            | Self::Unknown(i)
            | Self::PositionalOnly(i)
            | Self::Duplicate(i, _)
            | Self::Extra(i) => Some(i),
            Self::Missing(_) => None,
        }
    }
    pub fn message(self, name: &str, slots: &[Slot], labels: &[Option<&str>]) -> String {
        match self {
            Self::AfterNamed(_) => "A positional argument cannot follow a named argument".into(),
            Self::Unknown(i) => format!(
                "{name} has no parameter named `{}`",
                labels[i].unwrap_or_default()
            ),
            Self::PositionalOnly(i) => format!(
                "{name} takes `{}` as a positional argument only",
                labels[i].unwrap_or_default()
            ),
            Self::Duplicate(_, slot) => {
                format!("Argument {} of {name} was supplied twice", slots[slot].name)
            }
            Self::Missing(slot) => format!(
                "No matching signature for function {name}: the argument {} is missing",
                slots[slot].name
            ),
            Self::Extra(_) => {
                let n = slots.iter().filter(|s| s.positional).count();
                let others = slots
                    .iter()
                    .filter(|s| !s.positional)
                    .take(4)
                    .map(|s| format!("`{} => ...`", s.name))
                    .collect::<Vec<_>>();
                let count = match n {
                    0 => "no positional argument".into(),
                    1 => "1 positional argument".into(),
                    n => format!("{n} positional arguments"),
                };
                if others.is_empty() {
                    format!("No matching signature for function {name}: takes {count}")
                } else {
                    format!(
                        "{name} takes {count}, and its other parameters by name, as {}",
                        others.join(", ")
                    )
                }
            }
        }
    }
}

pub fn bind(slots: &[Slot], labels: &[Option<&str>], star: bool) -> Result<Binding, Failure> {
    let result = prefix(slots, labels)?;
    for (i, s) in slots.iter().enumerate() {
        if s.required && result.arguments[i].is_empty() && !(star && i == 0 && !s.repeated) {
            return Err(Failure::Missing(i));
        }
    }
    Ok(result)
}

/// Bind known arguments without requiring the caller to have finished typing.
pub fn prefix(slots: &[Slot], labels: &[Option<&str>]) -> Result<Binding, Failure> {
    let mut result = Binding {
        slots: Vec::with_capacity(labels.len()),
        arguments: vec![Vec::new(); slots.len()],
    };
    let mut named = false;
    let mut positions = slots
        .iter()
        .enumerate()
        .filter(|(_, s)| s.positional)
        .peekable();
    for (i, label) in labels.iter().enumerate() {
        let index = if let Some(label) = label {
            named = true;
            let index = slots
                .iter()
                .position(|s| s.name.eq_ignore_ascii_case(label))
                .ok_or(Failure::Unknown(i))?;
            if !slots[index].named {
                return Err(Failure::PositionalOnly(i));
            }
            index
        } else {
            if named {
                return Err(Failure::AfterNamed(i));
            }
            let &(index, slot) = positions.peek().ok_or(Failure::Extra(i))?;
            if !slot.repeated {
                positions.next();
            }
            index
        };
        if !slots[index].repeated && !result.arguments[index].is_empty() {
            return Err(Failure::Duplicate(i, index));
        }
        result.slots.push(index);
        result.arguments[index].push(i);
    }
    Ok(result)
}

/// A receiver rules a form out only when its known type cannot match.
/// Other arguments can still supply evidence to an unconstrained variable.
pub fn accepts_receiver(
    input: &super::Ty,
    pattern: &super::Ty,
    vars: &[(String, Vec<super::Ty>)],
) -> bool {
    use super::inference::{bounded, infer, Input};
    let mut evidence = std::collections::BTreeMap::new();
    let mut value = Input::new(input.clone(), None);
    value.literal = !matches!(input, super::Ty::Array(_));
    if !value.collect(pattern, &mut evidence) {
        return false;
    }
    let mut inferred = std::collections::BTreeMap::new();
    for (name, values) in evidence {
        if values.iter().all(|v| v.ty == super::Ty::Null) {
            continue;
        }
        let allowed = vars
            .iter()
            .find(|(v, _)| v.eq_ignore_ascii_case(&name))
            .map_or(&[][..], |(_, types)| types.as_slice());
        let Some(ty) = infer(&values).and_then(|t| bounded(&values, t, allowed)) else {
            return false;
        };
        inferred.insert(name, ty);
    }
    value.cost(&pattern.substitute(&inferred)).is_some()
}
