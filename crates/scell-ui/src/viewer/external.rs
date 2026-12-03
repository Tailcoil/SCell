//! 用本机应用打开远程文件：下载到临时目录交给系统，监视这个文件，保存后自动传回远端。
//! 传回前比对远端的大小与修改时间，别处改过时先询问。临时目录在退出时删除。
//!
//! 本机文件直接交给系统，不复制。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, AsyncApp, Global, Styled as _, Window};
use notify::Watcher as _;
use rust_i18n::t;
use scell_vfs::LocalFs;

use super::{FileRef, Stamp, copy};
use crate::app::AppState;
use crate::files::FsKey;
use crate::overlays::show_notification;

/// 编辑器保存时常连发多个事件（写临时文件、改名、改属性），合并后只传一次。
const SETTLE: Duration = Duration::from_millis(400);
/// 下载超过这个大小时先提示正在下载。
const ANNOUNCE_DOWNLOAD: u64 = 4 * 1024 * 1024;

#[derive(Default)]
struct Externals {
    /// 首次使用时创建，退出时随之删除。
    root: Option<tempfile::TempDir>,
    edits: HashMap<u64, Edit>,
    next: u64,
}

impl Global for Externals {}

/// 一个交给本机应用的远程文件。
struct Edit {
    file: FileRef,
    local: PathBuf,
    /// 下载或上次传回后远端的状态。
    remote: Option<Stamp>,
    /// 下载或上次传回时本机副本的大小与修改时间，未变化的事件（只读访问、自己的写入）忽略。
    synced: Option<(u64, SystemTime)>,
    uploading: bool,
    /// 传回期间又保存过，传完再传一次。
    again: bool,
    _watcher: notify::RecommendedWatcher,
}

pub(super) fn init(cx: &mut App) {
    cx.set_global(Externals::default());
    cx.on_app_quit(|cx| {
        // 删除临时目录；还在本机应用里打开的副本随之消失，远端已是最近一次传回的内容
        cx.remove_global::<Externals>();
        async {}
    })
    .detach();
}

pub(super) fn open(file: FileRef, choose: bool, _window: &mut Window, cx: &mut App) {
    if file.fs.key == FsKey::Local {
        launch(LocalFs::to_path(&file.path), choose, cx);
        return;
    }
    let existing = cx
        .global::<Externals>()
        .edits
        .values()
        .find(|e| e.file.same(&file))
        .map(|e| e.local.clone());
    if let Some(local) = existing {
        launch(local, choose, cx);
        return;
    }
    let local = match local_copy_path(&file.name, cx) {
        Ok(path) => path,
        Err(e) => {
            show_notification(Notification::error(e.to_string()), cx);
            return;
        }
    };
    if file.size.is_some_and(|s| s > ANNOUNCE_DOWNLOAD) {
        let text = t!("viewer.downloading", name = file.name);
        show_notification(Notification::info(text.into_owned()), cx);
    }
    cx.spawn(async move |cx| {
        let result = download(&file, &local, cx).await;
        cx.update(|cx| match result {
            Ok((file, remote)) => {
                if let Err(e) = watch(file, local.clone(), remote, cx) {
                    tracing::warn!(%e, "无法监视本机副本，保存后不会自动传回");
                }
                launch(local, choose, cx);
            }
            Err(e) => {
                let text = t!("viewer.download_failed", name = file.name, err = e);
                show_notification(Notification::error(text.into_owned()), cx);
            }
        });
    })
    .detach();
}

/// 临时目录下为这个文件新建一个子目录，保留原文件名，本机应用的标题栏里看得出是哪个文件。
fn local_copy_path(name: &str, cx: &mut App) -> std::io::Result<PathBuf> {
    let state = cx.global_mut::<Externals>();
    if state.root.is_none() {
        state.root = Some(tempfile::Builder::new().prefix("scell-edit-").tempdir()?);
    }
    state.next += 1;
    let dir = state
        .root
        .as_ref()
        .expect("刚创建")
        .path()
        .join(state.next.to_string());
    std::fs::create_dir(&dir)?;
    Ok(dir.join(local_name(name)))
}

