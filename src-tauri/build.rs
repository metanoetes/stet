fn main() {
    #[cfg(feature = "desktop")]
    {
        tauri_build::try_build(
            tauri_build::Attributes::new().app_manifest(
                tauri_build::AppManifest::new().commands(&[
                    "vault_list",
                    "vault_create",
                    "vault_open",
                    "vault_lock",
                    "journal_append",
                    "journal_load",
                ]),
            ),
        )
        .expect("tauri-build failed");
    }
}
