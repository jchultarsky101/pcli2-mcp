use pcli2_mcp::{compat, tools::TOOLS};
use std::process::Command;

#[tokio::test]
#[ignore = "requires a real PCLI2 executable, no account or network"]
async fn cli_contract() {
    let bin = pcli2_mcp::pcli::pcli2_executable();
    let report = compat::check(&bin).await;
    assert!(report.ok(), "{report:?}");
    let mut errors = Vec::new();
    for spec in TOOLS {
        // Legacy list delegates to the other list tools. Cache cleanup is internal.
        if spec.command.is_empty() || spec.command == ["--version"] {
            continue;
        }
        let out = Command::new(&bin)
            .args(spec.command)
            .arg("--help")
            .envs(pcli2_mcp::pcli::PCLI2_CHILD_ENV.iter().copied())
            .output()
            .unwrap();
        if !out.status.success() {
            errors.push(format!("{}: missing {:?}", spec.name, spec.command));
            continue;
        }
        let help = String::from_utf8_lossy(&out.stdout);
        for arg in spec.args.iter().filter(|a| !a.flag.is_empty()) {
            if !help
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .any(|s| s == arg.flag)
            {
                errors.push(format!("{}: missing {}", spec.name, arg.flag));
            }
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}
