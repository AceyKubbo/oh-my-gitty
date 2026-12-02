use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, State};

#[derive(Default, Clone)]
pub struct RepoWatcherState {
    watcher: Arc<Mutex<Option<RecommendedWatcher>>>,
    generation: Arc<AtomicU64>,
}

#[derive(serde::Serialize, Clone)]
struct RepoChanged {
    repo: String,
}

/// 开始监听当前项目目录。重复调用会先停止旧项目的监听，避免切换项目后仍收到旧事件。
/// 递归注册监听可能耗时较长，放到阻塞线程池执行，避免卡住 Tauri 主线程。
#[tauri::command]
pub async fn repo_watch_start(
    app: AppHandle,
    state: State<'_, RepoWatcherState>,
    repo: Option<String>,
) -> Result<(), String> {
    let watchers = state.watcher.clone();
    let generation = state.generation.clone();
    let gen = generation.fetch_add(1, Ordering::SeqCst) + 1;

    tauri::async_runtime::spawn_blocking(move || {
        // 期间又发起了新的切库:本次旧任务直接放弃,不再碰当前监听器。
        if generation.load(Ordering::SeqCst) != gen {
            return Ok(());
        }

        // 先取出并释放旧监听器的锁,丢弃 watcher(可能等待其内部线程)不占锁。
        let previous = watchers
            .lock()
            .map_err(|_| "项目文件监听器状态不可用".to_string())?
            .take();
        drop(previous);

        let Some(repo) = repo.filter(|path| !path.trim().is_empty()) else {
            return Ok(());
        };
        let repo_for_event = repo.clone();
        let app_for_event = app.clone();
        let mut watcher = RecommendedWatcher::new(
            move |result: notify::Result<Event>| {
                let Ok(event) = result else { return };
                if !is_relevant_event(&event)
                    || event.paths.iter().all(|path| is_inside_git_dir(path))
                {
                    return;
                }
                let _ = app_for_event.emit(
                    "repo-files-changed",
                    RepoChanged {
                        repo: repo_for_event.clone(),
                    },
                );
            },
            Config::default(),
        )
        .map_err(|e| format!("无法监听项目目录：{e}"))?;
        watcher
            .watch(Path::new(&repo), RecursiveMode::Recursive)
            .map_err(|e| format!("无法监听项目目录：{e}"))?;

        let mut active = watchers
            .lock()
            .map_err(|_| "项目文件监听器状态不可用".to_string())?;
        if generation.load(Ordering::SeqCst) == gen {
            *active = Some(watcher);
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn is_relevant_event(event: &Event) -> bool {
    matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    )
}

fn is_inside_git_dir(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str() == ".git")
}
