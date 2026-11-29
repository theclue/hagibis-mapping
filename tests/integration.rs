//! End-to-end config lifecycle: load defaults → modify → save → reload →
//! resolve, exercising only the public API (which accepts explicit paths, so
//! no production code changes were needed).

use hagibis_hub_mapper::config::TargetEvent;
use hagibis_hub_mapper::config::manager;
use hagibis_hub_mapper::engine::key_mapper::ConfigKeyMapper;

/// Unique temp dir per test run: process id + nanosecond timestamp, so
/// parallel test processes never collide on a fixed directory name.
fn unique_temp_dir() -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "override-hub-integration-{}-{}",
        std::process::id(),
        nanos
    ))
}

#[test]
fn end_to_end_config_roundtrip_and_resolve() {
    let dir = unique_temp_dir();
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");

    // 1. Default: created on first load, with documented defaults.
    let mut config = manager::load_or_default(&path);
    assert_eq!(config.logging.loglevel, "debug");
    assert!(config.default.button_top_left.is_some());

    // 2. Modify.
    config.logging.loglevel = "warn".into();
    config.default.button_top_left = Some(TargetEvent::Keyboard {
        binding: "Cmd+N".into(),
        label: "New".into(),
    });

    // 3. Save.
    manager::save(&config, &path).expect("save should succeed");

    // 4. Load: the modification must round-trip.
    let loaded = manager::load_or_default(&path);
    assert_eq!(loaded.logging.loglevel, "warn");

    // 5. Resolve: the effective mapping must reflect the modified binding.
    let mapping = ConfigKeyMapper::resolve(&loaded, None);
    match mapping
        .button_top_left
        .as_ref()
        .expect("button_top_left should be set")
    {
        TargetEvent::Keyboard { binding, .. } => assert_eq!(binding, "Cmd+N"),
        other => panic!("expected Keyboard binding, got {:?}", other),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
