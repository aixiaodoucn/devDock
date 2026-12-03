use tauri::AppHandle;
use tauri_plugin_notification::NotificationExt;

/// 读取当前偏好；系统通知是尽力投递，不能改变构建或部署的执行结果。
pub(crate) fn send(app: &AppHandle, successful: bool, title: &str, body: &str) {
    let app = app.clone();
    let (title, body) = (title.to_owned(), body.to_owned());
    tauri::async_runtime::spawn_blocking(move || {
        let Ok(config) = crate::tasks::load(&app) else {
            return;
        };
        if config.settings.task_notifications.allows(successful) {
            let _ = app.notification().builder().title(title).body(body).show();
        }
    });
}
