//! The merge of the scale specs of a shared scale by the agreement rule of `Scale`, and of the
//! axes and the legends of its encodings by the rule of `Encoding.axis`: the specs and the guides
//! of the layers that share a scale must agree, and the merged one takes each field, at every
//! depth, that one of them sets.
//!
//! build.rs generates the field-by-field merge of the axes, the legends, the options of the scale
//! types, the pins of the fits, and the widgets from the descriptors of the format, so a field that
//! the format adds merges by the rule of its kind.

use crate::proto::{
    self,
    scale::{self, Domain, Range, Sort},
};

/// Why two specs disagree, as the end of a sentence about them, such as "set `range` to
/// different values".
pub(crate) type Disagreement = String;

pub(crate) type Merged = std::result::Result<(), Disagreement>;

/// Whether the values that two `ValueRef`s refer to are equal.
pub(crate) type SameValue<'a> = dyn Fn(proto::ValueRef, proto::ValueRef) -> bool + 'a;

/// A message whose fields merge one by one. build.rs implements it for each message that the
/// specs of a shared scale merge field by field.
pub(crate) trait MergeFields {
    /// Merges `other` into `self`, where `path` names `self` in a disagreement.
    fn merge_fields(&mut self, other: &Self, same: &SameValue, path: &str) -> Merged;
}

/// A message whose fields can be overridden field by field, with `other` winning where set.
#[cfg_attr(not(feature = "functions"), allow(dead_code))]
pub(crate) trait OverrideFields {
    fn override_fields(&mut self, other: &Self);
}

#[cfg_attr(not(feature = "functions"), allow(dead_code))]
fn override_plain<T: Default + PartialEq + Copy>(dst: &mut T, src: &T) {
    if *src != T::default() {
        *dst = *src;
    }
}

fn differ(field: &str) -> Disagreement {
    format!(
        "set `{}` to different values",
        field.trim_start_matches('.')
    )
}

/// An `optional` field or a message that does not merge field by field, set when it is `Some`.
fn optional<T: PartialEq + Clone>(
    merged: &mut Option<T>,
    other: &Option<T>,
    field: &str,
) -> Merged {
    match (merged.as_ref(), other) {
        (_, None) => Ok(()),
        (None, Some(other)) => {
            *merged = Some(other.clone());
            Ok(())
        }
        (Some(value), Some(other)) if value == other => Ok(()),
        _ => Err(differ(field)),
    }
}

/// A string field, set when it is not empty.
fn text(merged: &mut String, other: &str, field: &str) -> Merged {
    match (merged.is_empty(), other.is_empty()) {
        (_, true) => Ok(()),
        (true, false) => {
            *merged = other.to_string();
            Ok(())
        }
        (false, false) if merged == other => Ok(()),
        _ => Err(differ(field)),
    }
}

/// An enum field, set when it is not its zero value.
fn enumeration(merged: &mut i32, other: &i32, field: &str) -> Merged {
    match (*merged, *other) {
        (_, 0) => Ok(()),
        (0, other) => {
            *merged = other;
            Ok(())
        }
        (value, other) if value == other => Ok(()),
        _ => Err(differ(field)),
    }
}

/// A scalar field without a state of being not set, whose values must be equal.
fn plain<T: PartialEq>(merged: &mut T, other: &T, field: &str) -> Merged {
    match merged == other {
        true => Ok(()),
        false => Err(differ(field)),
    }
}

/// The classes of an axis or a legend, which join: the merged one has each class of either, in
/// order.
fn classes(merged: &mut Vec<String>, other: &[String], _field: &str) -> Merged {
    for class in other {
        if !merged.contains(class) {
            merged.push(class.clone());
        }
    }
    Ok(())
}

/// A repeated field, set when it is not empty.
fn repeated<T: PartialEq + Clone>(merged: &mut Vec<T>, other: &Vec<T>, field: &str) -> Merged {
    match (merged.is_empty(), other.is_empty()) {
        (_, true) => Ok(()),
        (true, false) => {
            *merged = other.clone();
            Ok(())
        }
        (false, false) if merged == other => Ok(()),
        _ => Err(differ(field)),
    }
}

