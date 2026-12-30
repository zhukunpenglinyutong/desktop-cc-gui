use super::*;
use crate::relay::pack::crc32;

/// The pack must be a zip any unzipper accepts: correct per-entry CRC and
/// sizes are exactly what a wrong hand-rolled header gets wrong, and the
/// key has to be baked in or the deployed Worker rejects every agent.
#[test]
fn deploy_pack_is_a_valid_store_zip() {
    let key = "TESTKEY23456789BCDFGHJKLMNPQRST";
    let pack = deploy_pack(key);
    assert_eq!(&pack[0..4], b"PK\x03\x04", "local file header");
    let eocd = pack.len() - 22;
    assert_eq!(
        &pack[eocd..eocd + 4],
        b"PK\x05\x06",
        "end of central directory"
    );
    assert_eq!(
        u16::from_le_bytes([pack[eocd + 10], pack[eocd + 11]]),
        3,
        "entry count"
    );

    let mut offset = 0usize;
    let mut names = Vec::new();
    for _ in 0..3 {
        let crc = u32::from_le_bytes(pack[offset + 14..offset + 18].try_into().unwrap());
        let size = u32::from_le_bytes(pack[offset + 18..offset + 22].try_into().unwrap()) as usize;
        assert_eq!(
            u16::from_le_bytes(pack[offset + 8..offset + 10].try_into().unwrap()),
            0,
            "method must be store"
        );
        let name_len =
            u16::from_le_bytes(pack[offset + 26..offset + 28].try_into().unwrap()) as usize;
        let data_start = offset + 30 + name_len;
        let name = String::from_utf8_lossy(&pack[offset + 30..data_start]).to_string();
        let data = &pack[data_start..data_start + size];
        assert_eq!(crc32(data), crc, "crc mismatch for {name}");
        names.push(name);
        offset = data_start + size;
    }
    assert_eq!(
        names,
        [
            "ccgui-relay/README.txt",
            "ccgui-relay/wrangler.toml",
            "ccgui-relay/src/index.js",
        ]
    );
    assert!(String::from_utf8_lossy(&pack).contains(key), "key baked in");
}

#[test]
fn relay_key_is_url_safe_and_long() {
    let key = new_relay_key();
    assert_eq!(key.len(), 32);
    assert!(key.chars().all(|c| c.is_ascii_alphanumeric()));
}
