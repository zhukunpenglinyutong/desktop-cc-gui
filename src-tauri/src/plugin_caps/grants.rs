use crate::engine::resolve::find_cli_binary;

// ── grant parsing / matching ────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PortSpec {
    Any,
    Single(u16),
    Range(u16, u16),
}

fn parse_port_spec(part: &str) -> Option<PortSpec> {
    // Ports are 1..=65535 (0 is not a usable service port; u16 parse already
    // rejects >65535) — mirrors the SDK's networkGrantAllows.
    let parse_port = |s: &str| -> Option<u16> { s.parse::<u16>().ok().filter(|p| *p > 0) };
    if let Some((a, b)) = part.split_once('-') {
        let a = parse_port(a)?;
        let b = parse_port(b)?;
        if a > b {
            return None;
        }
        Some(PortSpec::Range(a, b))
    } else {
        Some(PortSpec::Single(parse_port(part)?))
    }
}

fn is_valid_host(host: &str) -> bool {
    !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

fn is_valid_bin_name(bin: &str) -> bool {
    !bin.is_empty()
        && bin
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

/// Parse `network:<host>[:<port>|<a>-<b>]` into (lowercased host, ports).
/// `network:none` is a base permission handled by KNOWN_PERMISSIONS and
/// deliberately never parses as a grant here.
fn parse_network_grant(permission: &str) -> Option<(String, PortSpec)> {
    let rest = permission.strip_prefix("network:")?;
    if rest == "none" {
        return None;
    }
    // The host charset excludes ':', so the first ':' cleanly separates it
    // from the port part.
    let (host, ports) = match rest.split_once(':') {
        Some((host, port_part)) => (host, parse_port_spec(port_part)?),
        None => (rest, PortSpec::Any),
    };
    if !is_valid_host(host) {
        return None;
    }
    Some((host.to_ascii_lowercase(), ports))
}

/// Install-time shape check for `network:` permissions (plugins.rs).
pub(crate) fn is_valid_network_grant(permission: &str) -> bool {
    parse_network_grant(permission).is_some()
}

/// Install-time shape check for `exec:` permissions (plugins.rs).
pub(crate) fn is_valid_exec_grant(permission: &str) -> bool {
    permission
        .strip_prefix("exec:")
        .is_some_and(is_valid_bin_name)
}

/// Does any `network:` grant cover `host` (exact, case-insensitive) at
/// `port`? A grant without a port covers any port; single-port and range
/// grants need an exact/in-range match.
pub(crate) fn network_grant_allows(grants: &[String], host: &str, port: Option<u16>) -> bool {
    let host = host.to_ascii_lowercase();
    grants.iter().any(|grant| {
        let Some((grant_host, ports)) = parse_network_grant(grant) else {
            return false;
        };
        grant_host == host
            && match ports {
                PortSpec::Any => true,
                PortSpec::Single(p) => port == Some(p),
                PortSpec::Range(a, b) => port.is_some_and(|p| (a..=b).contains(&p)),
            }
    })
}

/// Does any `exec:` grant name exactly `bin`?
pub(crate) fn exec_grant_allows(grants: &[String], bin: &str) -> bool {
    grants
        .iter()
        .any(|grant| grant.strip_prefix("exec:") == Some(bin))
}

// ── server-side gates ───────────────────────────────────────────────────────

fn require_enabled(plugin_id: &str, enabled: bool) -> Result<(), String> {
    if enabled {
        Ok(())
    } else {
        Err(format!("{plugin_id}: plugin is disabled"))
    }
}

pub(super) fn require_network_grant(
    grants: &[String],
    plugin_id: &str,
    host: &str,
    port: Option<u16>,
) -> Result<(), String> {
    if network_grant_allows(grants, host, port) {
        Ok(())
    } else {
        Err(format!(
            "{plugin_id}: missing network grant for {host}:{}",
            port.map(|p| p.to_string())
                .unwrap_or_else(|| "*".to_string())
        ))
    }
}

fn require_exec_grant(grants: &[String], plugin_id: &str, bin: &str) -> Result<(), String> {
    if exec_grant_allows(grants, bin) {
        Ok(())
    } else {
        Err(format!("{plugin_id}: missing exec grant exec:{bin}"))
    }
}

pub(super) fn require_agent_grant(grants: &[String], plugin_id: &str) -> Result<(), String> {
    if grants.iter().any(|g| g == "agent") {
        Ok(())
    } else {
        Err(format!("{plugin_id}: missing agent grant"))
    }
}

/// Shared gate for all three commands: the plugin must be installed and
/// enabled; its declared permissions come back for the caller's grant check.
pub(super) fn load_grants(plugin_id: &str) -> Result<Vec<String>, String> {
    let (enabled, permissions) = crate::plugins::plugin_enabled_permissions(plugin_id)?;
    require_enabled(plugin_id, enabled)?;
    Ok(permissions)
}

/// Shape + grant + resolution for both exec commands. Returns the resolved
/// binary path string for `command_for_binary`.
pub(super) fn resolve_granted_bin(
    plugin_id: &str,
    grants: &[String],
    bin: &str,
) -> Result<String, String> {
    if !is_valid_bin_name(bin) {
        return Err(format!("{plugin_id}: invalid binary name {bin:?}"));
    }
    require_exec_grant(grants, plugin_id, bin)?;
    let path = find_cli_binary(bin, None)
        .ok_or_else(|| format!("{plugin_id}: binary not found on PATH: {bin}"))?;
    Ok(path.to_string_lossy().to_string())
}

/// Grant gate for `plugin_add_workspace`, pure for tests: base permission
/// `host:workspace`; meta carrying a `wsl` key (remote execution steering)
/// additionally requires `host:workspace:remote`.
pub(super) fn require_workspace_grants(
    grants: &[String],
    plugin_id: &str,
    meta: Option<&serde_json::Value>,
) -> Result<(), String> {
    if !grants.iter().any(|p| p == "host:workspace") {
        return Err(format!("{plugin_id}: missing permission host:workspace"));
    }
    if let Some(m) = meta {
        if m.as_object().is_some_and(|o| o.contains_key("wsl"))
            && !grants.iter().any(|p| p == "host:workspace:remote")
        {
            return Err(format!(
                "{plugin_id}: meta.wsl requires permission host:workspace:remote"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