/// A reference to a value, set when it is `Some`, which agrees with another reference to an equal
/// value.
fn reference(
    merged: &mut Option<proto::ValueRef>,
    other: &Option<proto::ValueRef>,
    same: &SameValue,
    field: &str,
) -> Merged {
    match (*merged, *other) {
        (_, None) => Ok(()),
        (None, Some(other)) => {
            *merged = Some(other);
            Ok(())
        }
        (Some(value), Some(other)) if same(value, other) => Ok(()),
        _ => Err(differ(field)),
    }
}

include!(concat!(env!("OUT_DIR"), "/merge.rs"));

/// Merges `other` into `merged`. Their types must be equal, the custom scales of one name, or a
/// band and a point scale share a band scale. Summary and data domains merge, with their fit fields
/// field by field into `merged`, and explicit and selection domains must be equal, selection
/// domains with their fit fields. The range and the navigation that one spec sets is the merged
/// value, and those that both set must be equal, and a reversed spec reverses the merged one. The
/// options of the type merge field by field.
pub(crate) fn merge(merged: &mut proto::Scale, other: &proto::Scale, same: &SameValue) -> Merged {
    merge_type(&mut merged.r#type, &other.r#type, same)?;
    merge_domain(&mut merged.domain, other.domain.as_ref(), same)?;
    match (&merged.domain, &other.domain) {
        (Some(Domain::Selection(_)), Some(Domain::Selection(_)))
            if !fit_equal(merged, other, same) =>
        {
            return Err(differ("domain"))
        }
        _ => merge_fit(merged, other, same)?,
    }
    optional(&mut merged.range, &other.range, "range").or_else(|reason| {
        // Ranges of values are equal when their values are.
        match (&merged.range, &other.range) {
            (Some(Range::Values(a)), Some(Range::Values(b))) if same(*a, *b) => Ok(()),
            _ => Err(reason),
        }
    })?;
    merged.reverse |= other.reverse;
    optional(&mut merged.navigation, &other.navigation, "navigation")
}

/// Merges the axis and the legend of `other`, an encoding of a shared scale, into `axis` and
/// `legend` by the rule of `Encoding.axis`: field by field, where a setting that one sets is the
/// merged one, settings that both set must be equal, and the classes join.
pub(crate) fn merge_guides(
    axis: &mut Option<proto::Axis>,
    legend: &mut Option<proto::Legend>,
    other: &proto::Encoding,
    same: &SameValue,
) -> Merged {
    optional_merged(axis, &other.axis, same, "axis")?;
    optional_merged(legend, &other.legend, same, "legend")
}

/// Merges the fit fields of `other` into `merged`, field by field.
fn merge_fit(merged: &mut proto::Scale, other: &proto::Scale, same: &SameValue) -> Merged {
    optional(&mut merged.zero, &other.zero, "zero")?;
    optional(&mut merged.nice, &other.nice, "nice")?;
    optional_merged(&mut merged.pin, &other.pin, same, "pin")?;
    reference(
        &mut merged.domain_empty,
        &other.domain_empty,
        same,
        "domain_empty",
    )?;
    optional(&mut merged.sort, &other.sort, "sort").or_else(|reason| {
        // Preferred orders are equal when their values are.
        match (&merged.sort, &other.sort) {
            (Some(Sort::Preferred(a)), Some(Sort::Preferred(b))) if same(*a, *b) => Ok(()),
            _ => Err(reason),
        }
    })
}

/// The fit fields of `scale`, with no other field.
fn fit_fields(scale: &proto::Scale) -> proto::Scale {
    proto::Scale {
        zero: scale.zero,
        nice: scale.nice,
        pin: scale.pin,
        domain_empty: scale.domain_empty,
        sort: scale.sort,
        ..Default::default()
    }
}

/// Whether two specs set the same fit fields to the same values.
fn fit_equal(a: &proto::Scale, b: &proto::Scale, same: &SameValue) -> bool {
    let (a, b) = (fit_fields(a), fit_fields(b));
    let (mut ab, mut ba) = (a.clone(), b.clone());
    // A field that one sets and the other does not changes the merge of the other.
    merge_fit(&mut ab, &b, same).is_ok()
        && merge_fit(&mut ba, &a, same).is_ok()
        && ab == a
        && ba == b
}

/// Merges an optional message field by field: an absent side takes the other, and two present
/// sides merge their fields.
fn optional_merged<T: MergeFields + Clone>(
    merged: &mut Option<T>,
    other: &Option<T>,
    same: &SameValue,
    name: &str,
) -> Merged {
    match (merged.as_mut(), other) {
        (_, None) => Ok(()),
        (None, Some(other)) => {
            *merged = Some(other.clone());
            Ok(())
        }
        (Some(merged), Some(other)) => merged.merge_fields(other, same, name),
    }
}

/// The type of both specs, with its options merged.
fn merge_type(
    merged: &mut Option<scale::Type>,
    other: &Option<scale::Type>,
    same: &SameValue,
) -> Merged {
    use scale::Type;
    let (Some(merged_type), Some(other)) = (merged.as_mut(), other.as_ref()) else {
        return Ok(());
    };
    // A point scale's options as the options of the band scale that it shares.
    let as_band = |point: &proto::PointScale| -> Result<proto::BandScale, Disagreement> {
        if point.padding.is_some() {
            return Err("set the `padding` of a point scale, which is invalid on the band scale that they share".to_string());
        }
        Ok(proto::BandScale {
            align: point.align,
            round: point.round,
            clip_padding_lower: point.clip_padding_lower,
            clip_padding_upper: point.clip_padding_upper,
            ..Default::default()
        })
    };
    match (merged_type, other) {
        (Type::Custom(merged), Type::Custom(other)) => {
            if merged.name != other.name {
                return Err(differ("custom.name"));
            }
            for (name, value) in &other.options {
                match merged.options.get(name) {
                    Some(known) if known == value => {}
                    Some(_) => return Err(differ(&format!("custom.options.{name}"))),
                    None => {
                        merged.options.insert(name.clone(), value.clone());
                    }
                }
            }
            Ok(())
        }
        (Type::Band(band), Type::Point(point)) => band.merge_fields(&as_band(point)?, same, "band"),
        (merged_type @ Type::Point(_), Type::Band(other_band)) => {
            let Type::Point(point) = merged_type else {
                unreachable!("the type is a point scale")
            };
            let mut band = as_band(point)?;
            band.merge_fields(other_band, same, "band")?;
            *merged_type = Type::Band(band);
            Ok(())
        }
        (Type::Linear(a), Type::Linear(b)) => a.merge_fields(b, same, "linear"),
        (Type::Log(a), Type::Log(b)) => a.merge_fields(b, same, "log"),
        (Type::Pow(a), Type::Pow(b)) => a.merge_fields(b, same, "pow"),
        (Type::Symlog(a), Type::Symlog(b)) => a.merge_fields(b, same, "symlog"),
        (Type::Time(a), Type::Time(b)) => a.merge_fields(b, same, "time"),
        (Type::Band(a), Type::Band(b)) => a.merge_fields(b, same, "band"),
        (Type::Point(a), Type::Point(b)) => a.merge_fields(b, same, "point"),
        (Type::NestedBand(a), Type::NestedBand(b)) => a.merge_fields(b, same, "nested_band"),
        (Type::Ordinal(a), Type::Ordinal(b)) => a.merge_fields(b, same, "ordinal"),
        (Type::Quantile(a), Type::Quantile(b)) => a.merge_fields(b, same, "quantile"),
        (Type::Quantize(a), Type::Quantize(b)) => a.merge_fields(b, same, "quantize"),
        (Type::Threshold(a), Type::Threshold(b)) => a.merge_fields(b, same, "threshold"),
        _ => Err(differ("type")),
    }
}

/// Whether a domain is inferred: the producer's summary or, when unset, the layer's data.
pub(crate) fn inferred(domain: Option<&Domain>) -> bool {
    matches!(domain, None | Some(Domain::Summary(_)))
}

fn domain_equal(a: Option<&Domain>, b: Option<&Domain>, same: &SameValue) -> bool {
    use proto::selection_domain::Fallback;
    match (a, b) {
        (Some(Domain::Explicit(a)), Some(Domain::Explicit(b))) => same(*a, *b),
        (Some(Domain::Selection(a)), Some(Domain::Selection(b))) => {
            a.selection == b.selection
                && a.channel == b.channel
                && match (&a.fallback, &b.fallback) {
                    (Some(Fallback::Explicit(x)), Some(Fallback::Explicit(y)))
                    | (Some(Fallback::Summary(x)), Some(Fallback::Summary(y))) => same(*x, *y),
                    (None, None) => true,
                    _ => false,
                }
        }
        (a, b) => a == b,
    }
}

/// Merges the domain of `other` into `merged`: summary and data domains merge, and `merged` keeps
/// its own, and explicit and selection domains must be equal.
fn merge_domain(merged: &mut Option<Domain>, other: Option<&Domain>, same: &SameValue) -> Merged {
    match (inferred(merged.as_ref()), inferred(other)) {
        (true, true) => Ok(()),
        (false, false) if domain_equal(merged.as_ref(), other, same) => Ok(()),
        (false, false) => Err(differ("domain")),
        _ => Err("set an explicit or a selection domain and a summary or a data domain, which is a conflict".to_string()),
    }
}

/// Overrides `base` with any fields set on `over`. When `over` sets an explicit domain (or a
/// selection domain with an explicit fallback), default interval fit fields on `base` are cleared
/// before applying `over`'s fit fields so validation never sees both.
#[cfg_attr(not(feature = "functions"), allow(dead_code))]
pub(crate) fn override_scale(base: &mut proto::Scale, over: &proto::Scale) {
    use proto::selection_domain::Fallback;
    use scale::Type;
    match (&mut base.r#type, &over.r#type) {
        (_, None) => {}
        (Some(Type::Custom(a)), Some(Type::Custom(b))) if a.name == b.name => {
            for (k, v) in &b.options {
                a.options.insert(k.clone(), v.clone());
            }
        }
        (Some(Type::Linear(a)), Some(Type::Linear(b))) => a.override_fields(b),
        (Some(Type::Log(a)), Some(Type::Log(b))) => a.override_fields(b),
        (Some(Type::Pow(a)), Some(Type::Pow(b))) => a.override_fields(b),
        (Some(Type::Symlog(a)), Some(Type::Symlog(b))) => a.override_fields(b),
        (Some(Type::Time(a)), Some(Type::Time(b))) => a.override_fields(b),
        (Some(Type::Band(a)), Some(Type::Band(b))) => a.override_fields(b),
        (Some(Type::Point(a)), Some(Type::Point(b))) => a.override_fields(b),
        (Some(Type::NestedBand(a)), Some(Type::NestedBand(b))) => a.override_fields(b),
        (Some(Type::Ordinal(a)), Some(Type::Ordinal(b))) => a.override_fields(b),
        (Some(Type::Quantile(a)), Some(Type::Quantile(b))) => a.override_fields(b),
        (Some(Type::Quantize(a)), Some(Type::Quantize(b))) => a.override_fields(b),
        (Some(Type::Threshold(a)), Some(Type::Threshold(b))) => a.override_fields(b),
        (slot, Some(over_ty)) => *slot = Some(over_ty.clone()),
    }
    if let Some(dom) = &over.domain {
        let is_explicit = matches!(
            dom,
            Domain::Explicit(_)
                | Domain::Selection(proto::SelectionDomain {
                    fallback: Some(Fallback::Explicit(_)),
                    ..
                })
        );
        if is_explicit {
            base.zero = None;
            base.nice = None;
            base.pin = None;
            base.domain_empty = None;
        }
        base.domain = Some(dom.clone());
    }
    if over.zero.is_some() {
        base.zero = over.zero;
    }
    if over.nice.is_some() {
        base.nice = over.nice;
    }
    match (&mut base.pin, &over.pin) {
        (_, None) => {}
        (slot @ None, Some(p)) => *slot = Some(p.clone()),
        (Some(a), Some(b)) => a.override_fields(b),
    }
    if over.domain_empty.is_some() {
        base.domain_empty = over.domain_empty;
    }
    if over.sort.is_some() {
        base.sort = over.sort.clone();
    }
    if over.range.is_some() {
        base.range = over.range.clone();
    }
    base.reverse |= over.reverse;
    if over.navigation.is_some() {
        base.navigation = over.navigation.clone();
    }
}

#[cfg_attr(not(feature = "functions"), allow(dead_code))]
pub(crate) fn override_axis(base: &mut proto::Axis, over: &proto::Axis) {
    base.override_fields(over);
}

#[cfg_attr(not(feature = "functions"), allow(dead_code))]
pub(crate) fn override_legend(base: &mut proto::Legend, over: &proto::Legend) {
    base.override_fields(over);
}
