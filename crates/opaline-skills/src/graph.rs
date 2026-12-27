//! The dependency graph: composition order and cycle detection for
//! skills that build on other skills.

use crate::skill::Skill;
use anyhow::{anyhow, Result};
use std::collections::{HashMap, HashSet};

/// Skill dependency graph — resolves load order and detects cycles.
#[derive(Debug, Default)]
pub struct SkillGraph {
    skills: HashMap<String, Skill>,
    adjacency: HashMap<String, Vec<String>>,
}

impl SkillGraph {
    /// Build graph from a list of skills.
    pub fn new(skills: Vec<Skill>) -> Result<Self> {
        let mut graph = SkillGraph {
            skills: HashMap::new(),
            adjacency: HashMap::new(),
        };
        for skill in skills {
            let slug = skill.slug.clone();
            let deps = skill.depends_on.clone();
            graph.adjacency.insert(slug.clone(), deps);
            graph.skills.insert(slug, skill);
        }
        graph.validate()?;
        Ok(graph)
    }

    /// Validate graph: all deps exist, no cycles.
    fn validate(&self) -> Result<()> {
        // Check all dependencies exist
        for (slug, deps) in &self.adjacency {
            for dep in deps {
                if !self.skills.contains_key(dep) {
                    return Err(anyhow!("skill '{}' depends on missing skill '{}'", slug, dep));
                }
            }
        }

        // Detect cycles using DFS
        let mut visited = HashSet::new();
        let mut rec_stack = HashSet::new();

        fn visit(
            node: &str,
            adjacency: &HashMap<String, Vec<String>>,
            visited: &mut HashSet<String>,
            rec_stack: &mut HashSet<String>,
        ) -> Result<()> {
            visited.insert(node.to_string());
            rec_stack.insert(node.to_string());

            if let Some(deps) = adjacency.get(node) {
                for dep in deps {
                    if !visited.contains(dep) {
                        visit(dep, adjacency, visited, rec_stack)?;
                    } else if rec_stack.contains(dep) {
                        return Err(anyhow!("circular dependency detected: {} → {}", node, dep));
                    }
                }
            }

            rec_stack.remove(node);
            Ok(())
        }

        for slug in self.skills.keys() {
            if !visited.contains(slug) {
                visit(slug, &self.adjacency, &mut visited, &mut rec_stack)?;
            }
        }

        Ok(())
    }

    /// Get topological load order (dependencies first).
    pub fn load_order(&self) -> Result<Vec<String>> {
        let mut visited = HashSet::new();
        let mut order = Vec::new();

        fn dfs(
            node: &str,
            adjacency: &HashMap<String, Vec<String>>,
            visited: &mut HashSet<String>,
            order: &mut Vec<String>,
        ) -> Result<()> {
            visited.insert(node.to_string());
            if let Some(deps) = adjacency.get(node) {
                for dep in deps {
                    if !visited.contains(dep) {
                        dfs(dep, adjacency, visited, order)?;
                    }
                }
            }
            order.push(node.to_string());
            Ok(())
        }

        for slug in self.skills.keys() {
            if !visited.contains(slug) {
                dfs(slug, &self.adjacency, &mut visited, &mut order)?;
            }
        }

        Ok(order)
    }

    /// Get all transitive dependencies of a skill.
    pub fn transitive_deps(&self, slug: &str) -> Result<Vec<String>> {
        let mut deps = HashSet::new();
        let mut stack = vec![slug.to_string()];

        while let Some(current) = stack.pop() {
            if let Some(children) = self.adjacency.get(&current) {
                for child in children {
                    if deps.insert(child.clone()) {
                        stack.push(child.clone());
                    }
                }
            }
        }

        Ok(deps.into_iter().collect())
    }

    /// Get a skill by slug.
    pub fn get(&self, slug: &str) -> Option<&Skill> {
        self.skills.get(slug)
    }

    /// Get all skills.
    pub fn all(&self) -> Vec<&Skill> {
        self.skills.values().collect()
    }
}
