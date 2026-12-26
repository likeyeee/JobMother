use std::path::PathBuf;
use tauri::AppHandle;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tokio::sync::oneshot;

async fn pick_file_dialog(
    app: &AppHandle,
    title: &str,
    filter_name: &str,
    extensions: &[&str],
) -> Option<PathBuf> {
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_title(title)
        .add_filter(filter_name, extensions)
        .pick_file(move |picked| {
            let _ = tx.send(picked.and_then(|fp| fp.into_path().ok()));
        });
    rx.await.ok().flatten()
}

/// Native file open dialog restricted to resume formats (`.pdf`, `.docx`, `.md`, `.txt`).
pub async fn pick_resume_file(app: &AppHandle) -> Option<PathBuf> {
    pick_file_dialog(app, "上传简历", "简历文件", &["pdf", "docx", "md", "txt"]).await
}

/// Native file open dialog for JSON configuration import.
pub async fn pick_config_json(app: &AppHandle) -> Option<PathBuf> {
    pick_file_dialog(app, "导入配置", "JSON 配置", &["json"]).await
}

/// Native file save dialog.
pub async fn save_file_dialog(
    app: &AppHandle,
    title: &str,
    default_name: &str,
    filter_name: &str,
    extensions: &[&str],
) -> Option<PathBuf> {
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_title(title)
        .set_file_name(default_name)
        .add_filter(filter_name, extensions)
        .save_file(move |picked| {
            let _ = tx.send(picked.and_then(|fp| fp.into_path().ok()));
        });
    rx.await.ok().flatten()
}

/// Native quit confirmation dialog when a task or schedule is active.
pub async fn confirm_quit(app: &AppHandle) -> bool {
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .message("退出会停止后续操作。未确认的发送记录会保留，防止重复发送。")
        .title("当前任务仍在运行")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "停止并退出".to_string(),
            "返回任务".to_string(),
        ))
        .show(move |confirmed| {
            let _ = tx.send(confirmed);
        });
    rx.await.unwrap_or(false)
}
