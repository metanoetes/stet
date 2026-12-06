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
            ])),
        )
        .expect("tauri-build failed");
    }
}
