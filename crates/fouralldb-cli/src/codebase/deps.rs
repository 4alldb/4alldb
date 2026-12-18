// SPDX-License-Identifier: AGPL-3.0-only
//! Dependency manifests and lockfiles (Cargo, npm, Go, Python).

use serde_json::Value;
use std::collections::HashSet;

/// One declared or locked dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Dependency {
    pub manifest: String,
    pub ecosystem: String,
    pub name: String,
    pub version: String,
    pub direct: bool,
    pub features: Vec<String>,
    pub license: Option<String>,
}

fn parse_name_version(spec: &str) -> (String, String) {
    let s = spec.trim();
    let split = s
        .find(['=', '>', '<', '~', '^', '!', ' '])
        .unwrap_or(s.len());
    let name = s[..split].trim().trim_matches('"').to_owned();
    let version = s[split..]
        .trim()
        .trim_start_matches(['=', '>', '<', '~', '^', '!'])
        .trim()
        .trim_matches('"')
        .to_owned();
    (name, version)
}

fn cargo_dep(
    name: &str,
    value: &toml::Value,
    manifest: &str,
    direct: bool,
    license: Option<String>,
) -> Dependency {
    let (version, features) = match value {
        toml::Value::String(v) => (v.clone(), Vec::new()),
        toml::Value::Table(t) => {
            let v = t
                .get("version")
                .and_then(toml::Value::as_str)
                .unwrap_or("*")
                .to_owned();
            let f = t
                .get("features")
                .and_then(toml::Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(toml::Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            (v, f)
        }
        _ => ("*".into(), Vec::new()),
    };
    Dependency {
        manifest: manifest.to_owned(),
        ecosystem: "cargo".into(),
        name: name.to_owned(),
        version,
        direct,
        features,
        license,
    }
}

fn parse_cargo_toml(manifest: &str, text: &str, out: &mut Vec<Dependency>) {
    let Ok(v) = toml::from_str::<toml::Value>(text) else {
        return;
    };
    let license = v
        .get("package")
        .and_then(|p| p.get("license"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned);
    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(t) = v.get(section).and_then(toml::Value::as_table) {
            for (name, dep) in t {
                out.push(cargo_dep(name, dep, manifest, true, license.clone()));
            }
        }
    }
    if let Some(t) = v
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(toml::Value::as_table)
    {
        for (name, dep) in t {
            out.push(cargo_dep(name, dep, manifest, true, license.clone()));
        }
    }
}

fn parse_cargo_lock(manifest: &str, text: &str, out: &mut Vec<Dependency>) {
    let Ok(v) = toml::from_str::<toml::Value>(text) else {
        return;
    };
    let Some(packages) = v.get("package").and_then(toml::Value::as_array) else {
        return;
    };
    let direct: HashSet<String> = out
        .iter()
        .filter(|d| d.ecosystem == "cargo" && d.direct)
        .map(|d| d.name.clone())
        .collect();
    for p in packages {
        let name = p
            .get("name")
            .and_then(toml::Value::as_str)
            .unwrap_or_default();
        let version = p
            .get("version")
            .and_then(toml::Value::as_str)
            .unwrap_or_default();
        if name.is_empty() || direct.contains(name) {
            continue;
        }
        out.push(Dependency {
            manifest: manifest.to_owned(),
            ecosystem: "cargo".into(),
            name: name.to_owned(),
            version: version.to_owned(),
            direct: false,
            features: Vec::new(),
            license: p
                .get("license")
                .and_then(toml::Value::as_str)
                .map(str::to_owned),
        });
    }
}

fn parse_package_json(manifest: &str, text: &str, out: &mut Vec<Dependency>) {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return;
    };
    let license = v["license"].as_str().map(str::to_owned);
    for section in [
        "dependencies",
        "devDependencies",
        "peerDependencies",
        "optionalDependencies",
    ] {
        if let Some(obj) = v.get(section).and_then(Value::as_object) {
            for (name, version) in obj {
                out.push(Dependency {
                    manifest: manifest.to_owned(),
                    ecosystem: "npm".into(),
                    name: name.clone(),
                    version: version.as_str().unwrap_or("*").to_owned(),
                    direct: true,
                    features: Vec::new(),
                    license: license.clone(),
                });
            }
        }
    }
}

fn parse_package_lock(manifest: &str, text: &str, out: &mut Vec<Dependency>) {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return;
    };
    let direct: HashSet<String> = out
        .iter()
        .filter(|d| d.ecosystem == "npm" && d.direct)
        .map(|d| d.name.clone())
        .collect();
    if let Some(pkgs) = v["packages"].as_object() {
        for (path, info) in pkgs {
            let Some(name) = path.strip_prefix("node_modules/") else {
                continue;
            };
            if direct.contains(name) || name.is_empty() {
                continue;
            }
            let version = info["version"].as_str().unwrap_or("*").to_owned();
            out.push(Dependency {
                manifest: manifest.to_owned(),
                ecosystem: "npm".into(),
                name: name.to_owned(),
                version,
                direct: false,
                features: Vec::new(),
                license: info["license"].as_str().map(str::to_owned),
            });
        }
    }
}

