//! Activation-scoped dependency resolution (O7-05).
//!
//! Distinct from `SkillGraph` deliberately: the graph validates the WHOLE
//! skill set, so one malformed pair of skills anywhere in the project would
//! block every activation — a pollution amplifier. Activation resolution is
//! scoped to the closure actually reachable from the requested slug: an
//! unrelated cycle in the project is a project problem, not a reason to
//! strand a session whose skill chain is clean.

use crate::skill::Skill;
use std::collections::HashSet;
use std::fmt;

/// Context-bloat guard: every activated body enters the conversation, so a
/// dependency avalanche is a context attack surface whether it is malicious
/// or merely careless. The bound is total skills per activation, target
/// included — deep chains fail loudly instead of smothering the window.
pub const MAX_ACTIVATION_SKILLS: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub enum ResolveError {
    /// A skill declares a dependency no scanned skill provides.
    Missing { dependent: String, missing: String },
    /// The dependency chain loops; the chain renders the cycle readably.
    Cycle { chain: Vec<String> },
    /// The closure exceeds the context-bloat bound.
    TooMany { count: usize, limit: usize },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResolveError::Missing { dependent, missing } => write!(
                f,
                "skill '{dependent}' depends on '{missing}', which does not exist in the skills directory"
            ),
            ResolveError::Cycle { chain } => {
                write!(f, "circular skill dependency: {}", chain.join(" -> "))
            }
            ResolveError::TooMany { count, limit } => write!(
                f,
                "dependency closure is {count} skills, over the limit of {limit} — \
                 split the chain or activate leaf skills manually"
            ),
        }
    }
}

impl std::error::Error for ResolveError {}

/// Resolve the activation closure of `slug`: dependencies first in
/// topological order, the target last, each exactly once (diamonds dedup).
/// Errors are model-readable: the chain and the offender are always named.
pub fn resolve_activation<'a>(
    skills: &'a [Skill],
    slug: &str,
) -> Result<Vec<&'a Skill>, ResolveError> {
    let mut ordered: Vec<&'a Skill> = Vec::new();
    // Owned bookkeeping: the handful of slugs in a closure costs nothing,
    // and no lifetime contortion (or worse, a leak) is needed to mix the
    // caller's target slug with the skills' own dependency strings.
    let mut done: HashSet<String> = HashSet::new();
    let mut stack: Vec<String> = Vec::new();

    fn visit<'a>(
        skills: &'a [Skill],
        node: &str,
        ordered: &mut Vec<&'a Skill>,
        done: &mut HashSet<String>,
        stack: &mut Vec<String>,
    ) -> Result<(), ResolveError> {
        if done.contains(node) {
            return Ok(());
        }
        // Depth IS a lower bound on closure size, so a chain already deeper
        // than the limit can never come back under it — bail here and the
        // recursion physically cannot smash the stack on a hostile or
        // runaway chain, however deep the files on disk nest.
        if stack.len() >= MAX_ACTIVATION_SKILLS {
            return Err(ResolveError::TooMany {
                count: stack.len() + 1,
                limit: MAX_ACTIVATION_SKILLS,
            });
        }
        if stack.iter().any(|s| s == node) {
            // Render the loop itself, not the whole path: from the repeated
            // node back to it — "a -> b -> a", never a mystery.
            let start = stack.iter().position(|s| s == node).unwrap_or(0);
            let mut chain: Vec<String> = stack[start..].to_vec();
            chain.push(node.to_string());
            return Err(ResolveError::Cycle { chain });
        }
        let Some(skill) = skills.iter().find(|s| s.slug == node) else {
            // The caller checks the target's existence before recursing;
            // reaching here means a dependency pointed at nothing, and the
            // dependent is whoever is being resolved right now.
            let dependent = stack.last().cloned().unwrap_or_else(|| node.to_string());
            return Err(ResolveError::Missing { dependent, missing: node.to_string() });
        };
        stack.push(node.to_string());
        for dep in &skill.depends_on {
            visit(skills, dep, ordered, done, stack)?;
        }
        stack.pop();
        done.insert(node.to_string());
        ordered.push(skill);
        Ok(())
    }

    visit(skills, slug, &mut ordered, &mut done, &mut stack)?;
    if ordered.len() > MAX_ACTIVATION_SKILLS {
        return Err(ResolveError::TooMany { count: ordered.len(), limit: MAX_ACTIVATION_SKILLS });
    }
    Ok(ordered)
}

// O7-05 pins: resolution order, cycle honesty, missing-dep attribution,
// the bloat bound, and diamond dedup.
#[cfg(test)]
mod tests {
    use super::*;

