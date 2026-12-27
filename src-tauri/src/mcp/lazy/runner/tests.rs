use super::super::Cache;
use super::*;

struct ColdCache;
impl CacheStore for ColdCache {
    fn load(&self, _: &str) -> Option<Cache> {
        None
    }
    fn save(&self, _: &str, _: &Cache) {
        panic!("an unfinished handshake cannot populate the cache")
    }
}

#[test]
fn timeout_only_fails_the_current_generation_and_respects_the_shutdown_deadline() {
    let mut proxy = Proxy::new(ColdCache);
    let init = r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#;
    assert_eq!(proxy.on_client(init)[0], Action::Spawn(1));
    let now = Instant::now();
    let mut deadlines = Deadlines {
        start: Some((1, now + START_TIMEOUT)),
        shutdown: None,
    };
    assert_eq!(deadlines.timeout(now, &mut proxy), Some(vec![]));
    assert_eq!(deadlines.next(), Some(now + START_TIMEOUT));
    let actions = deadlines.timeout(now + START_TIMEOUT, &mut proxy).unwrap();
    assert!(actions.contains(&Action::Kill));
    assert!(!proxy.has_pending());
    assert_eq!(deadlines.next(), None);
    assert_eq!(proxy.on_client(init)[0], Action::Spawn(2));
    assert!(proxy.on_child_exit(1).is_empty());
    assert!(proxy.is_starting(2));
    deadlines.start = Some((2, now + START_TIMEOUT));
    deadlines.shutdown = Some(now + EOF_GRACE);
    assert_eq!(deadlines.next(), Some(now + EOF_GRACE));
    assert_eq!(deadlines.timeout(now + EOF_GRACE, &mut proxy), None);
}