fn parse_go_mod(manifest: &str, text: &str, out: &mut Vec<Dependency>) {
    let mut in_require = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("require (") {
            in_require = true;
            continue;
        }
        if in_require && t == ")" {
            in_require = false;
            continue;
        }
        let spec = if let Some(rest) = t.strip_prefix("require ") {
            if rest.trim() == "(" || rest.trim().is_empty() {
                in_require = true;
                continue;
            }
            rest
        } else if in_require && !t.starts_with("//") && !t.is_empty() {
            t
        } else {
            continue;
        };
        let indirect = spec.contains("// indirect");
        let clean = spec.split("//").next().unwrap_or(spec).trim();
        let mut parts = clean.split_whitespace();
        let (Some(name), Some(version)) = (parts.next(), parts.next()) else {
            continue;
        };
        out.push(Dependency {
            manifest: manifest.to_owned(),
            ecosystem: "go".into(),
            name: name.to_owned(),
            version: version.to_owned(),
            direct: !indirect,
            features: Vec::new(),
            license: None,
        });
    }
}

fn parse_pyproject(manifest: &str, text: &str, out: &mut Vec<Dependency>) {
    let Ok(v) = toml::from_str::<toml::Value>(text) else {
        return;
    };
    let Some(project) = v.get("project").and_then(toml::Value::as_table) else {
        return;
    };
    let license = project.get("license").and_then(|l| match l {
        toml::Value::String(s) => Some(s.clone()),
        toml::Value::Table(t) => t
            .get("text")
            .and_then(toml::Value::as_str)
            .map(str::to_owned),
        _ => None,
    });
    if let Some(list) = project.get("dependencies").and_then(toml::Value::as_array) {
        for item in list {
            if let Some(spec) = item.as_str() {
                let (name, version) = parse_name_version(spec.split(';').next().unwrap_or(spec));
                out.push(Dependency {
                    manifest: manifest.to_owned(),
                    ecosystem: "pypi".into(),
                    name,
                    version,
                    direct: true,
                    features: Vec::new(),
                    license: license.clone(),
                });
            }
        }
    }
}

fn parse_requirements(manifest: &str, text: &str, out: &mut Vec<Dependency>) {
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with('-') {
            continue;
        }
        let (name, version) = parse_name_version(t.split(';').next().unwrap_or(t));
        if name.is_empty() {
            continue;
        }
        out.push(Dependency {
            manifest: manifest.to_owned(),
            ecosystem: "pypi".into(),
            name,
            version,
            direct: true,
            features: Vec::new(),
            license: None,
        });
    }
}

/// Extracts dependencies from all recognized manifests in a file list.
pub(crate) fn extract(files: &[(String, String)]) -> Vec<Dependency> {
    let mut out = Vec::new();
    // Manifests first so lockfiles can tell direct from transitive.
    for (path, text) in files {
        match path.rsplit('/').next().unwrap_or(path) {
            "Cargo.toml" => parse_cargo_toml(path, text, &mut out),
            "package.json" => parse_package_json(path, text, &mut out),
            "go.mod" => parse_go_mod(path, text, &mut out),
            "pyproject.toml" => parse_pyproject(path, text, &mut out),
            name if name.starts_with("requirements") && name.ends_with(".txt") => {
                parse_requirements(path, text, &mut out)
            }
            _ => {}
        }
    }
    for (path, text) in files {
        match path.rsplit('/').next().unwrap_or(path) {
            "Cargo.lock" => parse_cargo_lock(path, text, &mut out),
            "package-lock.json" => parse_package_lock(path, text, &mut out),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // @id TEST-UNIT-codebase-deps-003 @fr FR-131 @type UNIT
    #[test]
    fn manifests_and_lockfiles_yield_direct_and_transitive_dependencies() {
        let files = vec![
            (
                "Cargo.toml".to_owned(),
                "[package]\nname = \"demo\"\nlicense = \"MIT\"\n[dependencies]\nserde = { version = \"1\", features = [\"derive\"] }\n".to_owned(),
            ),
            (
                "Cargo.lock".to_owned(),
                "[[package]]\nname = \"serde\"\nversion = \"1.0.1\"\n[[package]]\nname = \"itoa\"\nversion = \"1.0.0\"\n".to_owned(),
            ),
            ("package.json".to_owned(), "{\"dependencies\":{\"left-pad\":\"1.3.0\"}}".to_owned()),
            ("go.mod".to_owned(), "module x\ngo 1.22\nrequire (\n\tgithub.com/a/b v1.0.0\n)\n".to_owned()),
            ("requirements.txt".to_owned(), "requests==2.31.0\n".to_owned()),
        ];
        let deps = extract(&files);
        assert!(
            deps.iter()
                .any(|d| d.name == "serde" && d.direct && d.features == vec!["derive".to_owned()])
        );
        assert!(deps.iter().any(|d| d.name == "itoa" && !d.direct));
        assert!(
            deps.iter()
                .any(|d| d.name == "left-pad" && d.ecosystem == "npm")
        );
        assert!(
            deps.iter()
                .any(|d| d.name == "github.com/a/b" && d.ecosystem == "go")
        );
        assert!(
            deps.iter()
                .any(|d| d.name == "requests" && d.version == "2.31.0")
        );
    }
}
