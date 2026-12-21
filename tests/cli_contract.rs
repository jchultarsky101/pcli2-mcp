//! Walk canonical command names rather than accepting aliases that happen to parse.
use pcli2_mcp::{compat, pcli, tools::TOOLS};
use std::{collections::BTreeMap, process::Command};

fn walk(bin: &str, path: String, commands: &mut BTreeMap<String, String>) {
    let out = Command::new(bin)
        .args(path.split_whitespace())
        .arg("--help")
        .envs(pcli::PCLI2_CHILD_ENV.iter().copied())
        .output()
        .unwrap();
    assert!(out.status.success(), "pcli2 {path} --help failed");
    let help = String::from_utf8(out.stdout).unwrap().replace("\r\n", "\n");
    if let Some((_, section)) = help.split_once("\nCommands:\n") {
        for line in section.lines().take_while(|s| !s.is_empty()) {
            let Some(name) = line
                .strip_prefix("  ")
                .filter(|s| !s.starts_with(' '))
                .and_then(|s| s.split_whitespace().next())
            else {
                continue;
            };
            if !matches!(name, "help" | "man" | "completions") {
                walk(bin, format!("{path} {name}").trim().to_owned(), commands);
            }
        }
        if path != "config get" {
            return;
        }
    }
    commands.insert(path, help);
}

#[tokio::test]
#[ignore = "requires a real PCLI2 executable, no account or network"]
async fn cli_contract() {
    let bin = pcli::pcli2_executable();
    let report = compat::check(&bin).await;
    assert!(report.ok(), "{report:?}");
    let mut errors = Vec::new();
    let mut commands = BTreeMap::new();
    walk(&bin, String::new(), &mut commands);
    for spec in TOOLS {
        if spec.command.is_empty() || spec.command == ["--version"] {
            continue;
        }
        let Some(help) = commands.get(&spec.command.join(" ")) else {
            errors.push(format!("{}: missing {:?}", spec.name, spec.command));
            continue;
        };
        let flags: Vec<_> = help
            .lines()
            .filter_map(|line| {
                let text = line.trim_start();
                if !text.starts_with('-') {
                    return None;
                }
                text.split_whitespace().find(|word| word.starts_with("--"))
            })
            .collect();
        for arg in spec.args.iter().filter(|a| !a.flag.is_empty()) {
            // Only the CLI-to-tool direction applies before an option was added.
            let since = match (spec.name, arg.flag) {
                ("pcli2_asset_metadata_inference", "--dry-run") => (2, 9, 0),
                ("pcli2_asset_metadata_inference", "--uuid")
                | (
                    "pcli2_tenant_metadata_missing"
                    | "pcli2_folder_dependencies"
                    | "pcli2_folder_geometric_match"
                    | "pcli2_folder_part_match"
                    | "pcli2_folder_visual_match"
                    | "pcli2_report_create",
                    "--folder-uuid",
                )
                | ("pcli2_report_create", "--exclude-folder-uuid") => (3, 0, 0),
                ("pcli2_asset_get", "--details")
                | (
                    "pcli2_asset_create" | "pcli2_asset_create_batch",
                    "--collection-id" | "--collection-key" | "--collection-name"
                    | "--collection-tags",
                )
                | ("pcli2_report_create", "--cross-folder-matches-only") => (3, 1, 0),
                _ => compat::MIN_SUPPORTED,
            };
            if report.version.unwrap() >= since && !flags.contains(&arg.flag) {
                errors.push(format!("{}: missing {}", spec.name, arg.flag));
            }
        }
        let local = help.split("Global Options:").next().unwrap();
        let local = local
            .split_once("\nOptions:\n")
            .map_or("", |(_, opts)| opts);
        for line in local.lines().filter(|l| l.trim_start().starts_with('-')) {
            if let Some(flag) = line.split_whitespace().find(|word| word.starts_with("--"))
                && !matches!(flag, "--help" | "--version")
                // The server manages thumbnail output and passes login secrets via env.
                && !matches!((spec.name, flag), ("pcli2_asset_thumbnail", "--output") | ("pcli2_auth_login", "--client-secret"))
                && !spec.args.iter().any(|arg| arg.flag == flag)
            {
                errors.push(format!("unmapped {} {flag}", spec.name));
            }
        }
        if let Some(format) = spec.args.iter().find(|a| a.flag == "--format") {
            let text = local.split_whitespace().collect::<Vec<_>>().join(" ");
            let values = text
                .split_once("--format <")
                .and_then(|(_, s)| s.split_once("possible values: "))
                .and_then(|(_, s)| s.split_once(']'))
                .map(|(s, _)| s.split(", ").collect::<Vec<_>>());
            if values.as_deref() != Some(format.enum_values) {
                errors.push(format!("{}: format {values:?}", spec.name));
            }
        }
    }
    for name in commands.keys() {
        if !TOOLS.iter().any(|t| t.command.join(" ") == *name) {
            errors.push(format!("unmapped command: {name}"));
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}
