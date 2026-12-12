// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Checking a mod against the loaded aircraft's live schema before it is
//! sent, so the page can say what is wrong without waiting for a refusal.
//!
//! Advisory only: the mod is sent anyway. The aircraft is the authority (it
//! may know a path this schema copy predates), and a Paid path it cannot
//! take yet is HELD and lands once Paid is verified.

use std::collections::BTreeMap;

use infinity_mod_protocol::value::ValueError;
use infinity_mod_protocol::{Changeset, Class, Entry, Kind, Tier, Value};
use infinity_mods_ipc::{Issue, IssueKind};

/// The schema by path.
pub(crate) type Schema = BTreeMap<String, Entry>;

/// What is wrong with `changeset` against `schema`, path by path. `paid`
/// is whether the aircraft has verified Paid for this user.
///
/// Fault paths are the aircraft's own grammar and are not enumerated in the
/// schema, so only their tier is checked: every fault needs Paid.
pub(crate) fn validate(changeset: &Changeset, schema: &Schema, paid: bool) -> Vec<Issue> {
    let mut issues = Vec::new();
    for (path, value) in &changeset.params {
        let issue = |kind, detail: String| Issue {
            path: path.clone(),
            kind,
            detail,
        };
        let Some(entry) = schema.get(path) else {
            issues.push(issue(
                IssueKind::UnknownPath,
                "not in this aircraft's registry".into(),
            ));
            continue;
        };
        if entry.class != Class::Param {
            issues.push(issue(
                IssueKind::NotAParam,
                format!(
                    "is {} entry; a mod.toml sets params only",
                    class_name(entry.class)
                ),
            ));
            continue;
        }
        match value.check(entry.kind) {
            Ok(()) => {}
            Err(ValueError::WrongKind) => {
                issues.push(issue(
                    IssueKind::WrongKind,
                    format!(
                        "takes {}, the mod gives {}",
                        kind_name(entry.kind),
                        kind_name(value.kind())
                    ),
                ));
                continue;
            }
            Err(ValueError::NotFinite) => {
                issues.push(issue(IssueKind::BadValue, "is not a finite number".into()));
                continue;
            }
            Err(ValueError::BadTable) => {
                issues.push(issue(
                    IssueKind::BadValue,
                    "is a table with no points, too many, or x not increasing".into(),
                ));
                continue;
            }
        }
        // Finite by `check` above, so comparing cannot meet a NaN.
        if let Value::Number(v) = value {
            let below = entry.min.is_some_and(|min| min.is_finite() && *v < min);
            let above = entry.max.is_some_and(|max| max.is_finite() && *v > max);
            if below || above {
                issues.push(issue(IssueKind::OutOfRange, out_of_range(*v, entry)));
            }
        }
        if !entry.available {
            issues.push(match entry.tier {
                Tier::Paid => issue(
                    IssueKind::NeedsPaid,
                    "needs Paid: held until verified".into(),
                ),
                Tier::Free => issue(IssueKind::Unavailable, "is not available right now".into()),
            });
        }
    }
    if !paid {
        issues.extend(changeset.faults.iter().map(|path| Issue {
            path: path.clone(),
            kind: IssueKind::NeedsPaid,
            detail: "faults need Paid: held until verified".into(),
        }));
    }
    issues
}

fn out_of_range(v: f64, entry: &Entry) -> String {
    let unit = entry
        .unit
        .as_deref()
        .map(|u| format!(" {u}"))
        .unwrap_or_default();
    let bound = |b: Option<f64>| b.map_or_else(|| "…".to_owned(), |b| format!("{b}"));
    format!(
        "{v} is outside {} to {}{unit}",
        bound(entry.min),
        bound(entry.max)
    )
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Number => "a number",
        Kind::Bool => "a boolean",
        Kind::Table => "a table",
    }
}

