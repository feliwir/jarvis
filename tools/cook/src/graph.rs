//! Dependencies between recipes. One version per recipe, so the graph is
//! over names.

use std::collections::{BTreeMap, BTreeSet};

/// What the graph needs to know of a recipe.
pub trait Node {
    /// Needed to build it: their files are in its sysroot.
    fn build_dependencies(&self) -> &[String];
    /// Needed where it is installed.
    fn runtime_dependencies(&self) -> &[String];
}

impl Node for crate::recipe::Found {
    fn build_dependencies(&self) -> &[String] {
        &self.recipe.build.dependencies
    }
    fn runtime_dependencies(&self) -> &[String] {
        &self.recipe.package.dependencies
    }
}

/// The recipes to build for `wanted`, dependencies first: everything
/// `wanted` depends on, to build or to run.
pub fn build_order<N: Node>(
    all: &BTreeMap<String, N>,
    wanted: &[String],
) -> Result<Vec<String>, String> {
    let mut order = Vec::new();
    let mut state: BTreeMap<String, bool> = BTreeMap::new(); // false: on the path, true: done
    for name in wanted {
        visit(
            all,
            name,
            &mut state,
            &mut Vec::new(),
            &mut order,
            &|n: &N| {
                n.build_dependencies()
                    .iter()
                    .chain(n.runtime_dependencies())
                    .cloned()
                    .collect()
            },
        )?;
    }
    Ok(order)
}

/// `wanted` and everything they need at run time, in dependency order.
pub fn runtime_closure<N: Node>(
    all: &BTreeMap<String, N>,
    wanted: &[String],
) -> Result<Vec<String>, String> {
    let mut order = Vec::new();
    let mut state = BTreeMap::new();
    for name in wanted {
        visit(
            all,
            name,
            &mut state,
            &mut Vec::new(),
            &mut order,
            &|n: &N| n.runtime_dependencies().to_vec(),
        )?;
    }
    Ok(order)
}

/// The packages whose files are in `name`'s sysroot: its build
/// dependencies with what they need at run time.
pub fn sysroot<N: Node>(all: &BTreeMap<String, N>, name: &str) -> Result<Vec<String>, String> {
    let recipe = all
        .get(name)
        .ok_or_else(|| format!("no recipe named {name}"))?;
    runtime_closure(all, recipe.build_dependencies())
}

fn visit<N: Node>(
    all: &BTreeMap<String, N>,
    name: &str,
    state: &mut BTreeMap<String, bool>,
    path: &mut Vec<String>,
    order: &mut Vec<String>,
    next: &dyn Fn(&N) -> Vec<String>,
) -> Result<(), String> {
    match state.get(name) {
        Some(true) => return Ok(()),
        Some(false) => {
            let start = path.iter().position(|p| p == name).unwrap_or(0);
            let mut cycle = path[start..].to_vec();
            cycle.push(name.to_string());
            return Err(format!("dependency cycle: {}", cycle.join(" -> ")));
        }
        None => {}
    }
    let node = all.get(name).ok_or_else(|| match path.last() {
        Some(parent) => format!("{parent} depends on {name}, which has no recipe"),
        None => format!("no recipe named {name}"),
    })?;
    state.insert(name.to_string(), false);
    path.push(name.to_string());
    for dependency in next(node) {
        visit(all, &dependency, state, path, order, next)?;
    }
    path.pop();
    state.insert(name.to_string(), true);
    order.push(name.to_string());
    Ok(())
}

/// The names `wanted` reach, for `cook tree`: each with its dependencies,
/// indented.
pub fn tree<N: Node>(all: &BTreeMap<String, N>, name: &str) -> Result<String, String> {
    fn walk<N: Node>(
        all: &BTreeMap<String, N>,
        name: &str,
        depth: usize,
        kind: &str,
        seen: &mut BTreeSet<String>,
        out: &mut String,
    ) -> Result<(), String> {
        let node = all
            .get(name)
            .ok_or_else(|| format!("no recipe named {name}"))?;
        let again = !seen.insert(name.to_string());
        out.push_str(&format!(
            "{}{name}{kind}{}\n",
            "  ".repeat(depth),
            if again { " (above)" } else { "" }
        ));
        if again {
            return Ok(());
        }
        for dependency in node.build_dependencies() {
            walk(all, dependency, depth + 1, " [build]", seen, out)?;
        }
        for dependency in node.runtime_dependencies() {
            walk(all, dependency, depth + 1, "", seen, out)?;
        }
        Ok(())
    }
    let mut out = String::new();
    walk(all, name, 0, "", &mut BTreeSet::new(), &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(Vec<String>, Vec<String>);
    impl Node for Fake {
        fn build_dependencies(&self) -> &[String] {
            &self.0
        }
        fn runtime_dependencies(&self) -> &[String] {
            &self.1
        }
    }

    fn graph(edges: &[(&str, &[&str], &[&str])]) -> BTreeMap<String, Fake> {
        let list = |l: &[&str]| l.iter().map(|s| s.to_string()).collect();
        edges
            .iter()
            .map(|(name, build, run)| (name.to_string(), Fake(list(build), list(run))))
            .collect()
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn dependencies_come_first() {
        let all = graph(&[
            ("curl", &["openssl", "zlib"], &["ca-certificates"]),
            ("openssl", &[], &[]),
            ("zlib", &[], &[]),
            ("ca-certificates", &[], &[]),
        ]);
        assert_eq!(
            build_order(&all, &names(&["curl"])).unwrap(),
            ["openssl", "zlib", "ca-certificates", "curl"]
        );
        // Statically linked: only the certificates go along.
        assert_eq!(
            runtime_closure(&all, &names(&["curl"])).unwrap(),
            ["ca-certificates", "curl"]
        );
        assert_eq!(sysroot(&all, "curl").unwrap(), ["openssl", "zlib"]);
    }

    #[test]
    fn a_build_dependency_brings_what_it_needs_at_run_time() {
        let all = graph(&[
            ("app", &["lib"], &[]),
            ("lib", &[], &["data"]),
            ("data", &[], &[]),
        ]);
        assert_eq!(sysroot(&all, "app").unwrap(), ["data", "lib"]);
    }

    #[test]
    fn cycles_and_missing_recipes_are_errors() {
        let all = graph(&[("a", &["b"], &[]), ("b", &[], &["a"])]);
        assert_eq!(
            build_order(&all, &names(&["a"])).unwrap_err(),
            "dependency cycle: a -> b -> a"
        );
        let all = graph(&[("a", &["nope"], &[])]);
        assert_eq!(
            build_order(&all, &names(&["a"])).unwrap_err(),
            "a depends on nope, which has no recipe"
        );
    }
}
