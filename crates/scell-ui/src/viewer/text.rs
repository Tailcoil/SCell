//! 文本文件的解码与还原：编码、BOM 与换行符在保存时保持原样。

use scell_session::Encoding;

const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";
/// 在开头这么多字节里出现 NUL 即视为二进制文件。
const SNIFF: usize = 8 * 1024;

/// 读入时识别出的格式，保存时按它写回。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextFormat {
    pub(crate) encoding: Encoding,
    pub(crate) bom: bool,
    /// 全部换行都是 CRLF：编辑时换成 LF，保存时换回。混用两种换行的文件原样编辑。
    pub(crate) crlf: bool,
}

/// 按 UTF-8 解码，不是 UTF-8 时再试 `fallback`（主机配置的编码）。二进制或两者都解不了时为 `None`。
pub(crate) fn decode(bytes: &[u8], fallback: Encoding) -> Option<(String, TextFormat)> {
    let (bom, body) = match bytes.strip_prefix(UTF8_BOM) {
        Some(body) => (true, body),
        None => (false, bytes),
    };
    if body[..body.len().min(SNIFF)].contains(&0) {
        return None;
    }
    let (text, encoding) = match std::str::from_utf8(body) {
        Ok(text) => (text.to_owned(), Encoding::UTF_8),
        Err(_) if !bom && fallback != Encoding::UTF_8 => {
            (fallback.decode_strict(body)?.into_owned(), fallback)
        }
        Err(_) => return None,
    };
    let crlf = text.contains("\r\n") && text.matches('\n').count() == text.matches("\r\n").count();
    let text = if crlf {
        text.replace("\r\n", "\n")
    } else {
        text
    };
    Some((
        text,
        TextFormat {
            encoding,
            bom,
            crlf,
        },
    ))
}

/// 按读入时的格式还原。含该编码表示不了的字符时为 `None`。
pub(crate) fn encode(text: &str, format: TextFormat) -> Option<Vec<u8>> {
    let text = if format.crlf {
        std::borrow::Cow::Owned(text.replace('\n', "\r\n"))
    } else {
        std::borrow::Cow::Borrowed(text)
    };
    let body = format.encoding.encode(&text)?;
    let mut bytes = Vec::with_capacity(body.len() + UTF8_BOM.len());
    if format.bom {
        bytes.extend_from_slice(UTF8_BOM);
    }
    bytes.extend_from_slice(&body);
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(bytes: &[u8], fallback: Encoding) -> TextFormat {
        let (text, format) = decode(bytes, fallback).expect("是文本");
        assert_eq!(encode(&text, format).as_deref(), Some(bytes));
        format
    }

    #[test]
    fn utf8() {
        let f = round_trip("a\nb 中文\n".as_bytes(), Encoding::UTF_8);
        assert_eq!((f.encoding, f.bom, f.crlf), (Encoding::UTF_8, false, false));
    }

    #[test]
    fn bom_and_crlf() {
        let bytes = b"\xEF\xBB\xBFa\r\nb\r\n";
        let (text, _) = decode(bytes, Encoding::UTF_8).expect("是文本");
        assert_eq!(text, "a\nb\n");
        let f = round_trip(bytes, Encoding::UTF_8);
        assert!(f.bom && f.crlf);
    }

    #[test]
    fn mixed_line_endings_are_kept() {
        let f = round_trip(b"a\r\nb\nc", Encoding::UTF_8);
        assert!(!f.crlf);
    }

    #[test]
    fn host_encoding() {
        let gbk = Encoding::for_label("gbk").expect("gbk");
        let bytes = gbk.encode("中文").expect("可编码").into_owned();
        assert!(decode(&bytes, Encoding::UTF_8).is_none());
        let f = round_trip(&bytes, gbk);
        assert_eq!(f.encoding, gbk);
    }

    #[test]
    fn binary() {
        assert!(decode(b"\x7fELF\0\0\x01", Encoding::UTF_8).is_none());
    }
}
