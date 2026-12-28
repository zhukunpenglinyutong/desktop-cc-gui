use super::*;
use std::path::PathBuf;

const T1: &str = "00000000-0000-0000-0000-000000000001";
const T2: &str = "00000000-0000-0000-0000-000000000002";
const T3: &str = "00000000-0000-0000-0000-000000000003";
const T4: &str = "00000000-0000-0000-0000-000000000004";
const T_MILLION: &str = "00000000-0000-0000-0000-000000100000";

fn scratch(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("ccgui-codex-usage-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

mod lookup;
mod rewrite;
mod tail;
