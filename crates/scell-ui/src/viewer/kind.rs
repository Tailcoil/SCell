//! 按文件名判断用哪种方式打开，以及代码高亮用的语言。

use gpui_kit::ImageFormat;

/// 内建查看器能打开的类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// 文本与代码，内容是否真是文本要读到之后才知道。
    Text,
    Markdown,
    Image(ImageFormat),
}

/// 交给本机应用、不尝试按文本打开的扩展名：压缩包、文档、可执行文件、音视频、字体、数据库。
const BINARY: &[&str] = &[
    "7z", "a", "apk", "avi", "bin", "bz2", "class", "db", "deb", "dll", "dmg", "doc", "docx",
    "exe", "flac", "gz", "img", "iso", "jar", "m4a", "mkv", "mov", "mp3", "mp4", "msi", "o", "odp",
    "ods", "odt", "ogg", "otf", "pdf", "ppt", "pptx", "psd", "pyc", "rar", "rpm", "so", "sqlite",
    "tar", "tgz", "ttf", "war", "wav", "webm", "woff", "woff2", "xls", "xlsx", "xz", "zip", "zst",
];

impl Kind {
    /// `None` 表示交给本机应用打开。
    pub(crate) fn of(name: &str) -> Option<Self> {
        let ext = extension(name).map(str::to_ascii_lowercase);
        let ext = ext.as_deref().unwrap_or_default();
        let image = match ext {
            "png" => Some(ImageFormat::Png),
            "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
            "gif" => Some(ImageFormat::Gif),
            "webp" => Some(ImageFormat::Webp),
            "svg" => Some(ImageFormat::Svg),
            "bmp" => Some(ImageFormat::Bmp),
            "tif" | "tiff" => Some(ImageFormat::Tiff),
            "ico" => Some(ImageFormat::Ico),
            _ => None,
        };
        if let Some(format) = image {
            return Some(Self::Image(format));
        }
        if BINARY.contains(&ext) {
            return None;
        }
        Some(match ext {
            "md" | "markdown" | "mdx" => Self::Markdown,
            _ => Self::Text,
        })
    }
}

/// 名称中最后一个 `.` 之后的部分；以 `.` 开头的隐藏文件（`.bashrc`）没有扩展名。
fn extension(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then_some(ext)
}

/// 交给高亮器的语言名。高亮器按扩展名与语法名匹配，认不出的就不高亮。
///
/// 没有扩展名的文件先看文件名（`Dockerfile`、`.bashrc`），再看首行的 shebang。
pub(crate) fn language(name: &str, first_line: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let by_name = match lower.as_str() {
        "dockerfile" | "containerfile" => Some("dockerfile"),
        "makefile" | "gnumakefile" => Some("makefile"),
        "cmakelists.txt" => Some("cmake"),
        "nginx.conf" => Some("nginx"),
        ".bashrc" | ".bash_profile" | ".bash_logout" | ".profile" | ".zshrc" | ".zprofile"
        | ".zshenv" | "pkgbuild" | ".env" => Some("bash"),
        ".vimrc" => Some("vim"),
        ".gitconfig" | ".editorconfig" => Some("ini"),
        "sshd_config" | "ssh_config" => Some("ssh_config"),
        _ => None,
    };
    if let Some(language) = by_name {
        return language.to_owned();
    }
    if lower.starts_with("dockerfile.") || lower.ends_with(".dockerfile") {
        return "dockerfile".to_owned();
    }
    if let Some(ext) = extension(&lower) {
        return ext.to_owned();
    }
    shebang(first_line).unwrap_or_default().to_owned()
}

/// `#!/usr/bin/env python3` 这类首行给出的解释器。
fn shebang(line: &str) -> Option<&'static str> {
    let rest = line.strip_prefix("#!")?;
    let mut words = rest.split_whitespace();
    let mut program = words.next()?.rsplit('/').next()?;
    if program == "env" {
        program = words.find(|w| !w.starts_with('-'))?;
    }
    let program = program.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    Some(match program {
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "ash" => "bash",
        "python" => "python",
        "node" | "nodejs" | "deno" | "bun" => "javascript",
        "perl" => "perl",
        "ruby" => "ruby",
        "php" => "php",
        "lua" | "luajit" => "lua",
        "fish" => "fish",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(Kind::of("a.PNG"), Some(Kind::Image(ImageFormat::Png)));
        assert_eq!(Kind::of("README.md"), Some(Kind::Markdown));
        assert_eq!(Kind::of("backup.tar.gz"), None);
        assert_eq!(Kind::of("nginx.conf"), Some(Kind::Text));
        assert_eq!(Kind::of(".bashrc"), Some(Kind::Text));
        assert_eq!(Kind::of("Makefile"), Some(Kind::Text));
    }

    #[test]
    fn languages() {
        assert_eq!(language("main.rs", ""), "rs");
        assert_eq!(language("Dockerfile", ""), "dockerfile");
        assert_eq!(language("Dockerfile.prod", ""), "dockerfile");
        assert_eq!(language(".bashrc", ""), "bash");
        assert_eq!(language("nginx.conf", ""), "nginx");
        assert_eq!(language("deploy", "#!/usr/bin/env python3 -u"), "python");
        assert_eq!(language("run", "#!/bin/sh"), "bash");
        assert_eq!(language("notes", "hello"), "");
    }
}
