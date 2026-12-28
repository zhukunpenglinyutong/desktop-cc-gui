//! Codex app-server v2 approvals. Keep the reviewed values on the host:
//! the UI can return a yes/no decision, never a replacement permission profile.
use serde_json::{json, Value};

const COMMAND: &str = "item/commandExecution/requestApproval";
const FILE_CHANGE: &str = "item/fileChange/requestApproval";
const PERMISSIONS: &str = "item/permissions/requestApproval";

#[derive(Clone, Debug)]
pub(super) struct Approval {
    pub(super) tool_name: &'static str,
    pub(super) input: Value,
}

impl Approval {
    pub(super) fn decision(&self, allow: bool) -> Value {
        match self.tool_name {
            // PermissionGrantScope has no per-call variant. Grant only the
            // displayed profile for this turn, never for the session.
            "permissions" if allow => {
                json!({"permissions": self.input["permissions"], "scope": "turn"})
            }
            "permissions" => decline(PERMISSIONS),
            "commandExecution" | "fileChange" if allow => json!({"decision": "accept"}),
            _ => json!({"decision": "decline"}),
        }
    }
}

pub(super) fn decline(method: &str) -> Value {
    match method {
        PERMISSIONS => json!({"permissions": {}}),
        COMMAND | FILE_CHANGE => json!({"decision": "decline"}),
        _ => json!({}),
    }
}

fn nonblank(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn only_fields(v: &Value, names: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|obj| obj.keys().all(|key| names.contains(&key.as_str())))
}

// v2 may supply both legacy read/write roots and entries. Never drop an
// unknown restriction or convert a glob/special path into a broader grant.
fn valid_file_access(fs: &Value) -> bool {
    if !only_fields(fs, &["read", "write", "entries"]) {
        return false;
    }
    let mut has_path = false;
    for key in ["read", "write"] {
        if !fs[key].is_null() {
            let Some(paths) = fs[key].as_array() else {
                return false;
            };
            if !paths.iter().all(nonblank) {
                return false;
            }
            has_path |= !paths.is_empty();
        }
    }
    if fs["entries"].is_null() {
        return has_path;
    }
    fs["entries"].as_array().is_some_and(|entries| {
        !entries.is_empty()
            && entries.iter().all(|entry| {
                only_fields(entry, &["access", "path"])
                    && matches!(entry["access"].as_str(), Some("read" | "write"))
                    && only_fields(&entry["path"], &["type", "path"])
                    && entry["path"]["type"] == "path"
                    && nonblank(&entry["path"]["path"])
            })
    })
}

fn valid_profile(profile: &Value) -> bool {
    let network = &profile["network"];
    let files = &profile["fileSystem"];
    only_fields(profile, &["network", "fileSystem"])
        && (!network.is_null() || !files.is_null())
        && (network.is_null() || network == &json!({"enabled": true}))
        && (files.is_null() || valid_file_access(files))
}

fn valid_command(params: &Value) -> bool {
    // A writeStdin callback is not an approval of the shell command itself.
    if !params["kind"].is_null() && params["kind"] != "command" {
        return false;
    }
    // Older servers omit the list. An explicit list can forbid one-off
    // approval even if it offers session or policy-amendment decisions.
    let decisions = &params["availableDecisions"];
    if !decisions.is_null()
        && !decisions
            .as_array()
            .is_some_and(|options| options.iter().any(|option| option == "accept"))
    {
        return false;
    }
    let extra = &params["additionalPermissions"];
    if !extra.is_null() && !valid_profile(extra) {
        return false;
    }
    // Managed-network prompts intentionally omit command and cwd.
    let target = &params["networkApprovalContext"];
    if target.is_null() {
        return nonblank(&params["command"]);
    }
    only_fields(target, &["host", "protocol"])
        && nonblank(&target["host"])
        && matches!(
            target["protocol"].as_str(),
            Some("http" | "https" | "socks5Tcp" | "socks5Udp")
        )
        && (params["command"].is_null() || nonblank(&params["command"]))
}

