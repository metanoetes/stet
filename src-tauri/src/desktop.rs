use crate::commands;

pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![commands::schema_version])
        .run(tauri::generate_context!())
        .expect("error while running stet");
}
