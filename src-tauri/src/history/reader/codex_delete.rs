//! Decode the bounded snapshot locally (WSL need not have zstd), then
//! remove only the versions identified by this explicit deletion request.
use super::{
    is_plausible_remote_session_path, remote_transfer_receive_cap, validate_remote_codex,
    MAX_REMOTE_SESSION_BYTES,
};
use crate::engine::wsl_transport::{run_script_output_bounded, sh_quote, WslTransport};
use base64::Engine as _;
use sha2::{Digest, Sha256};

const REFUSED: &str = "CCGUI_SESSION_DELETE_REFUSED";

fn setup(path: &str) -> Result<String, String> {
    if !is_plausible_remote_session_path("codex", path) {
        return Err(REFUSED.into());
    }
    let (dir, name) = path.rsplit_once('/').ok_or(REFUSED)?;
    let mut script = format!(
        "set -eo pipefail\ncd -- {} || exit 3\nsrc={}\n",
        sh_quote(dir),
        sh_quote(&format!("./{name}"))
    );
    script.push_str(
        r#"
refuse() { echo CCGUI_SESSION_DELETE_REFUSED >&2; exit 3; }
absent() { [ ! -e "$1" ] && [ ! -L "$1" ]; }
regular() { [ -f "$1" ] && [ ! -L "$1" ]; }
files=("$src" "$src.ccgui-backup")
if [[ "$src" == *.zst ]]; then
    sibling="${src%.zst}"
    files+=("$sibling.ccgui-backup")
else
    sibling="$src.zst"
fi
absent "$sibling" && regular "$src" || refuse
"#,
    );
    Ok(script)
}

pub(super) fn snapshot_script(path: &str) -> Result<String, String> {
    let mut script = setup(path)?;
    script.push_str(&format!("cap={}\n", MAX_REMOTE_SESSION_BYTES + 1));
    script.push_str(
        r#"
for f in "${files[@]}"; do
    if absent "$f"; then
        echo -
    else
        regular "$f" || refuse
        head -c "$cap" < "$f" | base64 | tr -d '\r\n'
        echo
    fi
done
"#,
    );
    Ok(script)
}

pub(super) fn verified_script(path: &str, session: &str, snapshot: &str) -> Result<String, String> {
    let mut script = setup(path)?;
    let compressed = path.ends_with(".jsonl.zst");
    let mut lines = snapshot.lines();
    let mut hashes = Vec::new();
    for index in 0..if compressed { 3 } else { 2 } {
        let line = lines.next().ok_or(REFUSED)?;
        if index != 0 && line == "-" {
            hashes.push("-".to_owned());
            continue;
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(line)
            .map_err(|_| REFUSED)?;
        if bytes.len() as u64 > MAX_REMOTE_SESSION_BYTES {
            return Err(REFUSED.into());
        }
        validate_remote_codex(
            &bytes,
            compressed && index != 2,
            session,
            MAX_REMOTE_SESSION_BYTES,
        )
        .map_err(|_| REFUSED)?;
        hashes.push(format!("{:x}", Sha256::digest(&bytes)));
    }
    if lines.next().is_some() {
        return Err(REFUSED.into());
    }
    // Only local hex digests and '-' are interpolated into the remote script.
    script.push_str(&format!("expected=({})\n", hashes.join(" ")));
    script.push_str(
        r#"
# Rename first, then compare the exact objects held in a private directory on
# this filesystem. Never unlink a live pathname or overwrite a newer writer.
hold=$(mktemp -d ./.ccgui-delete.XXXXXXXX) || refuse
restore() {
    for i in "${!files[@]}"; do
        if ! absent "$hold/$i" && absent "${files[$i]}"; then
            mv -n "$hold/$i" "${files[$i]}" || :
        fi
    done
    rmdir "$hold" || echo "CCGUI_SESSION_DELETE_REFUSED: $hold" >&2
}
trap restore EXIT
trap 'exit 3' HUP INT TERM
for i in "${!files[@]}"; do
    f="${files[$i]}"
    if [ "${expected[$i]}" = - ]; then
        absent "$f" || refuse
        continue
    fi
    regular "$f" || refuse
    mv "$f" "$hold/$i" || refuse
    regular "$hold/$i" || refuse
    if command -v sha256sum >/dev/null; then
        hash=$(sha256sum < "$hold/$i") || refuse
    else
        hash=$(shasum -a 256 < "$hold/$i") || refuse
    fi
    [ "${hash%% *}" = "${expected[$i]}" ] || refuse
done
absent "$sibling" || refuse
for f in "${files[@]}"; do absent "$f" || refuse; done
for i in "${!files[@]}"; do rm -f "$hold/$i" || refuse; done
trap - EXIT
rmdir "$hold"
absent "$src" && absent "$sibling" || refuse
"#,
    );
    Ok(script)
}

pub(super) fn remote_error(error: String) -> String {
    if error.ends_with(REFUSED) {
        REFUSED.into()
    } else {
        error
    }
}

pub(super) async fn prepare(
    transport: &WslTransport,
    path: &str,
    session: &str,
) -> Result<String, String> {
    let read = snapshot_script(path)?;
    let snapshot = run_script_output_bounded(
        transport,
        &read,
        remote_transfer_receive_cap(MAX_REMOTE_SESSION_BYTES) + 64,
    )
    .await
    .map_err(remote_error)?;
    let path = path.to_owned();
    let session = session.to_owned();
    tauri::async_runtime::spawn_blocking(move || verified_script(&path, &session, &snapshot))
        .await
        .map_err(|e| e.to_string())?
}