/// The caller checks ownership and joins file requests to their item/started
/// changes before parsing. A reason or an opaque item id alone is insufficient.
pub(super) fn parse(method: &str, params: &Value) -> Option<Approval> {
    let tool_name = match method {
        COMMAND if valid_command(params) => "commandExecution",
        // grantRoot asks for writes for the rest of the session.
        FILE_CHANGE if params["grantRoot"].is_null() => {
            let changes = params["changes"].as_array()?;
            if changes.is_empty()
                || !changes.iter().all(|change| {
                    nonblank(&change["path"])
                        && change["diff"].is_string()
                        && (change["kind"].is_null()
                            || matches!(
                                change["kind"]["type"].as_str(),
                                Some("add" | "update" | "delete")
                            ))
                })
            {
                return None;
            }
            "fileChange"
        }
        PERMISSIONS if valid_profile(&params["permissions"]) => "permissions",
        _ => return None,
    };
    // Only omit routing metadata, derived command summaries and proposals
    // that we never accept. Keep the exact command, cwd, diff and scopes.
    let mut input = json!({});
    for (key, value) in params.as_object()? {
        if value.is_null() {
            continue;
        }
        match key.as_str() {
            "threadId" | "turnId" | "itemId" | "approvalId" | "startedAtMs" => continue,
            "kind"
            | "availableDecisions"
            | "commandActions"
            | "proposedExecpolicyAmendment"
            | "proposedNetworkPolicyAmendments"
                if method == COMMAND =>
            {
                continue
            }
            "cwd" | "environmentId" | "reason" if value.is_string() => (),
            "command" | "additionalPermissions" | "networkApprovalContext" if method == COMMAND => {
                ()
            }
            "changes" if method == FILE_CHANGE => (),
            "permissions" if method == PERMISSIONS => (),
            _ => return None,
        }
        input[key] = value.clone();
    }
    Some(Approval { tool_name, input })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_command_does_not_install_proposed_rules_or_grant_a_session() {
        let params = json!({
            "threadId":"thread", "turnId":"turn", "itemId":"tool", "approvalId":"part",
            "kind":"command", "startedAtMs":123, "environmentId":"local",
            "command":"gh api user --jq .login", "commandActions":[], "cwd":"D:/项目",
            "reason":"Check login", "additionalPermissions":{"network":{"enabled":true}},
            "proposedExecpolicyAmendment":["gh"],
            "availableDecisions":["accept","acceptForSession",{"acceptWithExecpolicyAmendment":{}},"cancel"]
        });
        let ask = parse(COMMAND, &params).unwrap();
        assert_eq!(ask.tool_name, "commandExecution");
        assert_eq!(
            ask.input,
            json!({
                "command":"gh api user --jq .login", "cwd":"D:/项目", "reason":"Check login",
                "environmentId":"local", "additionalPermissions":{"network":{"enabled":true}}
            })
        );
        assert_eq!(ask.decision(true), json!({"decision":"accept"}));
        assert_eq!(ask.decision(false), json!({"decision":"decline"}));
        for legacy in [
            json!({"command":"echo ok"}),
            json!({"command":"echo ok","kind":null,"availableDecisions":null}),
        ] {
            assert!(parse(COMMAND, &legacy).is_some());
        }
    }

    #[test]
    fn network_prompts_need_a_visible_target_and_one_time_approval() {
        let target = json!({"host":"api.github.com","protocol":"https"});
        let params = json!({
            "networkApprovalContext":target,"command":null,"cwd":null,
            "proposedNetworkPolicyAmendments":[{"action":"allow","host":"api.github.com"}]
        });
        let ask = parse(COMMAND, &params).unwrap();
        assert_eq!(ask.input, json!({"networkApprovalContext":target}));
        assert_eq!(ask.decision(true), json!({"decision":"accept"}));
        for invalid in [
            json!({"reason":"trust me"}),
            json!({"command":"   "}),
            json!({"command":"echo ok","kind":"writeStdin"}),
            json!({"command":"echo ok","availableDecisions":["acceptForSession","cancel"]}),
            json!({"networkApprovalContext":target,"availableDecisions":[]}),
            json!({"networkApprovalContext":{"protocol":"http","host":""}}),
            json!({"command":"echo ok","additionalPermissions":{"unrecognized":true}}),
            json!({"command":"echo ok","grantRoot":"/"}),
        ] {
            assert!(parse(COMMAND, &invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn file_approval_requires_the_actual_changes_and_no_session_grant() {
        let changes = json!([
            {"path":"a","kind":{"type":"add"},"diff":"+x"},
            {"path":"b","kind":{"type":"update","move_path":"c"},"diff":"-y\n+z"}
        ]);
        let ask = parse(FILE_CHANGE, &json!({"changes":changes, "grantRoot":null})).unwrap();
        assert_eq!(ask.tool_name, "fileChange");
        assert_eq!(ask.input["changes"], changes);
        assert_eq!(ask.decision(true), json!({"decision":"accept"}));
        assert_eq!(ask.decision(false), decline(FILE_CHANGE));
        for invalid in [
            json!({"itemId":"item"}),
            json!({"changes":[]}),
            json!({"changes":[{"path":"a"}]}),
            json!({"changes":changes, "grantRoot":"/"}),
        ] {
            assert!(parse(FILE_CHANGE, &invalid).is_none());
        }
    }

    #[test]
    fn permission_response_never_exceeds_the_reviewed_turn_profile() {
        for profile in [
            json!({"network":{"enabled":true}}),
            json!({"fileSystem":{"read":["/read"],"write":["/write"]}}),
            json!({"fileSystem":{
                "read":null,"write":["D:/repo"],
                "entries":[{"access":"write","path":{"type":"path","path":"D:/repo"}}]
            }}),
        ] {
            let ask = parse(PERMISSIONS, &json!({"permissions":profile})).unwrap();
            assert_eq!(ask.tool_name, "permissions");
            assert_eq!(ask.input["permissions"], profile);
            assert_eq!(
                ask.decision(true),
                json!({"permissions":profile,"scope":"turn"})
            );
            assert_eq!(ask.decision(false), json!({"permissions":{}}));
        }
        for profile in [
            json!({}),
            json!({"fileSystem":{"read":[""]}}),
            json!({"fileSystem":{"write":["/ok"],"entries":[{"access":"write","path":{"type":"special"}}]}}),
            json!({"network":{"enabled":true,"except":"hidden"}}),
            json!({"network":{"enabled":true},"scope":"session"}),
        ] {
            assert!(parse(PERMISSIONS, &json!({"permissions":profile})).is_none());
        }
    }
}