    fn skill(slug: &str, deps: &[&str]) -> Skill {
        // Block-style yaml list — no quoting gymnastics, and an empty dep
        // set simply omits the key (absent means none in the schema).
        let deps_block = if deps.is_empty() {
            String::new()
        } else {
            let items = deps.iter().map(|d| format!("  - {d}\n")).collect::<String>();
            format!("depends_on:\n{items}")
        };
        let text = format!("---\nname: {slug}\ndescription: d\n{deps_block}---\nbody\n");
        Skill::parse(slug, &text, std::path::PathBuf::from(format!("/skills/{slug}"))).expect("fixture parses")
    }

    #[test]
    fn dependencies_resolve_before_the_target_in_order() {
        // c <- b <- a: activation order must be c, b, a.
        let skills = vec![
            skill("a", &["b"]),
            skill("b", &["c"]),
            skill("c", &[]),
        ];
        let order = resolve_activation(&skills, "a").unwrap();
        let slugs: Vec<&str> = order.iter().map(|s| s.slug.as_str()).collect();
        assert_eq!(slugs, vec!["c", "b", "a"]);
    }

    #[test]
    fn diamond_dependencies_activate_exactly_once() {
        // a deps [b, c]; both dep [d] — d enters context once, not twice.
        let skills = vec![
            skill("a", &["b", "c"]),
            skill("b", &["d"]),
            skill("c", &["d"]),
            skill("d", &[]),
        ];
        let order = resolve_activation(&skills, "a").unwrap();
        let slugs: Vec<&str> = order.iter().map(|s| s.slug.as_str()).collect();
        assert_eq!(slugs.iter().filter(|s| **s == "d").count(), 1, "dedup: {slugs:?}");
        assert_eq!(slugs.last(), Some(&"a"), "target closes the activation");
        assert_eq!(slugs.len(), 4);
    }

    #[test]
    fn a_cycle_is_a_named_error_not_a_hang() {
        let skills = vec![skill("x", &["y"]), skill("y", &["x"])];
        let err = resolve_activation(&skills, "x").unwrap_err();
        match err {
            ResolveError::Cycle { chain } => {
                let rendered = chain.join(" -> ");
                assert_eq!(rendered, "x -> y -> x", "the loop renders readably: {rendered}");
            }
            other => panic!("expected cycle, got {other:?}"),
        }
    }

    #[test]
    fn a_missing_dependency_names_its_dependent() {
        let skills = vec![skill("lonely", &["ghost"])];
        let err = resolve_activation(&skills, "lonely").unwrap_err();
        match err {
            ResolveError::Missing { dependent, missing } => {
                assert_eq!(dependent, "lonely");
                assert_eq!(missing, "ghost");
            }
            other => panic!("expected missing, got {other:?}"),
        }
    }

    #[test]
    fn a_wide_closure_over_the_bound_is_refused() {
        // one target fanning out past MAX: depth stays shallow, count trips.
        let wide: Vec<String> = (0..MAX_ACTIVATION_SKILLS + 2).map(|i| format!("leaf{i}")).collect();
        let wide_refs: Vec<&str> = wide.iter().map(String::as_str).collect();
        let mut skills = vec![skill("hub", &wide_refs)];
        for leaf in &wide {
            skills.push(skill(leaf, &[]));
        }
        let err = resolve_activation(&skills, "hub").unwrap_err();
        assert!(matches!(err, ResolveError::TooMany { .. }), "bloat refused: {err:?}");
    }

    #[test]
    fn a_deep_chain_cannot_recurse_past_the_bound() {
        // depth exceeds MAX with each skill having exactly one dep — the
        // guard must trip before the recursion nests without bound.
        let depth = MAX_ACTIVATION_SKILLS * 4;
        let mut skills = Vec::new();
        for i in 0..depth {
            let next = format!("n{}", i + 1);
            skills.push(skill(&format!("n{i}"), &[&next]));
        }
        skills.push(skill(&format!("n{depth}"), &[]));
        let err = resolve_activation(&skills, "n0").unwrap_err();
        assert!(matches!(err, ResolveError::TooMany { .. }), "deep chain refused early: {err:?}");
    }

    #[test]
    fn an_unrelated_cycle_elsewhere_does_not_block_a_clean_activation() {
        // THE scoping pin: the project contains a vicious cycle between two
        // skills the target never touches — activation of the clean skill
        // must succeed because resolution is closure-scoped, not global.
        let skills = vec![
            skill("clean", &[]),
            skill("loop1", &["loop2"]),
            skill("loop2", &["loop1"]),
        ];
        let order = resolve_activation(&skills, "clean").unwrap();
        assert_eq!(order.len(), 1);
    }
}
