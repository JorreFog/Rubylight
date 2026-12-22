//! What a firewall on this PC does to inbound streams: firewalld and ufw, the two CachyOS offers.
use anyhow::Result;
use std::path::Path;

fn quiet(program: &str, args: &[&str]) -> Option<(bool, String)> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    Some((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

/// Each reason the active firewall keeps clients out, as far as an unprivileged host can read
/// it. Empty when no known firewall is active or it lets Rubylight in.
pub fn problems(_program: &Path) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    if let Some((true, state)) = quiet("firewall-cmd", &["--state"])
        && state.trim() == "running"
    {
        let services = quiet("firewall-cmd", &["--list-services"])
            .map(|(_, text)| text)
            .unwrap_or_default();
        let ports = quiet("firewall-cmd", &["--list-ports"])
            .map(|(_, text)| text)
            .unwrap_or_default();
        if !services
            .split_whitespace()
            .any(|s| matches!(s, "rubylight" | "sunshine"))
            && !ports.contains("47989/tcp")
        {
            problems.push(
                "firewalld blocks Rubylight's ports. Run: sudo firewall-cmd --permanent --add-port={47984,47989,47990,48010}/tcp --add-port=47998-48010/udp && sudo firewall-cmd --reload"
                    .to_owned(),
            );
        }
    }
    // ufw's rules need root; its on/off state and rule files usually do not.
    let ufw = std::fs::read_to_string("/etc/ufw/ufw.conf").unwrap_or_default();
    if ufw
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case("ENABLED=yes"))
        && let Ok(rules) = std::fs::read_to_string("/etc/ufw/user.rules")
        && !rules.contains("47989")
    {
        problems.push(
            "ufw blocks Rubylight's ports. Run: sudo ufw allow 47984,47989,47990,48010/tcp && sudo ufw allow 47998:48010/udp"
                .to_owned(),
        );
    }
    Ok(problems)
}
