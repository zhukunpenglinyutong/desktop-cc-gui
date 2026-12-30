use super::*;

/// A timed-out probe with no earlier success returns only the models.yml /
/// models.json entries: that list is not everything the CLI can run, so it
/// must not let the frontend reset (and persist over) the user's pick.
#[tokio::test]
async fn pi_family_timeout_fallback_is_not_authoritative() {
    let configured = vec![EngineModel {
        id: "custom/m".to_string(),
        name: None,
        description: None,
        provider: "custom".to_string(),
        context_window: None,
    }];
    let (catalog, probed) = pi_family_catalog_with(configured, None, |_| async {
        Err(ProbeError::Timeout("omp models --json timed out".into()))
    })
    .await;
    assert!(!probed);
    assert_eq!(catalog.models.len(), 1);
    assert!(!catalog.authoritative);
}

#[tokio::test]
async fn pi_family_catalog_stops_immediately_on_timeout_and_preserves_last_good() {
    let mut stages_called = Vec::new();
    let last_good = EngineCatalog::authoritative(vec![EngineModel {
        id: "cached/model".to_string(),
        name: None,
        description: None,
        provider: "cached".to_string(),
        context_window: None,
    }]);
    let (catalog, probed) = pi_family_catalog_with(Vec::new(), Some(last_good), |stage| {
        let name = match stage {
            PiCatalogStage::ModelsJson => "models-json",
            PiCatalogStage::ListModelsNoExtensions => "list-no-ext",
            PiCatalogStage::ListModelsBare => "list-bare",
        };
        stages_called.push(name);
        async move { Err(ProbeError::Timeout("omp models --json timed out".into())) }
    })
    .await;
    assert!(!probed);
    assert_eq!(
        stages_called,
        vec!["models-json"],
        "a timeout must not chain fallback --list-models spawns"
    );
    assert_eq!(catalog.models.len(), 1);
    assert_eq!(catalog.models[0].id, "cached/model");
}

#[tokio::test]
async fn pi_family_catalog_falls_back_on_non_timeout_failure() {
    let mut stages_called = Vec::new();
    let (catalog, probed) = pi_family_catalog_with(Vec::new(), None, |stage| {
        let name = match stage {
            PiCatalogStage::ModelsJson => "models-json",
            PiCatalogStage::ListModelsNoExtensions => "list-no-ext",
            PiCatalogStage::ListModelsBare => "list-bare",
        };
        stages_called.push(name);
        async move {
            match stage {
                PiCatalogStage::ModelsJson => {
                    Err(ProbeError::Failed("unknown subcommand models".into()))
                }
                PiCatalogStage::ListModelsNoExtensions => Ok(vec![EngineModel {
                    id: "legacy/m1".to_string(),
                    name: None,
                    description: None,
                    provider: "legacy".to_string(),
                    context_window: None,
                }]),
                PiCatalogStage::ListModelsBare => unreachable!("should have succeeded already"),
            }
        }
    })
    .await;
    assert!(probed);
    assert_eq!(stages_called, vec!["models-json", "list-no-ext"]);
    assert_eq!(catalog.models.len(), 1);
    assert_eq!(catalog.models[0].id, "legacy/m1");
}

#[test]
fn pi_family_local_catalog_ttl_is_longer_than_unfingerprinted_engines() {
    assert_eq!(LOCAL_CATALOG_TTL, std::time::Duration::from_secs(120));
    assert_eq!(
        PI_FAMILY_LOCAL_CATALOG_TTL,
        std::time::Duration::from_secs(600)
    );
}
