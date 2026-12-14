//! 窗口创建与 `WindowOps` 的桌面实现（D123）。
//!
//! 为什么这部分不在 `host-runtime` 里：建窗要 `tauri::WebviewWindowBuilder`，而运行时
//! 的职责是「纳管插件」——它不该知道窗口长什么样。运行时只产出 `PreparedWindow`
//! （label / title / init_script / plugin_id 这份纯数据），窗口由这里建。
//!
//! 这样 CLI 侧同一份 manager 也能跑：它注入 `NoWindows`，`is_running` 恒 false、
//! `close_windows` 是空操作，而安装/授权/加载/invoke/卸载的代码**一行都不用分叉**。

use host_runtime::manager::PreparedWindow;
use host_runtime::WindowOps;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

/// `WindowOps` 的 Tauri 实现：运行时问「窗口开着吗 / 关掉它」，由这里回答。
pub struct TauriWindows {
    app: AppHandle,
}

impl TauriWindows {
    pub fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

impl WindowOps for TauriWindows {
    fn close(&self, label: &str) {
        if let Some(win) = self.app.get_webview_window(label) {
            let _ = win.destroy();
        }
    }

    fn is_open(&self, label: &str) -> bool {
        self.app.get_webview_window(label).is_some()
    }
}

/// command 入口：async + run_on_main_thread + channel 同步等待结果
/// 同步 command 阻塞主线程事件循环导致 run_on_main_thread 闭包无法执行，
/// 故 async；channel 让前端拿到真实成败而非"已调度"。
pub async fn create_plugin_window(
    app: &AppHandle,
    prepared: &PreparedWindow,
) -> Result<(), String> {
    if let Some(existing) = app.get_webview_window(&prepared.label) {
        let _ = existing.show();
        let _ = existing.set_focus();
        eprintln!("[window] 复用已存在的窗口: {}", prepared.label);
        return Ok(());
    }

    let label = prepared.label.clone();
    let title = prepared.title.clone();
    let init_script = prepared.init_script.clone();
    let plugin_id = prepared.plugin_id.clone();
    // 尺寸由插件声明（D127）：抄进闭包，prepared 在闭包里活不了那么久
    let (win_w, win_h) = (prepared.width, prepared.height);
    let app_clone = app.clone();

    eprintln!("[window] 创建独立窗口 label={} plugin_id={} url=plugin://localhost/{}/", label, plugin_id, plugin_id);

    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let tx = std::sync::Mutex::new(Some(tx));

    let url_str = format!("plugin://localhost/{}/", plugin_id);
    app.run_on_main_thread(move || {
        let url = match tauri::Url::parse(&url_str) {
            Ok(u) => u,
            Err(e) => {
                eprintln!("[window] URL 解析失败: {e}");
                if let Ok(mut g) = tx.lock() { if let Some(s) = g.take() { let _ = s.send(Err(format!("URL parse: {e}"))); } }
                return;
            }
        };
        let result = WebviewWindowBuilder::new(&app_clone, &label, WebviewUrl::External(url))
            .title(&title)
            .inner_size(win_w, win_h)
            .decorations(true)
            .closable(true)
            .initialization_script(&init_script)
            .build()
            .map(|_| {
                eprintln!("[window] 窗口构建成功: {}", label);
            })
            .map_err(|e| {
                eprintln!("[window] 窗口构建失败: {e}");
                format!("build: {e}")
            });
        if let Ok(mut g) = tx.lock() { if let Some(s) = g.take() { let _ = s.send(result); } }
    })
    .map_err(|e| format!("run_on_main_thread 调度失败: {e}"))?;

    rx.recv_timeout(std::time::Duration::from_secs(10))
        .map_err(|_| "窗口创建超时".to_string())?
}
