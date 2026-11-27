//! 文件查看与编辑：文本与代码（带高亮）、Markdown（编辑与预览）、图片在工作区标签中打开；
//! 其他文件，或用户选择时，下载到本机临时目录交给本机应用，保存后自动传回远端。

mod external;
mod kind;
mod text;
mod view;

use gpui_kit::{App, SharedString, Window};
use scell_vfs::{Metadata, Vfs, VfsPath, WriteMode};

use crate::files::Fs;
pub(crate) use view::FileView;

pub(crate) fn init(cx: &mut App) {
    view::bind_keys(cx);
    external::init(cx);
}

/// 打开方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenWith {
    /// 内建查看器；打不开的类型交给本机默认应用。
    Viewer,
    /// 本机默认应用。
    System,
    /// 让用户选择本机应用。
    Choose,
}

/// 要打开的文件。
#[derive(Clone)]
pub(crate) struct FileRef {
    pub(crate) fs: Fs,
    pub(crate) path: VfsPath,
    /// 按文件系统的编码解码后的文件名。
    pub(crate) name: SharedString,
    pub(crate) size: Option<u64>,
}

impl FileRef {
    /// 同一台机器上的同一路径。
    pub(crate) fn same(&self, other: &Self) -> bool {
        self.fs.key == other.fs.key && self.path == other.path
    }
}

pub(crate) fn open(file: FileRef, with: OpenWith, window: &mut Window, cx: &mut App) {
    let viewable = kind::Kind::of(&file.name).is_some();
    match with {
        OpenWith::Viewer if viewable => {
            if let Some(ws) = crate::app::workspace_of(window, cx) {
                ws.update(cx, |ws, cx| ws.open_file(file, window, cx));
            }
        }
        OpenWith::Viewer | OpenWith::System => external::open(file, false, window, cx),
        OpenWith::Choose => external::open(file, true, window, cx),
    }
}

/// 本平台能弹出“选择应用”对话框。
pub(crate) fn can_choose_app() -> bool {
    cfg!(any(target_os = "linux", target_os = "windows"))
}

/// 远端文件的大小与修改时间，保存前与读入时比对，发现别处的修改。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    size: Option<u64>,
    modified: Option<u64>,
}

impl Stamp {
    fn of(metadata: &Metadata) -> Self {
        Self {
            size: metadata.size,
            modified: metadata.modified,
        }
    }
}

/// 读取整个文件；超过 `limit` 字节时为 `None`。
async fn read_all(vfs: &dyn Vfs, path: &VfsPath, limit: u64) -> scell_vfs::Result<Option<Vec<u8>>> {
    let mut reader = vfs.open_read(path, 0).await?;
    let mut bytes = Vec::new();
    while let Some(chunk) = reader.read().await? {
        if (bytes.len() + chunk.len()) as u64 > limit {
            return Ok(None);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Some(bytes))
}

/// 就地覆盖写入，保留文件原有的属主与权限。
async fn write_all(vfs: &dyn Vfs, path: &VfsPath, bytes: Vec<u8>) -> scell_vfs::Result<()> {
    let mut writer = vfs.open_write(path, WriteMode::Truncate).await?;
    writer.write(bytes.into()).await?;
    writer.finish().await
}

/// 在两个文件系统之间复制一个文件（就地覆盖目标）。
async fn copy(
    from: &dyn Vfs,
    from_path: &VfsPath,
    to: &dyn Vfs,
    to_path: &VfsPath,
) -> scell_vfs::Result<()> {
    let mut reader = from.open_read(from_path, 0).await?;
    let mut writer = to.open_write(to_path, WriteMode::Truncate).await?;
    while let Some(chunk) = reader.read().await? {
        writer.write(chunk).await?;
    }
    writer.finish().await
}