fn class_name(class: Class) -> &'static str {
    match class {
        Class::Param => "a param",
        Class::Input => "an input",
        Class::Fault => "a fault",
        Class::Read => "a read-only",
        Class::Signal => "a signal",
        Class::State => "a state",
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use infinity_mod_protocol::Apply;

    fn entry(path: &str, class: Class, kind: Kind, tier: Tier, available: bool) -> Entry {
        Entry {
            id: 1,
            path: path.into(),
            class,
            kind,
            unit: Some("gpm".into()),
            min: Some(38.0),
            max: Some(50.0),
            default: None,
            apply: Apply::Rebuild,
            tier,
            available,
            description: String::new(),
        }
    }

    fn schema() -> Schema {
        [
            entry("hyd.flow", Class::Param, Kind::Number, Tier::Free, true),
            entry(
                "hyd.paid_flow",
                Class::Param,
                Kind::Number,
                Tier::Paid,
                false,
            ),
            entry("hyd.locked", Class::Param, Kind::Number, Tier::Free, false),
            entry("hyd.enabled", Class::Param, Kind::Bool, Tier::Free, true),
            entry("hyd.schedule", Class::Param, Kind::Table, Tier::Free, true),
            entry("hyd.pressure", Class::Read, Kind::Number, Tier::Free, true),
        ]
        .into_iter()
        .map(|e| (e.path.clone(), e))
        .collect()
    }

    fn kinds(issues: &[Issue]) -> Vec<(&str, IssueKind)> {
        issues.iter().map(|i| (i.path.as_str(), i.kind)).collect()
    }

    #[test]
    fn a_clean_changeset_has_no_issues() {
        let mut c = Changeset::default();
        c.params.insert("hyd.flow".into(), Value::Number(50.0));
        c.params.insert("hyd.enabled".into(), Value::Bool(true));
        c.params.insert(
            "hyd.schedule".into(),
            Value::Table(vec![[0.0, 1.0], [1.0, 2.0]]),
        );
        assert!(validate(&c, &schema(), false).is_empty());
    }

    #[test]
    fn each_kind_of_problem_is_named_on_its_path() {
        let mut c = Changeset::default();
        c.params.insert("hyd.flow".into(), Value::Number(51.0));
        c.params.insert("hyd.nope".into(), Value::Number(1.0));
        c.params.insert("hyd.pressure".into(), Value::Number(40.0));
        c.params.insert("hyd.enabled".into(), Value::Number(1.0));
        c.params.insert(
            "hyd.schedule".into(),
            Value::Table(vec![[1.0, 1.0], [0.0, 2.0]]),
        );
        c.params.insert("hyd.paid_flow".into(), Value::Number(40.0));
        c.params.insert("hyd.locked".into(), Value::Number(37.0));
        c.faults.push("electrical.cb.LM_G16".into());
        let issues = validate(&c, &schema(), false);
        assert_eq!(
            kinds(&issues),
            vec![
                ("hyd.enabled", IssueKind::WrongKind),
                ("hyd.flow", IssueKind::OutOfRange),
                ("hyd.locked", IssueKind::OutOfRange),
                ("hyd.locked", IssueKind::Unavailable),
                ("hyd.nope", IssueKind::UnknownPath),
                ("hyd.paid_flow", IssueKind::NeedsPaid),
                ("hyd.pressure", IssueKind::NotAParam),
                ("hyd.schedule", IssueKind::BadValue),
                ("electrical.cb.LM_G16", IssueKind::NeedsPaid),
            ]
        );
        let range = issues.iter().find(|i| i.path == "hyd.flow").unwrap();
        assert_eq!(range.detail, "51 is outside 38 to 50 gpm");
        assert!(
            issues
                .iter()
                .filter(|i| i.kind == IssueKind::NeedsPaid)
                .all(|i| !i.kind.refuses())
        );
    }

    #[test]
    fn faults_are_fine_once_paid_is_verified() {
        let mut c = Changeset::default();
        c.faults.push("hydraulics.res.1.leak".into());
        assert!(validate(&c, &schema(), true).is_empty());
    }
}
