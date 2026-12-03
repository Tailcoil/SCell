//! 文件浏览与传输界面。

mod browser;
mod panel;
mod sftp_tab;
mod transfers;

use std::sync::Arc;

use gpui_kit::{App, AppContext, Entity, EventEmitter, Global};
use scell_config::HostId;
use scell_session::{Encoding, SessionHandle};
use scell_vfs::{Vfs, VfsError, VfsPath};

pub(crate) use panel::{FilesPanel, FilesPanelEvent};
pub(crate) use sftp_tab::SftpView;
pub(crate) use transfers::{button as transfers_button, list as transfer_list};

/// 须在 [`crate::app::AppState`] 就绪后调用。
pub(crate) fn init(cx: &mut App) {
    let bus = cx.new(|_| FsBus);
    cx.set_global(GlobalFsBus(bus));
    browser::bind_keys(cx);
    transfers::init(cx);
}

/// 文件所在的机器。同一主机上的不同 SFTP 通道（侧面板、SFTP 标签）看到的是同一个文件系统。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum FsKey {
    Local,
    Host(HostId),
}

/// 一台机器的文件系统：VFS、文件名编码，以及 SFTP 通道断开后用来重新打开它的会话。
#[derive(Clone)]
pub(crate) struct Fs {
    pub(crate) vfs: Arc<dyn Vfs>,
    pub(crate) encoding: Encoding,
    pub(crate) key: FsKey,
    /// 本机为 `None`。
    pub(crate) session: Option<SessionHandle>,
}

impl Fs {
    pub(crate) fn local(cx: &App) -> Self {
        Self {
            vfs: cx.global::<crate::app::AppState>().sessions.local_vfs(),
            encoding: Encoding::UTF_8,
            key: FsKey::Local,
            session: None,
        }
    }

    pub(crate) fn display_path(&self, path: &VfsPath) -> String {
        self.encoding.decode(path.as_bytes()).into_owned()
    }

    /// 在 IO 运行时上执行 `op`；SFTP 通道已断开时经会话重新打开一次再试，并换用新的 VFS。
    /// 会话本身也断了（窗格已关闭、正在重连）时返回原来的错误。
    pub(crate) async fn run<T, F, Fut>(
        &mut self,
        sessions: &scell_session::SessionService,
        op: F,
    ) -> Result<T, String>
    where
        T: Send + 'static,
        F: Fn(Arc<dyn Vfs>) -> Fut,
        Fut: Future<Output = scell_vfs::Result<T>> + Send + 'static,
    {
        let closed = || rust_i18n::t!("files.closed").into_owned();
        match sessions.run(op(self.vfs.clone())).await {
            Some(Ok(value)) => return Ok(value),
            Some(Err(VfsError::ConnectionLost)) if self.session.is_some() => {}
            Some(Err(e)) => return Err(e.to_string()),
            None => return Err(closed()),
        }
        let session = self.session.as_ref().expect("已检查");
        self.vfs = session.open_vfs().await?;
        match sessions.run(op(self.vfs.clone())).await {
            Some(result) => result.map_err(|e| e.to_string()),
            None => Err(closed()),
        }
    }
}

/// 某台机器上 `dir` 的内容变了（传输完成、新建、重命名、删除、编辑器保存），正在显示它的浏览器据此刷新。
pub(crate) struct DirChanged {
    pub(crate) key: FsKey,
    pub(crate) dir: VfsPath,
}

pub(crate) struct FsBus;

impl EventEmitter<DirChanged> for FsBus {}

struct GlobalFsBus(Entity<FsBus>);

impl Global for GlobalFsBus {}

pub(crate) fn fs_bus(cx: &App) -> Entity<FsBus> {
    cx.global::<GlobalFsBus>().0.clone()
}

/// 广播目录变更。订阅者在当前更新结束后才收到，可以在任何实体的更新中调用。
pub(crate) fn dir_changed(key: FsKey, dir: VfsPath, cx: &mut App) {
    fs_bus(cx).update(cx, |_, cx| cx.emit(DirChanged { key, dir }));
}

/// 以 1024 为进制的大小，保留三位有效数字左右。
pub(crate) fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.;
    let mut unit = 0;
    while value >= 1024. && unit + 1 < UNITS.len() {
        value /= 1024.;
        unit += 1;
    }
    let digits = if value >= 100. {
        0
    } else if value >= 10. {
        1
    } else {
        2
    };
    format!("{value:.digits$} {}", UNITS[unit])
}

/// 修改时间（Unix 秒）：今年内省略年份。
pub(crate) fn format_time(secs: u64) -> String {
    let Some(time) = i64::try_from(secs)
        .ok()
        .and_then(|s| jiff::Timestamp::from_second(s).ok())
    else {
        return String::new();
    };
    let time = time.to_zoned_datetime(jiff::tz::TimeZone::system());
    let format = if time.year() == jiff::ZonedDateTime::now().year() {
        "%m-%d %H:%M"
    } else {
        "%Y-%m-%d"
    };
    time.strftime(format).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1536), "1.50 KB");
        assert_eq!(format_size(20 * 1024 * 1024), "20.0 MB");
        assert_eq!(format_size(300 * 1024 * 1024 * 1024), "300 GB");
    }

    #[test]
    fn times() {
        // 1971 年年中，任何时区下都不跨年
        assert!(format_time(86_400 * 545).starts_with("1971-"));
        assert_eq!(format_time(u64::MAX), "");
    }
}
