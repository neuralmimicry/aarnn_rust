// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The Claude plugin in `integrations/claude-plugin` and the marketplace
//! manifest: they parse, carry the required keys, match this crate's
//! version, name only tools that exist, and contain no secrets, internal
//! hostnames or addresses.

use aarnn_mcp::tools::catalogue;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn plugin() -> PathBuf {
    repo().join("integrations/claude-plugin")
}

fn json(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[test]
fn manifests_parse_and_versions_match() {
    let market = json(&repo().join(".claude-plugin/marketplace.json"));
    assert_eq!(market["name"], "neuralmimicry");
    assert!(market["owner"]["name"].is_string());
    let entry = market["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "aarnn")
        .expect("aarnn in the marketplace");
    assert_eq!(entry["source"], "./integrations/claude-plugin");
    assert_eq!(
        entry["version"], VERSION,
        "bump the marketplace entry with aarnn-mcp"
    );

    let manifest = json(&plugin().join(".claude-plugin/plugin.json"));
    for key in ["name", "version", "description", "license", "repository"] {
        assert!(manifest[key].is_string(), "plugin.json needs {key}");
    }
    assert_eq!(manifest["name"], "aarnn");
    assert_eq!(
        manifest["version"], VERSION,
        "bump the plugin with aarnn-mcp"
    );

    let portable = json(&plugin().join("plugin.json"));
    assert!(
        portable["$schema"]
            .as_str()
            .unwrap()
            .starts_with("https://agent-plugins.org/schemas/")
    );
    assert_eq!(portable["name"], "aarnn");
    assert_eq!(portable["version"], VERSION);
    let openai = &portable["extensions"]["com.openai"];
    assert!(
        !openai["interface"]["defaultPrompt"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(!openai["review"]["prompts"].as_array().unwrap().is_empty());
    let onboarding = openai["onboardingSkill"].as_str().unwrap();
    assert!(plugin().join(onboarding).is_file(), "{onboarding}");

    let portable_mcp = json(&plugin().join("mcp.json"));
    assert!(
        portable_mcp["$schema"]
            .as_str()
            .unwrap()
            .starts_with("https://agent-plugins.org/schemas/")
    );
    assert!(portable_mcp["mcpServers"]["aarnn"].is_object());
}

#[test]
fn local_connection_is_stdio_and_hosted_stays_off() {
    let mcp = json(&plugin().join(".mcp.json"));
    let servers = mcp["mcpServers"].as_object().unwrap();
    assert_eq!(servers.len(), 1);
    let aarnn = &servers["aarnn"];
    assert_eq!(aarnn["command"], "aarnn-mcp");
    assert!(
        aarnn["args"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == "--stdio")
    );
    assert!(
        aarnn.get("url").is_none(),
        "the hosted endpoint stays off until the M3 review"
    );

    let hosted = json(&plugin().join("hosted-preview/.mcp.json"));
    let server = &hosted["mcpServers"]["aarnn"];
    let url = server["url"].as_str().unwrap();
    assert!(url.starts_with("https://"));
    let host = url
        .trim_start_matches("https://")
        .split('/')
        .next()
        .unwrap();
    assert!(
        host == "neuralmimicry.ai" || host.ends_with(".neuralmimicry.ai"),
        "{host}"
    );
    assert_eq!(server["oauth"]["clientId"], "aarnn-mcp");
}

fn frontmatter(text: &str) -> Option<(String, String)> {
    let rest = text.strip_prefix("---\n")?;
    let end = rest.find("\n---\n")?;
    let head = &rest[..end];
    let field = |key: &str| {
        head.lines()
            .find_map(|l| l.strip_prefix(&format!("{key}:")))
            .map(|v| v.trim().to_string())
    };
    Some((field("name")?, field("description")?))
}

fn tool_like(word: &str) -> bool {
    const PREFIXES: [&str; 10] = [
        "experiment_",
        "network_",
        "networks_",
        "library_",
        "workspace_",
        "analytics_",
        "usage_",
        "morphology_",
        "shared_brain_",
        "runs_admin_",
    ];
    PREFIXES.iter().any(|p| word.starts_with(p))
        && word.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

#[test]
fn skills_are_well_formed_and_name_real_tools() {
    let tools: Vec<&str> = catalogue().iter().map(|t| t.name).collect();
    // Words that look like tool names but are spec fields or ids.
    const NOT_TOOLS: [&str; 4] = [
        "experiment_id",
        "network_digest",
        "experiment_form_",
        "network_ref",
    ];
    let mut skill_dirs: Vec<PathBuf> = std::fs::read_dir(plugin().join("skills"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    skill_dirs.push(repo().join(".claude/skills/aarnn-experiment"));
    assert!(skill_dirs.len() >= 12);
    for dir in skill_dirs {
        let path = dir.join("SKILL.md");
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(text.len() < 24 * 1024, "{} is over 24 kB", path.display());
        let (name, description) =
            frontmatter(&text).unwrap_or_else(|| panic!("{}: no frontmatter", path.display()));
        assert_eq!(name, dir.file_name().unwrap().to_str().unwrap());
        assert!(
            (20..=1024).contains(&description.len()),
            "{}: description length",
            path.display()
        );
        let mut all = vec![path.clone()];
        if dir.join("references").is_dir() {
            files(&dir.join("references"), &mut all);
        }
        for file in all {
            let text = std::fs::read_to_string(&file).unwrap();
            for word in text.split('`').skip(1).step_by(2) {
                if tool_like(word) && !NOT_TOOLS.contains(&word) {
                    assert!(
                        tools.contains(&word),
                        "{} names unknown tool `{word}`",
                        file.display()
                    );
                }
            }
            for reference in text.split("`references/").skip(1) {
                let name = reference.split('`').next().unwrap();
                assert!(
                    dir.join("references").join(name).is_file(),
                    "{}: missing references/{name}",
                    file.display()
                );
            }
        }
    }
}

#[test]
fn no_secrets_internal_hosts_or_addresses() {
    let mut all = Vec::new();
    files(&plugin(), &mut all);
    files(&repo().join(".claude-plugin"), &mut all);
    files(&repo().join(".claude/skills"), &mut all);
    const INTERNAL: [&str; 12] = [
        "qc0", "sm0", "n1sdp", "dpslot", "crowpi", "rk1", ".svc", ".local", ".lan", "spirit.",
        "vega.", "10.0.",
    ];
    const SECRETS: [&str; 5] = ["ghp_", "github_pat_", "sk-", "xoxb-", "Bearer ey"];
    for file in all {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let lower = text.to_lowercase();
        for word in INTERNAL {
            assert!(
                !lower.contains(word),
                "{} mentions internal `{word}`",
                file.display()
            );
        }
        for word in SECRETS {
            for (at, _) in text.match_indices(word) {
                let tail: String = text[at + word.len()..].chars().take(16).collect();
                let looks_real = tail.len() == 16
                    && tail
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
                assert!(
                    !looks_real,
                    "{} contains secret-like `{word}…`",
                    file.display()
                );
            }
        }
        // IPv4 addresses other than loopback.
        for token in text.split(|c: char| !(c.is_ascii_digit() || c == '.')) {
            let parts: Vec<_> = token.split('.').collect();
            if parts.len() == 4
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.parse::<u8>().is_ok())
            {
                assert!(
                    token == "127.0.0.1",
                    "{} contains address {token}",
                    file.display()
                );
            }
        }
    }
}