/// 本机文件系统不接受的字符换成 `_`。
fn local_name(name: &str) -> String {
    let invalid: &[char] = if cfg!(windows) {
        &['/', '\\', ':', '*', '?', '"', '<', '>', '|', '\0']
    } else {
        &['/', '\0']
    };
    let name: String = name
        .chars()
        .map(|c| if invalid.contains(&c) { '_' } else { c })
        .collect();
    match name.trim() {
        "" | "." | ".." => "file".to_owned(),
        _ => name,
    }
}

/// 下载到 `local`，返回（可能换了 SFTP 通道的）文件与远端状态。
async fn download(
    file: &FileRef,
    local: &Path,
    cx: &mut AsyncApp,
) -> Result<(FileRef, Stamp), String> {
    let (sessions, local_vfs) = cx.update(|cx| {
        let sessions = cx.global::<AppState>().sessions.clone();
        let local_vfs = sessions.local_vfs();
        (sessions, local_vfs)
    });
    let mut file = file.clone();
    let path = file.path.clone();
    let to = LocalFs::from_path(local);
    let stamp = file
        .fs
        .run(&sessions, move |vfs| {
            let (path, to, local_vfs) = (path.clone(), to.clone(), local_vfs.clone());
            async move {
                let metadata = vfs.stat(&path).await?;
                copy(vfs.as_ref(), &path, local_vfs.as_ref(), &to).await?;
                Ok(Stamp::of(&metadata))
            }
        })
        .await?;
    Ok((file, stamp))
}

fn local_state(path: &Path) -> Option<(u64, SystemTime)> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

/// 监视副本所在的目录而不是文件本身：不少编辑器保存时写新文件再改名替换，文件监视会跟丢。
fn watch(file: FileRef, local: PathBuf, remote: Stamp, cx: &mut App) -> notify::Result<()> {
    let (tx, rx) = flume::unbounded();
    let name = local.file_name().map(ToOwned::to_owned);
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(event) = event
            && !event.kind.is_access()
            && event.paths.iter().any(|p| p.file_name() == name.as_deref())
        {
            let _ = tx.send(());
        }
    })?;
    let dir = local.parent().unwrap_or(&local);
    watcher.watch(dir, notify::RecursiveMode::NonRecursive)?;
    let state = cx.global_mut::<Externals>();
    let id = state.next;
    state.edits.insert(
        id,
        Edit {
            file,
            synced: local_state(&local),
            local,
            remote: Some(remote),
            uploading: false,
            again: false,
            _watcher: watcher,
        },
    );
    cx.spawn(async move |cx| {
        while rx.recv_async().await.is_ok() {
            cx.background_executor().timer(SETTLE).await;
            while rx.try_recv().is_ok() {}
            let alive = cx.update(|cx| {
                let alive = cx.global::<Externals>().edits.contains_key(&id);
                if alive {
                    sync(id, false, cx);
                }
                alive
            });
            if !alive {
                break;
            }
        }
    })
    .detach();
    Ok(())
}

/// 本机副本变了就传回；`force` 时不检查远端是否在别处被改过。
fn sync(id: u64, force: bool, cx: &mut App) {
    let Some(edit) = cx.global_mut::<Externals>().edits.get_mut(&id) else {
        return;
    };
    let now = local_state(&edit.local);
    if !force && (now.is_none() || now == edit.synced) {
        return;
    }
    if edit.uploading {
        edit.again = true;
        return;
    }
    edit.uploading = true;
    let (mut file, local, expected) = (edit.file.clone(), edit.local.clone(), edit.remote);
    cx.spawn(async move |cx| {
        let (sessions, local_vfs) = cx.update(|cx| {
            let sessions = cx.global::<AppState>().sessions.clone();
            let local_vfs = sessions.local_vfs();
            (sessions, local_vfs)
        });
        let path = file.path.clone();
        let from = LocalFs::from_path(&local);
        let result = file
            .fs
            .run(&sessions, move |vfs| {
                let (path, from, local_vfs) = (path.clone(), from.clone(), local_vfs.clone());
                async move {
                    if !force && Some(Stamp::of(&vfs.stat(&path).await?)) != expected {
                        return Ok(None);
                    }
                    copy(local_vfs.as_ref(), &from, vfs.as_ref(), &path).await?;
                    Ok(Some(Stamp::of(&vfs.stat(&path).await?)))
                }
            })
            .await;
        cx.update(|cx| synced(id, file, now, result, cx));
    })
    .detach();
}

