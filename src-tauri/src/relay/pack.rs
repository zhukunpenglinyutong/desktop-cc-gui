//! Offline Worker archive generation and relay key creation.

use super::WORKER_SOURCE;

/// A fresh relay secret: 32 chars from an unambiguous alphabet. It travels in
/// the agent URL and seeds the Durable Object name, so it stays URL-safe and
/// free of look-alike characters.
pub(super) fn new_relay_key() -> String {
    const ALPHABET: &[u8] = b"23456789BCDFGHJKLMNPQRSTVWXZ";
    const LEN: usize = 32;
    let mut out = String::with_capacity(LEN);
    while out.len() < LEN {
        for byte in uuid::Uuid::new_v4().as_bytes() {
            if out.len() == LEN {
                break;
            }
            out.push(ALPHABET[*byte as usize % ALPHABET.len()] as char);
        }
    }
    out
}

pub(super) fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// Minimal STORE-only (uncompressed) zip writer. Deliberately not a dependency:
/// the pack is ~9 KB of text, and storing it verbatim means the bytes the user
/// unpacks are exactly the bytes they deploy — nothing hidden in a compressor.
fn zip_store(files: &[(&str, &[u8])]) -> Vec<u8> {
    // Fixed timestamp (2025-01-01 00:00) keeps the pack byte-reproducible.
    const DOS_DATE: u16 = (45 << 9) | (1 << 5) | 1;
    const DOS_TIME: u16 = 0;

    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let size = data.len() as u32;
        let name_len = name.len() as u16;

        push_u32(&mut out, 0x0403_4b50);
        push_u16(&mut out, 20); // version needed
        push_u16(&mut out, 0); // flags
        push_u16(&mut out, 0); // method: store
        push_u16(&mut out, DOS_TIME);
        push_u16(&mut out, DOS_DATE);
        push_u32(&mut out, crc);
        push_u32(&mut out, size);
        push_u32(&mut out, size);
        push_u16(&mut out, name_len);
        push_u16(&mut out, 0); // extra field length
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);

        push_u32(&mut central, 0x0201_4b50);
        push_u16(&mut central, 20); // version made by
        push_u16(&mut central, 20); // version needed
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, DOS_TIME);
        push_u16(&mut central, DOS_DATE);
        push_u32(&mut central, crc);
        push_u32(&mut central, size);
        push_u32(&mut central, size);
        push_u16(&mut central, name_len);
        push_u16(&mut central, 0); // extra
        push_u16(&mut central, 0); // comment
        push_u16(&mut central, 0); // disk number
        push_u16(&mut central, 0); // internal attributes
        push_u32(&mut central, 0); // external attributes
        push_u32(&mut central, offset);
        central.extend_from_slice(name.as_bytes());
    }

    let central_offset = out.len() as u32;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);
    push_u32(&mut out, 0x0605_4b50);
    push_u16(&mut out, 0); // this disk
    push_u16(&mut out, 0); // disk with central directory
    push_u16(&mut out, files.len() as u16);
    push_u16(&mut out, files.len() as u16);
    push_u32(&mut out, central_size);
    push_u32(&mut out, central_offset);
    push_u16(&mut out, 0); // comment length
    out
}

/// The deploy pack: Worker source + the wrangler project it belongs to, wired
/// to `key`. The user can read every byte before deploying it.
pub(super) fn deploy_pack(key: &str) -> Vec<u8> {
    let wrangler = format!(
        r#"name = "ccgui-relay"
main = "src/index.js"
compatibility_date = "2025-01-01"

# Durable Object: one instance per relay key owns the desktop's socket.
[[durable_objects.bindings]]
name = "RELAY"
class_name = "Relay"

[[migrations]]
tag = "v1"
new_sqlite_classes = ["Relay"]

[vars]
# 与 CC GUI「中转密钥」保持一致 / must match the key field in CC GUI.
# 部署后也可在控制台 Variables 里修改，改完无需重新部署。
RELAY_KEY = "{key}"
"#
    );
    let readme = r#"CC GUI 外网穿透 · 中继部署包
CC GUI relay deploy pack

【部署步骤 / Steps】
1. 装 Node ≥ 16.17（只为拿 npx wrangler）。
   Install Node ≥ 16.17 (only to get npx wrangler).
2. npx wrangler login      # 浏览器授权一次 / authorize once in the browser
3. npx wrangler deploy     # 输出 https://ccgui-relay.<你的子域>.workers.dev
4. CC GUI → 设置 → 远程访问 → 外网访问：
   中转地址 = 上一步的 URL，中转密钥 = 本包 wrangler.toml 里的 RELAY_KEY。
   CC GUI → Settings → Remote access → Outbound: relay URL = the URL above,
   relay key = RELAY_KEY from this pack's wrangler.toml.
5. 点「连接中转」；手机打开该 URL → 授权页 → 输入 CC GUI 上的 8 位配对密钥。
   Click Connect relay; open that URL on the phone → authorization page →
   enter the 8-character pairing key shown in CC GUI.

【包里有什么 / What's inside】
- src/index.js    Worker 源码 / the Worker source
- wrangler.toml   部署配置：Durable Object 绑定与 RELAY_KEY
                  deploy config: the Durable Object binding and RELAY_KEY

【说明 / Notes】
- RELAY_KEY 是桌面端与 Worker 之间的共享密钥，请勿外传；它同时决定手机访问的
  路径分片，换 key 后手机需重新配对。
  RELAY_KEY is the shared secret between the desktop and the Worker — keep it
  private. It also namespaces the phone's path, so a new key needs re-pairing.
- 部分地区无法直连 *.workers.dev：给这个 Worker 绑定自定义域名
  （Settings → Domains & Routes → Add custom domain），再把该域名填进 CC GUI 的
  「中转地址」—— 地址栏始终可手改。
  If *.workers.dev is unreachable where you are, bind a custom domain to this
  Worker (Settings → Domains & Routes → Add custom domain) and use it as the
  relay URL in CC GUI; that field stays editable.
"#;
    zip_store(&[
        ("ccgui-relay/README.txt", readme.as_bytes()),
        ("ccgui-relay/wrangler.toml", wrangler.as_bytes()),
        ("ccgui-relay/src/index.js", WORKER_SOURCE.as_bytes()),
    ])
}
