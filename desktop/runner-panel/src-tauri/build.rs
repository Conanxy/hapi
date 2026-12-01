fn main() {
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "runner_snapshot",
            "runner_stop_session",
            "runner_service",
            "runner_log",
            "hub_sessions",
            "hub_messages",
            "open_hub_session",
            "watch_hub",
            "unwatch_hub",
        ]),
    ))
    .expect("could not build HAPI Runner Panel manifest");
}