fn synced(
    id: u64,
    file: FileRef,
    local: Option<(u64, SystemTime)>,
    result: Result<Option<Stamp>, String>,
    cx: &mut App,
) {
    let Some(edit) = cx.global_mut::<Externals>().edits.get_mut(&id) else {
        return;
    };
    edit.uploading = false;
    edit.file.fs = file.fs;
    let again = std::mem::take(&mut edit.again);
    let name = edit.file.name.clone();
    match result {
        Ok(Some(stamp)) => {
            edit.remote = Some(stamp);
            edit.synced = local;
            let key = edit.file.fs.key.clone();
            if let Some(dir) = edit.file.path.parent() {
                crate::files::dir_changed(key, dir, cx);
            }
            let text = t!("viewer.uploaded", name = name);
            show_notification(Notification::success(text.into_owned()), cx);
            if again {
                sync(id, false, cx);
            }
        }
        Ok(None) => confirm_overwrite(id, name, cx),
        Err(e) => {
            let text = t!("viewer.upload_failed", name = name, err = e);
            show_notification(Notification::error(text.into_owned()), cx);
        }
    }
}

fn confirm_overwrite(id: u64, name: gpui_kit::SharedString, cx: &mut App) {
    let Some(window) = cx
        .active_window()
        .or_else(|| cx.windows().into_iter().next())
    else {
        return;
    };
    let _ = window.update(cx, |_, window, cx| {
        window.open_alert_dialog(cx, move |alert, _, cx| {
            alert
                .bg(crate::appearance::Appearance::surface(cx))
                .title(t!("viewer.changed_remotely").to_string())
                .description(t!("viewer.external_conflict", name = name).to_string())
                .show_cancel(true)
                .ok_text(t!("viewer.overwrite").to_string())
                .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    sync(id, true, cx);
                    true
                })
        });
    });
}

/// 交给系统：默认应用，或让用户选择应用（不支持选择的平台用默认应用）。
fn launch(path: PathBuf, choose: bool, cx: &mut App) {
    if !choose || !super::can_choose_app() {
        cx.open_with_system(&path);
        return;
    }
    cx.spawn(async move |cx| {
        let chooser = path.clone();
        let result = cx
            .background_executor()
            .spawn(async move { choose_app(&chooser).await })
            .await;
        if let Err(e) = result {
            tracing::warn!(%e, "无法弹出选择应用的对话框，改用默认应用");
            cx.update(|cx| cx.open_with_system(&path));
        }
    })
    .detach();
}

/// xdg 门户的“打开方式”对话框。
#[cfg(target_os = "linux")]
async fn choose_app(path: &Path) -> Result<(), String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    ashpd::desktop::open_uri::OpenFileRequest::default()
        .ask(true)
        .send_file(&file)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 资源管理器的“打开方式”对话框。
#[cfg(windows)]
async fn choose_app(path: &Path) -> Result<(), String> {
    std::process::Command::new("rundll32.exe")
        .arg("shell32.dll,OpenAs_RunDLL")
        .arg(path)
        .spawn()
        .map(drop)
        .map_err(|e| e.to_string())
}

#[cfg(not(any(target_os = "linux", windows)))]
async fn choose_app(_: &Path) -> Result<(), String> {
    Err("unsupported".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_names() {
        assert_eq!(local_name("a/b"), "a_b");
        assert_eq!(local_name(".."), "file");
        assert_eq!(local_name("报告.txt"), "报告.txt");
    }
}
