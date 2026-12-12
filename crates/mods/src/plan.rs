// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! What to send the aircraft. The manager holds the wanted set, not the
//! aircraft: each pass sends the whole of it again, which the protocol makes
//! harmless (`mod_apply` is a mod's complete state, and an unchanged one is a
//! no-op that renews its lease).

use std::collections::BTreeSet;

use infinity_mod_protocol::manifest::Manifest;
use infinity_mod_protocol::{ApplyRequest, Problem, ProblemCode};

/// One command of a pass.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    /// `mod_release`: a mod this manager applied that is no longer wanted.
    Release(String),
    /// `mod_apply`.
    Apply(ApplyRequest),
}

/// The commands for one pass, in order: releases first (so an entry a
/// dropped mod held is free for the next one), then every wanted mod that
/// targets `module`, in the user's order.
///
/// `wanted` is the enabled mods in apply order; `applied` the mods this
/// manager has applied on the aircraft and not yet released. A wanted mod
/// that does not target `module` is sent nothing, and released if it was
/// applied (a variant change can move the aircraft to another module).
pub(crate) fn plan(wanted: &[&Manifest], applied: &BTreeSet<String>, module: &str) -> Vec<Step> {
    let targeted: Vec<&Manifest> = wanted
        .iter()
        .copied()
        .filter(|m| m.targets(module))
        .collect();
    let keep: BTreeSet<&str> = targeted.iter().map(|m| m.meta.id.as_str()).collect();
    let releases = applied
        .iter()
        .filter(|id| !keep.contains(id.as_str()))
        .map(|id| Step::Release(id.clone()));
    let applies = targeted.into_iter().map(|m| {
        Step::Apply(ApplyRequest {
            mod_id: m.meta.id.clone(),
            version: m.meta.version.clone(),
            changeset: m.changeset_for(module),
        })
    });
    releases.chain(applies).collect()
}

/// The manager's own mods to release so `mine` can have the entries the
/// user's order gives it: the holders of its `CONFLICT`s that come LATER in
/// `order` (the wanted ids, in apply order). They are re-applied after it in
/// the same pass, and get the conflict instead.
///
/// A holder earlier in the order, or one this manager did not load (a code
/// mod), keeps its entry: that conflict is the answer to show.
pub(crate) fn evictions(problems: &[Problem], mine: &str, order: &[String]) -> Vec<String> {
    let Some(my_place) = order.iter().position(|id| id == mine) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for holder in problems
        .iter()
        .filter(|p| p.code == ProblemCode::Conflict)
        .filter_map(|p| p.holder.as_deref())
    {
        let later = order
            .iter()
            .position(|id| id == holder)
            .is_some_and(|p| p > my_place);
        if later && !out.iter().any(|o| o == holder) {
            out.push(holder.to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use infinity_mod_protocol::Value;

    fn manifest(id: &str, modules: &[&str], md10_override: Option<f64>) -> Manifest {
        let modules = modules
            .iter()
            .map(|m| format!("\"{m}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let over = md10_override
            .map(|v| format!("\n[modules.md10.params]\n\"a.b\" = {v:?}\n"))
            .unwrap_or_default();
        Manifest::parse(&format!(
            "schema = 1\n[mod]\nid = \"{id}\"\nname = \"N\"\nversion = \"2.0\"\nmodules = [{modules}]\n\n[params]\n\"a.b\" = 1.0\n{over}"
        ))
        .unwrap()
    }

    fn applied(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|s| (*s).to_owned()).collect()
    }

    fn names(steps: &[Step]) -> Vec<String> {
        steps
            .iter()
            .map(|s| match s {
                Step::Release(id) => format!("release {id}"),
                Step::Apply(a) => format!("apply {}", a.mod_id),
            })
            .collect()
    }

    #[test]
    fn releases_come_first_then_every_targeted_mod_in_order() {
        let a = manifest("com.a", &[], None);
        let b = manifest("com.b", &["dc10"], None);
        let c = manifest("com.c", &["md10"], None);
        // `old` was applied and is now disabled; `com.c` was applied but the
        // aircraft is now a dc10.
        let steps = plan(&[&b, &a, &c], &applied(&["com.a", "com.c", "old"]), "dc10");
        assert_eq!(
            names(&steps),
            ["release com.c", "release old", "apply com.b", "apply com.a"]
        );
        let Step::Apply(first) = &steps[2] else {
            unreachable!()
        };
        assert_eq!(first.version, "2.0");
        assert_eq!(first.changeset.params.get("a.b"), Some(&Value::Number(1.0)));
    }

    #[test]
    fn a_mod_for_another_module_is_sent_nothing() {
        let c = manifest("com.c", &["md10"], None);
        assert!(plan(&[&c], &applied(&[]), "kc10").is_empty());
    }

    #[test]
    fn the_changeset_is_the_loaded_modules() {
        let a = manifest("com.a", &[], Some(3.0));
        let steps = plan(&[&a], &applied(&[]), "md10");
        let [Step::Apply(req)] = steps.as_slice() else {
            unreachable!("{steps:?}")
        };
        assert_eq!(req.changeset.params.get("a.b"), Some(&Value::Number(3.0)));
    }

    #[test]
    fn nothing_wanted_and_nothing_applied_is_no_commands() {
        assert!(plan(&[], &applied(&[]), "dc10").is_empty());
        assert_eq!(
            names(&plan(&[], &applied(&["com.a"]), "dc10")),
            ["release com.a"]
        );
    }

    fn conflict(path: &str, holder: Option<&str>) -> Problem {
        Problem {
            path: path.into(),
            code: ProblemCode::Conflict,
            detail: String::new(),
            holder: holder.map(str::to_owned),
        }
    }

    #[test]
    fn only_a_later_holder_of_the_managers_is_evicted() {
        let order: Vec<String> = ["com.a", "com.b", "com.c"].map(str::to_owned).to_vec();
        let problems = [
            conflict("x.1", Some("com.c")),
            conflict("x.2", Some("com.c")),
            conflict("x.3", Some("com.a")),
            conflict("x.4", Some("com.code-mod")),
            conflict("x.5", None),
            Problem {
                code: ProblemCode::OutOfRange,
                ..conflict("x.6", Some("com.c"))
            },
        ];
        assert_eq!(evictions(&problems, "com.b", &order), ["com.c"]);
        assert!(evictions(&problems, "com.c", &order).is_empty());
        assert!(evictions(&problems, "com.unknown", &order).is_empty());
    }
}
