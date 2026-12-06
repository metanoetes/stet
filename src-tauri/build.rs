fn main() {
    #[cfg(feature = "desktop")]
    {
        tauri_build::try_build(
            tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(&[
                "append_change",
                "append_events",
                "load_doc",
                "identity_status",
                "l2_bursts",
                "model_configs",
                "model_set_config",
                "model_set_key",
                "model_key_status",
                "model_clear_key",
                "model_catalog",
                "model_test_connection",
                "export_recovery_phrase",
            ])),
        )
        .expect("tauri-build failed");
    }
}
