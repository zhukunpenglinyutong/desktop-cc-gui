use super::*;

use crate::engine::{ChildEntry, ProcessRegistry};
use crate::event_sink::{Emit, EventSink};

#[derive(Default)]
struct Observer(Mutex<Vec<Value>>);

impl Emit for Observer {
    fn emit_json(&self, _: &str, raw: &str) {
        self.0
            .lock()
            .unwrap()
            .extend(serde_json::from_str::<Vec<Value>>(raw).unwrap());
    }
}

fn parked(run: &str, pid: u32, request: &str) -> ChildEntry {
    let entry = ChildEntry {
        child: None,
        pid,
        run_id: run.into(),
        killed: Arc::new(AtomicBool::new(true)),
        reader_abort: Default::default(),
        stdin: None,
        questions: Default::default(),
        plans: Default::default(),
    };
    entry
        .questions
        .lock()
        .unwrap()
        .insert(request.into(), json!({}));
    entry
}

async fn cancel_before_startup(registry: Arc<ProcessRegistry>) -> Vec<Value> {
    let observer = Arc::new(Observer::default());
    let core = TurnCore {
        prompt_suggestions: false,
        sink: EventSink::new(observer.clone()),
        registry,
        engine_id: "omp".into(),
        run_id: "new".into(),
        db: None,
        followup: None,
    };
    let mut req = super::tests::sample_req();
    req.session_id = Some("shared".into());
    let spec = OmpDaemonSpec {
        bin: "unused".into(),
        auto_approve: false,
        service_tier: None,
        extra_env: BTreeMap::new(),
        search_path: None,
        proxy_env: BTreeMap::new(),
        config_stamps: Vec::new(),
        omp_on_demand_servers: Vec::new(),
    };
    run_daemon_turn(
        core,
        req,
        spec,
        Arc::new(OmpDaemonState::default()),
        Arc::new(AtomicBool::new(true)),
        2,
    )
    .await;
    let events = observer.0.lock().unwrap().clone();
    events
}

#[tokio::test]
async fn stopping_before_attach_spares_another_runs_native_session_cards() {
    let registry = Arc::new(ProcessRegistry::default());
    registry.insert("shared".into(), parked("old", 1, "their-question"));
    registry.insert("new".into(), parked("new", 2, "our-question"));
    let events = cancel_before_startup(registry.clone()).await;
    assert_eq!(registry.take_questions("shared"), vec!["their-question"]);
    assert!(registry.get("new").is_none());
    let json = json!(events).to_string();
    assert!(!json.contains("their-question"), "{json}");
    assert_eq!(json.matches("our-question").count(), 1, "{json}");
}

#[tokio::test]
async fn stopping_settles_a_legacy_native_key_owned_by_the_same_run() {
    let registry = Arc::new(ProcessRegistry::default());
    registry.insert("shared".into(), parked("new", 2, "our-question"));
    let events = cancel_before_startup(registry.clone()).await;
    assert!(registry.get("shared").is_none());
    let json = json!(events).to_string();
    assert_eq!(json.matches("our-question").count(), 1, "{json}");
}
